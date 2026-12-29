// SPDX-License-Identifier: GPL-3.0-or-later
// The word of iOS's Low Power Mode for xnuhost (runtime/xnuhost/src/ikernel_host/control_link.rs, low_power.request).
#ifndef ONEIOS_LOW_POWER_H
#define ONEIOS_LOW_POWER_H

#include <fcntl.h>
#include <stdbool.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

// xnuhost takes the file as soon as it has its name, so it is written beside it and renamed. A word that was not taken
// yet is replaced: only the last one counts. False when it could not be written (no session's folder yet).
static inline bool oneios_low_power_write(const char *dir, bool on)
{
    char beside[256], name[256];
    int a = snprintf(beside, sizeof beside, "%s/.low_power.%d.tmp", dir, (int)getpid());
    int b = snprintf(name, sizeof name, "%s/low_power.request", dir);
    if (a < 0 || b < 0 || (size_t)a >= sizeof beside || (size_t)b >= sizeof name)
        return false;
    const char *word = on ? "{\"action\":\"low_power\",\"enable\":true}\n" : "{\"action\":\"low_power\",\"enable\":false}\n";
    int fd = open(beside, O_WRONLY | O_CREAT | O_TRUNC | O_NOFOLLOW | O_CLOEXEC, 0644);
    if (fd < 0)
        return false;
    size_t length = strlen(word);
    bool written = write(fd, word, length) == (ssize_t)length;
    if (close(fd) != 0 || !written || rename(beside, name) != 0) {
        unlink(beside);
        return false;
    }
    return true;
}

#endif
