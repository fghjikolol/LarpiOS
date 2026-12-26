#!/system/bin/sh
# Run on the phone as root, with iOS stopped:  sh s25.sh VERB [ARCHIVE]
#   status | cellular-on [1|2] | cellular-off | jailbreak-on ARCHIVE | jailbreak-off | signin-check |
#   signin-kit | iauth-on PACKAGE [ARCHIVE] | iauth-off | signin-report | heat | ios-log
# It changes only native-cellular, cell-slot, ikernel-jailbreak and ikernel-tweaks in xnuhost.conf, /var/jb of iOS, and what OneiOS's own
# "repair iKernel" changes. A failed change puts xnuhost.conf back.
D=${ONEIOS_STAGE:-/data/local/tmp/oneios}
CONF=$D/config/xnuhost.conf
ROOT=$D/ikernel-root
TOOL=$D/runtime/bin/oneios-tool
IAUTH=dev.idroid.ext.appleauth
JB=$ROOT/private/var/jb
OK=0
# Folders made here must be readable for iOS apps, whatever the root shell uses.
umask 022

say() { echo "$*"; }
die() { echo "STOPPED: $*"; exit 1; }

version() { sed -n 's/^ *"version": *"\([^"]*\)".*/\1/p' "$D/runtime/runtime.json" 2>/dev/null | head -n 1; }

running() {
    p=$(cat "$D/session/xnuhost.pid" 2>/dev/null) || return 1
    [ -n "$p" ] && [ -r "/proc/$p/cmdline" ] && tr '\0' '\n' < "/proc/$p/cmdline" | grep -q 'xnuhost$'
}

ready() {
    [ "$(id -u)" = 0 ] || die "this needs root: KernelSU > Superuser > Shell > allow"
    [ -f "$CONF" ] && [ -d "$ROOT/private/var" ] || die "no prepared iKernel iOS on this phone"
    running && die "iOS is running. Return to One UI first."
    case "$(version)" in
        0.1.114-s25.[2-9]*|0.1.116-s25.[1-9]*|0.1.117-s25.[1-9]*|0.1.120-s25.[1-9]*|0.1.120.1-s25.[1-9]*) ;;
        *) die "the installed runtime is '$(version)'. Install oneios-runtime-0.1.120.1-s25.7 in the OneOS app first." ;;
    esac
}

value() { sed -n "s/^ *$1=//p" "$CONF" | tail -n 1; }

# set_conf KEY VALUE: every other line stays, with the file's owner and mode.
set_conf() {
    grep -v "^ *$1=" "$CONF" > "$CONF.s25-new"
    [ -s "$CONF.s25-new" ] || die "could not read $CONF"
    # A file without a final newline would join the last line with ours.
    [ -z "$(tail -c 1 "$CONF.s25-new")" ] || echo >> "$CONF.s25-new"
    echo "$1=$2" >> "$CONF.s25-new"
    cat "$CONF.s25-new" > "$CONF" && rm -f "$CONF.s25-new" || die "could not write $CONF"
}

restore() {
    [ "$OK" = 1 ] || { cat "$CONF.s25-before" > "$CONF"; say "xnuhost.conf is back as it was."; }
    rm -f "$CONF.s25-before" "$CONF.s25-new"
}

change() { # KEY VALUE [KEY VALUE]...
    cat "$CONF" > "$CONF.s25-before" || die "no space for a copy of xnuhost.conf"
    trap restore EXIT
    while [ $# -ge 2 ]; do set_conf "$1" "$2"; say "$1=$2"; shift 2; done
    say "Updating the iOS files (can take a few minutes)..."
    "$TOOL" phone ikernel prepare-v54 --local "$D" --repair < /dev/null || die "the iOS files could not be updated"
    last=$("$TOOL" phone ikernel prepare-v54 --local "$D" --check < /dev/null 2>&1 | tail -n 1)
    [ "$last" = "iKernel root ready" ] || die "the check says: $last"
    OK=1
}

# The SIM slot, 1 or 2, that One UI uses for mobile data. iOS cannot choose between two SIMs itself.
data_slot() {
    id=$(settings get global multi_sim_data_call 2>/dev/null)
    case "$id" in ''|*[!0-9]*) return 1 ;; esac
    n=$(dumpsys isub 2>/dev/null |
        sed -n "s/.*SubscriptionInfoInternal: id=$id .*simSlotIndex=\([0-9]\).*/\1/p" | head -n 1)
    case "$n" in 0|1) echo $((n + 1)) ;; *) return 1 ;; esac
}

