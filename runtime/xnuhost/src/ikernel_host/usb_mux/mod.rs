// SPDX-License-Identifier: MIT
//! `usb-link=iphone`: a PC on the cable finds an iPhone. See docs/usb.md.
mod gadget;
mod protocol;
mod transfers;

use crate::config::{Config, SessionMode};
use gadget::{Gadget, Places, MUX};
use protocol::Mux;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use transfers::{Link, Transfers};
use xh_core::{loge, logi};

const DIR: &str = "/data/session/usb-mux";
/// lockdownd's port, which launchd listens on for it. iOS is far enough for a PC once it does.
const LOCKDOWN: u16 = 62078;

/// What a PC on the cable finds while iOS runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UsbLink {
    /// Android's own USB, as at the switch: adb.
    #[default]
    Android,
    /// An iPhone.
    Iphone,
}

impl UsbLink {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "android" => Self::Android,
            "iphone" => Self::Iphone,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Android => "android",
            Self::Iphone => "iphone",
        }
    }
}

pub(super) struct Session {
    gadget: Arc<Mutex<Gadget>>,
    stop: UnixStream,
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.stop.shutdown(std::net::Shutdown::Both);
        // The return guard waits for no USB thread.
        if let Ok(mut g) = self.gadget.lock() {
            if let Err(e) = g.restore() {
                loge!("usb-mux: restore: {e}");
            }
        }
    }
}

pub(super) fn start(config: &Config) -> Option<Session> {
    // usb-mux.on: the switch of the first version, a file made by hand.
    let on = config.usb_link == UsbLink::Iphone || Path::new("/data/usb-mux.on").is_file();
    if !on || config.session_mode != SessionMode::Takeover || config.session != "/data/session" {
        return None;
    }
    if Path::new("/data/usb-repair.off").exists() {
        logi!("usb-mux: off: usb-repair.off keeps OneiOS away from USB");
        return None;
    }
    let base = fs::read_to_string("/data/control/base/usb").unwrap_or_default();
    let places = Places { dir: DIR.into(), gadgets: "/config/usb_gadget".into(), controllers: "/sys/class/udc".into() };
    match open(places, &base) {
        Ok(session) => Some(session),
        Err(e) => {
            loge!("usb-mux: no iPhone for a PC this time, Android keeps USB: {e}");
            None
        }
    }
}

fn open(at: Places, base: &str) -> io::Result<Session> {
    let dir = at.dir.clone();
    let mut gadget = Gadget::new(at, base)?;
    // iOS may start again within a session, also after a crash: nothing of the last time is true any more.
    gadget.restore()?;
    match fs::remove_dir_all(&dir) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => fs::create_dir(&dir)?,
    }
    let accepted = UnixDatagram::bind(dir.join("accepted"))?;
    let listeners = watch(&dir)?;
    let (stop, signal) = UnixStream::pair()?;
    let ends = gadget.open()?;
    let link = Box::new(Transfers::new(ends.input, ends.output)?);
    let wires = Wires { stop: signal, controls: ends.controls, link, accepted, listeners };
    fs::write(dir.join("ready"), b"1")?;
    logi!("usb-mux: ready: a PC finds an iPhone once iOS listens, until then Android's USB stays");
    let session = Session { gadget: Arc::new(Mutex::new(gadget)), stop };
    let owner = session.gadget.clone();
    thread::Builder::new().name("xh-usb-mux".into()).spawn(move || {
        if let Err(e) = serve(&dir, wires, &owner) {
            loge!("usb-mux: ended: {e}");
        }
        for name in ["active", "ready"] {
            let _ = fs::remove_file(dir.join(name));
        }
        if let Ok(mut g) = owner.lock() {
            if let Err(e) = g.restore() {
                loge!("usb-mux: restore: {e}");
            }
        }
    })?;
    Ok(session)
}

/// Readable when a file has been written in `dir`: ikernel's record of a listener.
fn watch(dir: &Path) -> io::Result<OwnedFd> {
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes())?;
    // SAFETY: a fresh descriptor, owned at once; the path is NUL-terminated.
    unsafe {
        let fd = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = OwnedFd::from_raw_fd(fd);
        if libc::inotify_add_watch(fd.as_raw_fd(), path.as_ptr(), libc::IN_CLOSE_WRITE) < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(fd)
    }
}

/// Answers a request of the PC that Linux does not know. Each needs an answer, or the PC waits for seconds.
fn answer(control: &mut File, setup: &[u8]) {
    let length = usize::from(u16::from_le_bytes([setup[6], setup[7]]));
    // The result does not matter: the PC may have given up, and a refusal is an error by itself.
    let _ = match (setup[0], setup[1]) {
        // Apple's driver for Windows and usbmuxd ask for the mode. This is what an iPhone says that was not asked for
        // another one (with a network interface, or its screen as a video): the third configuration.
        (0xc0, 0x45) if length > 0 => control.write(&[3, 3, 3, 0][..length.min(4)]),
        // Apple's driver offers more current for charging.
        (0x40, 0x40) if length == 0 => control.read(&mut []),
        // No: an access in the opposite direction stalls.
        (kind, _) if kind & 0x80 != 0 => control.read(&mut [0]),
        _ => control.write(&[0]),
    };
}

