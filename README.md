# OneiOS Keep

"Performance" and "Naps with Screen Off" inside the OneiOS app in iOS, for official OneiOS runtimes, as a module for
KernelSU, KernelSU Next, APatch or Magisk. It lives beside OneiOS, changes none of its files, and so survives every update of the
runtime and the app.

## What it does while iOS runs

- **Performance.** Cool, Balanced or Fast: the CPU at 55, 65 or 100 % of its top speed at most (45, 50 and 60 % with the screen
  off), the GPU at 70 % in Cool. A heat limit of OneiOS is always stronger, and everything goes back when iOS ends.
- **Naps with Screen Off.** After 2, 10 or 30 minutes with the screen off, iOS is paused for 25 of every 30 seconds until you
  touch the phone. Never while it charges, while sound plays or data moves. Alarms and messages can be up to 25 s late.
- **In iOS.** The OneiOS app gets a Performance button at the top right of its first page. For that, a copy of the app with one
  more library is laid over the original in the session's own file view; it is gone when iOS ends.

What needs changes in the runtime itself is not here: 60 frames a second in Cool and on a still screen, Low Power Mode as Cool,
the Wi-Fi chip's power saving, naps that know about location. A runtime with Performance of its own is left alone.

## Install

1. Root manager, Modules, install `OneiOS-Keep.zip`. No restart is needed.
2. Start iOS and open the OneiOS app: Performance is at the top right.

With root that has to be made again after each restart of the phone: make it, then press Action on the module if the button
is missing in iOS. Uninstalling the module gives everything back.

`/data/adb/oneios-keep/keep.log` says what it did.

## Tests

`./test.sh` runs the script in Android's shell (mksh) and in dash against a made-up phone in a folder. The workflow builds the
library as the official app is built, lays it into the official app 0.1.129 with the script's own function and uses the page in a
simulator. Nothing here ran on a phone yet.