cellular_on() {
    slot=$1
    case "$slot" in
        1|2) ;;
        '') slot=$(data_slot) || slot= ;;
        *) die "the SIM slot is 1 or 2" ;;
    esac
    if [ -n "$slot" ]; then
        case "$(version)" in
            0.1.117-s25.1) die "0.1.117-s25.1 cannot choose a SIM. Install oneios-runtime-0.1.120.1-s25.7 in the OneOS app first." ;;
            0.1.117-*|0.1.120-*|0.1.120.1-*) set_conf cell-slot "$slot"; say "Mobile data will use SIM $slot." ;;
        esac
    else
        say "Could not tell which SIM has mobile data. With two SIMs, run: sh s25.sh cellular-on 1   (or 2)"
    fi
    change native-cellular 1
}

busybox_path() {
    for b in /data/adb/ksu/bin/busybox /data/adb/magisk/busybox /data/adb/ap/bin/busybox; do
        [ -x "$b" ] && { echo "$b"; return; }
    done
}

# Puts /var/jb in place. Leaves xnuhost.conf with a value for ikernel-jailbreak.
jailbreak_files() {
    [ -f "$1" ] || die "no archive at $1"
    b=$(busybox_path)
    new=$ROOT/private/var/.jb-bootstrap-new
    [ ! -L "$JB" ] || die "/var/jb is a link. Not touching it."
    [ ! -e "$JB" ] || [ -f "$JB/.oneios_jb_enabled" ] || die "/var/jb exists and is not from OneiOS"
    say "Unpacking..."
    rm -rf "$new"
    mkdir "$new" || die "cannot write to the iOS files"
    $b tar -xpzf "$1" -C "$new" || { rm -rf "$new"; die "the archive is damaged or the phone is full"; }
    for f in usr/bin/dpkg usr/bin/apt-get usr/bin/ldid usr/bin/uicache usr/bin/oneios-ipa \
        Applications/Sileo.app/Sileo Applications/OneInstaller.app/TrollStoreLite; do
        [ -x "$new/$f" ] || { rm -rf "$new"; die "the archive has no $f"; }
    done
    chown -R 0:0 "$new"
    if [ -x "$JB/usr/bin/dpkg" ]; then
        # Installed packages and their database stay. Only our own files are replaced.
        for a in Sileo OneInstaller; do
            rm -rf "$JB/Applications/$a.app"
            $b cp -a "$new/Applications/$a.app" "$JB/Applications/$a.app" || die "could not copy $a"
        done
        for t in oneios-ipa uicache; do $b cp -a "$new/usr/bin/$t" "$JB/usr/bin/$t" || die "could not copy $t"; done
        rm -rf "$new"
    else
        rm -rf "$JB"
        mv "$new" "$JB" || die "could not put /var/jb in place"
    fi
    rm -rf "$JB/Applications/TrollStoreLite.app"
    echo 1 > "$JB/.oneios_jb_enabled"
    # If the next step fails, the copy that is put back must say 0: the marker alone would turn it on.
    [ -n "$(value ikernel-jailbreak)" ] || set_conf ikernel-jailbreak 0
}

jailbreak_on() {
    jailbreak_files "$1"
    change ikernel-jailbreak 1
    say "DONE. Start iOS. Sileo and OneInstaller appear a little after the first lock screen."
}

