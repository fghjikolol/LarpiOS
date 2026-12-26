// SPDX-License-Identifier: GPL-3.0-or-later
//
// Vendored from tiann/iauth@88c16e9be61b92914ad474b30f35a6ed5fa58670 (GPL-3.0-or-later); adapted for OneiOS.
//
// iOS-27 clean sign-in / sign-out compatibility hooks, ported from iauth's src/auth_compat.mm
// (the AuthKit/BAA, CDP, IDSSignInController, iCloud NAC and identity, AppleAccount sign-out and
// MobileActivation parts).
// On a hosted-XNU phone with no Apple SEP, no hardware APNs registration and missing cloud/backup
// daemons, iOS otherwise stalls Apple-ID sign-in for ~180 s (IDSSignInController), loops cdpd
// repair, blocks sign-out on absent dataclass daemons, and refuses AppleAccount removal
// (ACErrorDeniedByPlugin). These hooks make the no-Mac, on-device flow complete.
//
// This file is kept GPL-3.0-or-later and separate from the BSD-2-Clause-Patent OneiOSAppleID.mm on
// purpose: iauth is GPL and its code is never laundered into a permissive file. The only coupling is
// that OneiOSAppleID.mm exposes three thin bridges (oneios_signin_replace_method /
// oneios_signin_anisette_* / oneios_signin_build_baa) so these hooks reuse OneiOS's ABI check and
// on-device Anisette provider instead of duplicating them. Every hook goes through that ABI check and
// is class-gated, so it is a no-op where the framework is absent and refused-and-logged once on an
// unexpected ABI (OneiOS's "guarded, logged-once, never force-patched" rule).

#if defined(__APPLE__) && defined(__OBJC__)

#import "OneiOSSignInCompat.h"
#include "OneiOSCompatLogic.h"

#import <dispatch/dispatch.h>
#import <objc/message.h>
#import <os/lock.h>
#import <os/log.h>
#import <pthread.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <time.h>

#define SIGNIN_LOG(fmt, ...) os_log(OS_LOG_DEFAULT, "OneiOSSignInCompat: " fmt, ##__VA_ARGS__)

namespace {

// Standard self/_cmd prefix tables for the ABI check.
const char *const kArgs0[] = {"@", ":"};
const char *const kArgs1Obj[] = {"@", ":", "@"};
const char *const kArgs2Obj[] = {"@", ":", "@", "@"};
const char *const kArgs4Obj[] = {"@", ":", "@", "@", "@", "@"};
const char *const kArgs8Obj[] = {"@", ":", "@", "@", "@", "@", "@", "@", "@", "@"};
const char *const kArgs3Obj[] = {"@", ":", "@", "@", "@"};              // obj, obj, completion
const char *const kArgsChange[] = {"@", ":", "@", "INT", "@", "@"};       // account, change type, store, old account
const char *const kArgsCtxForceComp[] = {"@", ":", "@", "BOOL", "@"};   // ctx, forceFetch, completion
const char *const kArgsCanRemove[] = {"@", ":", "@", "@", "^@"};        // account, store, NSError**
const char *const kArgsSignInCred[] = {"@", ":", "@", "@", "INT", "BOOL", "@"};
const char *const kArgsSignInUser[] = {"@", ":", "@", "INT", "BOOL", "@"};
const char *const kArgsExcludeBaa[] = {"@", ":", "@", "@", "@"};        // procName, hostName, completion

int64_t parse_u64_obj(id obj) {
  if ([obj isKindOfClass:[NSNumber class]]) return [(NSNumber *)obj unsignedLongLongValue];
  if ([obj isKindOfClass:[NSString class]]) return strtoull([(NSString *)obj UTF8String], nullptr, 10);
  return 0;
}

bool is_internal_key(NSString *k) {
  // The provider also returns GSA-scoped client-info / device-id helper keys; never forward those.
  return [k hasPrefix:@"X-Idroid-"] || [k hasPrefix:@"X-Redwood-"] || [k hasPrefix:@"X-OneiOS-"];
}

bool baa_has_mid_otp(id obj) {
  if (!obj) return false;
  SEL midSel = sel_registerName("machineID");
  SEL otpSel = sel_registerName("oneTimePassword");
  if (![obj respondsToSelector:midSel] || ![obj respondsToSelector:otpSel]) return false;
  id mid = ((id (*)(id, SEL))objc_msgSend)(obj, midSel);
  id otp = ((id (*)(id, SEL))objc_msgSend)(obj, otpSel);
  return [mid isKindOfClass:[NSString class]] && [(NSString *)mid length] > 0 &&
         [otp isKindOfClass:[NSString class]] && [(NSString *)otp length] > 0;
}

void baa_fill_from_hdrs(id baa, NSDictionary *hdrs) {
  if (!baa || !hdrs) return;
  id mid = hdrs[@"X-Apple-I-MD-M"];
  id otp = hdrs[@"X-Apple-I-MD"];
  if (![mid isKindOfClass:[NSString class]] || [(NSString *)mid length] == 0 ||
      ![otp isKindOfClass:[NSString class]] || [(NSString *)otp length] == 0) {
    return;
  }
  uint64_t rinfo = (uint64_t)parse_u64_obj(hdrs[@"X-Apple-I-MD-RINFO"]);
  SEL setMid = sel_registerName("setMachineID:");
  SEL setOtp = sel_registerName("setOneTimePassword:");
  SEL setRi = sel_registerName("setRoutingInfo:");
  SEL setExcl = sel_registerName("setClientOrHostExcludesBAA:");
  if ([baa respondsToSelector:setMid]) ((void (*)(id, SEL, id))objc_msgSend)(baa, setMid, mid);
  if ([baa respondsToSelector:setOtp]) ((void (*)(id, SEL, id))objc_msgSend)(baa, setOtp, otp);
  if ([baa respondsToSelector:setRi]) ((void (*)(id, SEL, uint64_t))objc_msgSend)(baa, setRi, rinfo);
  if ([baa respondsToSelector:setExcl]) ((void (*)(id, SEL, BOOL))objc_msgSend)(baa, setExcl, YES);
}

void reply_ok_bool_async(void (^completion)(BOOL, NSError *), BOOL ok) {
  if (!completion) return;
  void (^cb)(BOOL, NSError *) = [completion copy];
  dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{ cb(ok, nil); });
}

void reply_ok_err_async(void (^completion)(NSError *)) {
  if (!completion) return;
  void (^cb)(NSError *) = [completion copy];
  dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{ cb(nil); });
}

NSString *acct_type_ident(id account) {
  if (!account || ![account respondsToSelector:sel_registerName("accountType")]) return nil;
  id at = ((id (*)(id, SEL))objc_msgSend)(account, sel_registerName("accountType"));
  if (!at || ![at respondsToSelector:sel_registerName("identifier")]) return nil;
  id ident = ((id (*)(id, SEL))objc_msgSend)(at, sel_registerName("identifier"));
  return [ident isKindOfClass:[NSString class]] ? (NSString *)ident : nil;
}

// --- BAA attestation exemption ---------------------------------------------------------------

__thread int t_in_baa_hook = 0;

IMP g_orig_ak_device_strong_id = nullptr;
BOOL g_h_ak_device_strong_id = NO;
BOOL hook_ak_device_strong_id(id, SEL) { return NO; }

IMP g_orig_ak_should_exclude_baa = nullptr;
BOOL g_h_ak_should_exclude_baa = NO;
void hook_ak_should_exclude_baa(id, SEL, id, id, void (^completion)(BOOL, NSError *)) {
  if (!completion) return;
  void (^cb)(BOOL, NSError *) = [completion copy];
  dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{ cb(YES, nil); });
}

IMP g_orig_nat_vm_baa_exempt = nullptr;
BOOL g_h_nat_vm_baa_exempt = NO;
BOOL hook_nat_vm_baa_exempt(id, SEL) { return YES; }

typedef void (*baa_update_fn)(id, SEL, id);
IMP g_orig_baa_update = nullptr;
BOOL g_h_baa_update = NO;
void hook_baa_update(id self, SEL _cmd, id anisetteData) {
  auto orig = reinterpret_cast<baa_update_fn>(g_orig_baa_update);
  if (t_in_baa_hook > 0) {
    if (orig) orig(self, _cmd, anisetteData);
    return;
  }
  t_in_baa_hook++;
  NSDictionary *hdrs = nil;
  id useData = anisetteData;
  if (!baa_has_mid_otp(useData) && oneios_signin_anisette_available()) {
    hdrs = oneios_signin_anisette_headers();
    id made = oneios_signin_build_baa(hdrs);  // an AKBAAAttestationData carrying the same mid/otp
    if (made) useData = made;
  }
  if (orig) orig(self, _cmd, useData);
  if (!baa_has_mid_otp(self)) {
    if (!hdrs) hdrs = oneios_signin_anisette_headers();
    baa_fill_from_hdrs(self, hdrs);
  }
  t_in_baa_hook--;
}

