#!/bin/sh
# oneios_switch.sh's last_location_save against a fake dumpsys.
set -eu
SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd)
if [ "$(id -u)" = 0 ]; then
    exec unshare --user --map-user=65534 --map-group=65534 -- /bin/sh "$SCRIPT_DIR/$(basename "$0")"
fi
t=$(mktemp -d)
trap 'rm -rf "$t"' EXIT
mkdir -p "$t/bin" "$t/data/local/tmp/oneios/control/base"
printf '#!/bin/sh\ncat "%s/dump"\n' "$t" > "$t/bin/dumpsys"
printf '#!/bin/sh\ncat "%s/mode"\n' "$t" > "$t/bin/settings"
chmod +x "$t/bin/dumpsys" "$t/bin/settings"
place="$t/data/local/tmp/oneios/control/base/last-location"
check() { # <what must be in the file>
    said=$(PATH="$t/bin:$PATH" ONEIOS_TEST_ROOT="$t" /bin/sh "$SCRIPT_DIR/oneios_switch.sh" --last-location)
    got=$(cat "$place" 2>/dev/null || true)
    [ "$got" = "$1" ] || { echo "FAIL: expected '$1', got '$got' ($said)" >&2; exit 1; }
    case "$said" in *10.77*) echo "FAIL: it printed the place" >&2; exit 1 ;; esac
}
echo 3 > "$t/mode"
cat > "$t/dump" <<'X'
  gps provider:
    last location=Location[gps 10.700000,106.600000 hAcc=4.0 et=+1h0m0s5ms alt=9.0 vAcc=2.0]
    last coarse location=Location[gps 11.000000,107.000000 hAcc=2000.0 et=+9h0m0s0ms]
  fused provider:
    last location=Location[fused 10.776530,106.700981 hAcc=20.4 et=+1d2h3m4s5ms alt=9.0 {Bundle[x]}]
  passive provider:
    last location=null
X
check '10.776530 106.700981 20 93784005'
echo 0 > "$t/mode"
check ''
echo 3 > "$t/mode"
sed -i 's/\([0-9]\)[0-9]\{5\},/\1*****,/' "$t/dump"
check ''
: > "$t/dump"
check ''
echo "last known place: ok"