status() {
    say "runtime: $(version)"
    running && say "iOS: running" || say "iOS: stopped"
    say "native-cellular: $(value native-cellular)"
    say "cell-slot (SIM for mobile data): $(value cell-slot)"
    say "ikernel-jailbreak: $(value ikernel-jailbreak)"
    say "/var/jb: $([ -x "$JB/usr/bin/dpkg" ] && echo complete || echo "not installed")"
    say "modem version for iOS: $(sed -n 's/^baseband_version=//p' "$ROOT/System/Library/Caches/idroid/identity" 2>/dev/null)"
    say "modem version now: $(getprop gsm.version.baseband 2>/dev/null)"
    say "place that iOS starts from: $([ -s "$D/control/base/last-location" ] && echo "saved at the last switch" || echo none)"
    say "data SIM and state: $(getprop gsm.sim.state 2>/dev/null) / $(getprop gsm.network.type 2>/dev/null)"
    [ -f "$ROOT/private/var/tmp/oneios-uicache.log" ] && { say "-- uicache"; tail -n 20 "$ROOT/private/var/tmp/oneios-uicache.log"; }
}

# Runtimes before 0.1.120.1-s25.6 have no loader for tweaks and never start a package's services.
loads_tweaks() {
    case "$(version)" in
        0.1.120.1-s25.[6-9]*|0.1.120.1-s25.[1-9][0-9]*) ;;
        *) return 1 ;;
    esac
}

iauth_version() {
    for db in Library/dpkg var/lib/dpkg; do
        [ -f "$JB/$db/status" ] || continue
        awk -v p="Package: $IAUTH" 'BEGIN { RS = ""; FS = "\n" } index($0 "\n", p "\n") {
            for (i = 1; i <= NF; i++) if (sub(/^Version: /, "", $i)) print $i }' "$JB/$db/status"
        return
    done
}

# Installs iauth (github.com/tiann/iauth) into the stopped iOS, with the jailbreak that it needs, and turns both on.
iauth_on() {
    loads_tweaks || die "runtime $(version) cannot load iauth. Install oneios-runtime-0.1.120.1-s25.7 in the OneOS app first."
    [ -f "$1" ] || die "no iauth package at $1"
    if [ ! -x "$JB/usr/bin/dpkg" ] || [ ! -f "$JB/.oneios_jb_enabled" ]; then
        # From 0.1.120.1-s25.8 the runtime brings Sileo itself.
        sileo="$D/runtime/jailbreak/jb.tar.gz"
        [ -f "$sileo" ] || sileo="${2:-}"
        [ -f "$sileo" ] || die "the jailbreak is not installed. Run s25-jailbreak-on.bat first."
        jailbreak_files "$sileo"
    fi
    "$TOOL" phone ikernel jailbreak-local --local "$D" --package "$1" < /dev/null || die "iauth could not be installed. Nothing else was changed."
    # Safe Mode is left by a crash of the Home Screen. A new installation starts without it.
    rm -f "$JB/.oneios_safe_mode" "$ROOT/private/var/mobile/.eksafemode" "$JB/var/mobile/.eksafemode" "$JB/usr/lib/ellekit/.safemode"
    change ikernel-jailbreak 1 ikernel-tweaks 1
    say "DONE. Start iOS, connect to Wi-Fi and wait 3 minutes: iauth downloads about 55 MB once. Then sign in."
}

