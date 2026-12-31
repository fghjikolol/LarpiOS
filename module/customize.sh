# SPDX-License-Identifier: MIT
# Run by the root manager when the module is installed. It works at once, without a restart.
ui_print "- OneiOS Keep: Performance and Naps with Screen Off"
[ "$ARCH" = arm64 ] || abort "! This phone is not arm64"
[ -d /data/local/tmp/oneios ] || ui_print "- OneiOS is not on this phone yet; it can come later"
touch "$MODPATH/skip_mount"
/system/bin/sh "$MODPATH/keep.sh" install 2>&1 | while read -r line; do ui_print "- $line"; done
ui_print "- Start iOS, open the OneiOS app: Performance is at the top right"
ui_print "- After a restart of the phone: root it again as always, then"
ui_print "  press Action on this module if the button is missing"
