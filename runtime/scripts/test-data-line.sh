#!/bin/sh
# The switch's record of One UI's mobile data line (control/base/data-line, docs/cellular.md) against a fake phone: no
# root, no phone. The staged tool answers, says nothing, fails or is missing; the switch goes on in every case.
set -eu

SELF=$(cd "$(dirname "$0")" && pwd)/$(basename "$0")
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
SWITCH="$ROOT/runtime/scripts/oneios_switch.sh"
TEST_SH=${ONEIOS_TEST_SH:-/bin/sh}

# The switch refuses ONEIOS_TEST_ROOT as root: run unprivileged, as test-cpu-cap.sh does.
if [ "$(id -u)" = 0 ]; then
    command -v unshare >/dev/null 2>&1 || { echo "data line test: unshare is required to run as an unprivileged user" >&2; exit 1; }
    exec unshare --user --map-user=65534 --map-group=65534 -- "$TEST_SH" "$SELF"
fi

FIXTURE=$(mktemp -d "${TMPDIR:-/tmp}/oneios-data-line.XXXXXX")
trap 'rm -rf "$FIXTURE"' EXIT
fail() { echo "data line test: FAIL: $*" >&2; printf '%s\n' "$OUTPUT" >&2; exit 1; }
STAGE="$FIXTURE/data/local/tmp/oneios"
RECORD="$STAGE/control/base/data-line"
mkdir -p "$FIXTURE/bin" "$STAGE/runtime/bin" "$STAGE/control/base"

save() { OUTPUT=$(ONEIOS_TEST_ROOT="$FIXTURE" "$TEST_SH" "$SWITCH" --data-line-save 2>&1); }
tool() { # <what it does>
    printf '#!/bin/sh\n[ "$*" = "phone sim data-line --local" ] || exit 9\n%s\n' "$1" > "$STAGE/runtime/bin/oneios-tool"
    chmod 700 "$STAGE/runtime/bin/oneios-tool"
}
nothing() { # <case>: no record, not even the last session's, and nothing said
    [ ! -e "$RECORD" ] || fail "$1 left a record"
    [ -z "$OUTPUT" ] || fail "$1 was reported"
    echo old > "$RECORD"
}

echo old > "$RECORD"
save || fail 'a runtime without the tool stopped the switch'
nothing 'a missing tool'
tool 'exit 0'
save || fail 'a phone without a data line stopped the switch'
nothing 'an empty answer'
tool 'echo slot=1; exit 1'
save || fail 'a failing tool stopped the switch'
nothing 'a failing tool'

tool 'printf "slot=2\ndata=on\napn=v-internet\n"; echo "WARNING: linker: something" >&2'
save || fail 'a data line stopped the switch'
[ "$(cat "$RECORD")" = "$(printf 'slot=2\ndata=on\napn=v-internet')" ] || fail 'the record is not what the tool said'
[ "$OUTPUT" = 'Mobile data of One UI: SIM 2, on, APN known' ] || fail 'wrong log line (it never has the APN)'
tool 'printf "slot=1\ndata=roaming-off\n"'
save || fail 'data off abroad stopped the switch'
[ "$OUTPUT" = 'Mobile data of One UI: SIM 1, roaming-off, APN not known' ] || fail 'wrong log line without an APN'

echo "data line test: passed"