# Whether iauth and OneiOS's sign-in services run, asked directly: an app of iOS and Android share 127.0.0.1. Names of
# the answer's fields only, never the codes in them.
signin_report() {
    [ "$(id -u)" = 0 ] || die "this needs root: KernelSU > Superuser > Shell > allow"
    running || die "iOS is not running. Start iOS, wait 3 minutes, try to sign in once, then run this."
    say "runtime: $(version)"
    say "ikernel-jailbreak: $(value ikernel-jailbreak), ikernel-tweaks: $(value ikernel-tweaks), iauth: $(iauth_version)"
    [ ! -e "$JB/.oneios_safe_mode" ] || say "FIX  Safe Mode is on: the Home Screen crashed with tweaks, so none load."
    say "-- services that this start of iOS may give tweaks"
    list=$(ls "$D"/*/native-sapd/payload/tweak-daemons "$D"/*/*/native-sapd/payload/tweak-daemons 2>/dev/null | head -n 1)
    [ -n "$list" ] && say "$(tr '\n' ',' < "$list")" || say "(no list: no tweak names one, or tweaks are off)"
    say "-- what iOS said about tweaks at this start"
    grep -a 'jailbreak: ' "$D/session/xnuhost.log" 2>/dev/null | sed 's/.*jailbreak: //' | sort | uniq -c | tail -n 40
    say "-- programs that have iauth loaded now"
    for p in /proc/[0-9]*; do
        grep -q 'TweakInject/AuthCompat' "$p/maps" 2>/dev/null && echo "  $(tr '\0' ' ' < "$p/cmdline" | cut -c1-90)"
    done
    get() { # NAME URL
        if command -v curl > /dev/null; then
            body=$(curl -s -m 40 -w '\n%{http_code}' "http://127.0.0.1:$2" 2>/dev/null)
            code=${body##*
}
        else
            body=$("$(busybox_path)" wget -q -T 40 -O - "http://127.0.0.1:$2" 2>/dev/null) && code=200 || code=000
        fi
        case "$code" in 000) say "$1: no answer" ;; *) say "$1: HTTP $code" ;; esac
    }
    fields() { # those of true, false and numbers with their value, texts with their length
        echo "$body" | tr -d '\n\\' | grep -oE '"[A-Za-z0-9_-]+" *: *("[^"]*"|[a-z0-9.]+)' |
            awk '{ k = $0; sub(/ *:.*/, "", k); v = substr($0, length(k) + 1); sub(/^ *: */, "", v)
                if (k ~ /error|status|version|reason/) print "    " k ": " v
                else if (v ~ /^"/) print "    " k ": text, " length(v) - 2 " characters"
                else print "    " k ": " v }' | hide
    }
    say "-- the device identity service (6969)"
    get health 6969/health; fields
    get "a sign-in's device identity" 6969/v1/anisette; fields
    say "-- the iCloud signature service of iauth (19836)"
    get health 19836/health; fields
    for f in anisetted nacd auth-compat anisetted-stderr nacd-stderr; do
        [ -s "$JB/tmp/$f.log" ] || continue
        say "-- iauth's $f.log, the last lines"
        tail -n 60 "$JB/tmp/$f.log" | hide
    done
    say "DONE."
}

# Mail addresses and long codes stay out of a report.
hide() { sed -E 's/[A-Za-z0-9._%+-]+(@|%40)[A-Za-z0-9.-]+/<mail>/g; s/[A-Za-z0-9+\/=_-]{24,}/<code>/g'; }

# What Apple Account sign-in needs, from the files alone. Reads no log and changes nothing.
signin_check() {
    [ "$(id -u)" = 0 ] || die "this needs root: KernelSU > Superuser > Shell > allow"
    bad=0
    fix() { say "FIX  $*"; bad=1; }
    kit=$D/sapd-kit
    img=$D/image/kernel.kc.gpuaddon
    case "$(version)" in
        0.1.120.1-s25.[1-6]) fix "runtime $(version): iOS takes the phone for offline and refuses the sign-in. Install 0.1.120.1-s25.7." ;;
        0.1.120.1-s25.*) say "ok   runtime $(version)" ;;
        *-s25.*) fix "runtime $(version): OneOS replaces it by the official one. Install 0.1.120.1-s25.7." ;;
        *) fix "runtime $(version) is the official one, without the iCloud sign-in. Install 0.1.120.1-s25.7." ;;
    esac
    where=; signer=0
    # An image add-on that has the sign-in service is used before the kit.
    if [ -f "$img" ] && grep -a -q 'oneios/sapd/sapd-ios' "$img" && grep -a -q 'oneios-anisetted' "$img"; then
        where=image
        grep -a -q 'AOSKit_x86_64' "$img" && signer=1
    elif [ -f "$kit/sapd-ios" ]; then
        where=kit
        [ -s "$kit/sapd-home/fp-engines/AOSKit_x86_64" ] && signer=1
    fi
    if [ -z "$where" ]; then
        fix "the sign-in kit is missing. Stop iOS and run s25-signin-kit.bat."
    elif [ "$signer" = 0 ]; then
        fix "the sign-in kit ($where) is too old for iCloud. Stop iOS and run s25-signin-kit.bat."
    else
        say "ok   sign-in kit ($where) with the iCloud signer"
    fi
    off=$(grep -oE '(oneios-(anisette|appleid-compat|sapd-inject|service-addon)|sheng-gpu-addon)=0' "$CONF" 2>/dev/null | tr '\n' ' ')
    [ -z "$off" ] || fix "turned off in xnuhost.conf: $off"
    if [ -f "$JB/usr/lib/TweakInject/AuthCompat.dylib" ] || [ -f "$JB/usr/libexec/idroid-anisetted" ]; then
        if ! loads_tweaks; then
            fix "iauth is installed, but runtime $(version) cannot load it. Install 0.1.120.1-s25.7, or run s25-iauth-off.bat."
        elif [ "$(value ikernel-jailbreak)" = 1 ] && [ "$(value ikernel-tweaks)" = 1 ]; then
            say "ok   iauth $(iauth_version) is installed and does the sign-in"
        else
            fix "iauth is installed but turned off. Stop iOS and run s25-iauth-on.bat (or s25-iauth-off.bat)."
        fi
    else
        say "ok   iauth is not installed; OneiOS's own sign-in is used"
    fi
    [ "$bad" = 0 ] && say "DONE. Nothing to fix." || say "DONE. See the FIX lines."
}

