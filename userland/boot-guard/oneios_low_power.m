// SPDX-License-Identifier: GPL-3.0-or-later
// Tells xnuhost when iOS's Low Power Mode goes on and off: it is the Cool mode of a session with performance modes
// (docs/s25.md, docs/userland.md). SpringBoard is there for the whole session and hears Foundation's public
// notification. iKernel loads this library into it for that only with ONEIOS_LOW_POWER_WATCH in the environment
// (runtime/ikernel/src/proc.rs, image_dylibs). Not booted.
#import <Foundation/Foundation.h>

#include <stdlib.h>
#include <string.h>

#include "oneios_low_power.h"

static const char kRunFolder[] = "/private/var/oneios/run";
static const int64_t kStartDelay = 20 * (int64_t)NSEC_PER_SEC;
static const int64_t kRetryDelay = 10 * (int64_t)NSEC_PER_SEC;

static dispatch_queue_t queue;
static int told = -1; // on the queue

static void tell(int tries)
{
    int on = NSProcessInfo.processInfo.lowPowerModeEnabled ? 1 : 0;
    if (on == told)
        return;
    if (oneios_low_power_write(kRunFolder, on != 0)) {
        told = on;
    } else if (tries > 0) {
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, kRetryDelay), queue, ^{ tell(tries - 1); });
    }
}

__attribute__((constructor))
static void start_low_power_watch(void)
{
    const char *name = getprogname();
    if (!getenv("ONEIOS_LOW_POWER_WATCH") || !name || strcmp(name, "SpringBoard") != 0)
        return;
    queue = dispatch_queue_create("org.oneios.low-power", DISPATCH_QUEUE_SERIAL);
    // SpringBoard's own start comes first.
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, kStartDelay), queue, ^{
        // Foundation posts the notification only after the property was read once.
        (void)NSProcessInfo.processInfo.lowPowerModeEnabled;
        [NSNotificationCenter.defaultCenter addObserverForName:NSProcessInfoPowerStateDidChangeNotification
                                                        object:nil
                                                         queue:nil
                                                    usingBlock:^(NSNotification *note) {
                                                        (void)note;
                                                        dispatch_async(queue, ^{ tell(5); });
                                                    }];
        tell(5);
    });
}
