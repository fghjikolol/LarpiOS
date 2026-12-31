#!/bin/sh
# SPDX-License-Identifier: MIT
# Host tests of module/keep.sh with a made-up phone in a folder: test.sh [SHELL...] (mksh is Android's).
here=$(cd "${0%/*}" && pwd)
[ $# -gt 0 ] || set -- mksh dash
fail() { echo "FAILED ($SH_NAME): $*" >&2; sed 's/^/  log: /' "$T/data/adb/oneios-keep/keep.log" >&2 2>/dev/null; exit 1; }
want() { [ "$(cat "$T/$1" 2>/dev/null)" = "$2" ] || fail "$3: $1 is '$(cat "$T/$1" 2>/dev/null)', not '$2'"; }
until_is() { # FILE VALUE WHAT
    n=0
    while [ "$(cat "$T/$1" 2>/dev/null)" != "$2" ]; do
        n=$((n + 1)); [ $n -lt 150 ] || fail "$3: $1 is '$(cat "$T/$1" 2>/dev/null)', not '$2'"
        sleep 0.1
    done
}
put() { mkdir -p "$T/${1%/*}"; printf '%s\n' "$2" > "$T/$1"; }
logged() { n=0; while ! grep -q "$1" "$T/data/adb/oneios-keep/keep.log" 2>/dev/null; do n=$((n + 1)); [ $n -lt 150 ] || fail "no '$1' in the log"; sleep 0.1; done; }

for SH_NAME in "$@"; do
    T=$(mktemp -d)
    P=sys/devices/system/cpu/cpufreq O=data/local/tmp/oneios R=data/local/tmp/oneios/ikernel-root/private/var/oneios/run
    A=$O/ikernel-root/Applications/OneiOS.app
    put $P/policy0/scaling_max_freq 3532800; put $P/policy0/cpuinfo_max_freq 3532800
    put $P/policy6/scaling_max_freq 4300000; put $P/policy6/cpuinfo_max_freq 4473600
    put sys/class/kgsl/kgsl-3d0/max_gpuclk 1200000000
    put sys/class/kgsl/kgsl-3d0/gpu_available_frequencies "1200000000 1100000000 832000000 734000000 160000000 "
    put sys/class/backlight/panel0-backlight/brightness 900
    put sys/class/power_supply/battery/status Discharging
    put sys/fs/cgroup/oneios_session/cgroup.freeze 0
    put proc/asound/card0/pcm0p/sub0/status closed
    put proc/uptime "1000.00 1.0"
    put proc/net/dev " wlan0: 5000000000 7 0"
    put $O/control/state stopped
    put $O/control/base/clocks "/sys/devices/system/cpu/cpufreq/policy6/scaling_max_freq 4300000 4300000"
    put $O/control/cpu-cap.level 0
    put $O/runtime/bin/xnuhost "official"
    mkdir -p "$T/$R" "$T/$O/session" "$T/$A" "$T/proc/4242"
    put $A/Info.plist "<plist/>"
    # A program with free room behind its load commands, or a stand-in where this computer cannot link one.
    if command -v ld64.lld-18 >/dev/null 2>&1 && command -v clang >/dev/null 2>&1; then
        echo 'int main(void) { return 0; }' > "$T/m.c"
        clang -target arm64-apple-ios26.0 -c "$T/m.c" -o "$T/m.o" &&
            ld64.lld-18 -arch arm64 -platform_version ios 26.0 26.0 -headerpad 0x200 -e _main -o "$T/$A/OneiOS" "$T/m.o" || fail "no test program"
        REAL=1
    else
        echo stand-in > "$T/$A/OneiOS"; REAL=0
    fi
    cp "$T/$A/OneiOS" "$T/original"
    # The root manager's busybox: enters the session, where the stage is /data.
    mkdir -p "$T/data/adb/ksu/bin" "$T/bin"
    cat > "$T/data/adb/ksu/bin/busybox" <<FAKE
#!/bin/sh
[ "\$1 \$2 \$3 \$4" = "nsenter -t 4242 -m" ] || exit 9
shift 4
there() { echo "$T/$O/\${1#/data/}"; }
case "\$1" in
    /system/bin/ls) [ -e "\$(there "\$2")" ] ;;
    /system/bin/mount) [ "\$2 \$3" = "-o bind" ] && mv "\$(there "\$5")" "$T/covered" && cp -a "\$(there "\$4")" "\$(there "\$5")" ;;
    *) exit 9 ;;