# Downloads OneiOS's sign-in kit with the runtime's own tool, as OneOS does, and puts it in place of the old one. The
# old kit stays until every file of the new one is checked. The download is from OneiOS's release and from Apple.
KIT_RELEASE=sapd-kit-0.1.120
signin_kit() {
    [ "$(id -u)" = 0 ] || die "this needs root: KernelSU > Superuser > Shell > allow"
    [ -d "$D/runtime" ] && [ -x "$TOOL" ] || die "no OneiOS runtime on this phone. Install it in OneOS first."
    running && die "iOS is running. Return to One UI first."
    [ ! -L "$D/sapd-kit" ] || die "sapd-kit is a link. Not touching it."
    x=$D/s25-kit-work
    rm -rf "$x"
    mkdir "$x" && chmod 0700 "$x" && mkdir "$x/tmp" || die "cannot write to $D"
    trap 'rm -rf "$x"' EXIT
    say "Downloading the sign-in kit (about 60 MB). This can take a few minutes..."
    TMPDIR=$x/tmp "$TOOL" sapd kit-fetch --release "$KIT_RELEASE" --out "$x/new" < /dev/null > "$x/out" 2> "$x/err"
    code=$?
    why=$(sed -n 's/^@@KIT error: //p' "$x/out" | tail -n 1)
    [ -n "$why" ] || why=$(grep -v '^ *$' "$x/err" | tail -n 1)
    [ "$code" = 0 ] && grep -q '^@@KIT placed: ' "$x/out" || die "the download failed: ${why:-no reason given (exit $code)}. The old kit is unchanged."
    say "Checking..."
    files=0
    while read -r path sum _; do
        [ "$(sha256sum "$x/new/$path" 2>/dev/null | cut -d' ' -f1)" = "$sum" ] || die "$path did not arrive whole. The old kit is unchanged."
        files=$((files + 1))
    done <<EOF
$(sed -n 's/^@@KIT file: //p' "$x/out")
EOF
    for f in sapd-ios oneios-anisetted lib/libhakios-mescal.dylib sapd-home/fp-engines/AOSKit_x86_64; do
        [ -s "$x/new/$f" ] || die "the new kit has no $f. The old kit is unchanged."
    done
    chown -R 0:0 "$x/new" && chmod 0700 "$x/new" || die "cannot set the owner of the new kit. The old kit is unchanged."
    [ ! -e "$D/sapd-kit" ] || mv "$D/sapd-kit" "$x/old" || die "the old kit cannot be moved. It is unchanged."
    if ! mv "$x/new" "$D/sapd-kit"; then
        [ ! -e "$x/old" ] || mv "$x/old" "$D/sapd-kit"
        die "the new kit cannot be put in place. The old kit is back."
    fi
    sync
    say "DONE. The new sign-in kit is in place ($files files)."
}

