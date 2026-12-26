// SPDX-License-Identifier: BSD-2-Clause-Patent
// The ported sign-in hooks against stand-in classes and a stand-in oneios-anisetted, on a Mac:
//   cd tools/sapd/compat; clang++ -fobjc-arc -Wall -Wextra -Werror -I. tests/test_signin_compat.mm OneiOSAppleID.mm \
//     OneiOSSignInCompat.mm -framework Foundation -framework Security -lz -o /tmp/Preferences
//   for p in akd accountsd SpringBoard; do cp /tmp/Preferences /tmp/$p; done
//   for p in Preferences akd accountsd SpringBoard; do /tmp/$p || exit 1; done
// The hooks go in by program name. The classes have the selectors and types that the hooks expect, so this does not
// show what the types are on a real iOS: a method with other types is left alone and logged.
#import <Foundation/Foundation.h>
#include <arpa/inet.h>
#include <netinet/in.h>
#include <sys/socket.h>
#include <unistd.h>
#include <atomic>
#include <string>
#include <thread>

#define CHECK(x) \
    do { \
        if (!(x)) { \
            fprintf(stderr, "%s: line %d: %s\n", getprogname(), __LINE__, #x); \
            exit(1); \
        } \
    } while (0)

typedef void (^OkErr)(BOOL, NSError *);

@interface NSMutableURLRequest (AuthKit)
- (void)ak_addAnisetteHeaders;
- (void)ak_addClientInfoHeader;
- (void)aa_addDeviceIDHeader;
@end
@implementation NSMutableURLRequest (AuthKit)
- (void)ak_addAnisetteHeaders {
    [self setValue:@"apple" forHTTPHeaderField:@"X-Apple-I-MD"];
}
- (void)ak_addClientInfoHeader {
    [self setValue:@"iphone" forHTTPHeaderField:@"X-MMe-Client-Info"];
}
- (void)aa_addDeviceIDHeader {
    [self setValue:@"iphone" forHTTPHeaderField:@"X-Mme-Device-Id"];
}
@end

@interface AAURLSessionContext : NSObject
@end
@implementation AAURLSessionContext
- (void)_additionalAbsintheHeadersForData:(id)d withFlowID:(id)f completion:(void (^)(NSDictionary *, NSError *))c {
    (void)d, (void)f;
    c(@{@"X-MMe-Nas-E" : @"-42184"}, nil);
}
@end
@interface AAAbsintheSigner : NSObject
@end
@implementation AAAbsintheSigner
- (void)signatureForData:(id)d completion:(void (^)(NSData *, NSError *))c {
    (void)d;
    c(nil, nil);
}
@end
@interface AALoginAccountRequest : NSObject
@property NSURL *url;
@end
@implementation AALoginAccountRequest
- (NSURLRequest *)urlRequest {
    return [NSURLRequest requestWithURL:self.url];
}
@end
@interface AAUIDeviceLocatorService : NSObject
@end
@implementation AAUIDeviceLocatorService
- (BOOL)isStateKnown {
    return NO;
}
- (BOOL)isEnabled {
    return YES;
}
@end
@interface AAUISignOutFlowControllerDelegate : NSObject
@end
@implementation AAUISignOutFlowControllerDelegate
- (void)_completedRestoreFromiCloud:(void (^)(BOOL))c {
    c(NO);
}
@end
@interface AIASSession : NSObject
@end
@implementation AIASSession
- (id)requestWithURL:(id)u data:(id)d clientInfo:(id)ci proxiedClientInfo:(id)p companionClientInfo:(id)co
           appleITeamId:(id)t appleIClientId:(id)i additionalHeaders:(id)h {
    (void)u, (void)p, (void)co, (void)t, (void)i;
    return @{@"data" : d, @"client" : ci, @"headers" : h ?: @{}};
}
@end
@interface TestType : NSObject
@property NSString *identifier;
@end
@implementation TestType
@end
@interface TestAccount : NSObject
@property TestType *accountType;
@property TestAccount *parentAccount;
@property NSString *identifier;
@end
@implementation TestAccount
@end
@interface TestClient : NSObject
@property NSString *bundleID;
@end
@implementation TestClient
@end
@interface ACDAccountStore : NSObject
@property TestClient *client;
@property int renewed;
@property id lastOptions;
@end
@implementation ACDAccountStore
- (void)renewCredentialsForAccount:(id)a options:(id)o completion:(void (^)(NSNumber *, NSError *))c {
    (void)a;
    self.renewed++;
    self.lastOptions = o;
    c(@0, nil);
}
@end

// Apple's code without a Secure Enclave: no block is ever called.
#pragma clang diagnostic ignored "-Wunused-parameter"
#define SILENT(sel) - (void)sel {}
@interface AKAnisetteData : NSObject
@property NSString *machineID, *oneTimePassword;
@property uint64_t routingInfo;
@end
@implementation AKAnisetteData
@end
@interface AKNativeAnisetteService : NSObject
@end
@implementation AKNativeAnisetteService
SILENT(fetchAnisetteDataAndProvisionIfNecessary : (BOOL)a withCompletion : (id)b)
SILENT(provisionAnisetteWithCompletion : (id)a)
SILENT(syncAnisetteWithSIMData : (id)a completion : (id)b)
SILENT(eraseAnisetteWithCompletion : (id)a)
SILENT(legacyAnisetteDataForDSID : (id)a withCompletion : (id)b)
@end
@interface AKAnisetteProvisioningService : NSObject
@end
@implementation AKAnisetteProvisioningService
SILENT(fetchAnisetteDataForContext : (id)a provisionIfNecessary : (BOOL)b withCompletion : (id)c)
SILENT(fetchAnisetteDataAndProvisionIfNecessary : (BOOL)a device : (id)b completion : (id)c)
SILENT(provisionAnisetteForContext : (id)a withCompletion : (id)b)
SILENT(provisionAnisetteForDevice : (id)a completion : (id)b)
SILENT(syncAnisetteForContext : (id)a withSIMData : (id)b completion : (id)c)
SILENT(syncAnisetteWithSIMData : (id)a device : (id)b completion : (id)c)
SILENT(eraseAnisetteForDevice : (id)a completion : (id)b)
SILENT(resetDeviceIdentityWithCompletion : (id)a)
SILENT(setTimeAdjustmentWithServerTime : (id)a completion : (id)b)
SILENT(legacyAnisetteDataForDSID : (id)a device : (id)b completion : (id)c)
SILENT(legacyAnisetteDataForContext : (id)a DSID : (id)b withCompletion : (id)c)
@end
@interface AKAnisetteProvisioningController : NSObject
@end
@implementation AKAnisetteProvisioningController
- (id)anisetteDataWithError:(NSError **)e { (void)e; return nil; }
- (id)anisetteDataForURLRequest:(id)a error:(NSError **)e { (void)a, (void)e; return nil; }
- (id)fetchAnisetteDataAndProvisionIfNecessary:(BOOL)a error:(NSError **)e { (void)a, (void)e; return nil; }
- (id)_fetchAnisetteDataAndProvisionIfNecessary:(BOOL)a error:(NSError **)e { (void)a, (void)e; return nil; }
SILENT(anisetteDataWithCompletion : (id)a)
SILENT(fetchAnisetteDataAndProvisionIfNecessary : (BOOL)a withCompletion : (id)b)
SILENT(_fetchAnisetteDataAndProvisionIfNecessary : (BOOL)a withCompletion : (id)b)
SILENT(legacyAnisetteDataForDSID : (id)a withCompletion : (id)b)
SILENT(syncWithSIMData : (id)a completion : (id)b)
SILENT(eraseWithCompletion : (id)a)
SILENT(resetDeviceIdentityWithCompletion : (id)a)
SILENT(setTimeAdjustmentWithServerTime : (id)a completion : (id)b)
SILENT(provisionWithCompletion : (id)a)
@end

static std::atomic<int> g_reprovisions{0}, g_provider_down{0};
static std::atomic<int> g_sign_calls{0}, g_sign_refuse{0}, g_sign_status{500};

// Answers "/" and "/absinthe-sign" as oneios-anisetted does.
static uint16_t serve(void) {
    int ls = socket(AF_INET, SOCK_STREAM, 0);
    sockaddr_in sa{};
    sa.sin_family = AF_INET;
    sa.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    socklen_t n = sizeof sa;
    CHECK(!bind(ls, (sockaddr *)&sa, sizeof sa) && !listen(ls, 16) && !getsockname(ls, (sockaddr *)&sa, &n));
    std::thread([ls] {
        for (;;) {
            int fd = accept(ls, nullptr, nullptr);
            std::string in;
            char buf[4096];
            size_t head, want = 0;
            for (;;) {
                ssize_t r = recv(fd, buf, sizeof buf, 0);
                if (r <= 0) break;
                in.append(buf, (size_t)r);
                head = in.find("\r\n\r\n");
                if (head == std::string::npos) continue;
                size_t cl = in.find("Content-Length: ");
                want = cl == std::string::npos ? 0 : strtoul(in.c_str() + cl + 16, nullptr, 10);
                if (in.size() >= head + 4 + want) break;
            }
            std::string status = "200 OK", body;
            if (in.rfind("POST /absinthe-sign ", 0) == 0) {
                g_sign_calls++;
                if (g_sign_refuse > 0) {
                    g_sign_refuse--;
                    status = std::to_string(g_sign_status) + " Refused";
                    body = "{}";
                } else {
                    body = "sig:" + in.substr(in.find("\r\n\r\n") + 4);
                    body.push_back('\0');
                }
            } else if (g_provider_down) {
                status = "503 Service Unavailable";
                body = "{}";
            } else {
                if (in.rfind("GET /reprovision ", 0) == 0) g_reprovisions++;
                body = "{\"ok\":true,\"X-Apple-I-MD\":\"otp\",\"X-Apple-I-MD-M\":\"mid\",\"X-Apple-I-MD-RINFO\":\"17106176\","
                       "\"X-Apple-I-MD-LU\":\"user\",\"X-Redwood-GSA-Client-Info\":\"mac\",\"X-Redwood-GSA-Device-Id\":\"dev\"}";
            }
            std::string out = "HTTP/1.1 " + status + "\r\nContent-Length: " + std::to_string(body.size()) +
                              "\r\nConnection: close\r\n\r\n" + body;
            send(fd, out.data(), out.size(), 0);
            close(fd);
        }
    }).detach();
    return ntohs(sa.sin_port);
}

static uint16_t g_port;
// Before the shim's own constructor: it reads the address once.
__attribute__((constructor(101))) static void early(void) {
    g_port = serve();
    const std::string url = "http://127.0.0.1:" + std::to_string(g_port);
    setenv("ONEIOS_ANISETTE_URL", url.c_str(), 1);
    setenv("ONEIOS_NAC_URL", url.c_str(), 1);
}

static NSMutableURLRequest *req(NSString *url) {
    return [NSMutableURLRequest requestWithURL:[NSURL URLWithString:url]];
}

int main(void) {
    @autoreleasepool {
        const std::string me = getprogname();
        const bool icloud = me == "Preferences" || me == "accountsd";
        const bool hooked = icloud || me == "akd";
        dispatch_queue_t q = dispatch_get_global_queue(0, 0);
        dispatch_semaphore_t sem = dispatch_semaphore_create(0);

        // One identity on GrandSlam and iCloud requests, and none anywhere else.
        NSMutableURLRequest *gsa = req(@"https://gsa.apple.com/grandslam/GsService2");
        [gsa ak_addAnisetteHeaders];
        CHECK([[gsa valueForHTTPHeaderField:@"X-Apple-I-MD"] isEqualToString:hooked ? @"otp" : @"apple"]);
        CHECK(!hooked || [[gsa valueForHTTPHeaderField:@"X-Mme-Device-Id"] isEqualToString:@"dev"]);
        for (NSString *k in gsa.allHTTPHeaderFields) CHECK(![k.lowercaseString hasPrefix:@"x-redwood-"]);
        NSMutableURLRequest *cloud = req(@"https://setup.icloud.com/setup/get_account_settings");
        [cloud aa_addDeviceIDHeader];
        CHECK([[cloud valueForHTTPHeaderField:@"X-Mme-Device-Id"] isEqualToString:icloud ? @"dev" : @"iphone"]);
        NSMutableURLRequest *other = req(@"https://www.apple.com/");
        [other ak_addClientInfoHeader];
        CHECK([[other valueForHTTPHeaderField:@"X-MMe-Client-Info"] isEqualToString:@"iphone"]);

        // The iCloud signature. The first handshake with Apple fails.
        __block NSDictionary *headers = nil;
        g_sign_refuse = icloud ? 1 : 0;
        dispatch_async(q, ^{
            [[AAURLSessionContext new] _additionalAbsintheHeadersForData:[@"login" dataUsingEncoding:4]
                                                              withFlowID:nil
                                                              completion:^(NSDictionary *h, NSError *e) {
                                                                  CHECK(!e);
                                                                  headers = h;
                                                                  dispatch_semaphore_signal(sem);
                                                              }];
        });
        CHECK(!dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 30 * NSEC_PER_SEC)));
        NSData *want = [NSData dataWithBytes:"sig:login" length:10];
        if (icloud) {
            CHECK([headers[@"X-MMe-Nas-Qualify"] isEqualToString:[want base64EncodedStringWithOptions:0]]);
            CHECK(headers.count == 1 && g_sign_calls == 2);
        } else {
            CHECK(headers[@"X-MMe-Nas-E"] && g_sign_calls == 0);
        }
        __block NSData *sig = nil;
        [[AAAbsintheSigner new] signatureForData:[@"login" dataUsingEncoding:4]
                                      completion:^(NSData *s, NSError *e) {
                                          CHECK(!e);
                                          sig = s;
                                          dispatch_semaphore_signal(sem);
                                      }];
        CHECK(!dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 30 * NSEC_PER_SEC)));
        CHECK(icloud ? [sig isEqualToData:want] : sig == nil);

        // Without the engine (503) there is one try and an answer at once, and then none for a minute.
        if (icloud) {
            g_sign_status = 503;
            g_sign_refuse = 1000;
            const int before = g_sign_calls;
            for (int i = 0; i < 3; i++) {
                const double t0 = CFAbsoluteTimeGetCurrent();
                __block BOOL called = NO;
                [[AAURLSessionContext new] _additionalAbsintheHeadersForData:[NSData data]
                                                                  withFlowID:nil
                                                                  completion:^(NSDictionary *h, NSError *e) {
                                                                      called = !h && !e;
                                                                      dispatch_semaphore_signal(sem);
                                                                  }];
                CHECK(!dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 30 * NSEC_PER_SEC)));
                CHECK(called && CFAbsoluteTimeGetCurrent() - t0 < 2);
            }
            CHECK(g_sign_calls == before + 1);
        }

        // The token exchange, and only that.
        AALoginAccountRequest *login = [AALoginAccountRequest new];
        login.url = [NSURL URLWithString:@"https://setup.icloud.com/setup/signin/v2/login"];
        CHECK(icloud == [[login.urlRequest valueForHTTPHeaderField:@"X-Apple-MD-M"] isEqualToString:@"mid"]);
        CHECK(icloud == [[login.urlRequest valueForHTTPHeaderField:@"Device-UDID"] isEqualToString:@"dev"]);
        login.url = [NSURL URLWithString:@"https://setup.icloud.com.example.org/setup/signin/v2/login"];
        CHECK(login.urlRequest.allHTTPHeaderFields.count == 0);

        // Sign-out.
        AAUIDeviceLocatorService *dls = [AAUIDeviceLocatorService new];
        CHECK(dls.isStateKnown == icloud && dls.isEnabled == !icloud);
        __block BOOL restored = NO;
        [[AAUISignOutFlowControllerDelegate new] _completedRestoreFromiCloud:^(BOOL ok) { restored = ok; }];
        CHECK(restored == icloud);

        // akd: headers and the signed part of the body agree, with RINFO's type kept.
        NSDictionary *cpd = @{@"x-mme-device-id" : @"iphone", @"X-Apple-I-MD-RINFO" : @1, @"loc" : @"en_US"};
        NSDictionary *r = [[AIASSession new] requestWithURL:gsa.URL data:@{@"o" : @"init", @"cpd" : cpd}
                                                 clientInfo:@"iphone" proxiedClientInfo:nil companionClientInfo:nil
                                               appleITeamId:nil appleIClientId:nil additionalHeaders:nil];
        if (me == "akd") {
            NSDictionary *c = r[@"data"][@"cpd"];
            CHECK([r[@"client"] isEqual:@"mac"] && [r[@"headers"][@"X-Mme-Device-Id"] isEqual:@"dev"]);
            CHECK([c[@"X-Mme-Device-Id"] isEqual:@"dev"] && !c[@"x-mme-device-id"] && [c[@"loc"] isEqual:@"en_US"]);
            CHECK([c[@"X-Apple-I-MD-RINFO"] isEqual:@17106176] && [r[@"data"][@"o"] isEqual:@"init"]);
        } else {
            CHECK([r[@"client"] isEqual:@"iphone"] && [r[@"data"][@"cpd"] isEqual:cpd]);
        }

        // No way of asking about this device's registration may stay without an answer.
        if (hooked) {
            __block int answers = 0;
            __block BOOL good = YES;
            void (^data)(id, NSError *) = ^(id d, NSError *e) {
                @synchronized(sem) {
                    answers++;
                    good = good && !e && [[d machineID] isEqual:@"mid"] && [[d oneTimePassword] isEqual:@"otp"];
                }
                dispatch_semaphore_signal(sem);
            };
            OkErr ok = ^(BOOL y, NSError *e) {
                @synchronized(sem) { answers++; good = good && y && !e; }
                dispatch_semaphore_signal(sem);
            };
            void (^done)(NSError *) = ^(NSError *e) {
                @synchronized(sem) { answers++; good = good && !e; }
                dispatch_semaphore_signal(sem);
            };
            // Orders from Apple's servers share one run: a new registration, five waits, and then an error.
            __block int kept = 0, ended = 0;
            OkErr order = ^(BOOL y, NSError *e) {
                @synchronized(sem) {
                    answers++;
                    kept += y && !e;
                    ended += !y && e.code == -8004;
                }
                dispatch_semaphore_signal(sem);
            };
            void (^reset)(NSError *) = ^(NSError *e) { order(!e, e); };
            AKNativeAnisetteService *n = [AKNativeAnisetteService new];
            AKAnisetteProvisioningService *s = [AKAnisetteProvisioningService new];
            AKAnisetteProvisioningController *c = [AKAnisetteProvisioningController new];
            [n fetchAnisetteDataAndProvisionIfNecessary:YES withCompletion:data];
            [n provisionAnisetteWithCompletion:ok];
            [n syncAnisetteWithSIMData:nil completion:order];
            [n eraseAnisetteWithCompletion:order];
            [n legacyAnisetteDataForDSID:nil withCompletion:data];
            [s fetchAnisetteDataForContext:nil provisionIfNecessary:YES withCompletion:data];
            [s fetchAnisetteDataAndProvisionIfNecessary:YES device:nil completion:data];
            [s provisionAnisetteForContext:nil withCompletion:ok];
            [s provisionAnisetteForDevice:nil completion:ok];
            [s syncAnisetteForContext:nil withSIMData:nil completion:order];
            [s syncAnisetteWithSIMData:nil device:nil completion:order];
            [s eraseAnisetteForDevice:nil completion:order];
            [s resetDeviceIdentityWithCompletion:reset];
            [s setTimeAdjustmentWithServerTime:nil completion:^(uint64_t t, NSError *e) { ok(t != 0, e); }];
            [s legacyAnisetteDataForDSID:nil device:nil completion:data];
            [s legacyAnisetteDataForContext:nil DSID:nil withCompletion:data];
            [c anisetteDataWithCompletion:data];
            [c fetchAnisetteDataAndProvisionIfNecessary:YES withCompletion:data];
            [c _fetchAnisetteDataAndProvisionIfNecessary:YES withCompletion:data];
            [c legacyAnisetteDataForDSID:nil withCompletion:data];
            [c syncWithSIMData:nil completion:order];
            [c eraseWithCompletion:order];
            [c resetDeviceIdentityWithCompletion:reset];
            [c setTimeAdjustmentWithServerTime:nil completion:done];
            [c provisionWithCompletion:ok];
            for (int i = 0; i < 25; i++)
                CHECK(!dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 20 * NSEC_PER_SEC)));
            CHECK(answers == 25 && good && kept == 8 && ended == 1);
            CHECK(g_reprovisions == 1);  // asked nine times
            NSError *e = nil;
            CHECK([c anisetteDataWithError:&e] && !e && [c anisetteDataForURLRequest:nil error:&e] && !e);
            CHECK([c fetchAnisetteDataAndProvisionIfNecessary:YES error:&e] && !e);
            CHECK([c _fetchAnisetteDataAndProvisionIfNecessary:YES error:&e] && !e);

            // Without the service there is an error at once, never Apple's silent code.
            g_provider_down = 1;
            __block int errors = 0;
            void (^fails)(id, NSError *) = ^(id d, NSError *err) {
                @synchronized(sem) { errors += !d && err.code == -8004; }
                dispatch_semaphore_signal(sem);
            };
            [n fetchAnisetteDataAndProvisionIfNecessary:YES withCompletion:fails];
            [s fetchAnisetteDataForContext:nil provisionIfNecessary:YES withCompletion:fails];
            [c anisetteDataWithCompletion:fails];
            [c legacyAnisetteDataForDSID:nil withCompletion:fails];
            for (int i = 0; i < 4; i++)
                CHECK(!dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 20 * NSEC_PER_SEC)));
            CHECK(errors == 4 && ![c anisetteDataWithError:&e] && e.code == -8004);
            g_provider_down = 0;
        }

        // Renewals: a person always gets through, Find My never, and others once a minute for each account.
        ACDAccountStore *store = [ACDAccountStore new];
        store.client = [TestClient new];
        TestAccount *account = [TestAccount new];
        account.accountType = [TestType new];
        account.accountType.identifier = @"com.apple.account.AppleAccount";
        account.identifier = @"one";
        __block long result = -1;
        void (^done)(NSNumber *, NSError *) = ^(NSNumber *v, NSError *) { result = v.longValue; };
        NSDictionary *force = @{@"ShouldForce" : @YES, @"Reason" : @"x"};
        store.client.bundleID = @"com.apple.findmydeviced";
        [store renewCredentialsForAccount:account options:force completion:done];
        CHECK(store.renewed == (hooked ? 0 : 1) && result == (hooked ? 1 : 0));
        if (hooked) {
            store.client.bundleID = @"com.apple.cloudd";
            [store renewCredentialsForAccount:account options:force completion:done];
            CHECK(store.renewed == 1 && result == 0 && [store.lastOptions isEqual:@{@"Reason" : @"x"}]);
            for (int i = 1; i <= 6; i++) {
                [store renewCredentialsForAccount:account options:force completion:done];
                CHECK(store.renewed == 1 && result == (i <= 5 ? 0 : 1));
            }
            account.identifier = @"two";
            [store renewCredentialsForAccount:account options:force completion:done];
            CHECK(store.renewed == 2 && result == 0);
            store.client.bundleID = @"com.apple.Preferences";
            [store renewCredentialsForAccount:account options:force completion:done];
            CHECK(store.renewed == 3 && result == 0 && [store.lastOptions isEqual:force]);
            store.client.bundleID = @"com.apple.findmydeviced";
            account.accountType.identifier = @"com.apple.account.Google";
            [store renewCredentialsForAccount:account options:force completion:done];
            CHECK(store.renewed == 4);
        }
        printf("test_signin_compat (%s): ok\n", me.c_str());
    }
    return 0;
}
