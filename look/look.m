// A look at SpringBoard's library in the simulator's own SpringBoard: it locks, waits, wakes, and writes down what iOS's
// display service says of itself. LOOK=plain: the same without the library.
#import <Foundation/Foundation.h>
#import <objc/runtime.h>
#include <mach/mach_time.h>

static void note(NSString *text)
{
    static NSDate *start;
    if (!start) start = [NSDate date];
    NSString *line = [NSString stringWithFormat:@"%6.1f %@\n", -start.timeIntervalSinceNow, text];
    FILE *f = fopen(getenv("LOOK_LOG"), "a");
    if (f) { fputs(line.UTF8String, f); fclose(f); }
}

#include "../userland/boot-guard/oneios_always_on.m"

void look_heard(NSDictionary *words) { note([NSString stringWithFormat:@"THE KERNEL HEARS state %@: %@", words[@"OneiOSDisplayState"], words[@"OneiOSDisplayReason"]]); }

@interface NSObject (Look)
+ (id)sharedProvider;
+ (id)sharedService;
+ (id)sharedInstance;
- (id)initWithRequestedActivityState:(NSInteger)state explanation:(NSString *)why timestamp:(uint64_t)at sourceEvent:(NSInteger)event sourceEventMetadata:(id)more;
- (id)performChangeRequest:(id)request;
- (void)_simulateLockButtonPress;
- (void)lockUIFromSource:(int)source withOptions:(id)options;
@end

static NSString *values(id object, NSArray<NSString *> *keys)
{
    NSMutableArray *all = [NSMutableArray array];
    for (NSString *key in keys) {
        if (![object respondsToSelector:NSSelectorFromString(key)]) { [all addObject:[key stringByAppendingString:@"=?"]]; continue; }
        @try { [all addObject:[NSString stringWithFormat:@"%@=%@", key, [object valueForKey:key]]]; } @catch (NSException *e) { [all addObject:[key stringByAppendingString:@"=!"]]; }
    }
    return [all componentsJoinedByString:@" "];
}

static id provider(void)
{
    Class c = NSClassFromString(@"BLSHBacklightOSInterfaceProvider");
    @try { return [c respondsToSelector:@selector(sharedProvider)] ? [c sharedProvider] : nil; } @catch (NSException *e) { return nil; }
}

static void dump(NSString *when)
{
    note([NSString stringWithFormat:@"--- %@", when]);
    @try {
        id backlight = [NSClassFromString(@"BLSBacklight") sharedBacklight];
        note([NSString stringWithFormat:@"%@: %@", [backlight class], values(backlight, @[@"backlightState", @"flipbookState", @"deviceSupportsAlwaysOn", @"isAlwaysOnEnabled", @"isAlwaysOnSuppressed", @"isTransitioning"])]);
        id p = provider();
        note([NSString stringWithFormat:@"%@: %@", [p class], values(p, @[@"caDisplayState", @"cbDisplayMode", @"cbFlipbookState", @"deviceSupportsAlwaysOn", @"deviceSupportsAlwaysOnFlipbook"])]);
        id service = [NSClassFromString(@"BLSHService") sharedService];
        NSString *about = [service debugDescription];
        note([about substringToIndex:MIN(about.length, 2500)]);
    } @catch (NSException *e) { note(e.description); }
}

static void request(NSInteger state)
{
    @try {
        id r = [[NSClassFromString(@"BLSBacklightChangeRequest") alloc] initWithRequestedActivityState:state explanation:@"look" timestamp:mach_continuous_time() sourceEvent:1 sourceEventMetadata:nil];
        [[NSClassFromString(@"BLSBacklight") sharedBacklight] performChangeRequest:r];
    } @catch (NSException *e) { note(e.description); }
}

static BOOL yes(id self, SEL _cmd) { return YES; }

// LOOK_LATER: how much longer a slow machine gets for SpringBoard's start.
static void at(double second, dispatch_block_t work) { dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)((second + atof(getenv("LOOK_LATER") ?: "0")) * NSEC_PER_SEC)), dispatch_get_main_queue(), work); }

__attribute__((constructor))
static void look(void)
{
    if (strcmp(getprogname(), "SpringBoard") || !getenv("LOOK_LOG")) return;
    note([NSString stringWithFormat:@"SpringBoard of iOS %@, library: %s", NSProcessInfo.processInfo.operatingSystemVersionString, getenv("ONEIOS_SPRINGBOARD_WATCH") ?: "no"]);
    // As OneiOS's device tree answers: a display with the FlipBook.
    Class c = NSClassFromString(@"BLSHBacklightOSInterfaceProvider");
    for (NSString *name in @[@"deviceSupportsAlwaysOn", @"deviceSupportsAlwaysOnFlipbook"]) {
        Method m = class_getInstanceMethod(c, NSSelectorFromString(name));
        note([NSString stringWithFormat:@"%@ %@: %s", c, name, m ? "there" : "not there"]);
        if (m && getenv("LOOK_FORCE")) method_setImplementation(m, (IMP)yes);
    }
    at(32, ^{ dump(@"before the lock"); });
    at(33, ^{
        id app = [NSClassFromString(@"UIApplication") performSelector:@selector(sharedApplication)];
        id locks = [NSClassFromString(@"SBLockScreenManager") respondsToSelector:@selector(sharedInstance)] ? [NSClassFromString(@"SBLockScreenManager") sharedInstance] : nil;
        @try {
            if ([app respondsToSelector:@selector(_simulateLockButtonPress)]) { note(@"lock button"); [app _simulateLockButtonPress]; }
            else if ([locks respondsToSelector:@selector(lockUIFromSource:withOptions:)]) { note(@"lockUI"); [locks lockUIFromSource:1 withOptions:nil]; request(0); }
            else { note(@"request only"); request(0); }
        } @catch (NSException *e) { note(e.description); }
    });
    at(36, ^{ dump(@"3 s after the lock"); if (![values([NSClassFromString(@"BLSBacklight") sharedBacklight], @[@"backlightState"]) hasSuffix:@"=1"]) { note(@"asking for inactive"); request(0); } });
    at(41, ^{ dump(@"8 s"); });
    at(53, ^{ dump(@"20 s"); });
    at(93, ^{ dump(@"60 s"); });
    at(95, ^{ note(@"wake"); request(1); });
    at(96, ^{ dump(@"1 s after the wake"); });
    at(99, ^{ dump(@"4 s after the wake"); note(@"done"); });
}
