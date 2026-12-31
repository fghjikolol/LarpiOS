#!/system/bin/sh
# SPDX-License-Identifier: MIT
# OneiOS Keep: "Performance" and "Naps with Screen Off" inside the OneiOS app in iOS, for official OneiOS runtimes.
#
# It lives beside OneiOS (/data/adb/oneios-keep) and changes none of its files, so no update of the runtime or the app
# removes it. While iOS runs it
#   - holds the CPU's and the GPU's highest clocks at the chosen mode's (never above what OneiOS or One UI allow),
#   - pauses iOS for 25 of every 30 seconds with the screen off, if naps are on,
#   - shows both choices in the OneiOS app: a copy of the app with one more library, laid over the original in the
#     session's own file view. The view ends with the session, the copy with it.
# Without iOS it sleeps. A runtime that has Performance itself is left alone.
#
#   keep.sh install   copy to /data/adb/oneios-keep and start
#   keep.sh start | stop | status | remove

T=${KEEP_TEST_ROOT:-}
K=$T/data/adb/oneios-keep
STAGE=$T/data/local/tmp/oneios
CTL=$STAGE/control
APP=ikernel-root/Applications/OneiOS.app
RUN=$STAGE/ikernel-root/private/var/oneios/run
FREEZE=$T/sys/fs/cgroup/oneios_session/cgroup.freeze
LIB=OneiOSKeep.dylib
TICK=${KEEP_TEST_TICK:-3}
NAP_LENGTH=${KEEP_TEST_NAP:-25}
NAP_BETWEEN=5
NO_LIMIT=2000000000 # Android's sh counts in 32 bits
PATH=${KEEP_TEST_PATH:-/system/bin:/system/xbin:/vendor/bin}:$PATH
export PATH

say() { echo "$(date '+%F %T') $*" >> "$K/keep.log"; }

# ---- settings ----------------------------------------------------------------------------------------------------------

load() {
    MODE=balanced NAP=0
    while IFS='=' read -r key value; do set_one "$key" "$value"; done 2>/dev/null < "$K/settings"
}
set_one() {
    case "$1=$2" in
        mode=cool|mode=balanced|mode=fast) MODE=$2 ;;
        nap=0|nap=2|nap=10|nap=30) NAP=$2 ;;
        *) return 1 ;;
    esac
}
save() { printf 'mode=%s\nnap=%s\n' "$MODE" "$NAP" > "$K/settings.new" && mv -f "$K/settings.new" "$K/settings"; }

# ---- small readers without a process of their own ------------------------------------------------------------------------

now() { read -r NOW rest < "$T/proc/uptime"; NOW=${NOW%%.*}; }
is_number() { case "$1" in ''|*[!0-9]*) return 1 ;; esac; }
first_line() { LINE=""; read -r LINE 2>/dev/null < "$1"; [ -n "$LINE" ]; }
# A signal ends the wait at once.
pause() { sleep "$1" & wait $!; }

# iOS runs in a takeover: PID is xnuhost's.
session_runs() {
    first_line "$CTL/state" && [ "$LINE" = running ] || return 1
    first_line "$CTL/xnuhost.pid" || first_line "$STAGE/session/xnuhost.pid" || return 1
    PID=$LINE
    is_number "$PID" && [ -d "$T/proc/$PID" ]
}

# ---- the OneiOS app ------------------------------------------------------------------------------------------------------

busybox() {
    for b in "$T/data/adb/ksu/bin/busybox" "$T/data/adb/magisk/busybox" "$T/data/adb/ap/bin/busybox"; do
        [ -x "$b" ] && { echo "$b"; return; }
    done
}
# Runs a command in the session's file view, where the stage is /data.
in_session() {
    b=$(busybox)
    if [ -n "$b" ]; then "$b" nsenter -t "$PID" -m "$@"; else nsenter -t "$PID" -m "$@"; fi
}

u32() { od -An -tu4 -j"$2" -N4 "$1" 2>/dev/null | tr -d ' \n'; }
bytes4() { printf '\\%03o\\%03o\\%03o\\%03o' $(($1 & 255)) $(($1 >> 8 & 255)) $(($1 >> 16 & 255)) $(($1 >> 24 & 255)); }
put() { printf "$3" | dd of="$1" bs=1 seek="$2" conv=notrunc 2>/dev/null; }

