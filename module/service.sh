#!/system/bin/sh
# SPDX-License-Identifier: MIT
# Once per start of the phone, where the root manager runs it.
/system/bin/sh "${0%/*}/keep.sh" install