esac
FAKE
    # A key press is a line in keys; without one getevent waits.
    cat > "$T/bin/getevent" <<FAKE
#!/bin/sh
while [ ! -s "$T/keys" ]; do sleep 0.1; done
cat "$T/keys"; : > "$T/keys"
FAKE
    chmod +x "$T/data/adb/ksu/bin/busybox" "$T/bin/getevent"
    # The phone's clock: ten times as fast.
    (i=1000; while [ -d "$T/bin" ]; do printf '%s.00 1.0\n' $i > "$T/proc/uptime.new" 2>/dev/null && mv "$T/proc/uptime.new" "$T/proc/uptime" 2>/dev/null; i=$((i + 1)); sleep 0.1; done) >/dev/null 2>&1 &
    export KEEP_TEST_ROOT="$T" KEEP_TEST_PATH="$T/bin" KEEP_TEST_WAIT=0.2 KEEP_TEST_TICK=0.1 KEEP_TEST_SHELL="$SH_NAME"
    K=data/adb/oneios-keep
    mkdir -p "$T/module"; cp "$here/module/keep.sh" "$T/module/"; echo library > "$T/module/OneiOSKeep.dylib"
    keep() { $SH_NAME "$T/$K/keep.sh" "$@"; }

    $SH_NAME "$T/module/keep.sh" install | grep -q "Keep runs" || fail "install"
    keep status | grep -q "Performance: balanced. Naps with Screen Off: 0" || fail "status: $(keep status)"
    sleep 0.5; want $P/policy6/scaling_max_freq 4300000 "without iOS nothing is held"

    # iOS starts: the clocks at Balanced's two thirds, the report, the app.
    put $O/control/xnuhost.pid 4242; put $O/control/state running
    until_is $P/policy0/scaling_max_freq 2296320 "Balanced"
    until_is $P/policy6/scaling_max_freq 2795000 "Balanced, from the top that OneiOS wrote down"
    want sys/class/kgsl/kgsl-3d0/max_gpuclk 1200000000 "Balanced leaves the GPU"
    until_is $R/keep.json '{"version":1,"mode":"balanced","nap_minutes":0,"nap_available":true,"cpu_percent":65,"answered":0,"note":""}' "the report"
    if [ $REAL = 1 ]; then
        logged "app: Performance is in the OneiOS app"
        cmp -s "$T/original" "$T/covered/OneiOS" || fail "the original changed"
        [ "$(cat "$T/$A/OneiOSKeep.dylib")" = library ] || fail "no library in the app"
        llvm-objdump-18 --macho --all-headers "$T/$A/OneiOS" 2>/dev/null > "$T/headers"
        grep -A8 LC_LOAD_WEAK_DYLIB "$T/headers" | grep -q "name @executable_path/OneiOSKeep.dylib (offset 24)" || fail "no load command"
        # Nothing else of the program differs: the header's two numbers and the new command.
        [ "$(cmp -l "$T/original" "$T/$A/OneiOS" | awk '$1 < 17 || ($1 > 24 && $1 < 33)' | wc -l)" = 0 ] || fail "the header"
        [ "$(wc -c < "$T/original")" = "$(wc -c < "$T/$A/OneiOS")" ] || fail "the size"
        $SH_NAME "$T/$K/keep.sh" library "$T/$A/Info.plist" x 2>&1 | grep -q "not a 64-bit program" || fail "a text file"
        long=$(printf '%017000d' 0)
        $SH_NAME "$T/$K/keep.sh" library "$T/$A/OneiOS" "$long" 2>&1 | grep -q "no room" || fail "no room"
    else
        logged "app: left as it is: not a 64-bit program"
    fi

    # A choice in iOS.
    printf 'id=77\nmode=cool\nrm=-rf\nnap=5\n' > "$T/$R/keep.request.new"; mv "$T/$R/keep.request.new" "$T/$R/keep.request"
    until_is $P/policy0/scaling_max_freq 1943040 "Cool"
    until_is sys/class/kgsl/kgsl-3d0/max_gpuclk 832000000 "Cool's GPU step"
    grep -q '"mode":"cool","nap_minutes":0.*"answered":77' "$T/$R/keep.json" || fail "the answer: $(cat "$T/$R/keep.json")"
    want $K/settings "mode=cool