# Takes iauth (dev.idroid.ext.appleauth) out of the stopped iOS without Sileo or dpkg. Its files are moved to
# $D/iauth-removed, not deleted. Other packages, the iOS data and the signed-in accounts stay as they are.
iauth_off() {
    [ "$(id -u)" = 0 ] || die "this needs root: KernelSU > Superuser > Shell > allow"
    [ -d "$ROOT/private/var" ] || die "no prepared iKernel iOS on this phone"
    running && die "iOS is running. Return to One UI first."
    [ ! -L "$JB" ] || die "/var/jb is a link. Not touching it."
    [ -d "$JB" ] || { say "DONE. iauth is not installed: this iOS has no /var/jb at all."; return; }
    keep=$D/iauth-removed
    n=2
    while [ -e "$keep" ]; do keep=$D/iauth-removed-$n; n=$((n + 1)); done
    count=0
    out() { # <path under /var/jb>
        [ -e "$JB/$1" ] || [ -L "$JB/$1" ] || return 0
        mkdir -p "$keep/${1%/*}" && mv "$JB/$1" "$keep/$1" || die "could not move /var/jb/$1. The rest is in $keep"
        say "  removed /var/jb/$1"
        count=$((count + 1))
    }
    for f in usr/lib/TweakInject/AuthCompat.dylib usr/lib/TweakInject/AuthCompat.plist \
        usr/libexec/idroid-anisetted usr/libexec/idroid-nacd usr/libexec/idroid-auth-selftest \
        Library/LaunchDaemons/dev.idroid.ext.anisetted.plist Library/LaunchDaemons/dev.idroid.ext.nacd.plist \
        var/db/idroid-auth tmp/.run-auth-selftest; do
        out "$f"
    done
    # The loader has the same name as ElleKit's. Only iauth's own names this service.
    if [ -f "$JB/usr/lib/TweakInject.dylib" ] && grep -a -q 'com\.apple\.fpsd' "$JB/usr/lib/TweakInject.dylib"; then
        out usr/lib/TweakInject.dylib
    fi
    for db in Library/dpkg var/lib/dpkg; do
        [ ! -L "$JB/$db" ] || continue
        for f in "$JB/$db/info/$IAUTH".*; do
            [ ! -e "$f" ] || out "$db/info/${f##*/}"
        done
        st=$JB/$db/status
        if [ -f "$st" ] && [ ! -L "$st" ] && grep -q "^Package: $IAUTH\$" "$st"; then
            mkdir -p "$keep/$db" && cat "$st" > "$keep/$db/status" || die "could not copy the package list"
            awk -v p="Package: $IAUTH" 'BEGIN { RS = ""; ORS = "\n\n" } { n = split($0, l, "\n"); mine = 0
                for (i = 1; i <= n; i++) if (l[i] == p) mine = 1
                if (!mine) print }' "$keep/$db/status" > "$keep/$db/status.new" || die "could not edit the package list"
            [ "$(grep -c '^Package: ' "$keep/$db/status.new")" = "$(($(grep -c '^Package: ' "$keep/$db/status") - 1))" ] ||
                die "the package list did not come out right. It is unchanged."
            cat "$keep/$db/status.new" > "$st" || { cat "$keep/$db/status" > "$st"; die "could not write the package list"; }
            say "  removed it from the package list"
            count=$((count + 1))
        fi
    done
    # A /var/jb that held nothing else goes too, or a later jailbreak-on would refuse it.
    if [ "$count" != 0 ] && [ ! -e "$JB/.oneios_jb_enabled" ] && [ ! -e "$JB/usr/bin/dpkg" ]; then
        for d in usr/lib/TweakInject usr/lib usr/libexec usr Library/LaunchDaemons Library var/db var tmp .; do
            rmdir "$JB/$d" 2>/dev/null
        done
        rmdir "$JB" 2>/dev/null
    fi
    if [ "$count" = 0 ]; then
        say "DONE. iauth is not installed. Nothing was changed."
    else
        sync
        say "DONE. iauth is gone. Its files are in $keep; you can delete that folder later."
    fi
}

