// SPDX-License-Identifier: GPL-3.0-or-later
// The word that SpringBoard's helper leaves for xnuhost: whole, under its name, the last one, or nothing.
#define _DEFAULT_SOURCE
#include <assert.h>
#include <dirent.h>
#include <stdlib.h>

#include "../boot-guard/oneios_low_power.h"

static void expect(const char *dir, const char *want)
{
    char path[512], text[128] = "";
    snprintf(path, sizeof path, "%s/low_power.request", dir);
    FILE *f = fopen(path, "r");
    assert(f);
    size_t n = fread(text, 1, sizeof text - 1, f);
    fclose(f);
    assert(n == strlen(want) && !strcmp(text, want));
    int files = 0;
    DIR *d = opendir(dir);
    assert(d);
    for (struct dirent *e; (e = readdir(d));)
        files += strcmp(e->d_name, ".") && strcmp(e->d_name, "..");
    closedir(d);
    assert(files == 1);
}

int main(void)
{
    char dir[] = "/tmp/oneios-low-power.XXXXXX", path[512], longer[300];
    assert(mkdtemp(dir));
    assert(oneios_low_power_write(dir, true));
    expect(dir, "{\"action\":\"low_power\",\"enable\":true}\n");
    assert(oneios_low_power_write(dir, false));
    expect(dir, "{\"action\":\"low_power\",\"enable\":false}\n");
    snprintf(path, sizeof path, "%s/low_power.request", dir);
    assert(!unlink(path) && !rmdir(dir));
    assert(!oneios_low_power_write(dir, true)); // no folder: no session to tell
    memset(longer, 'a', sizeof longer - 1);
    longer[sizeof longer - 1] = 0;
    assert(!oneios_low_power_write(longer, true));
    return 0;
}
