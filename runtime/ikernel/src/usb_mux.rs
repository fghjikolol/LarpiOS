// SPDX-License-Identifier: GPL-3.0-or-later
//! The iPhone's side of the USB cable (docs/usb.md). xnuhost is the USB device and forwards a PC's connections to iOS's
//! own TCP ports. Here iOS hears that a PC is there, its lockdownd hears that such a connection comes from the cable, and
//! xnuhost hears where iOS listens. Never change socket options, pairing policy or any bytes exchanged with the guest.
use core::ffi::c_void;
use core::mem::{ManuallyDrop, MaybeUninit};
use core::ptr;
use std::fs;
use std::io;
use std::net::{SocketAddr, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};

use crate::global::Global;
use crate::lock::{Hold, Lock};
use crate::{baseband, ipc, signals};

/// What xnuhost and this program tell each other, outside of iOS's reach.
#[cfg(not(test))]
fn dir() -> &'static Path {
    Path::new("/data/session/usb-mux")
}
#[cfg(test)]
pub(crate) fn dir() -> &'static Path {
    static DIR: std::sync::LazyLock<PathBuf> =
        std::sync::LazyLock::new(|| std::env::temp_dir().join(format!("ik-usb-mux-{}", std::process::id())));
    &DIR
}

/// Guest code neither sees nor closes a descriptor from here on.
const PRIVATE_FD: RawFd = 2000;
/// What `AppleUSBDeviceMux` tells those who take a general interest in it: a PC has come (argument 1) or gone (0).
const HOST_ATTACHED: u32 = 0xe3ff_8201;

pub fn available() -> bool {
    dir().join("ready").is_file()
}

/// A PC uses the cable.
pub fn active() -> bool {
    dir().join("active").is_file()
}

fn family(address: SocketAddr) -> u8 {
    if address.is_ipv4() {
        4
    } else {
        6
    }
}

/// Whether a PC on the cable is at the other end of this TCP connection. lockdownd asks for the process there and serves
/// no one but the kernel (process 0), from which an iPhone's own USB driver connects. Here xnuhost does, and notes each
/// of its ports in its folder before it connects.
pub fn from_pc(fd: RawFd) -> bool {
    // SAFETY: only borrow the live socket for an address query. The guest retains ownership.
    let socket = ManuallyDrop::new(unsafe { TcpStream::from_raw_fd(fd) });
    socket.peer_addr().is_ok_and(|peer| peer.ip().is_loopback() && note(peer).is_file())
}

pub(crate) fn note(peer: SocketAddr) -> PathBuf {
    dir().join(format!("peer-{}-{}", family(peer), peer.port()))
}

struct Client {
    notifier: u64,
    refs: [u64; 8],
    told: bool,
}

static CLIENTS_LOCK: Lock = Lock::new();
static CLIENTS: Global<Vec<Client>> = Global::new(Vec::new());
static WATCHING: Global<bool> = Global::new(false);

/// Tells every client that has not heard it yet. CLIENTS_LOCK is held.
fn tell(now: bool) {
    // SAFETY: the caller holds CLIENTS_LOCK.
    unsafe { &mut *CLIENTS.get() }.retain_mut(|client| {
        if client.told == now {
            return true;
        }
        client.told = now;
        let body = baseband::interest_body(&client.refs, HOST_ATTACHED, &u64::from(now).to_ne_bytes());
        let size = body.len() as u32;
        ipc::io_interest_event(client.notifier, baseband::kOSNotificationMessageID, body.as_ptr().cast(), size)
    });
}

/// The folder in which `active` comes and goes, and a descriptor that is readable when something has.
struct Watch {
    dir: PathBuf,
    fd: OwnedFd,
}

