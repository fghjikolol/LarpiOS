// SPDX-License-Identifier: GPL-3.0-or-later
// SpringBoard's library for the Always-On Display against stand-ins for Apple's display service and for the kernel
// (mock-darwin/IOKit). Needs a Mac: host.sh runs it there.
#undef NDEBUG
#import <Foundation/Foundation.h>
#include <assert.h>
#include <dlfcn.h>

// The kernel: what it was told, in order.
static NSMutableArray<NSNumber *> *heard;
static NSString *reason;
static kern_return_t hear(unsigned int service, CFTypeRef properties)
{
    NSDictionary *words = (__bridge NSDictionary *)properties;
    assert(service && words.count == 2);
    [heard addObject:words[@"OneiOSDisplayState"]];
    reason = words[@"OneiOSDisplayReason"];
    return KERN_SUCCESS;
}
#define dlsym(where, name) (assert(!strcmp(name, "IORegistryEntrySetCFProperties")), (void *)hear)

#include "../boot-guard/oneios_always_on.m"

static BOOL host, broken;
static __weak OneiOSDisplayWatch *observer;
static int acquired;

@interface BLSRuntime : NSObject
@end
@implementation BLSRuntime
+ (BOOL)isHostProcess { return host; }
@end

@interface BLSBacklight : NSObject
@end
@implementation BLSBacklight
+ (id)sharedBacklight
{
    static BLSBacklight *one;
    return one = one ?: [self new];
}
- (void)addObserver:(id)newObserver
{
    if (broken)
        [NSException raise:NSInternalInconsistencyException format:@"no display"];
    observer = newObserver;
}
- (NSInteger)backlightState { return kOn; }
@end

@interface BLSDisableFlipbookAttribute : NSObject
@end
@implementation BLSDisableFlipbookAttribute
+ (id)disableFlipbook { return [self new]; }
@end

@interface BLSAssertion : NSObject
@end
@implementation BLSAssertion
- (id)initWithExplanation:(NSString *)explanation attributes:(NSArray *)attributes
{
    assert(explanation.length && attributes.count == 1 && [attributes[0] isKindOfClass:BLSDisableFlipbookAttribute.class]);
    return [super init];
}
- (void)acquireWithObserver:(id)none
{
    assert(!none);
    acquired++;
}
@end

@interface Event : NSObject
@property NSInteger state;
@end
@implementation Event
- (id)bls_shortLoggingString { return @"a reason"; }
@end

static Event *to(NSInteger state)
{
    Event *event = [Event new];
    event.state = state;
    return event;
}

static void expect(NSArray<NSNumber *> *states)
{
    if (![heard isEqual:states]) {
        NSLog(@"heard %@, not %@", heard, states);
        exit(1);
    }
    [heard removeAllObjects];
}

int main(void)
{
    @autoreleasepool {
        heard = [NSMutableArray array];
        // Too early: SpringBoard has no display service yet.
        assert(!start() && !observer && !acquired);
        expect(@[]);
        // A service that fails leaves SpringBoard running, and the kernel hears why nothing changes.
        host = broken = YES;
        try_to_start(0);
        assert(!acquired && [reason containsString:@"no display"]);
        expect(@[@(kOn)]);
        broken = NO;
        try_to_start(0);
        assert(acquired == 1 && observer);
        expect(@[@(kOn)]);
        OneiOSDisplayWatch *it = observer;
        // A lock: the fade, and then its end.
        [it backlight:nil performingEvent:to(kAlwaysOn)];
        expect(@[@(kFadingToAlwaysOn)]);
        [it backlight:nil didCompleteUpdateToState:kAlwaysOn forEvents:@[to(kAlwaysOn)] abortedEvents:@[]];
        assert([reason isEqual:@"a reason"]);
        expect(@[@(kAlwaysOn)]);
        // A wake: at once.
        [it backlight:nil performingEvent:to(kOn)];
        expect(@[@(kOn)]);
        [it backlight:nil didCompleteUpdateToState:kOn forEvents:@[] abortedEvents:@[]];
        expect(@[@(kOn)]);
        // A wake during the fade: that Always-On Display never comes, whatever is still said of it.
        [it backlight:nil performingEvent:to(kAlwaysOn)];
        [it backlight:nil performingEvent:to(kOn)];
        [it backlight:nil didCompleteUpdateToState:kAlwaysOn forEvents:@[] abortedEvents:@[]];
        expect(@[@(kFadingToAlwaysOn), @(kOn)]);
        // iOS ends it for a reason of its own.
        [it backlight:nil performingEvent:to(kAlwaysOn)];
        [it backlight:nil didCompleteUpdateToState:kAlwaysOn forEvents:@[] abortedEvents:@[]];
        [it backlight:nil performingEvent:to(kOff)];
        expect(@[@(kFadingToAlwaysOn), @(kAlwaysOn), @(kOff)]);
        // An iOS that tells of a change in the other way.
        [it backlight:nil deactivatingWithEvent:to(kAlwaysOn)];
        [it backlight:nil didCompleteUpdateToState:kAlwaysOn forEvents:@[] abortedEvents:@[]];
        [it backlight:nil activatingWithEvent:to(kOn)];
        expect(@[@(kFadingToAlwaysOn), @(kAlwaysOn), @(kOn)]);
    }
    return 0;
}