typedef void (*baa_encode_fn)(id, SEL, id);
IMP g_orig_baa_encode = nullptr;
BOOL g_h_baa_encode = NO;
void hook_baa_encode(id self, SEL _cmd, id coder) {
  auto orig = reinterpret_cast<baa_encode_fn>(g_orig_baa_encode);
  if (t_in_baa_hook == 0 && !baa_has_mid_otp(self) && oneios_signin_anisette_available()) {
    t_in_baa_hook++;
    baa_fill_from_hdrs(self, oneios_signin_anisette_headers());
    t_in_baa_hook--;
  }
  if (orig) orig(self, _cmd, coder);
}

typedef NSDictionary *(*baa_headers_fn)(id, SEL);
IMP g_orig_baa_headers = nullptr;
BOOL g_h_baa_headers = NO;
NSDictionary *hook_baa_headers(id self, SEL _cmd) {
  auto orig = reinterpret_cast<baa_headers_fn>(g_orig_baa_headers);
  if (t_in_baa_hook > 0) return orig ? orig(self, _cmd) : nil;
  t_in_baa_hook++;
  NSDictionary *hdrs = nil;
  if (!baa_has_mid_otp(self) && oneios_signin_anisette_available()) {
    hdrs = oneios_signin_anisette_headers();
    baa_fill_from_hdrs(self, hdrs);
  }
  NSDictionary *origDict = orig ? orig(self, _cmd) : nil;
  bool origIsDict = [origDict isKindOfClass:[NSDictionary class]];
  bool hasMd = origIsDict && [origDict[@"X-Apple-I-MD"] isKindOfClass:[NSString class]] &&
               [(NSString *)origDict[@"X-Apple-I-MD"] length] > 0;
  bool hasMdm = origIsDict && [origDict[@"X-Apple-I-MD-M"] isKindOfClass:[NSString class]] &&
                [(NSString *)origDict[@"X-Apple-I-MD-M"] length] > 0;
  bool hasRinfo = origIsDict && origDict[@"X-Apple-I-MD-RINFO"] != nil;
  NSDictionary *res = origDict;
  if ((!origIsDict || !hasMd || !hasMdm || !hasRinfo) && oneios_signin_anisette_available()) {
    if (!hdrs) hdrs = oneios_signin_anisette_headers();
    if (hdrs) {
      NSMutableDictionary *merged =
          origIsDict ? [NSMutableDictionary dictionaryWithDictionary:origDict]
                     : [NSMutableDictionary dictionaryWithCapacity:hdrs.count];
      for (NSString *k in hdrs) {
        if (is_internal_key(k)) continue;
        id v = hdrs[k];
        if ([v isKindOfClass:[NSString class]] && [(NSString *)v length] > 0) merged[k] = v;
      }
      res = merged;
    }
  }
  t_in_baa_hook--;
  return res;
}

IMP g_orig_svc_refresh_baa = nullptr;
BOOL g_h_svc_refresh_baa = NO;
void hook_svc_refresh_baa(id, SEL, void (^completion)(NSError *)) { reply_ok_err_async(completion); }

IMP g_orig_apc_refresh_baa = nullptr;
BOOL g_h_apc_refresh_baa = NO;
void hook_apc_refresh_baa(id, SEL, void (^completion)(NSError *)) { reply_ok_err_async(completion); }

// --- cdpd repair-loop prevention -------------------------------------------------------------

typedef void (*cdpd_state_fn)(id, SEL, id, id, void (^)(BOOL, BOOL, NSError *));
IMP g_orig_cdpd_handle_state = nullptr;
BOOL g_h_cdpd_handle_state = NO;
void hook_cdpd_handle_state(id self, SEL _cmd, id ctx, id uiProvider, void (^completion)(BOOL, BOOL, NSError *)) {
  auto orig = reinterpret_cast<cdpd_state_fn>(g_orig_cdpd_handle_state);
  if (uiProvider != nil) {
    SIGNIN_LOG("cdpd handleCloudDataProtectionState interactive -> short-circuit (YES,NO,nil)");
    if (completion) {
      void (^cb)(BOOL, BOOL, NSError *) = [completion copy];
      dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{ cb(YES, NO, nil); });
    }
    return;
  }
  if (orig) orig(self, _cmd, ctx, uiProvider, completion);
}

typedef void (*cdpd_repair_fn)(id, SEL, id, id, void (^)(BOOL, NSError *));
IMP g_orig_cdpd_repair_cdp = nullptr;
BOOL g_h_cdpd_repair_cdp = NO;
void hook_cdpd_repair_cdp(id self, SEL _cmd, id ctx, id uiProvider, void (^completion)(BOOL, NSError *)) {
  auto orig = reinterpret_cast<cdpd_repair_fn>(g_orig_cdpd_repair_cdp);
  if (uiProvider != nil) {
    SIGNIN_LOG("cdpd repairCloudDataProtectionState interactive -> short-circuit");
    reply_ok_bool_async(completion, YES);
    return;
  }
  if (orig) orig(self, _cmd, ctx, uiProvider, completion);
}

IMP g_orig_cdpd_repair_pdp = nullptr;
BOOL g_h_cdpd_repair_pdp = NO;
void hook_cdpd_repair_pdp(id self, SEL _cmd, id ctx, id uiProvider, void (^completion)(BOOL, NSError *)) {
  auto orig = reinterpret_cast<cdpd_repair_fn>(g_orig_cdpd_repair_pdp);
  if (uiProvider != nil) {
    SIGNIN_LOG("cdpd repairPDPState interactive -> short-circuit");
    reply_ok_bool_async(completion, YES);
    return;
  }
  if (orig) orig(self, _cmd, ctx, uiProvider, completion);
}

IMP g_orig_cdpd_should_repair = nullptr;
BOOL g_h_cdpd_should_repair = NO;
void hook_cdpd_should_repair(id, SEL, id, BOOL, void (^completion)(BOOL, NSError *)) {
  reply_ok_bool_async(completion, NO);
}

IMP g_orig_cdpd_should_auth_repair = nullptr;
BOOL g_h_cdpd_should_auth_repair = NO;
void hook_cdpd_should_auth_repair(id, SEL, id, BOOL, void (^completion)(BOOL, NSError *)) {
  reply_ok_bool_async(completion, NO);
}

IMP g_orig_cdpd_should_silent = nullptr;
BOOL g_h_cdpd_should_silent = NO;
void hook_cdpd_should_silent(id, SEL, id, BOOL, void (^completion)(BOOL, NSError *)) {
  reply_ok_bool_async(completion, NO);
}

IMP g_orig_cdpd_allow_enroll = nullptr;
BOOL g_h_cdpd_allow_enroll = NO;
BOOL hook_cdpd_allow_enroll(id, SEL) { return NO; }

// --- IDSSignInController: avoid the 180 s APNs registration stall -----------------------------

typedef double (*ids_timeout_fn)(id, SEL);
IMP g_orig_ids_timeout = nullptr;
BOOL g_h_ids_timeout = NO;
double hook_ids_timeout(id self, SEL _cmd) {
  auto orig = reinterpret_cast<ids_timeout_fn>(g_orig_ids_timeout);
  double v = orig ? orig(self, _cmd) : 5.0;
  return (v > 5.0 || v <= 0.0) ? 5.0 : v;
}

typedef void (*ids_cred_fn)(id, SEL, id, id, unsigned long long, BOOL, id);
IMP g_orig_ids_cred = nullptr;
BOOL g_h_ids_cred = NO;
void hook_ids_cred(id self, SEL _cmd, id user, id cred, unsigned long long svc, BOOL waitReg, id comp) {
  auto orig = reinterpret_cast<ids_cred_fn>(g_orig_ids_cred);
  if (waitReg) SIGNIN_LOG("IDSSignInController svc=%llu waitUntilRegistered=1 -> NO (avoid 180s APNs stall)", svc);
  if (orig) orig(self, _cmd, user, cred, svc, NO, comp);
}

typedef void (*ids_user_fn)(id, SEL, id, unsigned long long, BOOL, id);
IMP g_orig_ids_user = nullptr;
BOOL g_h_ids_user = NO;
void hook_ids_user(id self, SEL _cmd, id user, unsigned long long svc, BOOL waitReg, id comp) {
  auto orig = reinterpret_cast<ids_user_fn>(g_orig_ids_user);
  if (waitReg) SIGNIN_LOG("IDSSignInController(noCred) svc=%llu waitUntilRegistered=1 -> NO", svc);
  if (orig) orig(self, _cmd, user, svc, NO, comp);
}

// --- Find-My veto override: ACDAccountNotifier canRemoveAccount ------------------------------

