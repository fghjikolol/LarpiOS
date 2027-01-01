// SPDX-License-Identifier: GPL-3.0-or-later
// The IOKit of userland/tests/always_on.m: one service, the backlight, whose properties the test itself takes.
#ifndef ONEIOS_MOCK_DARWIN_IOKITLIB_H
#define ONEIOS_MOCK_DARWIN_IOKITLIB_H

typedef unsigned int io_service_t;
#define kIOMainPortDefault 0
#define IOServiceMatching(name) (name)
#define IOServiceGetMatchingService(port, name) (strcmp(name, "AppleARMBacklight") == 0)
#define IOObjectRelease(service) ((void)(service))
#define IORegistryEntrySetCFProperties(service, words) hear((__bridge NSDictionary *)(words))

#endif
