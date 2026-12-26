#!/system/bin/sh
# Run on the phone as root, with iOS stopped:  sh s25.sh VERB [ARCHIVE]
#   status | cellular-on [1|2] | cellular-off | jailbreak-on ARCHIVE | jailbreak-off | signin-check | ios-log
# It changes only native-cellular, cell-slot and ikernel-jailbreak in xnuhost.conf, /var/jb of iOS, and what OneiOS's own
# "repair iKernel" changes. A failed change puts xnuhost.conf back.
D=${ONEIOS_STAGE:-/data/local/tmp/oneios}
CONF=$D/config/xnuhost.conf
ROOT=$D/ikernel-root
TOOL=$D/runtime/bin/oneios-tool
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
        0.1.114-s25.[2-9]*|0.1.116-s25.[1-9]*|0.1.117-s25.[1-9]*|0.1.120-s25.[1-9]*) ;;
        *) die "the installed runtime is '$(version)'. Install oneios-runtime-0.1.120-s25.2 in the OneOS app first." ;;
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

change() {
    cat "$CONF" > "$CONF.s25-before" || die "no space for a copy of xnuhost.conf"
    trap restore EXIT
    set_conf "$1" "$2"
    say "$1=$2. Updating the iOS files (can take a few minutes)..."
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
            0.1.117-s25.1) die "0.1.117-s25.1 cannot choose a SIM. Install oneios-runtime-0.1.120-s25.2 in the OneOS app first." ;;
            0.1.117-*|0.1.120-*) set_conf cell-slot "$slot"; say "Mobile data will use SIM $slot." ;;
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

jailbreak_on() {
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
    say "data SIM and state: $(getprop gsm.sim.state 2>/dev/null) / $(getprop gsm.network.type 2>/dev/null)"
    [ -f "$ROOT/private/var/tmp/oneios-uicache.log" ] && { say "-- uicache"; tail -n 20 "$ROOT/private/var/tmp/oneios-uicache.log"; }
}

# What Apple Account sign-in needs, from the files alone. Reads no log and changes nothing.
signin_check() {
    [ "$(id -u)" = 0 ] || die "this needs root: KernelSU > Superuser > Shell > allow"
    bad=0
    fix() { say "FIX  $*"; bad=1; }
    kit=$D/sapd-kit
    img=$D/image/kernel.kc.gpuaddon
    menu="OneOS > FairPlay, Apple ID and SAPD > Fetch and place"
    case "$(version)" in
        0.1.120-s25.1) fix "runtime 0.1.120-s25.1 can hang at sign-in. Install 0.1.120-s25.2." ;;
        0.1.120-s25.*) say "ok   runtime $(version)" ;;
        *) fix "runtime $(version) is not one with iCloud sign-in. Install 0.1.120-s25.2." ;;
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
        fix "the sign-in kit is missing. $menu."
    elif [ "$signer" = 0 ]; then
        fix "the sign-in kit ($where) is too old for iCloud. $menu."
    else
        say "ok   sign-in kit ($where) with the iCloud signer"
    fi
    off=$(grep -oE '(oneios-(anisette|appleid-compat|sapd-inject|service-addon)|sheng-gpu-addon)=0' "$CONF" 2>/dev/null | tr '\n' ' ')
    [ -z "$off" ] || fix "turned off in xnuhost.conf: $off"
    if [ -f "$JB/usr/lib/TweakInject/AuthCompat.dylib" ] || [ -f "$JB/usr/libexec/idroid-anisetted" ]; then
        fix "iauth (iDroid Apple Auth) is still installed. Remove it in Sileo, then restart iOS."
        tweaks=$(value ikernel-tweaks)
        [ -n "$tweaks" ] || { [ -e "$JB/.oneios_tweaks_enabled" ] && tweaks=1; }
        case "$tweaks" in
            1|true|yes) say "     Tweaks are on, so it also loads into Settings now." ;;
            *) say "     Tweaks are off, so it does not load now." ;;
        esac
    else
        say "ok   iauth is not installed"
    fi
    [ "$bad" = 0 ] && say "DONE. Nothing to fix." || say "DONE. See the FIX lines."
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
    cellular-on) ready; cellular_on "${2:-}"; say "DONE. Start iOS, wait a minute, then turn Wi-Fi off in iOS and open a page." ;;
    cellular-off) ready; change native-cellular 0; say "DONE. Mobile data in iOS is off again." ;;
    jailbreak-on) ready; jailbreak_on "${2:-}" ;;
    jailbreak-off) ready; change ikernel-jailbreak 0; say "DONE. Sileo and its packages stay on the phone but no longer load." ;;
    *) die "say what to do: status, cellular-on, cellular-off, jailbreak-on ARCHIVE, jailbreak-off, signin-check, ios-log" ;;
esac
