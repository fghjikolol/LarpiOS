# A PC on the USB cable

`usb-link` says what a PC on the cable finds while iOS runs. The app has it as the switch "USB cable to a PC", group Session.

| `usb-link` | What a PC finds | adb over USB |
|---|---|---|
| `android`, the default | Android's gadget, as at the switch | works, and the [session's watcher](../oneos/interface.md#6a-usb-and-adb-during-a-session) keeps it |
| `iphone`, the default of the base Galaxy S25 only | an iPhone, as soon as iOS can answer it | waits until the return to Android |

iKernel in Android takeover only.

**Tested with Linux's USB stack on a virtual cable and the real usbmuxd. No phone has run it, and no Windows PC has seen it.**
The Trust prompt, pairing, iTunes, 3uTools and an app's installation are untried.

## What happens

1. At the start of a session xnuhost makes a USB gadget of its own, `/config/usb_gadget/oneios`, beside Android's `g1`, which it
   never changes. Android keeps the controller and adb works.
2. ikernel sees launchd listen on lockdownd's port, 62078, and tells xnuhost the device's ID first. xnuhost takes the controller
   from `g1` and gives it to its gadget: a PC sees Android go and an iPhone come.
3. The PC chooses the third configuration, and its iPhone software opens the mux. iOS hears that a PC is there.
4. Each connection that the PC opens goes to iOS's own port over the loopback interface. lockdownd and the services behind it
   do the rest: Trust, pairing, TLS, files. Nothing of that is changed or read on the way.
5. When the cable comes out, every connection ends and iOS hears that the PC is gone. The next plug-in starts anew.
6. At the end of the session the controller goes back to `g1`, if `g1` had it. After a crash the return script does it
   (`usb_mux_restore`), and so does the next start of iOS within the session.

The gadget's folder stays, without a controller, until the phone restarts: on android15-6.6 the removal of any gadget takes the
parent device of Android's USB accessory functions along.

## The device

What Apple's driver for Windows and usbmuxd look for decides the layout (`runtime/xnuhost/src/ikernel_host/usb_mux/gadget.rs`):

- 05ac:12a8, "Apple Inc.", "iPhone", and the device's ID without its dash as the serial number (24 digits).
- Three configurations. `appleusb.inf` takes the third one (`OriginalConfigurationValue` 2, which
  [counts from 0](https://learn.microsoft.com/en-us/windows-hardware/drivers/usbcon/selecting-the-configuration-for-a-multiple-interface--composite--usb-d))
  and looks for the mux on its interface 1 (`MI_01`).

| Configuration | Interface 0 | Interface 1 |
|---|---|---|
| 1, "PTP" | camera, `06/01/01`, no endpoint | |
| 2, "iPod USB Interface" | camera, `06/01/01`, no endpoint | |
| 3, "PTP + Apple Mobile Device" | camera, `06/01/01`, no endpoint | usbmux, `ff/fe/02`, a bulk endpoint each way |

- An interface 0 that is no camera makes the phone one in restore mode to that driver, and one FunctionFS function shared by
  the configurations ends with code 10 (both found by [iDroid #3189](https://github.com/tiann/iDroid/pull/3189)). So each has a
  function of its own. The camera has no photos: nothing answers PTP.
- Requests to the device, which come before a configuration is chosen as well: `c0/45` (which mode?) is answered with
  `3 3 3 0`, `40/40` (more current for charging) with yes, everything else with a stall, at once.

## The mux

[Version 2 of Apple's USB mux](https://github.com/libimobiledevice/usbmuxd/blob/master/src/device.c): frames with a TCP header.

- A frame may come in pieces. Transfers go through Linux AIO on the endpoints, as adbd's do, up to four of 16 KiB each way, so
  neither a PC that reads nothing nor an idle one holds up anything.
- The PC may send 128 KiB on a connection before iOS has read it, and hears how much iOS has taken. So a large upload waits for
  a slow service and is not cut.
- Up to 64 connections. iOS has 30 s to accept one, since launchd starts lockdownd for the first.
- The PC reaches lockdownd and the ports that lockdownd opens for the services that it was asked for. An iPhone lets a PC reach
  every port. Here some of the project's own helpers listen on the loopback interface too, and take anyone there for a program
  of iOS. Android's ports are out of reach as well.

## What iOS is told

In `/data/session/usb-mux`, which iOS cannot see, the two programs leave each other notes:

| File | By | Meaning |
|---|---|---|
| `ready` | xnuhost | a session with `usb-link=iphone`: the device tree has the USB function and its driver |
| `udid` | ikernel | the chip's ID and the unique one, as in MobileGestalt's `UniqueDeviceID` |
| `listen-4-PORT`, `listen-6-PORT` | ikernel | launchd or lockdownd listens there: process, descriptor and socket, which are checked before each use |
| `port`, `was-bound` | xnuhost | the controller is ours, and `g1` had it |
| `active` | xnuhost | a PC uses the third configuration |
| `peer-4-PORT`, `peer-6-PORT` | xnuhost | this local port is the PC's end of a connection |

- **`TCP_PEER_PID`.** lockdownd asks which process is at the other end of a connection, and takes the kernel only (process 0),
  from which an iPhone's USB driver connects. ikernel says 0 for the ports noted in `peer-*`, and has no answer for any other, as
  before: no app gets at lockdownd this way.
- **`IsActive`** of the function `AppleUSBMux` (`IOUSBDeviceInterface`) and of its driver `AppleUSBDeviceMux` is true while
  `active` is there. Those with a general interest in the driver get `0xe3ff8201` with 1 for a PC that has come and 0 for one that
  is gone, each time, in order.
- **`SO_NOSIGPIPE`** holds for write(2) as well. A PC ends a connection whenever it likes, and Linux would end the service that
  writes to it then (also from iDroid #3189).

## On the PC

- Windows needs Apple's driver and its connection service: iTunes, or Apple Devices from the Microsoft Store.
- Linux needs usbmuxd. `idevice_id -l` shows the ID, `ideviceinfo -s` what iOS says before it trusts the PC, `idevicepair pair`
  asks for the Trust prompt.
- Not there: photos (PTP), the phone as a network adapter, Xcode's own pairing, the restore mode.

## Turn it off

Set the switch to `android`. `usb-repair.off` in the stage keeps OneiOS away from USB altogether. `usb-mux.on`, a file that
switched the first version on, still means `iphone`.

That first version (2026-12) had the mux as an extra interface of Android's gadget. No PC could use it: Windows looks for
another layout, the watcher gave the phone Samsung's IDs back at every replug, and lockdownd refused the connection.

## Proof lines

In `xnuhost.log`:

```text
usb-mux: ready: a PC finds an iPhone once iOS listens, until then Android's USB stays
usb-mux: iOS listens: a PC now finds the iPhone 00008150..., adb waits until the return
usb-mux: a PC uses the iPhone link (512-byte packets)          1024 with USB 3
usb-mux: the PC's iPhone software is connected (mux v2)
usb-mux: iOS accepted the PC's connection to TCP 62078
usb-mux: the PC is gone
usb-mux: Android has its USB back
```

- `a PC took configuration 1, which has no iPhone link` and nothing after it: the PC has no iPhone software.
- `no iPhone for a PC this time, Android keeps USB: ...`: the gadget could not be made, and the line says why.
- `iOS has not accepted the PC's connection to TCP 62078 in 30s`: lockdownd did not come up.
- `the PC asks for TCP N, where lockdownd does not listen: refused`: when N came from lockdownd, another program of iOS listens
  there, which `authorized` in `runtime/ikernel/src/usb_mux.rs` would have to know.
- `control/usb.log`: `a PC finds an iPhone on this port now (usb-link=iphone): adb waits for the return`.

## Tests

```sh
cargo test --manifest-path runtime/Cargo.toml -p xnuhost --lib usb_mux
cargo test --manifest-path runtime/ikernel/Cargo.toml usb_mux
```

`tools/oneios-tool/tests/phone/usb.sh` has the scripts' part ([how to run it](port-handoff/usb-watcher.md#host-checks-and-phone-proof)).

One more test needs root, usbmuxd, libimobiledevice's tools and a kernel with Linux's virtual cable, `dummy_hcd`. It is the PC
and the phone at once: the layout as Windows reads it, the requests, `idevice_id` and `ideviceinfo` through the real usbmuxd to a
stand-in lockdownd, 48 MB there and back, the cable out in the middle of it, three plug-ins in each of two sessions, and
Android's gadget back after each while "init" tries to take the port the whole time.

```sh
runtime/target/debug/deps/xnuhost-* --ignored --nocapture --exact \
  ikernel_host::usb_mux::cable_tests::a_real_usbmuxd_finds_the_iphone_on_a_virtual_cable
```

It takes over the machine's usbmuxd and the lockdown folder, so give it a kernel of its own. Linux 6.6 built with `ARCH=um`
(user-mode Linux) runs it as a program, with the machine's own files (`rootfstype=hostfs rootflags=/`) and an init script that
mounts proc, sysfs, devtmpfs, configfs and an empty `/run`, `/tmp` and `/var/lib/lockdown`. Beside `defconfig` it needs
`USB`, `USB_GADGET`, `USB_DUMMY_HCD`, `USB_CONFIGFS`, `USB_CONFIGFS_F_FS`, `USB_CONFIGFS_ACM`, `CONFIGFS_FS` and `AIO`. On the kernel's
command line `dummy_hcd.is_super_speed=1` makes it USB 3, and `dummy_hcd.is_high_speed=0` USB 1.

Passed on 2027-01-01 with Linux 6.6.60 at all three speeds.

## Credits

The layout, the requests and the process number are what [iDroid #3189](https://github.com/tiann/iDroid/pull/3189) by iamr0s
and [ios-hyper #28](https://github.com/melvincarroz/ios-hyper/pull/28) by jiuyan660 found with Windows PCs. The first version of this link
is the OneiOS project's.