# Adds a weak LC_LOAD_DYLIB for $2 to the Mach-O program $1, in the free room behind its load commands. A weak library
# that is missing or does not fit is left out by dyld, and the app starts without it.
add_library() {
    f=$1 name=$2
    [ "$(od -An -tx4 -N4 "$f" 2>/dev/null | tr -d ' \n')" = feedfacf ] || { WHY="not a 64-bit program"; return 1; }
    count=$(u32 "$f" 16) size=$(u32 "$f" 20)
    is_number "$count" && is_number "$size" && [ "$count" -lt 1000 ] && [ "$size" -lt 65536 ] || { WHY="odd header"; return 1; }
    length=$(((24 + ${#name} + 8) / 8 * 8))
    at=$((32 + size))
    # The first section's bytes begin behind the free room.
    first=0 p=32 i=0
    while [ $i -lt "$count" ]; do
        cmd=$(u32 "$f" $p) step=$(u32 "$f" $((p + 4)))
        is_number "$step" && [ "$step" -ge 8 ] || { WHY="odd load command"; return 1; }
        if [ "$cmd" = 25 ]; then # LC_SEGMENT_64
            sections=$(u32 "$f" $((p + 64))) s=0
            while [ $s -lt "${sections:-0}" ]; do
                offset=$(u32 "$f" $((p + 72 + s * 80 + 48)))
                [ "${offset:-0}" -eq 0 ] || { [ $first -ne 0 ] && [ "$offset" -ge $first ]; } || first=$offset
                s=$((s + 1))
            done
        fi
        p=$((p + step)) i=$((i + 1))
    done
    [ $first -ge $((at + length)) ] || { WHY="no room for one more library"; return 1; }
    [ -z "$(od -An -v -tx1 -j$at -N$length "$f" 2>/dev/null | tr -d ' 0\n')" ] || { WHY="the room is in use"; return 1; }
    # LC_LOAD_WEAK_DYLIB 0x80000018: its size, where the name begins, a date, two versions 1.0, the name.
    put "$f" $at "\\030\\000\\000\\200$(bytes4 $length)$(bytes4 24)$(bytes4 2)$(bytes4 65536)$(bytes4 65536)$name" &&
        put "$f" 16 "$(bytes4 $((count + 1)))$(bytes4 $((size + length)))"
    [ "$(u32 "$f" 16) $(u32 "$f" 20)" = "$((count + 1)) $((size + length))" ] &&
        [ "$(u32 "$f" $at) $(u32 "$f" $((at + 4))) $(u32 "$f" $((at + 8)))" = "2147483672 $length 24" ] &&
        [ "$(dd if="$f" bs=1 skip=$((at + 24)) count=${#name} 2>/dev/null)" = "$name" ] || { WHY="could not write it"; return 1; }
}

# Lays the copy with the library over the app. Again after an update of OneiOS, from the new original.
put_in_app() {
    in_session /system/bin/ls "/data/$APP/$LIB" >/dev/null 2>&1 && return 0 # iOS started again in the same view
    [ -f "$STAGE/$APP/OneiOS" ] || { say "app: no OneiOS app in iOS"; return 1; }
    copy=$STAGE/session/oneios-keep
    rm -rf "$copy"
    cp -a "$STAGE/$APP" "$copy" && cp "$K/$LIB" "$copy/$LIB" && chmod 0755 "$copy/$LIB" || { say "app: could not copy it"; return 1; }
    WHY="?"
    add_library "$copy/OneiOS" "@executable_path/$LIB" || { say "app: left as it is: $WHY"; rm -rf "$copy"; return 1; }
    in_session /system/bin/mount -o bind /data/session/oneios-keep "/data/$APP" ||
        { say "app: could not lay the copy over it"; rm -rf "$copy"; return 1; }
    say "app: Performance is in the OneiOS app"
}

# ---- what the app shows and asks -------------------------------------------------------------------------------------------

report() {
    [ -d "$RUN" ] || return 0
    naps=false; [ ! -e "$FREEZE" ] || naps=true
    printf '{"version":1,"mode":"%s","nap_minutes":%s,"nap_available":%s,"cpu_percent":%s,"answered":%s,"note":"%s"}\n' \
        "$MODE" "$NAP" "$naps" "$CPU" "${ANSWERED:-0}" "$NOTE" > "$RUN/keep.json.new" 2>/dev/null &&
        chmod 0644 "$RUN/keep.json.new" && mv -f "$RUN/keep.json.new" "$RUN/keep.json"
}

take_request() {
    r=$RUN/keep.request
    [ -f "$r" ] && [ ! -h "$r" ] || return 0
    n=0
    while [ $n -lt 4 ] && IFS='=' read -r key value; do
        n=$((n + 1))
        case "$key" in
            id) is_number "$value" && ANSWERED=$value ;;
            *) set_one "$key" "$value" && say "chosen in iOS: $key=$value" ;;
        esac
    done < "$r"
    rm -f "$r"
    save
    REPORT=1
}

# ---- the clocks ------------------------------------------------------------------------------------------------------------

percent() {
    case "$MODE:$DARK" in
        cool:0) CPU=55 ;; cool:1) CPU=45 ;;
        balanced:0) CPU=65 ;; balanced:1) CPU=50 ;;
        fast:1) CPU=60 ;; *) CPU=100 ;;
    esac
    GPU=100; [ "$MODE" != cool ] || GPU=70
}

