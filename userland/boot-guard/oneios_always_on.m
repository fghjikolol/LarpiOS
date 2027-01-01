// SPDX-License-Identifier: GPL-3.0-or-later
// iOS's own Always-On Display on a panel that is not Apple's (docs/hardware.md, "A live Always-On Display").
//
// An iPhone's display can show the next pictures by itself, which Apple calls its FlipBook. Some seconds after the lock
// iOS leaves it a few of them, stops drawing and turns its own side of the display off. Here that left a black panel.
// iOS has a live mode too, in which it goes on drawing its Lock Screen, for what needs more than the FlipBook can show:
// whoever holds an assertion gets it, as some of SpringBoard's own parts do. This holds one for the whole session.
//
// The kernel hears nothing of a live Always-On Display: to it the display is on, only darker. So this also passes on
// what iOS's display does, and why, as two properties of the backlight. iKernel (brightness.rs) needs that for what the
// phone does differently then: a picture a second, the touch panel's own double tap, the light by the room, the clocks.
// And from the first step of the way an iPhone's touch panel takes no contacts (iokit/away_touch.rs).
//
// iKernel loads this library into SpringBoard for it only with "always-on" in ONEIOS_SPRINGBOARD_WATCH
// (runtime/ikernel/src/proc.rs, image_dylibs). Apple's classes are looked up at run time: where iOS has changed them,
// nothing happens here. Tried in the SpringBoard of the iOS 26.5 and 27.0 simulators; not booted on a phone.
#import <Foundation/Foundation.h>
#import <IOKit/IOKitLib.h>
#include <dlfcn.h>

#include "oneios_watch.h"

// What is used of Apple's BacklightServices.
@interface NSObject (OneiOSBacklightServices)
+ (BOOL)isHostProcess;                                                                // BLSRuntime
+ (id)sharedBacklight;                                                                // BLSBacklight
- (void)addObserver:(id)observer;                                                     //
- (NSInteger)backlightState;                                                          //
+ (id)disableFlipbook;                                                                // BLSDisableFlipbookAttribute
- (id)initWithExplanation:(NSString *)explanation attributes:(NSArray *)attributes;  // BLSAssertion
- (void)acquireWithObserver:(id)observer;                                             //
- (NSInteger)state;                                                                   // BLSBacklightChangeEvent
- (id)bls_shortLoggingString;                                                         //
@end

// Its display states, and one more for iKernel: on its way to the Always-On Display.
enum { kOff, kAlwaysOn, kOn, kDimmed, kFadingToAlwaysOn };

static const int64_t kStartDelay = 20 * (int64_t)NSEC_PER_SEC;
static const int64_t kRetryDelay = 10 * (int64_t)NSEC_PER_SEC;

// The SDK keeps this function of IOKit from apps for iOS. Apple's own display service calls it all the time.
typedef kern_return_t (*SetProperties)(io_object_t entry, CFTypeRef properties);

static void tell(NSInteger state, NSString *why)
{
    SetProperties set = (SetProperties)dlsym(RTLD_DEFAULT, "IORegistryEntrySetCFProperties");
    io_service_t backlight = IOServiceGetMatchingService(kIOMainPortDefault, IOServiceMatching("AppleARMBacklight"));
    if (!backlight)
        return;
    NSDictionary *words = @{@"OneiOSDisplayState" : @(state), @"OneiOSDisplayReason" : why ?: @""};
    if (set)
        set(backlight, (__bridge CFDictionaryRef)words);
    IOObjectRelease(backlight);
}

@interface OneiOSDisplayWatch : NSObject
@end

@implementation OneiOSDisplayWatch {
    NSInteger _target; // the state that iOS is going to, -1 before the first
}

- (instancetype)init
{
    if ((self = [super init]))
        _target = -1;
    return self;
}

- (void)goingTo:(id)event
{
    _target = [event state];
    // The fade into Always-On Display is drawn as everything else, but iOS takes no touch any more. Every other change
    // holds from its start.
    tell(_target == kAlwaysOn ? kFadingToAlwaysOn : _target,
         [event respondsToSelector:@selector(bls_shortLoggingString)] ? [event bls_shortLoggingString] : nil);
}

// An observer hears of every change, or only of those that it asks for: which of the two depends on the version of iOS.
- (BOOL)observesPerformingAllEvents { return YES; }
- (BOOL)observesActivation { return YES; }
- (BOOL)observesDeactivation { return YES; }
- (void)backlight:(id)backlight performingEvent:(id)event { [self goingTo:event]; }
- (void)backlight:(id)backlight activatingWithEvent:(id)event { [self goingTo:event]; }
- (void)backlight:(id)backlight deactivatingWithEvent:(id)event { [self goingTo:event]; }

- (void)backlight:(id)backlight
    didCompleteUpdateToState:(NSInteger)state
                   forEvents:(NSArray *)events
               abortedEvents:(NSArray *)aborted
{
    // A change that has overtaken this one counts.
    if (_target >= 0 && _target != state)
        return;
    id event = events.lastObject;
    tell(state, [event respondsToSelector:@selector(bls_shortLoggingString)] ? [event bls_shortLoggingString] : nil);
}

@end

static OneiOSDisplayWatch *watch;
static id assertion;

static BOOL start(void)
{
    Class runtime = NSClassFromString(@"BLSRuntime"), shared = NSClassFromString(@"BLSBacklight");
    Class holder = NSClassFromString(@"BLSAssertion"), flipbook = NSClassFromString(@"BLSDisableFlipbookAttribute");
    if (![runtime respondsToSelector:@selector(isHostProcess)] || ![shared respondsToSelector:@selector(sharedBacklight)] ||
        ![holder instancesRespondToSelector:@selector(initWithExplanation:attributes:)] ||
        ![holder instancesRespondToSelector:@selector(acquireWithObserver:)] ||
        ![flipbook respondsToSelector:@selector(disableFlipbook)]) {
        tell(kOn, @"this iOS has another display service: its Always-On Display stays as it is");
        return YES;
    }
    // Before SpringBoard has started the service, the same calls would look for it in another program.
    if (![runtime isHostProcess])
        return NO;
    id backlight = [shared sharedBacklight];
    watch = [OneiOSDisplayWatch new];
    [backlight addObserver:watch];
    assertion = [[holder alloc] initWithExplanation:@"OneiOS: the panel has no FlipBook" attributes:@[ [flipbook disableFlipbook] ]];
    [assertion acquireWithObserver:nil];
    tell([backlight backlightState], [NSString stringWithFormat:@"asked for a live Always-On Display: %@", assertion]);
    return YES;
}

static void try_to_start(int tries)
{
    BOOL done = YES;
    @try {
        done = start();
    } @catch (NSException *problem) {
        tell(kOn, [@"its Always-On Display stays as it is: " stringByAppendingString:problem.description]);
    }
    if (!done && tries > 0)
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, kRetryDelay), dispatch_get_main_queue(), ^{ try_to_start(tries - 1); });
}

__attribute__((constructor))
static void start_always_on(void)
{
    if (!oneios_watch_wants("always-on"))
        return;
    // SpringBoard's own start comes first.
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, kStartDelay), dispatch_get_main_queue(), ^{ try_to_start(30); });
}