nap=0" "saved"
    [ ! -e "$T/$R/keep.request" ] || fail "the request stays"

    # A heat step of OneiOS's wins, and nothing goes up while one is on.
    put $O/control/cpu-cap.level 2; put $P/policy0/scaling_max_freq 1000000
    sleep 0.5; want $P/policy0/scaling_max_freq 1000000 "a stricter limit"
    printf 'id=78\nmode=fast\n' > "$T/$R/keep.request"
    until_is $K/settings "mode=fast
nap=0" "Fast"
    sleep 0.5; want $P/policy6/scaling_max_freq 2365000 "Fast during a heat step"
    put $O/control/cpu-cap.level 0; put $P/policy0/scaling_max_freq 3532800
    until_is $P/policy6/scaling_max_freq 4300000 "Fast after it"
    want $P/policy0/scaling_max_freq 3532800 "Fast after it"
    want sys/class/kgsl/kgsl-3d0/max_gpuclk 1200000000 "Fast's GPU"

    # Naps: only in the dark, without sound, and a key ends one at once.
    printf 'id=79\nnap=2\nmode=balanced\n' > "$T/$R/keep.request"
    until_is $P/policy0/scaling_max_freq 2296320 "Balanced again"
    put proc/asound/card0/pcm0p/sub0/status "state: RUNNING"
    put sys/class/backlight/panel0-backlight/brightness 1
    until_is $P/policy0/scaling_max_freq 1766400 "Balanced in the dark"
    logged "naps wait: sound or the microphone is in use"
    want sys/fs/cgroup/oneios_session/cgroup.freeze 0 "sound plays"
    put proc/asound/card0/pcm0p/sub0/status closed
    until_is sys/fs/cgroup/oneios_session/cgroup.freeze 1 "a nap"
    echo "/dev/input/event0: EV_KEY KEY_POWER DOWN" > "$T/keys.new"; mv "$T/keys.new" "$T/keys"
    until_is sys/fs/cgroup/oneios_session/cgroup.freeze 0 "a key"
    put sys/class/backlight/panel0-backlight/brightness 900
    until_is $P/policy0/scaling_max_freq 2296320 "awake"

    # Killed in a nap: iOS goes on.
    put sys/class/backlight/panel0-backlight/brightness 0
    until_is sys/fs/cgroup/oneios_session/cgroup.freeze 1 "a second nap"
    kill -9 "$(cat "$T/$K/keep.pid")"
    until_is sys/fs/cgroup/oneios_session/cgroup.freeze 0 "the guard"
    put sys/class/backlight/panel0-backlight/brightness 900

    # Started again it holds again, stopped it gives everything back.
    keep start | grep -q "Keep runs" || fail "start"
    until_is $P/policy0/scaling_max_freq 2296320 "started again"
    put $P/policy0/scaling_max_freq 3532800; until_is $P/policy0/scaling_max_freq 2296320 "OneiOS wrote its top"
    keep stop | grep -q stopped || fail "stop"
    want $P/policy0/scaling_max_freq 3532800 "given back"
    [ ! -e "$T/$K/keep.pid" ] || fail "the pid file stays"

    # The session's end, and a runtime that has all this itself.
    keep start >/dev/null
    until_is $P/policy0/scaling_max_freq 2296320 "started a third time"
    put $O/control/state returning; put $P/policy0/scaling_max_freq 3532800
    logged "iOS ended"; want $P/policy0/scaling_max_freq 3532800 "One UI's value stays"
    put $O/runtime/bin/xnuhost "x perf_mode.request x"; put $O/control/state running
    logged "this runtime has Performance itself"
    sleep 0.5; want $P/policy0/scaling_max_freq 3532800 "left alone"
    keep remove | grep -q removed || fail "remove"
    [ ! -e "$T/$K" ] || fail "files stay"
    rm -rf "$T"
    echo "ok: $SH_NAME"
done