typedef BOOL (*acd_can_remove_fn)(id, SEL, id, id, NSError *__autoreleasing *);
IMP g_orig_acd_can_remove = nullptr;
BOOL g_h_acd_can_remove = NO;
BOOL hook_acd_can_remove(id self, SEL _cmd, id account, id store, NSError *__autoreleasing *error) {
  auto orig = reinterpret_cast<acd_can_remove_fn>(g_orig_acd_can_remove);
  NSError *localErr = nil;
  BOOL ok = orig ? orig(self, _cmd, account, store, &localErr) : YES;
  NSString *acctType = acct_type_ident(account);
  if (!ok) {
    // Missing Find-My SEP / backupd can make a notification plugin reject AppleAccount removal
    // with ACErrorDeniedByPlugin (17); override only that exact case.
    if ([acctType isEqualToString:@"com.apple.account.AppleAccount"] && localErr &&
        [localErr.domain isEqualToString:@"com.apple.accounts"] && localErr.code == 17L) {
      SIGNIN_LOG("ACDAccountNotifier.canRemoveAccount override AppleAccount ACErrorDeniedByPlugin -> YES");
      if (error) *error = nil;
      return YES;
    }
  }
  if (error) *error = localErr;
  return ok;
}

// --- Fast legacy sign-out path ---------------------------------------------------------------

IMP g_orig_aa_better_signout = nullptr;
BOOL g_h_aa_better_signout = NO;
BOOL hook_aa_better_signout(id, SEL) { return NO; }

IMP g_orig_aaui_signout_redesign = nullptr;
BOOL g_h_aaui_signout_redesign = NO;
BOOL hook_aaui_signout_redesign(id, SEL) { return NO; }

// Many dataclass daemons (backupd, homed, healthd, ...) are absent, so dataclassActionsForAccountDeletion:
// blocks for minutes. Returning empty @{} lets AAUISignOutController proceed to confirmation & removal.
IMP g_orig_aaui_so_dataclass = nullptr;
BOOL g_h_aaui_so_dataclass = NO;
id hook_aaui_so_dataclass(id, SEL) { return @{}; }

// --- mobileactivationd local activation state ------------------------------------------------

IMP g_orig_mad_should_hactivate = nullptr;
BOOL g_h_mad_should_hactivate = NO;
BOOL hook_mad_should_hactivate(id, SEL) { return YES; }

typedef void (*mad_get_state_fn)(id, SEL, void (^)(id, id));
IMP g_orig_mad_get_state = nullptr;
BOOL g_h_mad_get_state = NO;
void hook_mad_get_state(id self, SEL _cmd, void (^completion)(id, id)) {
  auto orig = reinterpret_cast<mad_get_state_fn>(g_orig_mad_get_state);
  if (!orig) {
    if (completion) completion(@"Activated", nil);
    return;
  }
  if (!completion) {
    orig(self, _cmd, completion);
    return;
  }
  void (^cb)(id, id) = [completion copy];
  orig(self, _cmd, ^(id state, id err) {
    if ([state isKindOfClass:[NSDictionary class]]) {
      NSDictionary *d = (NSDictionary *)state;
      id cur = d[@"ActivationState"];
      if ([cur isKindOfClass:[NSString class]] && [(NSString *)cur isEqualToString:@"Activated"] && !err) {
        cb(state, nil);
        return;
      }
      NSMutableDictionary *md = [d mutableCopy];
      md[@"ActivationState"] = @"Activated";
      cb(md, nil);
      return;
    }
    if ([state isKindOfClass:[NSString class]]) {
      cb(@"Activated", nil);
      return;
    }
    cb(state ?: @"Activated", state ? err : nil);
  });
}

// --- Every other way AuthKit asks for, renews or resets this device's registration -----------------
// OneiOSAppleID.mm answers the two most used. Each one left to Apple's code ends at adid and the Secure Enclave, which
// never answer here: after the password Settings then loads for ever. Apple's servers ask for a renewal ("sync",
// "reset") when they do not know the device, so a new device meets these first.

typedef void (^DataReply)(id, NSError *);
typedef void (^OkReply)(BOOL, NSError *);

NSError *no_anisette(void) { return [NSError errorWithDomain:@"AKAnisetteError" code:-8004 userInfo:nil]; }

id anisette_now(NSError *__autoreleasing *error) {
  id data = oneios_signin_build_anisette(oneios_signin_anisette_headers());
  if (error) *error = data ? nil : no_anisette();
  return data;
}

void in_background(void (^work)(void)) {
  dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{ @autoreleasepool { work(); } });
}

void give_data(DataReply reply) {
  if (!reply) return;
  DataReply cb = [reply copy];
  in_background(^{
    NSError *err = nil;
    id data = anisette_now(&err);
    cb(data, err);
  });
}

void give_registered(OkReply reply) {
  if (!reply) return;
  OkReply cb = [reply copy];
  in_background(^{
    bool ok = oneios_signin_anisette_headers() != nil;
    cb(ok, ok ? nil : no_anisette());
  });
}

// An order from Apple's servers to register or sync this device, in whichever of its forms.
void carry_out_order(void (^done)(BOOL)) {
  static oneios_order_run run;
  static os_unfair_lock lock = OS_UNFAIR_LOCK_INIT;
  os_unfair_lock_lock(&lock);
  const int answer = oneios_order_answer_c(&run, (long long)(clock_gettime_nsec_np(CLOCK_MONOTONIC) / 1000000ULL));
  os_unfair_lock_unlock(&lock);
  os_log(OS_LOG_DEFAULT, "OneiOSSignIn: Apple asked for this device's registration again: %{public}d", answer);
  if (answer <= 0) {
    in_background(^{ done(answer == 0 && oneios_signin_reprovision() != nil); });
    return;
  }
  dispatch_after(dispatch_time(DISPATCH_TIME_NOW, answer * (int64_t)NSEC_PER_SEC),
                 dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
                   @autoreleasepool { done(oneios_signin_anisette_headers() != nil); }
                 });
}
void give_order(OkReply reply) {
  if (!reply) return;
  OkReply cb = [reply copy];
  carry_out_order(^(BOOL ok) { cb(ok, ok ? nil : no_anisette()); });
}

void data_2(id, SEL, id, DataReply cb) { give_data(cb); }
void data_3(id, SEL, id, id, DataReply cb) { give_data(cb); }
void data_bool(id, SEL, BOOL, DataReply cb) { give_data(cb); }
void data_bool_obj(id, SEL, BOOL, id, DataReply cb) { give_data(cb); }
id data_now(id, SEL, NSError *__autoreleasing *err) { return anisette_now(err); }
id data_now_obj(id, SEL, id, NSError *__autoreleasing *err) { return anisette_now(err); }
id data_now_bool(id, SEL, BOOL, NSError *__autoreleasing *err) { return anisette_now(err); }
void provision_1(id, SEL, OkReply cb) { give_registered(cb); }
void provision_2(id, SEL, id, OkReply cb) { give_registered(cb); }
void erase_1(id, SEL, OkReply cb) { give_order(cb); }
void erase_2(id, SEL, id, OkReply cb) { give_order(cb); }
void sync_2(id, SEL, id, OkReply cb) { give_order(cb); }
void sync_3(id, SEL, id, id, OkReply cb) { give_order(cb); }
void reset_1(id, SEL, void (^reply)(NSError *)) {
  if (!reply) return;
  void (^cb)(NSError *) = [reply copy];
  carry_out_order(^(BOOL ok) { cb(ok ? nil : no_anisette()); });
}
void time_client(id, SEL, id, void (^cb)(NSError *)) { reply_ok_err_async(cb); }
// The service's own block has the adjusted time first.
void time_service(id, SEL, id, void (^reply)(uint64_t, NSError *)) {
  if (!reply) return;
  void (^cb)(uint64_t, NSError *) = [reply copy];
  in_background(^{ cb(1, nil); });
}

struct Registration {
  const char *cls, *sel, *ret;
  unsigned argc;
  const char *args[5];  // after self and _cmd
  IMP imp;
};
#define R(cls, sel, ret, fn, ...) \
  {cls, sel, ret, sizeof((const char *[]){__VA_ARGS__}) / sizeof(char *), {__VA_ARGS__}, reinterpret_cast<IMP>(fn)}