# hold N NODE WANT: at most WANT, and at most what OneiOS or One UI last wrote there themselves.
hold() {
    first_line "$2" && is_number "$LINE" || return 0
    cur=$LINE
    eval "mine=\${MINE_$1:-} theirs=\${THEIRS_$1:-} asked=\${ASKED_$1:-}"
    [ "$cur" = "$mine" ] || theirs=$cur asked=""
    new=$3; [ "$new" -lt "$theirs" ] || new=$theirs
    [ "$new" != "$asked" ] || return 0
    if [ "$new" -gt "$cur" ]; then
        # A heat step of OneiOS's can be the very value held here. While one is on, nothing goes up.
        first_line "$CTL/cpu-cap.level" && [ "$LINE" != 0 ] && return 0
    fi
    if [ "$new" != "$cur" ]; then
        echo "$new" 2>/dev/null > "$2" || return 0
        first_line "$2" && cur=$LINE
    fi
    eval "MINE_$1=\$cur THEIRS_$1=\$theirs ASKED_$1=\$new"
    # For the next start in this session, should this one be killed.
    echo "$PID $cur $theirs" > "$K/held.$1"
}
# Takes over what a killed start left in the node.
taken_over() { # N
    eval "MINE_$1='' THEIRS_$1='' ASKED_$1=''"
    first_line "$K/held.$1" || return 0
    rest=${LINE#* }
    [ "${LINE%% *}" = "$PID" ] && eval "MINE_$1=\${rest%% *} THEIRS_$1=\${rest#* }"
}

# The top of a node: what OneiOS wrote down at the switch, else the hardware's.
top_of() {
    TOP=""
    while read -r its_node its_old its_top; do
        [ "$its_node" != "${1#"$T"}" ] || TOP=$its_top
    done 2>/dev/null < "$CTL/base/clocks"
    is_number "$TOP" || { first_line "$2" && TOP=${LINE%% *}; }
    is_number "$TOP"
}

find_clocks() {
    NODES=0
    for node in "$T"/sys/devices/system/cpu/cpufreq/policy*/scaling_max_freq; do
        top_of "$node" "${node%/*}/cpuinfo_max_freq" || continue
        NODES=$((NODES + 1))
        eval "NODE_$NODES=\$node TOP_$NODES=\$TOP"
        taken_over $NODES
    done
    GPU_NODE=$T/sys/class/kgsl/kgsl-3d0/max_gpuclk GPU_TOP=0 STEPS=""
    first_line "$T/sys/class/kgsl/kgsl-3d0/gpu_available_frequencies" && STEPS=$LINE
    for step in $STEPS; do is_number "$step" && [ "$step" -gt $GPU_TOP ] && GPU_TOP=$step; done
    taken_over g
}

limits() {
    percent
    n=1
    while [ $n -le $NODES ]; do
        eval "node=\$NODE_$n top=\$TOP_$n"
        hold $n "$node" $((top / 100 * CPU))
        n=$((n + 1))
    done
    [ "$GPU_TOP" -gt 0 ] || return 0
    want=0
    for step in $STEPS; do
        is_number "$step" && [ "$step" -le $((GPU_TOP / 100 * GPU)) ] && [ "$step" -gt $want ] && want=$step
    done
    [ $want -eq 0 ] || hold g "$GPU_NODE" $want
}

give_back() {
    n=1
    while [ $n -le "${NODES:-0}" ]; do
        eval "node=\$NODE_$n"
        hold $n "$node" $NO_LIMIT
        n=$((n + 1))
    done
    [ "${GPU_TOP:-0}" -eq 0 ] || hold g "$GPU_NODE" $NO_LIMIT
}

# ---- naps ------------------------------------------------------------------------------------------------------------------

screen() {
    now
    lit=1
    for b in "$T"/sys/class/backlight/*/brightness; do
        first_line "$b" && is_number "$LINE" && { lit=$LINE; break; }
        lit=2
    done
    if [ "$lit" -gt 1 ]; then
        DARK=0
    elif [ "$DARK" != 1 ]; then
        DARK=1 DARK_SINCE=$NOW
    fi
}

# Why iOS has to go on although the screen is off: WHY. False: nothing.
busy() {
    first_line "$T/sys/class/power_supply/battery/status" && [ "$LINE" = Discharging ] || { WHY="the phone is charging"; return 0; }
    for s in "$T"/proc/asound/card*/pcm*/sub0/status; do
        first_line "$s" && [ "$LINE" != closed ] && { WHY="sound or the microphone is in use"; return 0; }
    done
    # In KiB: a byte count can be more than 32 bits.
    moved=0
    while read -r name in rest; do
        case "$name" in
            wlan*:|rmnet*:|swlan*:) is_number "$in" && in=${in%???} && moved=$((moved + ${in:-0})) ;;
        esac
    done 2>/dev/null < "$T/proc/net/dev"
    was=${MOVED:-$moved} when=${MOVED_AT:-$NOW}
    MOVED=$moved MOVED_AT=$NOW
    [ "$NOW" -gt "$when" ] || { WHY=""; return 0; }
    [ $(((moved - was) / (NOW - when))) -lt 48 ] || { WHY="a transfer is running"; return 0; }
    return 1
}

