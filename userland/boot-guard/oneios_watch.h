// SPDX-License-Identifier: GPL-3.0-or-later
// What iKernel loads this library into SpringBoard for: a list of words in its environment
// (runtime/ikernel/src/proc.rs, image_dylibs). No list: for the startup guard alone.
#ifndef ONEIOS_WATCH_H
#define ONEIOS_WATCH_H

#include <stdbool.h>
#include <stdlib.h>
#include <string.h>

static inline bool oneios_watch_wants(const char *what)
{
    const char *program = getprogname(), *list = getenv("ONEIOS_SPRINGBOARD_WATCH");
    return program && list && strcmp(program, "SpringBoard") == 0 && strstr(list, what);
}

#endif
