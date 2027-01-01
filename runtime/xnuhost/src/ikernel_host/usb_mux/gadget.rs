// SPDX-License-Identifier: MIT
//! The USB device in which a PC finds an iPhone: a gadget of our own beside Android's `g1`, which keeps its functions,
//! IDs and strings. The phone's one USB controller goes from Android's to ours and back.
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, OpenOptionsExt};
use std::path::{Path, PathBuf};
use xh_core::{loge, logi};

/// Android's gadget.
const ANDROID: &str = "g1";
/// Ours. It stays when the session ends, without a controller and out of Android's way. Removing a gadget takes the
/// parent device of Android's USB accessory functions along, whichever gadget it is (android15-6.6,
/// `android_device_destroy`).
const OURS: &str = "oneios";

/// The configurations of an iPhone and the function in each.
///
/// Apple's driver for Windows decides this layout (`appleusb.inf`): it takes the third configuration of a 05ac:12a8
/// (`OriginalConfigurationValue` 2 counts from 0) and looks for the mux on its interface 1 (`MI_01`). Interface 0 has the
/// class of a camera, as on an iPhone: a device that begins with the mux is one in restore mode to that driver. The
/// first two are functions of their own, since Windows refuses a device with one function in all three (code 10;
/// iDroid #3189).
const CONFIGURATIONS: [(&str, &str, &str); 3] = [
    ("c.1", "PTP", "oneios_ptp1"),
    ("c.2", "iPod USB Interface", "oneios_ptp2"),
    ("c.3", "PTP + Apple Mobile Device", "oneios_mux"),
];
/// The number of configurations, which the last one with the mux has as its own.
pub(super) const MUX: usize = CONFIGURATIONS.len();

/// FunctionFS descriptors, version 2, for full, high and super speed: a camera's interface without endpoints and, with
/// `mux`, usbmux with a bulk endpoint each way. Endpoint numbers are virtual, the kernel gives out real ones. Requests
/// to the device come to us too, also before a configuration is set (`ALL_CTRL_RECIP`, `CONFIG0_SETUP`).
fn descriptors(mux: bool) -> Vec<u8> {
    let (each, with_companions) = if mux { (4u32, 6u32) } else { (1, 1) };
    let mut bytes: Vec<_> =
        [3u32, 0, 7 | 64 | 128, each, each, with_companions].into_iter().flat_map(u32::to_le_bytes).collect();
    for size in [64u16, 512, 1024] {
        bytes.extend([9, 4, 0, 0, 0, 6, 1, 1, 1]);
        if !mux {
            continue;
        }
        bytes.extend([9, 4, 1, 0, 2, 0xff, 0xfe, 2, 2]);
        for address in [0x81, 2] {
            bytes.extend([7, 5, address, 2]);
            bytes.extend(size.to_le_bytes());
            bytes.push(0);
            if size == 1024 {
                bytes.extend([6, 48, 0, 0, 0, 0]);
            }
        }
    }
    let len = bytes.len() as u32;
    bytes[4..8].copy_from_slice(&len.to_le_bytes());
    bytes
}

/// The names of the interfaces, in English.
fn strings(mux: bool) -> Vec<u8> {
    let names: &[u8] = if mux { b"PTP\0Apple USB Multiplexor\0" } else { b"PTP\0" };
    let mut bytes: Vec<_> =
        [2u32, 18 + names.len() as u32, 1 + u32::from(mux), 1].into_iter().flat_map(u32::to_le_bytes).collect();
    bytes.extend(0x409u16.to_le_bytes());
    bytes.extend(names);
    bytes
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).map(|text| text.trim().to_owned()).unwrap_or_default()
}

/// The controller that a gadget's `UDC` names, if any.
fn bound(gadget: &Path) -> Option<String> {
    Some(read(&gadget.join("UDC"))).filter(|name| !matches!(name.as_str(), "" | "none"))
}

/// Made before, by an earlier session: as good as made now.
fn made(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        other => other,
    }
}