const char kNative[] = "AKNativeAnisetteService";
const char kService[] = "AKAnisetteProvisioningService";
const char kClient[] = "AKAnisetteProvisioningController";
const Registration kRegistration[] = {
    R(kNative, "provisionAnisetteWithCompletion:", "v", provision_1, "@"),
    R(kNative, "syncAnisetteWithSIMData:completion:", "v", sync_2, "@", "@"),
    R(kNative, "eraseAnisetteWithCompletion:", "v", erase_1, "@"),
    R(kNative, "legacyAnisetteDataForDSID:withCompletion:", "v", data_2, "@", "@"),
    R(kService, "fetchAnisetteDataAndProvisionIfNecessary:device:completion:", "v", data_bool_obj, "BOOL", "@", "@"),
    R(kService, "provisionAnisetteForContext:withCompletion:", "v", provision_2, "@", "@"),
    R(kService, "provisionAnisetteForDevice:completion:", "v", provision_2, "@", "@"),
    R(kService, "syncAnisetteForContext:withSIMData:completion:", "v", sync_3, "@", "@", "@"),
    R(kService, "syncAnisetteWithSIMData:device:completion:", "v", sync_3, "@", "@", "@"),
    R(kService, "eraseAnisetteForDevice:completion:", "v", erase_2, "@", "@"),
    R(kService, "resetDeviceIdentityWithCompletion:", "v", reset_1, "@"),
    R(kService, "setTimeAdjustmentWithServerTime:completion:", "v", time_service, "@", "@"),
    R(kService, "legacyAnisetteDataForDSID:device:completion:", "v", data_3, "@", "@", "@"),
    R(kService, "legacyAnisetteDataForContext:DSID:withCompletion:", "v", data_3, "@", "@", "@"),
    R(kClient, "anisetteDataWithError:", "@", data_now, "^@"),
    R(kClient, "anisetteDataForURLRequest:error:", "@", data_now_obj, "@", "^@"),
    R(kClient, "fetchAnisetteDataAndProvisionIfNecessary:error:", "@", data_now_bool, "BOOL", "^@"),
    R(kClient, "_fetchAnisetteDataAndProvisionIfNecessary:error:", "@", data_now_bool, "BOOL", "^@"),
    R(kClient, "fetchAnisetteDataAndProvisionIfNecessary:withCompletion:", "v", data_bool, "BOOL", "@"),
    R(kClient, "_fetchAnisetteDataAndProvisionIfNecessary:withCompletion:", "v", data_bool, "BOOL", "@"),
    R(kClient, "legacyAnisetteDataForDSID:withCompletion:", "v", data_2, "@", "@"),
    R(kClient, "syncWithSIMData:completion:", "v", sync_2, "@", "@"),
    R(kClient, "eraseWithCompletion:", "v", erase_1, "@"),
    R(kClient, "resetDeviceIdentityWithCompletion:", "v", reset_1, "@"),
    R(kClient, "setTimeAdjustmentWithServerTime:completion:", "v", time_client, "@", "@"),
    R(kClient, "provisionWithCompletion:", "v", provision_1, "@"),
};
#undef R
BOOL g_h_registration[sizeof(kRegistration) / sizeof(kRegistration[0])];

// --- iCloud sign-in: the NAC signature and one device identity --------------------------------
// setup.icloud.com refuses a login without X-MMe-Nas-Qualify (HTTP 400, x-apple-reason-code 3005). Apple's own
// signer needs hardware that this iPhone does not have, so sapd signs on the phone.

NSString *str_or_nil(id v) {
  return [v isKindOfClass:[NSString class]] && [(NSString *)v length] > 0 ? (NSString *)v : nil;
}

bool url_is_gsa(NSURL *u) {
  return [u.scheme.lowercaseString isEqualToString:@"https"] && oneios_host_is_gsa_c(u.host.UTF8String);
}
bool url_is_icloud(NSURL *u) {
  return [u.scheme.lowercaseString isEqualToString:@"https"] && oneios_host_is_icloud_c(u.host.UTF8String);
}
bool wants_icloud(void) {
  static bool wants = oneios_appleid_wants_icloud_login_c(getprogname()) != 0;
  return wants;
}
bool url_wants_identity(NSURL *u) { return url_is_gsa(u) || (wants_icloud() && url_is_icloud(u)); }

// NSDictionary keys are case sensitive and header names are not.
void set_ci(NSMutableDictionary *d, NSString *key, id val) {
  for (id k in d.allKeys) {
    if ([k isKindOfClass:[NSString class]] && [(NSString *)k caseInsensitiveCompare:key] == NSOrderedSame)
      [d removeObjectForKey:k];
  }
  d[key] = val;
}
id get_ci(NSDictionary *d, NSString *key) {
  for (id k in d) {
    if ([k isKindOfClass:[NSString class]] && [(NSString *)k caseInsensitiveCompare:key] == NSOrderedSame) return d[k];
  }
  return nil;
}

NSArray<NSString *> *md_keys(void) {
  return @[ @"X-Apple-I-MD", @"X-Apple-I-MD-M", @"X-Apple-I-MD-RINFO", @"X-Apple-I-MD-LU" ];
}

void apply_identity(NSMutableURLRequest *req) {
  if (!url_wants_identity(req.URL)) return;
  NSDictionary *who = oneios_signin_gsa_identity();
  if (!who) return;
  NSString *device = who[@"device"];
  [req setValue:who[@"client"] forHTTPHeaderField:@"X-MMe-Client-Info"];
  [req setValue:device forHTTPHeaderField:@"X-Mme-Device-Id"];
  [req setValue:device forHTTPHeaderField:@"X-Apple-I-Provisioning-Device-Id"];
  if (url_is_icloud(req.URL)) {
    [req setValue:device forHTTPHeaderField:@"Device-UDID"];
    [req setValue:device forHTTPHeaderField:@"X-Apple-Device-Id"];
    if ([req valueForHTTPHeaderField:@"X-Client-UDID"]) [req setValue:device forHTTPHeaderField:@"X-Client-UDID"];
  }
  if (str_or_nil(who[@"user"])) [req setValue:who[@"user"] forHTTPHeaderField:@"X-Apple-I-MD-LU"];
}

void apply_anisette_and_identity(id obj) {
  if (![obj isKindOfClass:[NSMutableURLRequest class]]) return;
  NSMutableURLRequest *req = (NSMutableURLRequest *)obj;
  if (!url_is_gsa(req.URL) && !url_is_icloud(req.URL)) return;
  NSDictionary *hdrs = oneios_signin_anisette_headers();
  if (!hdrs) return;
  for (NSString *k in md_keys()) {
    if (str_or_nil(hdrs[k])) [req setValue:hdrs[k] forHTTPHeaderField:k];
  }
  apply_identity(req);
}

typedef void (*void_fn)(id, SEL);
typedef void (*void_obj_fn)(id, SEL, id);
typedef void (*void_obj_block_fn)(id, SEL, id, id);
typedef id (*id_fn)(id, SEL);

// Each hook's original and its "installed" flag.
#define SIGNIN_SLOT(name) \
  IMP g_orig_##name = nullptr; \
  BOOL g_h_##name = NO

SIGNIN_SLOT(add_anisette);
void hook_add_anisette(id self, SEL _cmd) {
  NSDictionary *hdrs = [self isKindOfClass:[NSMutableURLRequest class]] ? oneios_signin_anisette_headers() : nil;
  if (!hdrs) {
    auto orig = reinterpret_cast<void_fn>(g_orig_add_anisette);
    if (orig) orig(self, _cmd);
    return;
  }
  NSMutableURLRequest *req = (NSMutableURLRequest *)self;
  for (NSString *k in hdrs) {
    if (!is_internal_key(k) && str_or_nil(hdrs[k])) [req setValue:hdrs[k] forHTTPHeaderField:k];
  }
  apply_identity(req);
}

SIGNIN_SLOT(add_attest);
void hook_add_attest(id self, SEL _cmd) {
  auto orig = reinterpret_cast<void_fn>(g_orig_add_attest);
  if (orig) orig(self, _cmd);
  apply_anisette_and_identity(self);
}

SIGNIN_SLOT(add_client_info);
void hook_add_client_info(id self, SEL _cmd) {
  auto orig = reinterpret_cast<void_fn>(g_orig_add_client_info);
  if (orig) orig(self, _cmd);
  if (![self isKindOfClass:[NSMutableURLRequest class]] || !url_wants_identity([(NSURLRequest *)self URL])) return;
  NSString *client = oneios_signin_gsa_identity()[@"client"];
  if (client) [(NSMutableURLRequest *)self setValue:client forHTTPHeaderField:@"X-MMe-Client-Info"];
}

SIGNIN_SLOT(add_udid);
void hook_add_udid(id self, SEL _cmd) {
  auto orig = reinterpret_cast<void_fn>(g_orig_add_udid);
  if (orig) orig(self, _cmd);
  if ([self isKindOfClass:[NSMutableURLRequest class]]) apply_identity((NSMutableURLRequest *)self);
}

SIGNIN_SLOT(add_prov_udid);
void hook_add_prov_udid(id self, SEL _cmd) {
  auto orig = reinterpret_cast<void_fn>(g_orig_add_prov_udid);
  if (orig) orig(self, _cmd);
  if ([self isKindOfClass:[NSMutableURLRequest class]]) apply_identity((NSMutableURLRequest *)self);
}

SIGNIN_SLOT(aa_devid);
void hook_aa_devid(id self, SEL _cmd) {
  auto orig = reinterpret_cast<void_fn>(g_orig_aa_devid);
  if (orig) orig(self, _cmd);
  if ([self isKindOfClass:[NSMutableURLRequest class]]) apply_identity((NSMutableURLRequest *)self);
}