impl Watch {
    fn new(dir: &Path) -> io::Result<Self> {
        let path = std::ffi::CString::new(dir.as_os_str().as_bytes())?;
        let own = |fd: RawFd| {
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: a fresh descriptor.
            Ok(unsafe { OwnedFd::from_raw_fd(fd) })
        };
        // SAFETY: plain calls on a NUL-terminated path and live descriptors.
        unsafe {
            let low = own(libc::inotify_init1(libc::IN_CLOEXEC))?;
            let fd = own(libc::fcntl(low.as_raw_fd(), libc::F_DUPFD_CLOEXEC, PRIVATE_FD))?;
            if libc::inotify_add_watch(fd.as_raw_fd(), path.as_ptr(), libc::IN_CREATE | libc::IN_DELETE) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { dir: dir.into(), fd })
        }
    }

    fn active(&self) -> bool {
        self.dir.join("active").is_file()
    }
}

extern "C" fn watch_main(watch: *mut c_void) -> *mut c_void {
    // SAFETY: `add_interest_at` gives its box to this thread.
    let watch = unsafe { Box::from_raw(watch.cast::<Watch>()) };
    let mut events = [0u8; 4096];
    loop {
        {
            let _hold = Hold::new(&CLIENTS_LOCK);
            tell(watch.active());
        }
        // SAFETY: reads into a buffer of this size. What it says is not needed.
        let n = unsafe { libc::read(watch.fd.as_raw_fd(), events.as_mut_ptr().cast(), events.len()) };
        if n < 0 && crate::sys::errno() != libc::EINTR {
            return ptr::null_mut();
        }
    }
}

/// Registers a general interest in the mux. Returns the kernel's notifier, 0 for none.
pub fn add_interest(port: u32, refs: &[u64; 8], service_node: u64) -> u64 {
    add_interest_at(dir(), port, refs, service_node)
}

fn add_interest_at(dir: &Path, port: u32, refs: &[u64; 8], service_node: u64) -> u64 {
    let _hold = Hold::new(&CLIENTS_LOCK);
    let notifier = ipc::io_interest_create(port, service_node);
    if notifier == 0 {
        return 0;
    }
    let result = Watch::new(dir).and_then(|watch| {
        let now = watch.active();
        // SAFETY: CLIENTS_LOCK is held. The thread's first look at the clients waits for it.
        unsafe {
            if !*WATCHING.get() {
                let watch = Box::into_raw(Box::new(watch));
                let mut thread = MaybeUninit::uninit();
                let err = signals::create_host_thread(thread.as_mut_ptr(), ptr::null(), watch_main, watch.cast());
                if err != 0 {
                    drop(Box::from_raw(watch));
                    return Err(io::Error::from_raw_os_error(err));
                }
                libc::pthread_detach(thread.assume_init());
                *WATCHING.get() = true;
            }
            (*CLIENTS.get()).push(Client { notifier, refs: *refs, told: false });
        }
        tell(now);
        Ok(())
    });
    if let Err(e) = result {
        logf!("ikernel: iOS hears of no PC on the cable (errno %d)", e.raw_os_error().unwrap_or(0));
        ipc::io_interest_cancel(notifier);
        return 0;
    }
    notifier
}

pub fn before_fork() {
    CLIENTS_LOCK.lock();
}

pub fn after_fork(child: bool) {
    if child {
        // SAFETY: before_fork left the lock held in both processes. The parent's thread is not in this one.
        unsafe {
            (*CLIENTS.get()).clear();
            *WATCHING.get() = false;
        }
    }
    CLIENTS_LOCK.unlock();
}

/// Whose listener a PC may reach: launchd's for lockdownd, and lockdownd's own, which are the services that the PC has asked
/// it for. Other programs, the project's helpers among them, take anyone on the loopback interface for a program of iOS.
fn authorized(exe: &[u8], port: u16) -> bool {
    (port == 62078 && exe == b"/sbin/launchd") || (port != 0 && exe == b"/usr/libexec/lockdownd")
}