/// Where things are. Another place than the phone's in the tests.
#[derive(Clone)]
pub(super) struct Places {
    /// The session's folder for the iPhone link (`mod.rs`).
    pub dir: PathBuf,
    /// configfs' `usb_gadget`.
    pub gadgets: PathBuf,
    /// The USB controllers.
    pub controllers: PathBuf,
}

/// What a session reads and writes: the control endpoints of the three functions, and the mux's data from and to the PC.
pub(super) struct Endpoints {
    pub controls: [File; MUX],
    pub input: File,
    pub output: File,
}

pub(super) struct Gadget {
    at: Places,
    controller: String,
    mounts: Vec<PathBuf>,
    /// The controller is ours, or was when something failed.
    taken: bool,
}

impl Gadget {
    /// `base` is the switch's record of Android's USB (`control/base/usb`).
    pub fn new(at: Places, base: &str) -> io::Result<Self> {
        let recorded = base.lines().find_map(|line| line.strip_prefix("controller=")).unwrap_or("").to_owned();
        let only = || {
            let mut names = fs::read_dir(&at.controllers).ok()?.flatten().map(|e| e.file_name().into_string());
            names.next()?.ok().filter(|_| names.next().is_none())
        };
        let controller = [bound(&at.gadgets.join(ANDROID)), bound(&at.gadgets.join(OURS)), Some(recorded)]
            .into_iter()
            .flatten()
            .find(|name| name != "none" && crate::usb::controller_ok(name))
            .or_else(only)
            .ok_or_else(|| io::Error::other("no USB controller"))?;
        // Left behind by a crash in this session, after which iOS starts again.
        let taken = at.dir.join("port").exists();
        Ok(Self { at, controller, mounts: Vec::new(), taken })
    }

    fn ours(&self) -> PathBuf {
        self.at.gadgets.join(OURS)
    }

    /// Makes the gadget, all but its serial number. Android keeps the controller.
    fn build(&self) -> io::Result<()> {
        let g = self.ours();
        made(fs::create_dir(&g))?;
        if bound(&g).is_some() {
            fs::write(g.join("UDC"), "\n")?;
        }
        // 05ac:12a8 is every iPhone. The release is the model's number, here an iPhone18,2.
        for (name, value) in [("idVendor", "0x05ac"), ("idProduct", "0x12a8"), ("bcdDevice", "0x1802")] {
            fs::write(g.join(name), value)?;
        }
        made(fs::create_dir_all(g.join("strings/0x409")))?;
        fs::write(g.join("strings/0x409/manufacturer"), "Apple Inc.")?;
        fs::write(g.join("strings/0x409/product"), "iPhone")?;
        // In their order: a PC counts them, it does not read their names.
        for (config, title, function) in CONFIGURATIONS {
            let (c, f) = (g.join("configs").join(config), g.join("functions").join(format!("ffs.{function}")));
            made(fs::create_dir(&f))?;
            made(fs::create_dir(&c))?;
            fs::write(c.join("MaxPower"), "500")?;
            made(fs::create_dir(c.join("strings/0x409")))?;
            fs::write(c.join("strings/0x409/configuration"), title)?;
            made(symlink(&f, c.join("f1")))?;
        }
        Ok(())
    }