SIGNIN_SLOT(srl_sign);
void hook_srl_sign(id self, SEL _cmd, id req) {
  auto orig = reinterpret_cast<void_obj_fn>(g_orig_srl_sign);
  if (orig) orig(self, _cmd, req);
  apply_anisette_and_identity(req);
}

SIGNIN_SLOT(srl_sign_block);
void hook_srl_sign_block(id self, SEL _cmd, id req, void (^completion)(BOOL, NSError *)) {
  auto orig = reinterpret_cast<void_obj_block_fn>(g_orig_srl_sign_block);
  if (!orig) return;
  void (^cb)(BOOL, NSError *) = [completion copy];
  orig(self, _cmd, req, ^(BOOL ok, NSError *err) {
    if (ok) apply_anisette_and_identity(req);
    if (cb) cb(ok, err);
  });
}

SIGNIN_SLOT(srl_common);
void hook_srl_common(id self, SEL _cmd, id req) {
  auto orig = reinterpret_cast<void_obj_fn>(g_orig_srl_common);
  if (orig) orig(self, _cmd, req);
  apply_anisette_and_identity(req);
}

SIGNIN_SLOT(rui_load);
void hook_rui_load(id self, SEL _cmd, id req) {
  apply_anisette_and_identity(req);
  auto orig = reinterpret_cast<void_obj_fn>(g_orig_rui_load);
  if (orig) orig(self, _cmd, req);
}

SIGNIN_SLOT(rui_load_main);
void hook_rui_load_main(id self, SEL _cmd, id req) {
  apply_anisette_and_identity(req);
  auto orig = reinterpret_cast<void_obj_fn>(g_orig_rui_load_main);
  if (orig) orig(self, _cmd, req);
}

// akd's GrandSlam session: the same identity in the headers and in the signed "cpd" part of the body.
typedef id (*aias_fn)(id, SEL, id, id, id, id, id, id, id, id);
SIGNIN_SLOT(aias);
id hook_aias(id self, SEL _cmd, id url, id data, id client, id proxied, id companion, id team, id clientID, id headers) {
  auto orig = reinterpret_cast<aias_fn>(g_orig_aias);
  if (!orig) return nil;
  NSDictionary *who = nil;
  NSDictionary *hdrs = nil;
  if ([url isKindOfClass:[NSURL class]] && url_is_gsa((NSURL *)url)) {
    who = oneios_signin_gsa_identity();
    hdrs = who ? oneios_signin_anisette_headers() : nil;
  }
  if (!who || !hdrs) return orig(self, _cmd, url, data, client, proxied, companion, team, clientID, headers);
  NSMutableDictionary *h = [headers isKindOfClass:[NSDictionary class]] ? [(NSDictionary *)headers mutableCopy]
                                                                        : [NSMutableDictionary dictionary];
  set_ci(h, @"X-MMe-Client-Info", who[@"client"]);
  set_ci(h, @"X-Mme-Device-Id", who[@"device"]);
  if (get_ci(h, @"X-Apple-I-Provisioning-Device-Id")) set_ci(h, @"X-Apple-I-Provisioning-Device-Id", who[@"device"]);
  for (NSString *k in md_keys()) {
    if (str_or_nil(hdrs[k])) set_ci(h, k, hdrs[k]);
  }
  id body = data;
  id cpd = [data isKindOfClass:[NSDictionary class]] ? ((NSDictionary *)data)[@"cpd"] : nil;
  if ([cpd isKindOfClass:[NSDictionary class]]) {
    NSMutableDictionary *c = [(NSDictionary *)cpd mutableCopy];
    set_ci(c, @"X-Mme-Device-Id", who[@"device"]);
    if (get_ci(c, @"X-MMe-Client-Info")) set_ci(c, @"X-MMe-Client-Info", who[@"client"]);
    if (get_ci(c, @"X-Apple-I-Provisioning-Device-Id")) set_ci(c, @"X-Apple-I-Provisioning-Device-Id", who[@"device"]);
    for (NSString *k in md_keys()) {
      if (!str_or_nil(hdrs[k])) continue;
      bool number = [k isEqualToString:@"X-Apple-I-MD-RINFO"] && [get_ci(c, k) isKindOfClass:[NSNumber class]];
      set_ci(c, k, number ? (id) @((unsigned long long)parse_u64_obj(hdrs[k])) : (id)hdrs[k]);
    }
    NSMutableDictionary *m = [(NSDictionary *)data mutableCopy];
    m[@"cpd"] = [c copy];
    body = [m copy];
  }
  return orig(self, _cmd, url, body, who[@"client"], proxied, companion, team, clientID, [h copy]);
}

// akd waits 30 s for a push token that never comes without APNs. Answer nil until there is a connection with one.
SIGNIN_SLOT(aps_token);
__thread int t_in_aps_probe = 0;
id hook_aps_token(id self, SEL _cmd) {
  auto orig = reinterpret_cast<id_fn>(g_orig_aps_token);
  Ivar qi = class_getInstanceVariable(object_getClass(self), "_pushServiceQueue");
  Ivar ci = class_getInstanceVariable(object_getClass(self), "_apsConnection");
  id queue = qi ? object_getIvar(self, qi) : nil;
  if (t_in_aps_probe > 0 || !ci || !queue) return orig ? orig(self, _cmd) : nil;
  __block bool ready = false;
  void (^probe)(void) = ^{
    id conn = object_getIvar(self, ci);
    SEL sel = sel_registerName("publicToken");
    ready = conn && [conn respondsToSelector:sel] && ((id (*)(id, SEL))objc_msgSend)(conn, sel) != nil;
  };
  t_in_aps_probe++;
  const char *here = dispatch_queue_get_label(DISPATCH_CURRENT_QUEUE_LABEL);
  const char *there = dispatch_queue_get_label((dispatch_queue_t)queue);
  if (here && there && there[0] && !strcmp(here, there))
    probe();
  else
    dispatch_sync((dispatch_queue_t)queue, probe);
  t_in_aps_probe--;
  return ready && orig ? orig(self, _cmd) : nil;
}

// Without a signature the header is left out: Apple's local signer only yields an error value that Apple refuses.
SIGNIN_SLOT(ak_nac);
id hook_ak_nac(id, SEL, id req) {
  NSData *body = [req isKindOfClass:[NSURLRequest class]] ? [(NSURLRequest *)req HTTPBody] : nil;
  return [oneios_signin_nac_signature(body) base64EncodedStringWithOptions:0];
}

void nac_async(NSData *body, void (^done)(NSData *)) {
  NSData *copy = [body isKindOfClass:[NSData class]] ? [body copy] : [NSData data];
  dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
    @autoreleasepool {
      NSData *sig = oneios_signin_nac_signature(copy);
      SIGNIN_LOG("iCloud signature for %lu bytes: %lu bytes", (unsigned long)copy.length, (unsigned long)sig.length);
      done(sig);
    }
  });
}

SIGNIN_SLOT(ak_nac_block);
void hook_ak_nac_block(id, SEL, id req, void (^completion)(NSString *, NSError *)) {
  if (!completion) return;
  void (^cb)(NSString *, NSError *) = [completion copy];
  nac_async([req isKindOfClass:[NSURLRequest class]] ? [(NSURLRequest *)req HTTPBody] : nil,
            ^(NSData *sig) { cb([sig base64EncodedStringWithOptions:0], nil); });
}

SIGNIN_SLOT(aa_nac);
void hook_aa_nac(id, SEL, id data, void (^completion)(NSData *, NSError *)) {
  if (!completion) return;
  void (^cb)(NSData *, NSError *) = [completion copy];
  nac_async(data, ^(NSData *sig) { cb(sig, nil); });
}

SIGNIN_SLOT(aa_nac_headers);
void hook_aa_nac_headers(id, SEL, id data, id, void (^completion)(NSDictionary *, NSError *)) {
  if (!completion) return;
  void (^cb)(NSDictionary *, NSError *) = [completion copy];
  nac_async(data, ^(NSData *sig) {
    cb(sig ? @{@"X-MMe-Nas-Qualify" : [sig base64EncodedStringWithOptions:0]} : nil, nil);
  });
}

SIGNIN_SLOT(aa_prov_info);
id hook_aa_prov_info(id self, SEL _cmd) {
  Ivar dsid = class_getInstanceVariable(object_getClass(self), "_dsid");
  if (dsid && object_getIvar(self, dsid) == nil) return nil;
  NSDictionary *hdrs = oneios_signin_anisette_headers();
  NSString *mid = str_or_nil(hdrs[@"X-Apple-I-MD-M"]);
  NSString *otp = str_or_nil(hdrs[@"X-Apple-I-MD"]);
  if (mid && otp) return @{@"mid_data" : mid, @"otp_data" : otp};
  auto orig = reinterpret_cast<id_fn>(g_orig_aa_prov_info);
  return orig ? orig(self, _cmd) : nil;
}