/// An iOS program listens. Leaves a record of it for xnuhost when a PC may connect.
pub fn listening(fd: RawFd) {
    // SAFETY: set at exec, immutable under the syscall lock.
    let exe = crate::global::cbuf(unsafe { &*crate::g_exe_path.get() }).to_bytes();
    if !matches!(exe, b"/sbin/launchd" | b"/usr/libexec/lockdownd") || !available() {
        return;
    }
    if !matches!(crate::bsd_net::get_socket_int(fd, libc::SO_DOMAIN), Some(libc::AF_INET | libc::AF_INET6)) {
        return;
    }
    // SAFETY: only borrow the live socket for an address query. The guest retains ownership.
    let socket = ManuallyDrop::new(unsafe { TcpStream::from_raw_fd(fd) });
    let Ok(addr) = socket.local_addr() else { return };
    if !authorized(exe, addr.port()) || !(addr.ip().is_loopback() || addr.ip().is_unspecified()) {
        return;
    }
    if addr.port() == 62078 {
        // First: xnuhost shows the iPhone to the PC once this port is there, with its ID as the USB serial number. In one
        // step: launchd may listen on two addresses, and xnuhost be reading it since the first.
        if let Some(serial) = crate::iokit::usb_serial() {
            let new = dir().join("udid.new");
            let _ = fs::write(&new, serial).and_then(|()| fs::rename(new, dir().join("udid")));
        }
    }
    let _ = record(fd, addr);
}

fn record(fd: RawFd, addr: SocketAddr) -> io::Result<()> {
    let inode = fs::read_link(format!("/proc/self/fd/{fd}"))?;
    fs::write(
        dir().join(format!("listen-{}-{}", family(addr), addr.port())),
        format!("{} {fd} {}", std::process::id(), inode.display()),
    )
}