    /// Makes the gadget and opens its functions.
    pub fn open(&mut self) -> io::Result<Endpoints> {
        self.build()?;
        let mut controls = Vec::new();
        let mut mux = PathBuf::new();
        for (i, (_, _, function)) in CONFIGURATIONS.into_iter().enumerate() {
            let path = self.at.dir.join(function);
            fs::create_dir(&path)?;
            self.mounts.push(path.clone());
            let (source, target) = (CString::new(function)?, CString::new(path.as_os_str().as_bytes())?);
            let flags = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
            // SAFETY: NUL-terminated strings that live through the call, in the session's own mount namespace.
            if unsafe { libc::mount(source.as_ptr(), target.as_ptr(), c"functionfs".as_ptr(), flags, std::ptr::null()) }
                != 0
            {
                return Err(io::Error::last_os_error());
            }
            let mut control = OpenOptions::new().read(true).write(true).open(path.join("ep0"))?;
            control.write_all(&descriptors(i + 1 == MUX))?;
            control.write_all(&strings(i + 1 == MUX))?;
            controls.push(control);
            mux = path;
        }
        // Without a PC an access fails at once (O_NONBLOCK), and one that has begun ends when the PC goes.
        let endpoint = |write: bool, name: &str| {
            OpenOptions::new().read(!write).write(write).custom_flags(libc::O_NONBLOCK).open(mux.join(name))
        };
        let controls = controls.try_into().map_err(|_| io::Error::other("a function is missing"))?;
        Ok(Endpoints { controls, input: endpoint(false, "ep2")?, output: endpoint(true, "ep1")? })
    }

    /// The controller goes from Android's gadget to ours: a PC sees Android go and an iPhone come. Android's adb waits.
    pub fn attach(&mut self, serial: &str) -> io::Result<()> {
        fs::write(self.ours().join("strings/0x409/serialnumber"), serial)?;
        // First of all: the switch's USB watcher leaves the port alone from here on.
        fs::write(self.at.dir.join("port"), &self.controller)?;
        self.taken = true;
        let android = self.at.gadgets.join(ANDROID);
        let mut again = 5;
        let result = loop {
            let result = (|| {
                if let Some(name) = bound(&android) {
                    if name != self.controller {
                        return Err(io::Error::other(format!("Android's USB is on {name} now")));
                    }
                    fs::write(self.at.dir.join("was-bound"), &name)?;
                    fs::write(android.join("UDC"), "\n")?;
                }
                fs::write(self.ours().join("UDC"), &self.controller)
            })();
            // adbd starts afresh when its gadget loses the controller, and then Android's init gives it back. That may
            // come in between. Once the controller is ours the kernel refuses it.
            let lost = matches!(&result, Err(e) if e.raw_os_error() == Some(libc::EBUSY));
            if !lost || again == 0 {
                break result;
            }
            again -= 1;
        };
        if result.is_err() {
            self.restore()?;
        }
        result
    }

    /// Gives the controller back to Android, if it had it. The return script does the same after a kill
    /// (`usb_mux_restore`).
    pub fn restore(&mut self) -> io::Result<()> {
        if !self.taken {
            return Ok(());
        }
        let (ours, android) = (self.ours(), self.at.gadgets.join(ANDROID));
        if bound(&ours).is_some() {
            fs::write(ours.join("UDC"), "\n")?;
        }
        if self.at.dir.join("was-bound").exists() && bound(&android).is_none() {
            fs::write(android.join("UDC"), &self.controller)?;
        }
        let _ = fs::remove_file(self.at.dir.join("was-bound"));
        fs::remove_file(self.at.dir.join("port"))?;
        self.taken = false;
        logi!("usb-mux: Android has its USB back");
        Ok(())
    }
}

