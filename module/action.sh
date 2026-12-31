#!/system/bin/sh
# SPDX-License-Identifier: MIT
# The module's Action button: starts it if it does not run, then says how it is.
here=${0%/*}
/system/bin/sh "$here/keep.sh" status | grep -q "Keep runs" || /system/bin/sh "$here/keep.sh" install
/system/bin/sh "$here/keep.sh" status