/// An iOS program has taken a connection. When a PC is at the other end xnuhost lets its bytes through from now on, and not
/// before: launchd's socket alone does not mean that lockdownd is there. lockdownd may have a service take it.
pub fn accepted(fd: RawFd) {
    // SAFETY: as in `listening`.
    let socket = ManuallyDrop::new(unsafe { TcpStream::from_raw_fd(fd) });
    let (Ok(ours), Ok(peer)) = (socket.local_addr(), socket.peer_addr()) else { return };
    if peer.ip().is_loopback() && note(peer).is_file() {
        let _ = UnixDatagram::unbound().and_then(|confirm| {
            confirm.set_nonblocking(true)?;
            let ports = [ours.port().to_be_bytes(), peer.port().to_be_bytes()].concat();
            confirm.send_to(&ports, dir().join("accepted"))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shm;
    use std::net::{Ipv6Addr, TcpListener};
    use std::time::{Duration, Instant};

    #[test]
    fn only_a_noted_port_is_the_cable() {
        fs::create_dir_all(dir()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, peer) = listener.accept().unwrap();
        let other = (Ipv6Addr::LOCALHOST, peer.port()).into();
        assert!(note(other).ends_with(format!("peer-6-{}", peer.port())));
        fs::write(note(other), b"1").unwrap();
        assert!(!from_pc(server.as_raw_fd()), "the same number of the other family is someone else");
        fs::write(note(peer), b"1").unwrap();
        assert!(from_pc(server.as_raw_fd()));
        assert!(!from_pc(client.as_raw_fd()), "it is the peer that counts");
        for address in [peer, other] {
            fs::remove_file(note(address)).unwrap();
        }
        assert!(!from_pc(server.as_raw_fd()));
    }

    #[test]
    fn iphone_hears_of_every_pc_that_comes_and_goes() {
        let _ipc = shm::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        shm::init();
        ipc::init(1);
        let dir = std::env::temp_dir().join(format!("ik-usb-interest-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let wake = ipc::port_allocate(1);
        let heard = |registration: u32| {
            let end = Instant::now() + Duration::from_secs(10);
            let (mut msg, mut size) = ([0u8; 256], 0);
            while ipc::receive_into(wake, 0, msg.as_mut_ptr() as u64, 256, &mut size) != 0 {
                assert!(Instant::now() < end, "no message");
                std::thread::sleep(Duration::from_millis(5));
            }
            let word = |at: usize| u32::from_ne_bytes(msg[at..at + 4].try_into().unwrap());
            assert_eq!((word(8), word(20), word(40), word(44)), (registration, 53, size - 112, 160));
            assert_eq!(u64::from_ne_bytes(msg[48..56].try_into().unwrap()), 7, "the client's own reference");
            for right in [word(28), registration] {
                assert_eq!(ipc::port_deallocate(right), 0);
            }
            (word(112), u64::from_ne_bytes(msg[116..124].try_into().unwrap()))
        };
        let active = dir.join("active");
        let registration = ipc::test_register_interest(add_interest_at(&dir, wake, &[7; 8], 9));
        // A PC that is gone before lockdownd has read of it: it hears both, in order.
        for now in [true, false, true] {
            let told = || {
                let _hold = Hold::new(&CLIENTS_LOCK);
                // SAFETY: CLIENTS_LOCK is held.
                unsafe { (&*CLIENTS.get())[0].told }
            };
            if now { fs::write(&active, b"1") } else { fs::remove_file(&active) }.unwrap();
            let end = Instant::now() + Duration::from_secs(10);
            while told() != now {
                assert!(Instant::now() < end, "the watcher has not seen it");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        for argument in [1, 0, 1] {
            assert_eq!(heard(registration), (0xe3ff_8201, argument));
        }
        // One who asks later hears at once that a PC is there.
        let late = ipc::test_register_interest(add_interest_at(&dir, wake, &[7; 8], 9));
        assert_eq!(heard(late), (0xe3ff_8201, 1));
        for right in [registration, late] {
            assert_eq!(ipc::port_deallocate(right), 0);
        }
        // Nobody listens any more, and a child starts with nothing.
        before_fork();
        tell(false);
        // SAFETY: CLIENTS_LOCK is held.
        assert!(unsafe { (*CLIENTS.get()).is_empty() });
        CLIENTS_LOCK.unlock();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_pc_reaches_lockdownd_and_its_services_only() {
        assert!(authorized(b"/sbin/launchd", 62078) && authorized(b"/usr/libexec/lockdownd", 54291));
        for (exe, port) in [
            (&b"/sbin/launchd"[..], 5555),
            (b"/usr/libexec/lockdownd", 0),
            (b"/tmp/lockdownd", 62078),
            (b"/usr/libexec/oneios-anisetted", 6969),
        ] {
            assert!(!authorized(exe, port), "{} {port}", String::from_utf8_lossy(exe));
        }
    }

    #[test]
    fn publishes_the_real_listener_and_the_accept_of_a_pc() {
        fs::create_dir_all(dir()).unwrap();
        let confirmed = UnixDatagram::bind(dir().join("accepted")).unwrap();
        confirmed.set_nonblocking(true).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        record(listener.as_raw_fd(), addr).unwrap();
        let path = dir().join(format!("listen-4-{}", addr.port()));
        assert!(fs::read_to_string(&path).unwrap().contains("socket:["));
        let _client = TcpStream::connect(addr).unwrap();
        let (server, peer) = listener.accept().unwrap();
        let mut ports = [0; 4];
        accepted(server.as_raw_fd());
        assert!(confirmed.recv(&mut ports).is_err(), "a program of the phone is no PC");
        fs::write(note(peer), b"1").unwrap();
        accepted(server.as_raw_fd());
        assert_eq!(confirmed.recv(&mut ports).unwrap(), 4);
        assert_eq!(ports.to_vec(), [addr.port().to_be_bytes(), peer.port().to_be_bytes()].concat());
        for path in [note(peer), path, dir().join("accepted")] {
            fs::remove_file(path).unwrap();
        }
    }
}