impl Drop for Gadget {
    fn drop(&mut self) {
        if let Err(e) = self.restore() {
            loge!("usb-mux: restore: {e}, return will retry");
        }
        for path in &self.mounts {
            if let Ok(c) = CString::new(path.as_os_str().as_bytes()) {
                // SAFETY: only the private FunctionFS mounts we created.
                unsafe { libc::umount2(c.as_ptr(), libc::MNT_DETACH) };
            }
            let _ = fs::remove_dir(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder with a phone's gadgets in it, as files.
    fn phone(name: &str, android: &str) -> Places {
        let root = std::env::temp_dir().join(format!("usb-gadget-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let at = Places { dir: root.join("link"), gadgets: root.join("gadgets"), controllers: root.join("udc") };
        fs::create_dir_all(&at.dir).unwrap();
        fs::create_dir_all(at.controllers.join("a600000.dwc3")).unwrap();
        let g1 = at.gadgets.join(ANDROID);
        fs::create_dir_all(&g1).unwrap();
        fs::write(g1.join("UDC"), android).unwrap();
        // What configfs makes with a gadget.
        for folder in ["configs", "functions", "configs/c.1/strings", "configs/c.2/strings", "configs/c.3/strings"] {
            fs::create_dir_all(at.gadgets.join(OURS).join(folder)).unwrap();
        }
        fs::write(at.gadgets.join(OURS).join("UDC"), "").unwrap();
        at
    }

    /// (number, class, endpoints) of the interfaces at one speed, and the endpoints themselves.
    type Interfaces = (Vec<(u8, [u8; 3], u8)>, Vec<(u8, u16)>);

    /// Reads descriptors as the kernel does.
    fn parse(d: &[u8]) -> Vec<Interfaces> {
        let word = |at: usize| u32::from_le_bytes(d[at..at + 4].try_into().unwrap()) as usize;
        assert_eq!((word(0), word(4), word(8)), (3, d.len(), 0xc7));
        let mut at = 24;
        let speeds = (0..3)
            .map(|speed| {
                let (mut interfaces, mut endpoints) = (Vec::new(), Vec::new());
                for _ in 0..word(12 + 4 * speed) {
                    let one = &d[at..at + usize::from(d[at])];
                    match one[1] {
                        4 => interfaces.push((one[2], [one[5], one[6], one[7]], one[4])),
                        5 => endpoints.push((one[2], u16::from_le_bytes([one[4], one[5]]))),
                        48 => assert_eq!((speed, one.len()), (2, 6)),
                        other => panic!("descriptor {other}"),
                    }
                    at += one.len();
                }
                (interfaces, endpoints)
            })
            .collect();
        assert_eq!(at, d.len());
        speeds
    }

    #[test]
    fn windows_finds_the_mux_on_interface_1_of_the_third_configuration() {
        assert_eq!(CONFIGURATIONS.map(|(name, ..)| name), ["c.1", "c.2", "c.3"]);
        let camera = (0, [6, 1, 1], 0);
        for ((interfaces, endpoints), size) in parse(&descriptors(true)).into_iter().zip([64, 512, 1024]) {
            assert_eq!(interfaces, [camera, (1, [0xff, 0xfe, 2], 2)]);
            assert_eq!(endpoints, [(0x81, size), (2, size)]);
        }
        assert_eq!(parse(&descriptors(false)), vec![(vec![camera], vec![]); 3]);
        for (mux, names) in [(true, &b"PTP\0Apple USB Multiplexor\0"[..]), (false, b"PTP\0")] {
            let s = strings(mux);
            let count = names.iter().filter(|&&b| b == 0).count() as u32;
            let head: Vec<u8> = [2, s.len() as u32, count, 1].into_iter().flat_map(u32::to_le_bytes).collect();
            assert_eq!((&s[..16], &s[16..18], &s[18..]), (&head[..], &[9, 4][..], names));
        }
    }

    #[test]
    fn the_controller_goes_to_ours_and_back_and_android_keeps_its_gadget() {
        let at = phone("turn", "a600000.dwc3\n");
        let (g1, ours) = (at.gadgets.join(ANDROID), at.gadgets.join(OURS));
        let mut gadget = Gadget::new(at.clone(), "adb=0\ncontroller=a600000.dwc3\n").unwrap();
        // Twice, as in the second session since the phone's start.
        gadget.build().unwrap();
        gadget.build().unwrap();
        assert_eq!((bound(&g1).as_deref(), bound(&ours)), (Some("a600000.dwc3"), None), "Android keeps it for now");
        for (file, text) in [("idVendor", "0x05ac"), ("idProduct", "0x12a8"), ("strings/0x409/product", "iPhone")] {
            assert_eq!(read(&ours.join(file)), text);
        }
        for (config, title, function) in CONFIGURATIONS {
            let c = ours.join("configs").join(config);
            assert_eq!(fs::read_link(c.join("f1")).unwrap(), ours.join("functions").join(format!("ffs.{function}")));
            assert_eq!(read(&c.join("strings/0x409/configuration")), title);
        }
        gadget.attach("000081500012345678ABCDEF").unwrap();
        assert_eq!((bound(&g1), bound(&ours).as_deref()), (None, Some("a600000.dwc3")));
        assert_eq!(read(&ours.join("strings/0x409/serialnumber")), "000081500012345678ABCDEF");
        assert!(at.dir.join("port").is_file() && at.dir.join("was-bound").is_file());
        gadget.restore().unwrap();
        gadget.restore().unwrap();
        assert_eq!((bound(&g1).as_deref(), bound(&ours)), (Some("a600000.dwc3"), None));
        assert!(fs::read_dir(&at.dir).unwrap().next().is_none());
        drop(gadget);
        fs::remove_dir_all(at.dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_failure_gives_android_its_usb_back() {
        let at = phone("failure", "a600000.dwc3");
        let (g1, ours) = (at.gadgets.join(ANDROID), at.gadgets.join(OURS));
        let mut gadget = Gadget::new(at.clone(), "").unwrap();
        gadget.build().unwrap();
        // The kernel refuses our gadget.
        fs::remove_file(ours.join("UDC")).unwrap();
        fs::create_dir(ours.join("UDC")).unwrap();
        assert!(gadget.attach("0").is_err());
        assert_eq!(bound(&g1).as_deref(), Some("a600000.dwc3"));
        assert!(!at.dir.join("port").exists());
        drop(gadget);
        fs::remove_dir_all(at.dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn the_controller_is_androids_the_recorded_one_or_the_only_one() {
        let at = phone("controller", "");
        let name = |base: &str| Gadget::new(at.clone(), base).map(|g| g.controller.clone()).ok();
        assert_eq!(name("controller=a700000.dwc3").as_deref(), Some("a700000.dwc3"));
        for base in ["", "controller=\n", "controller=none", "controller=../x"] {
            assert_eq!(name(base).as_deref(), Some("a600000.dwc3"), "{base}");
        }
        fs::write(at.gadgets.join("g1/UDC"), "a800000.dwc3").unwrap();
        assert_eq!(name("controller=a700000.dwc3").as_deref(), Some("a800000.dwc3"));
        fs::write(at.gadgets.join("g1/UDC"), "none").unwrap();
        fs::create_dir(at.controllers.join("dummy_udc.0")).unwrap();
        assert_eq!(name(""), None, "two of them, and nothing says which");
        // Android's gadget was not bound (no cable, or USB debugging off): it stays so.
        let mut gadget = Gadget::new(at.clone(), "controller=a600000.dwc3").unwrap();
        gadget.build().unwrap();
        gadget.attach("0").unwrap();
        gadget.restore().unwrap();
        assert_eq!(bound(&at.gadgets.join(ANDROID)), None);
        drop(gadget);
        fs::remove_dir_all(at.dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_crash_within_the_session_gives_android_its_usb_back_first() {
        let at = phone("crash", "a600000.dwc3");
        let (g1, ours) = (at.gadgets.join(ANDROID), at.gadgets.join(OURS));
        let mut gadget = Gadget::new(at.clone(), "").unwrap();
        gadget.build().unwrap();
        gadget.attach("0").unwrap();
        std::mem::forget(gadget);
        // iOS starts again, and nothing but the files is left.
        let mut next = Gadget::new(at.clone(), "").unwrap();
        next.restore().unwrap();
        assert_eq!((bound(&g1).as_deref(), bound(&ours)), (Some("a600000.dwc3"), None));
        assert!(!at.dir.join("port").exists() && !at.dir.join("was-bound").exists());
        drop(next);
        fs::remove_dir_all(at.dir.parent().unwrap()).unwrap();
    }
}