SIGNIN_SLOT(aa_request);
id hook_aa_request(id self, SEL _cmd) {
  auto orig = reinterpret_cast<id_fn>(g_orig_aa_request);
  id req = orig ? orig(self, _cmd) : nil;
  if (![req isKindOfClass:[NSURLRequest class]] || !url_is_icloud([(NSURLRequest *)req URL])) return req;
  NSMutableURLRequest *m = [req isKindOfClass:[NSMutableURLRequest class]] ? req : [req mutableCopy];
  apply_identity(m);
  return m;
}

id align_token_exchange(id req) {
  if (![req isKindOfClass:[NSURLRequest class]]) return req;
  NSURL *u = [(NSURLRequest *)req URL];
  if (!url_is_icloud(u) || !oneios_is_icloud_token_exchange_c(u.host.UTF8String, u.path.UTF8String)) return req;
  NSMutableURLRequest *m = [req isKindOfClass:[NSMutableURLRequest class]] ? req : [req mutableCopy];
  apply_identity(m);
  NSDictionary *hdrs = oneios_signin_anisette_headers();
  NSString *mid = str_or_nil(hdrs[@"X-Apple-I-MD-M"]);
  NSString *otp = str_or_nil(hdrs[@"X-Apple-I-MD"]);
  if (mid && otp) {
    [m setValue:otp forHTTPHeaderField:@"X-Apple-MD"];
    [m setValue:mid forHTTPHeaderField:@"X-Apple-MD-M"];
  }
  return m;
}

SIGNIN_SLOT(aa_delegates);
id hook_aa_delegates(id self, SEL _cmd) {
  auto orig = reinterpret_cast<id_fn>(g_orig_aa_delegates);
  return align_token_exchange(orig ? orig(self, _cmd) : nil);
}

SIGNIN_SLOT(aa_login);
id hook_aa_login(id self, SEL _cmd) {
  auto orig = reinterpret_cast<id_fn>(g_orig_aa_login);
  return align_token_exchange(orig ? orig(self, _cmd) : nil);
}

// The retry after a 401 or 409 builds its headers again.
typedef void (*aa_retry_fn)(id, SEL, id, id, id, id);
SIGNIN_SLOT(aa_retry);
void hook_aa_retry(id self, SEL _cmd, id session, id task, id response, void (^completion)(BOOL, NSDictionary *)) {
  auto orig = reinterpret_cast<aa_retry_fn>(g_orig_aa_retry);
  if (!orig) return;
  NSURLRequest *req = [task isKindOfClass:[NSURLSessionTask class]]
                          ? ([(NSURLSessionTask *)task currentRequest] ?: [(NSURLSessionTask *)task originalRequest])
                          : nil;
  if (!completion || !url_is_icloud(req.URL)) {
    orig(self, _cmd, session, task, response, completion);
    return;
  }
  BOOL udid = [req valueForHTTPHeaderField:@"X-Client-UDID"] != nil;
  void (^cb)(BOOL, NSDictionary *) = [completion copy];
  orig(self, _cmd, session, task, response, ^(BOOL retry, NSDictionary *headers) {
    NSDictionary *who = retry ? oneios_signin_gsa_identity() : nil;
    if (!who) {
      cb(retry, headers);
      return;
    }
    NSMutableDictionary *m =
        [headers isKindOfClass:[NSDictionary class]] ? [headers mutableCopy] : [NSMutableDictionary dictionary];
    set_ci(m, @"X-MMe-Client-Info", who[@"client"]);
    for (NSString *k in @[ @"X-Mme-Device-Id", @"Device-UDID", @"X-Apple-I-Provisioning-Device-Id", @"X-Apple-Device-Id" ])
      set_ci(m, k, who[@"device"]);
    if (udid) set_ci(m, @"X-Client-UDID", who[@"device"]);
    if (str_or_nil(who[@"user"])) set_ci(m, @"X-Apple-I-MD-LU", who[@"user"]);
    cb(retry, [m copy]);
  });
}

// --- Sign-out checks that never get an answer --------------------------------------------------
// Without backupd "restoring from iCloud" stays unknown (AAError -12), and without a Secure Enclave so does the
// state of Find My (AAError -11). This iPhone has no Activation Lock.

SIGNIN_SLOT(restore_done);
void hook_restore_done(id, SEL, void (^completion)(BOOL)) {
  if (completion) completion(YES);
}
SIGNIN_SLOT(restore_done_conv);
void hook_restore_done_conv(id, SEL, void (^completion)(BOOL)) {
  if (completion) completion(YES);
}
SIGNIN_SLOT(locator_known);
BOOL hook_locator_known(id, SEL) { return YES; }
SIGNIN_SLOT(locator_enabled);
BOOL hook_locator_enabled(id, SEL) { return NO; }

// bird (iCloud Drive) ends while it makes its file provider domain, because iKernel keeps no file ACLs, and accountsd
// waits for it on every change of the account. Leave that one plugin out until iKernel keeps ACLs.
SIGNIN_SLOT(br_will);
BOOL hook_br_will(id, SEL, id, int, id, id) { return NO; }
SIGNIN_SLOT(br_did);
void hook_br_did(id, SEL, id, int, id, id) {}

// Background daemons that cannot work here must not make accountsd renew the Apple Account again and again.
typedef void (*acd_renew_fn)(id, SEL, id, id, id);
SIGNIN_SLOT(acd_renew);
void hook_acd_renew(id self, SEL _cmd, id account, id options, id completion) {
  auto orig = reinterpret_cast<acd_renew_fn>(g_orig_acd_renew);
  NSString *type = acct_type_ident(account);
  id parent = [account respondsToSelector:sel_registerName("parentAccount")]
                  ? ((id (*)(id, SEL))objc_msgSend)(account, sel_registerName("parentAccount"))
                  : nil;
  NSArray *ours = @[
    @"com.apple.account.AppleAccount", @"com.apple.account.CloudKit", @"com.apple.account.DeviceLocator",
    @"com.apple.account.FindMyFriends"
  ];
  if (!orig || (![ours containsObject:type ?: @""] && ![acct_type_ident(parent) isEqualToString:ours[0]])) {
    if (orig) orig(self, _cmd, account, options, completion);
    return;
  }
  id client = [self respondsToSelector:sel_registerName("client")]
                  ? ((id (*)(id, SEL))objc_msgSend)(self, sel_registerName("client"))
                  : nil;
  NSString *who = [client respondsToSelector:sel_registerName("bundleID")]
                      ? str_or_nil(((id (*)(id, SEL))objc_msgSend)(client, sel_registerName("bundleID")))
                      : nil;
  if (!who && [client respondsToSelector:sel_registerName("name")])
    who = str_or_nil(((id (*)(id, SEL))objc_msgSend)(client, sel_registerName("name")));
  bool find_my = [who containsString:@"findmy"] || [who containsString:@"searchpartyd"];
  bool person = [who containsString:@"Preferences"] || [who containsString:@"Setup"] || [who containsString:@"PurpleBuddy"];
  int64_t now = (int64_t)clock_gettime_nsec_np(CLOCK_MONOTONIC) / 1000000000LL;
  // Each account's last renewal, and how many requests were answered from it. A first sign-in renews several accounts
  // in a row: "rejected" for the second, because of the first, ends it. Only somebody who asks in a loop gets that.
  static NSMutableDictionary<NSString *, NSArray<NSNumber *> *> *renewed;
  static os_unfair_lock lock = OS_UNFAIR_LOCK_INIT;
  NSString *ident = [account respondsToSelector:sel_registerName("identifier")]
                        ? str_or_nil(((id (*)(id, SEL))objc_msgSend)(account, sel_registerName("identifier")))
                        : nil;
  long answered = 0;
  if (!person && !find_my && ident) {
    os_unfair_lock_lock(&lock);
    NSArray<NSNumber *> *last = renewed[ident];
    if (last && now - last[0].longLongValue < 60) {
      answered = last[1].longValue + 1;
      renewed[ident] = @[ last[0], @(answered) ];
    }
    os_unfair_lock_unlock(&lock);
  }
  void (^cb)(NSNumber *, NSError *) = [completion copy];
  if (find_my || answered > 0) {
    // ACAccountCredentialRenewResultRenewed: it was, just now. Rejected: the client backs off.
    if (cb) cb(find_my || answered > 5 ? @1 : @0, nil);
    return;
  }
  if (!person && [options isKindOfClass:[NSDictionary class]] && ((NSDictionary *)options)[@"ShouldForce"]) {
    NSMutableDictionary *m = [(NSDictionary *)options mutableCopy];
    [m removeObjectForKey:@"ShouldForce"];  // accountsd's own rate limit applies again
    options = m;
  }
  orig(self, _cmd, account, options, ^(NSNumber *result, NSError *err) {
    if (ident && [result respondsToSelector:@selector(longValue)] && [result longValue] == 0 && !err) {
      os_unfair_lock_lock(&lock);
      if (!renewed) renewed = [NSMutableDictionary new];
      renewed[ident] = @[ @(now), @0 ];
      os_unfair_lock_unlock(&lock);
    }
    if (cb) cb(result, err);
  });
}