freeze() { echo "$1" 2>/dev/null > "$FREEZE"; }

# iOS must not stay paused if this program is killed.
guard() {
    [ -z "$GUARD" ] || return 0
    me=$$
    (
        trap - EXIT TERM INT
        while kill -0 $me 2>/dev/null; do sleep 2; done
        freeze 0
    ) &
    GUARD=$!
}

nap() {
    [ "$NAP" -gt 0 ] && [ "$DARK" = 1 ] && [ -z "$NO_NAPS" ] && [ -e "$FREEZE" ] || return 0
    [ $((NOW - DARK_SINCE)) -ge $((NAP * 60)) ] && [ $((NOW - ${NAP_END:-0})) -ge $NAP_BETWEEN ] || return 0
    if busy; then
        [ -z "$WHY" ] || [ "$WHY" = "$NOTE" ] || { NOTE=$WHY SAID="" REPORT=1; say "naps wait: $WHY"; }
        return 0
    fi
    [ "$SAID" = naps ] || { SAID=naps NOTE="" REPORT=1; say "naps: iOS is paused $NAP_LENGTH of every $((NAP_LENGTH + NAP_BETWEEN)) s until you touch the phone"; }
    guard
    from=$NOW
    freeze 1 || return 0
    while :; do
        left=$((from + NAP_LENGTH - NOW))
        [ $left -gt 0 ] && first_line "$CTL/state" && [ "$LINE" = running ] || break
        # Any key or touch, on any device; read beside iOS, taken from nobody.
        began=$NOW
        event=$(timeout $left getevent -qlc 1 2>/dev/null)
        now
        case "$event" in
            *EV_KEY*|*EV_ABS*|*EV_SW*) DARK=0; break ;;
            '') [ $((NOW - began)) -ge $((left - 1)) ] || { NO_NAPS=1; say "naps: this phone's getevent does not work, so no naps"; break; } ;;
        esac
    done
    freeze 0
    now
    NAP_END=$NOW MOVED="" MOVED_AT=""
}

# ---- the program -----------------------------------------------------------------------------------------------------------