# How warm the phone is and what holds its speed down, now. Reads only; best while iOS runs.
heat() {
    node() { cat "$1" 2>/dev/null; }
    deg() { t=$(node "$1"); case "$t" in ''|*[!0-9]*) echo "?" ;; *) echo "$((t / 10)).$((t % 10)) C" ;; esac; }
    mhz() { case "$1" in ''|*[!0-9]*) echo "?" ;; *) echo "$(($1 / $2)) MHz" ;; esac; }
    bat=/sys/class/power_supply/battery gpu=/sys/class/kgsl/kgsl-3d0
    say "runtime: $(version)"
    running && say "iOS: running" || say "iOS: stopped (start it and run this again for useful numbers)"
    say "case $(deg $bat/lrp), battery $(deg $bat/temp)"
    say "heat step: $(node "$D/control/cpu-cap.level") (0 none; 1, 2, 3 from 42, 44, 46 C)"
    set25=$(value s25-case-cpu-cap)
    say "setting s25-case-cpu-cap: ${set25:-not set (on)}"
    say "screen rate chosen (display-hz): $(value display-hz)"
    for p in /sys/devices/system/cpu/cpufreq/policy*; do
        say "CPU ${p##*/}: now $(mhz "$(node "$p/scaling_cur_freq")" 1000), limit $(mhz "$(node "$p/scaling_max_freq")" 1000) of $(mhz "$(node "$p/cpuinfo_max_freq")" 1000)"
    done
    say "One UI's limits when iOS started: $(awk '/scaling_max_freq/ { printf "%d MHz ", $2 / 1000 }' "$D/control/base/clocks" 2>/dev/null)"
    say "GPU: now $(mhz "$(node $gpu/gpuclk)" 1000000), limit $(mhz "$(node $gpu/max_gpuclk)" 1000000), busy $(node $gpu/gpu_busy_percentage)"
    held=$(node $gpu/thermal_pwrlevel)
    say "GPU step Android holds it at: ${held:-?} (0 none; 14 is the slowest, 160 MHz)"
}

# iOS's own log of the last session, only the parts about AirDrop and the always-on display.
ios_log() {
    cache=$ROOT/private/preboot/Cryptexes/OS/System/Library/Caches/com.apple.dyld/dyld_shared_cache_arm64e
    show() { "$TOOL" ioslog show "$ROOT/private/var" --boot last ${dsc:+--dyld-cache "$dsc"} "$@" 2>&1; }
    dsc=; [ -f "$cache" ] && dsc=$cache
    say "== sharingd and wifip2pd"
    show --proc sharingd --proc wifip2pd | tail -n 12000
    say "== others about AirDrop"
    show --proc bluetoothd --proc mDNSResponder --proc SpringBoard --proc wifid --grep '(?i)airdrop|awdl' | tail -n 6000
    say "== always-on display"
    show --proc SpringBoard --proc backboardd --grep '(?i)alwayson|always.on|flipbook|\baot\b' | tail -n 3000
}

case "${1:-}" in
    status) status ;;
    ios-log) ios_log ;;
    signin-check) signin_check ;;
    iauth-on) ready; iauth_on "${2:-}" "${3:-}" ;;
    iauth-off) iauth_off ;;
    signin-report) signin_report ;;
    signin-kit) signin_kit ;;
    heat) heat ;;
    cellular-on) ready; cellular_on "${2:-}"; say "DONE. Start iOS, wait a minute, then turn Wi-Fi off in iOS and open a page." ;;
    cellular-off) ready; change native-cellular 0; say "DONE. Mobile data in iOS is off again." ;;
    jailbreak-on) ready; jailbreak_on "${2:-}" ;;
    jailbreak-off) ready; change ikernel-jailbreak 0; say "DONE. Sileo and its packages stay on the phone but no longer load." ;;
    *) die "say what to do: status, cellular-on, cellular-off, jailbreak-on ARCHIVE, jailbreak-off, signin-check, signin-kit, iauth-on PACKAGE, iauth-off, signin-report, heat, ios-log" ;;
esac