// --- registration helpers --------------------------------------------------------------------

// Instance-method replacement through OneiOS's ABI check.
// Takes a __strong pointer (`firstError`) owned outside the @autoreleasepool so any ABI-refusal
// NSError survives the pool pop before being handed back through the __autoreleasing out-param.
void reg(Class target, const char *sel, const char *ret, const char *const *args, unsigned argc, IMP imp,
         IMP *origOut, BOOL *hooked, NSString *label, NSError *__strong *firstError) {
  if (!target) return;
  NSError *e = nil;
  if (!oneios_signin_replace_method(target, sel, ret, args, argc, imp, origOut, hooked, label, &e)) {
    if (firstError && !*firstError) *firstError = e;  // report the first refusal; keep installing the rest
  }
}

}  // namespace

BOOL oneios_appleid_activate_signin_compat(NSError **error) {
  NSError *firstError = nil;
  @autoreleasepool {
    // BAA attestation exemption.
    Class akDevice = objc_getClass("AKDevice");
    reg(akDevice, "isStrongDeviceIdentitySupported", "BOOL", kArgs0, 2,
        reinterpret_cast<IMP>(hook_ak_device_strong_id), &g_orig_ak_device_strong_id, &g_h_ak_device_strong_id,
        @"-[AKDevice isStrongDeviceIdentitySupported]", &firstError);

    Class signer = objc_getClass("AKStrongDeviceIdentitySigner");
    reg(signer, "_shouldExcludeBAAForProcessName:requestHostName:completion:", "v", kArgsExcludeBaa, 5,
        reinterpret_cast<IMP>(hook_ak_should_exclude_baa), &g_orig_ak_should_exclude_baa,
        &g_h_ak_should_exclude_baa,
        @"-[AKStrongDeviceIdentitySigner _shouldExcludeBAAForProcessName:requestHostName:completion:]", &firstError);

    Class nat = objc_getClass("AKNativeAnisetteService");
    reg(nat, "_isProcessExemptedFromVMBAA", "BOOL", kArgs0, 2, reinterpret_cast<IMP>(hook_nat_vm_baa_exempt),
        &g_orig_nat_vm_baa_exempt, &g_h_nat_vm_baa_exempt,
        @"-[AKNativeAnisetteService _isProcessExemptedFromVMBAA]", &firstError);

    Class baa = objc_getClass("AKBAAAttestationData");
    reg(baa, "updateFromAnisetteData:", "v", kArgs1Obj, 3, reinterpret_cast<IMP>(hook_baa_update),
        &g_orig_baa_update, &g_h_baa_update, @"-[AKBAAAttestationData updateFromAnisetteData:]", &firstError);
    reg(baa, "encodeWithCoder:", "v", kArgs1Obj, 3, reinterpret_cast<IMP>(hook_baa_encode), &g_orig_baa_encode,
        &g_h_baa_encode, @"-[AKBAAAttestationData encodeWithCoder:]", &firstError);
    reg(baa, "allHeaders", "@", kArgs0, 2, reinterpret_cast<IMP>(hook_baa_headers), &g_orig_baa_headers,
        &g_h_baa_headers, @"-[AKBAAAttestationData allHeaders]", &firstError);

    Class svc = objc_getClass("AKAnisetteProvisioningService");
    reg(svc, "refreshBAADeviceTokenWithCompletion:", "v", kArgs1Obj, 3,
        reinterpret_cast<IMP>(hook_svc_refresh_baa), &g_orig_svc_refresh_baa, &g_h_svc_refresh_baa,
        @"-[AKAnisetteProvisioningService refreshBAADeviceTokenWithCompletion:]", &firstError);
    Class apc = objc_getClass("AKAnisetteProvisioningController");
    reg(apc, "refreshBAADeviceTokenWithCompletion:", "v", kArgs1Obj, 3,
        reinterpret_cast<IMP>(hook_apc_refresh_baa), &g_orig_apc_refresh_baa, &g_h_apc_refresh_baa,
        @"-[AKAnisetteProvisioningController refreshBAADeviceTokenWithCompletion:]", &firstError);

    // cdpd repair-loop prevention.
    Class cdpd = objc_getClass("CDPDClientHandler");
    reg(cdpd, "handleCloudDataProtectionStateWithContext:uiProvider:completion:", "v", kArgs3Obj, 5,
        reinterpret_cast<IMP>(hook_cdpd_handle_state), &g_orig_cdpd_handle_state, &g_h_cdpd_handle_state,
        @"-[CDPDClientHandler handleCloudDataProtectionStateWithContext:uiProvider:completion:]", &firstError);
    reg(cdpd, "repairCloudDataProtectionStateWithContext:uiProvider:completion:", "v", kArgs3Obj, 5,
        reinterpret_cast<IMP>(hook_cdpd_repair_cdp), &g_orig_cdpd_repair_cdp, &g_h_cdpd_repair_cdp,
        @"-[CDPDClientHandler repairCloudDataProtectionStateWithContext:uiProvider:completion:]", &firstError);
    reg(cdpd, "repairPDPStateWithContext:uiProvider:completion:", "v", kArgs3Obj, 5,
        reinterpret_cast<IMP>(hook_cdpd_repair_pdp), &g_orig_cdpd_repair_pdp, &g_h_cdpd_repair_pdp,
        @"-[CDPDClientHandler repairPDPStateWithContext:uiProvider:completion:]", &firstError);
    reg(cdpd, "shouldPerformRepairForContext:forceFetch:completion:", "v", kArgsCtxForceComp, 5,
        reinterpret_cast<IMP>(hook_cdpd_should_repair), &g_orig_cdpd_should_repair, &g_h_cdpd_should_repair,
        @"-[CDPDClientHandler shouldPerformRepairForContext:forceFetch:completion:]", &firstError);
    reg(cdpd, "shouldPerformAuthenticatedRepairForContext:forceFetch:completion:", "v", kArgsCtxForceComp, 5,
        reinterpret_cast<IMP>(hook_cdpd_should_auth_repair), &g_orig_cdpd_should_auth_repair,
        &g_h_cdpd_should_auth_repair,
        @"-[CDPDClientHandler shouldPerformAuthenticatedRepairForContext:forceFetch:completion:]", &firstError);
    reg(cdpd, "shouldPerformSilentEscrowRecordRepairWithContext:usingCache:completion:", "v", kArgsCtxForceComp,
        5, reinterpret_cast<IMP>(hook_cdpd_should_silent), &g_orig_cdpd_should_silent, &g_h_cdpd_should_silent,
        @"-[CDPDClientHandler shouldPerformSilentEscrowRecordRepairWithContext:usingCache:completion:]", &firstError);
    Class cdpsm = objc_getClass("CDPDStateMachine");
    reg(cdpsm, "shouldAllowCDPEnrollment", "BOOL", kArgs0, 2, reinterpret_cast<IMP>(hook_cdpd_allow_enroll),
        &g_orig_cdpd_allow_enroll, &g_h_cdpd_allow_enroll, @"-[CDPDStateMachine shouldAllowCDPEnrollment]",
        &firstError);

    // IDSSignInController APNs stall kill.
    Class ids = objc_getClass("IDSSignInController");
    reg(ids, "signInTimeout", "d", kArgs0, 2, reinterpret_cast<IMP>(hook_ids_timeout), &g_orig_ids_timeout,
        &g_h_ids_timeout, @"-[IDSSignInController signInTimeout]", &firstError);
    reg(ids, "signInUsername:withProvidedCredential:onService:waitUntilRegistered:completion:", "v",
        kArgsSignInCred, 7, reinterpret_cast<IMP>(hook_ids_cred), &g_orig_ids_cred, &g_h_ids_cred,
        @"-[IDSSignInController signInUsername:withProvidedCredential:onService:waitUntilRegistered:completion:]",
        &firstError);
    reg(ids, "signInUsername:onService:waitUntilRegistered:withCompletion:", "v", kArgsSignInUser, 6,
        reinterpret_cast<IMP>(hook_ids_user), &g_orig_ids_user, &g_h_ids_user,
        @"-[IDSSignInController signInUsername:onService:waitUntilRegistered:withCompletion:]", &firstError);

    // Find-My veto override.
    Class notifier = objc_getClass("ACDAccountNotifier");
    reg(notifier, "canRemoveAccount:inStore:error:", "BOOL", kArgsCanRemove, 5,
        reinterpret_cast<IMP>(hook_acd_can_remove), &g_orig_acd_can_remove, &g_h_acd_can_remove,
        @"-[ACDAccountNotifier canRemoveAccount:inStore:error:]", &firstError);

    // Fast legacy sign-out path (class methods -> metaclass target).
    Class aaFlags = objc_getClass("AAFeatureFlags");
    if (aaFlags)
      reg(object_getClass(aaFlags), "isBetterSignOutEnabled", "BOOL", kArgs0, 2,
          reinterpret_cast<IMP>(hook_aa_better_signout), &g_orig_aa_better_signout, &g_h_aa_better_signout,
          @"+[AAFeatureFlags isBetterSignOutEnabled]", &firstError);
    Class aauiFlags = objc_getClass("AAUIFeatureFlags");
    if (aauiFlags)
      reg(object_getClass(aauiFlags), "isSignOutRedesignEnabled", "BOOL", kArgs0, 2,
          reinterpret_cast<IMP>(hook_aaui_signout_redesign), &g_orig_aaui_signout_redesign,
          &g_h_aaui_signout_redesign, @"+[AAUIFeatureFlags isSignOutRedesignEnabled]", &firstError);
    Class aauiSO = objc_getClass("AAUISignOutController");
    reg(aauiSO, "_dataclassOptions", "@", kArgs0, 2, reinterpret_cast<IMP>(hook_aaui_so_dataclass),
        &g_orig_aaui_so_dataclass, &g_h_aaui_so_dataclass, @"-[AAUISignOutController _dataclassOptions]",
        &firstError);

    // mobileactivationd local activation state.
    Class devType = objc_getClass("DeviceType");
    reg(devType, "should_hactivate", "BOOL", kArgs0, 2, reinterpret_cast<IMP>(hook_mad_should_hactivate),
        &g_orig_mad_should_hactivate, &g_h_mad_should_hactivate, @"-[DeviceType should_hactivate]", &firstError);
    Class mad = objc_getClass("MobileActivationDaemon");
    reg(mad, "getActivationStateWithCompletionBlock:", "v", kArgs1Obj, 3,
        reinterpret_cast<IMP>(hook_mad_get_state), &g_orig_mad_get_state, &g_h_mad_get_state,
        @"-[MobileActivationDaemon getActivationStateWithCompletionBlock:]", &firstError);

#define REG(cls, sel, ret, args, name) \
  reg(cls, sel, ret, args, sizeof(args) / sizeof((args)[0]), reinterpret_cast<IMP>(hook_##name), &g_orig_##name, \
      &g_h_##name, @"" #name, &firstError)
    if (oneios_signin_anisette_available()) {
      for (size_t i = 0; i < sizeof(kRegistration) / sizeof(kRegistration[0]); i++) {
        const Registration &r = kRegistration[i];
        const char *types[7] = {"@", ":"};
        for (unsigned k = 0; k < r.argc; k++) types[k + 2] = r.args[k];
        reg(objc_getClass(r.cls), r.sel, r.ret, types, r.argc + 2, r.imp, nullptr, &g_h_registration[i],
            [NSString stringWithFormat:@"-[%s %s]", r.cls, r.sel], &firstError);
      }
    }
    // One device identity on every sign-in request.
    Class mreq = objc_getClass("NSMutableURLRequest");
    REG(mreq, "ak_addAnisetteHeaders", "v", kArgs0, add_anisette);
    REG(mreq, "ak_addAttestationDataHeaders", "v", kArgs0, add_attest);
    REG(mreq, "ak_addClientInfoHeader", "v", kArgs0, add_client_info);
    REG(mreq, "ak_addDeviceUDIDHeader", "v", kArgs0, add_udid);
    REG(mreq, "ak_addProvisioningUDIDHeader", "v", kArgs0, add_prov_udid);
    Class srl = objc_getClass("AKAppleIDServerResourceLoadDelegate");
    REG(srl, "signRequest:", "v", kArgs1Obj, srl_sign);
    REG(srl, "signRequest:withCompletionHandler:", "v", kArgs2Obj, srl_sign_block);
    REG(srl, "signRequestWithCommonHeaders:", "v", kArgs1Obj, srl_common);
    Class rui = objc_getClass("RUIHTTPRequest");
    REG(rui, "loadRequest:", "v", kArgs1Obj, rui_load);
    REG(rui, "_loadRequestMain:", "v", kArgs1Obj, rui_load_main);
    Class aks = objc_getClass("AKAbsintheSigner");
    REG(aks, "signatureForURLRequest:", "@", kArgs1Obj, ak_nac);
    REG(aks, "signatureForURLRequest:completionHandler:", "v", kArgs2Obj, ak_nac_block);
    if (!strcmp(getprogname(), "akd")) {
      REG(objc_getClass("AIASSession"),
          "requestWithURL:data:clientInfo:proxiedClientInfo:companionClientInfo:appleITeamId:appleIClientId:"
          "additionalHeaders:",
          "@", kArgs8Obj, aias);
      REG(objc_getClass("AKAppleIDPushHelperService"), "_publicAPSToken", "@", kArgs0, aps_token);
    }
    if (wants_icloud()) {
      REG(mreq, "aa_addDeviceIDHeader", "v", kArgs0, aa_devid);
      REG(objc_getClass("AADeviceProvisioningSession"), "deviceProvisioningInfo", "@", kArgs0, aa_prov_info);
      Class ctx = objc_getClass("AAURLSessionContext");
      REG(ctx, "_additionalAbsintheHeadersForData:withFlowID:completion:", "v", kArgs3Obj, aa_nac_headers);
      REG(ctx, "URLSession:task:getAppleIDHeadersForResponse:completionHandler:", "v", kArgs4Obj, aa_retry);
      REG(objc_getClass("AAAbsintheSigner"), "signatureForData:completion:", "v", kArgs2Obj, aa_nac);
      REG(objc_getClass("AARequest"), "urlRequest", "@", kArgs0, aa_request);
      REG(objc_getClass("AALoginDelegatesRequest"), "urlRequest", "@", kArgs0, aa_delegates);
      REG(objc_getClass("AALoginAccountRequest"), "urlRequest", "@", kArgs0, aa_login);
      REG(objc_getClass("AAUISignOutFlowControllerDelegate"), "_completedRestoreFromiCloud:", "v", kArgs1Obj,
          restore_done);
      REG(objc_getClass("AAUIAccountConversionSignOutFlowControllerDelegate"), "_completedRestoreFromiCloud:", "v",
          kArgs1Obj, restore_done_conv);
      Class dls = objc_getClass("AAUIDeviceLocatorService");
      REG(dls, "isStateKnown", "BOOL", kArgs0, locator_known);
      REG(dls, "isEnabled", "BOOL", kArgs0, locator_enabled);
    }
    Class br = objc_getClass("BRAccountNotificationPlugin");
    REG(br, "account:willChangeWithType:inStore:oldAccount:", "BOOL", kArgsChange, br_will);
    REG(br, "account:didChangeWithType:inStore:oldAccount:", "v", kArgsChange, br_did);
    REG(objc_getClass("ACDAccountStore"), "renewCredentialsForAccount:options:completion:", "v", kArgs3Obj, acd_renew);
#undef REG
  }
  if (error && firstError) *error = firstError;
  return firstError == nil;
}

void oneios_signin_compat_reset_for_test(void) {
  BOOL *flags[] = {&g_h_ak_device_strong_id, &g_h_ak_should_exclude_baa, &g_h_nat_vm_baa_exempt, &g_h_baa_update,
                   &g_h_baa_encode, &g_h_baa_headers, &g_h_svc_refresh_baa, &g_h_apc_refresh_baa,
                   &g_h_cdpd_handle_state, &g_h_cdpd_repair_cdp, &g_h_cdpd_repair_pdp, &g_h_cdpd_should_repair,
                   &g_h_cdpd_should_auth_repair, &g_h_cdpd_should_silent, &g_h_cdpd_allow_enroll, &g_h_ids_timeout,
                   &g_h_ids_cred, &g_h_ids_user, &g_h_acd_can_remove, &g_h_aa_better_signout,
                   &g_h_aaui_signout_redesign, &g_h_aaui_so_dataclass, &g_h_mad_should_hactivate,
                   &g_h_mad_get_state, &g_h_add_anisette, &g_h_add_attest, &g_h_add_client_info, &g_h_add_udid, &g_h_add_prov_udid, &g_h_aa_devid, &g_h_srl_sign, &g_h_srl_sign_block, &g_h_srl_common, &g_h_rui_load, &g_h_rui_load_main, &g_h_aias, &g_h_aps_token, &g_h_ak_nac, &g_h_ak_nac_block, &g_h_aa_nac, &g_h_aa_nac_headers, &g_h_aa_prov_info, &g_h_aa_request, &g_h_aa_delegates, &g_h_aa_login, &g_h_aa_retry, &g_h_restore_done, &g_h_restore_done_conv, &g_h_locator_known, &g_h_locator_enabled, &g_h_acd_renew, &g_h_br_will, &g_h_br_did};
  for (BOOL *f : flags) *f = NO;
  for (BOOL &f : g_h_registration) f = NO;
}

#endif /* __APPLE__ && __OBJC__ */