session() {
    if grep -q perf_mode.request "$STAGE/runtime/bin/xnuhost" 2>/dev/null; then
        say "this runtime has Performance itself: nothing to do in this session"
        while session_runs; do pause $((TICK * 10)); done
        return 0
    fi
    DARK=0 DARK_SINCE=0 SAID="" NOTE="" NAP_END=0 MOVED="" MOVED_AT="" NO_NAPS="" GUARD="" REPORT=1 ANSWERED=0
    say "iOS runs: mode $MODE, naps $NAP min"
    put_in_app
    find_clocks
    session_pid=$PID n_tick=0
    HELD=1
    while session_runs && [ "$PID" = "$session_pid" ]; do
        take_request
        screen
        limits
        nap
        # Every half minute too: the app takes an old report for nobody there.
        [ -z "$REPORT" ] && [ $((n_tick % 10)) -ne 0 ] || { report; REPORT=""; }
        n_tick=$((n_tick + 1))
        pause $TICK
    done
    leave
    say "iOS ended"
}

leave() {
    [ -n "$HELD" ] || return 0
    HELD=""
    [ -z "$GUARD" ] || kill "$GUARD" 2>/dev/null
    [ ! -e "$FREEZE" ] || freeze 0
    give_back
    rm -f "$K"/held.*
}

run() {
    # Not in the group of the app or cable that started it: it would end with that one.
    for g in "$T/sys/fs/cgroup" "$T/dev/cpuctl" "$T/dev/cpuset" "$T/dev/stune"; do echo $$ 2>/dev/null > "$g/cgroup.procs"; done
    echo $$ > "$K/keep.pid"
    trap 'leave; rm -f "$K/keep.pid"' EXIT
    trap 'exit 0' TERM INT
    trap '' HUP
    load
    while :; do
        ! session_runs || session
        pause ${KEEP_TEST_WAIT:-10}
    done
}

alive() {
    first_line "$K/keep.pid" && WHO=$LINE && is_number "$WHO" && grep -q keep.sh "/proc/$WHO/cmdline" 2>/dev/null
}

stop() {
    alive || return 0
    kill "$WHO"
    n=0
    while alive && [ $n -lt 40 ]; do sleep 1; n=$((n + 1)); done
    ! alive
}

start() {
    stop
    [ "$(wc -c 2>/dev/null < "$K/keep.log" || echo 0)" -lt 200000 ] || mv -f "$K/keep.log" "$K/keep.log.old"
    # shellcheck disable=SC2086
    setsid ${KEEP_TEST_SHELL:-/system/bin/sh} "$K/keep.sh" run </dev/null >/dev/null 2>&1 &
    sleep 1
    alive
}

status() {
    load
    if alive; then echo "OneiOS Keep runs."; else echo "OneiOS Keep does not run."; fi
    echo "Performance: $MODE. Naps with Screen Off: $NAP minutes (0: off)."
    if session_runs; then echo "iOS is running."; else echo "iOS is not running."; fi
    [ ! -f "$K/keep.log" ] || { echo "Last words:"; tail -n 6 "$K/keep.log"; }
}

here=${0%/*}
case "$1" in
    install)
        mkdir -p "$K" && chmod 0700 "$K" || exit 1
        for f in keep.sh $LIB; do
            [ "$here/$f" -ef "$K/$f" ] || { cp "$here/$f" "$K/$f.new" && mv -f "$K/$f.new" "$K/$f"; } || exit 1
        done
        chmod 0700 "$K/keep.sh"; chmod 0644 "$K/$LIB"
        start && echo "OneiOS Keep runs." || { echo "OneiOS Keep did not start."; exit 1; }
        ;;
    start) start && echo "OneiOS Keep runs." || { echo "OneiOS Keep did not start."; exit 1; } ;;
    stop) stop && echo "OneiOS Keep is stopped." ;;
    status) status ;;
    remove) stop; rm -rf "$K"; rm -f "$RUN/keep.json" "$RUN/keep.request"; echo "OneiOS Keep is removed." ;;
    run) run ;;
    library) add_library "$2" "$3" || { echo "$WHY" >&2; exit 1; } ;;
    *) echo "usage: keep.sh install|start|stop|status|remove" >&2; exit 2 ;;
esac