/// All that a session listens to, and the way to the PC.
struct Wires {
    /// Hung up at the end of the session.
    stop: UnixStream,
    /// The control endpoints of the functions.
    controls: [File; MUX],
    link: Box<dyn Link>,
    /// ikernel: an iOS program has accepted a connection.
    accepted: UnixDatagram,
    /// ikernel: iOS listens on a port.
    listeners: OwnedFd,
}

fn serve(dir: &Path, wires: Wires, gadget: &Mutex<Gadget>) -> io::Result<()> {
    const STOP: usize = 0;
    const ACCEPTED: usize = 1;
    const LISTENERS: usize = 2;
    const LINK: usize = 3;
    const CONTROLS: usize = 4;
    const STREAMS: usize = CONTROLS + MUX;
    let Wires { stop, mut controls, mut link, accepted, listeners } = wires;
    let active = dir.join("active");
    let mut mux = Mux::new(dir);
    let mut attached = false;
    // A PC uses the configuration with the mux.
    let mut used = false;
    let (mut fds, mut ports) = (Vec::new(), Vec::new());
    loop {
        if !attached && protocol::registered(dir, LOCKDOWN).is_some() {
            let serial = fs::read_to_string(dir.join("udid")).unwrap_or_default();
            if serial.is_empty() {
                // A PC tells iPhones apart by it, and lockdownd must say the same.
                return Err(io::Error::other("this iOS has no device ID"));
            }
            let mut gadget = gadget.lock().map_err(|_| io::Error::other("the session is over"))?;
            gadget.attach(&serial)?;
            logi!("usb-mux: iOS listens: a PC now finds the iPhone {serial}, adb waits until the return");
            attached = true;
        }
        // Before the connections say what they wait for: they wait while much is on its way.
        let goes = !used || link.go(&mut mux.out);
        fds.clear();
        ports.clear();
        fds.extend(
            [stop.as_raw_fd(), accepted.as_raw_fd(), if attached { -1 } else { listeners.as_raw_fd() }, link.fd()]
                .into_iter()
                .chain(controls.iter().map(AsRawFd::as_raw_fd))
                .map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }),
        );
        let mut timeout = mux.interests(&mut fds, &mut ports);
        if !goes {
            timeout = if timeout < 0 { 100 } else { timeout.min(100) };
        }
        // SAFETY: the pollfd array and all owning descriptors live through this blocking call.
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, timeout) } < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if fds[STOP].revents != 0 {
            return Ok(());
        }
        if fds[LISTENERS].revents != 0 {
            let mut events = [0u8; 4096];
            // SAFETY: reads into a buffer of this size. What it says is not needed: the record itself is looked up.
            unsafe { libc::read(listeners.as_raw_fd(), events.as_mut_ptr().cast(), events.len()) };
        }
        // Before the control endpoints: what has come belongs to the PC that they may say is gone.
        if fds[LINK].revents != 0 {
            if let Err(e) = link.take(&mut |bytes| mux.receive(bytes)) {
                // It starts anew with the next configuration.
                logi!("usb-mux: the PC takes nothing more ({e})");
                mux.reset();
            }
        }
        for (i, control) in controls.iter_mut().enumerate() {
            if fds[CONTROLS + i].revents == 0 {
                continue;
            }
            let mut event = [0; 12];
            control.read_exact(&mut event)?;
            let configuration = i + 1;
            match event[8] {
                // ENABLE: the PC has chosen this configuration.
                2 if configuration == MUX => {
                    let packet_size = link.begin();
                    mux.reset();
                    used = true;
                    fs::write(&active, b"1")?;
                    logi!("usb-mux: a PC uses the iPhone link ({packet_size}-byte packets)");
                }
                2 => logi!("usb-mux: a PC took configuration {configuration}, which has no iPhone link"),
                // UNBIND, DISABLE: the cable is out, or the PC chooses again.
                1 | 3 if configuration == MUX => {
                    if used {
                        logi!("usb-mux: the PC is gone");
                    }
                    used = false;
                    mux.reset();
                    let _ = fs::remove_file(&active);
                }
                4 => answer(control, &event[..8]),
                _ => {}
            }
        }
        if fds[ACCEPTED].revents != 0 {
            let mut msg = [0; 5];
            if accepted.recv(&mut msg)? == 4 {
                mux.accepted(msg[..4].try_into().unwrap());
            }
        }

        for (fd, &key) in fds[STREAMS..].iter().zip(&ports) {
            if fd.revents != 0 {
                mux.ready(key, fd.revents);
            }
        }
        mux.expire();
    }
}

#[cfg(test)]
mod cable_tests;
#[cfg(test)]
mod windows_tests;
