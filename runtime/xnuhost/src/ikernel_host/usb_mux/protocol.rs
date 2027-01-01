// SPDX-License-Identifier: MIT
//! Device half of Apple's USB mux, versions 1 and 2: frames of a mux header and a TCP header, network byte order.
//! Only forward opaque bytes. The real guest handles TLS, Trust and StartService.
use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use xh_core::{loge, logi};

/// The largest frame taken from the PC (usbmuxd sends 48 KiB at most).
const MAX_FRAME: usize = 65536;
/// What the PC may send on a connection before iOS has taken it. The header counts it in units of 256 bytes.
const WINDOW: usize = 128 * 1024;
/// The data of one frame to the PC: it fits into usbmuxd's 16 KiB read and never ends on a USB packet's end.
const PAYLOAD: usize = 16000;
/// With so many frames waiting for the PC, iOS waits too.
const QUEUE: usize = 8;
const MAX_STREAMS: usize = 64;
/// In the mux header of version 2.
const MAGIC: u32 = 0xfeedface;
const FIN: u8 = 1;
const SYN: u8 = 2;
const RST: u8 = 4;
const ACK: u8 = 16;
/// The TCP header.
const HEADER: usize = 20;
/// How long iOS may take to accept, and to read a closed connection's rest. launchd starts lockdownd for the first
/// connection, in a busy boot too.
const TIMEOUT: Duration = Duration::from_secs(30);
/// So many lines in the log about single connections of one PC. Some programs open hundreds.
const LINES: u8 = 60;
pub(super) type Ports = (u16, u16); // guest, desktop

fn word(p: &[u8]) -> u32 {
    u32::from_be_bytes(p[..4].try_into().unwrap())
}
fn short(p: &[u8]) -> u16 {
    u16::from_be_bytes(p[..2].try_into().unwrap())
}

/// Reject stale registrations, including a closed socket whose fd was reused by launchd.
/// The private session directory is outside the firmware root. Still require a second
/// confirmation, from iOS's accept of *this* TCP connection.
pub(super) fn registered(dir: &Path, port: u16) -> Option<SocketAddr> {
    [4, 6].into_iter().find_map(|family| {
        let record = fs::read_to_string(dir.join(format!("listen-{family}-{port}"))).ok()?;
        let mut fields = record.split_ascii_whitespace();
        let pid = fields.next()?.parse::<u32>().ok()?;
        let fd = fields.next()?.parse::<u32>().ok()?;
        let inode = fields.next()?;
        if !inode.starts_with("socket:[") || fs::read_link(format!("/proc/{pid}/fd/{fd}")).ok()? != Path::new(inode) {
            return None;
        }
        Some(if family == 4 { (Ipv4Addr::LOCALHOST, port).into() } else { (Ipv6Addr::LOCALHOST, port).into() })
    })
}

/// Says that a local TCP port is ours, for as long as it lives. iOS's lockdownd asks which process is at the other end of
/// a connection and takes only the kernel, which the USB driver of an iPhone connects from: ikernel answers so for
/// these ports and no others (`runtime/ikernel/src/usb_mux.rs`).
struct PortNote(PathBuf);

impl PortNote {
    fn new(dir: &Path, ours: SocketAddr) -> io::Result<Self> {
        let path = dir.join(format!("peer-{}-{}", if ours.is_ipv4() { 4 } else { 6 }, ours.port()));
        fs::write(&path, b"1")?;
        Ok(Self(path))
    }
}

impl Drop for PortNote {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn check(result: libc::c_int) -> io::Result<()> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// An address as the kernel takes it.
fn raw(address: SocketAddr) -> (libc::sockaddr_storage, libc::socklen_t) {
    // SAFETY: zeroed is a valid sockaddr_storage, which is large and aligned enough for both kinds.
    unsafe {
        let mut storage: libc::sockaddr_storage = std::mem::zeroed();
        let size = match address {
            SocketAddr::V4(a) => {
                let v4 = &mut *(&raw mut storage).cast::<libc::sockaddr_in>();
                v4.sin_family = libc::AF_INET as _;
                v4.sin_port = a.port().to_be();
                v4.sin_addr.s_addr = u32::from(*a.ip()).to_be();
                size_of::<libc::sockaddr_in>()
            }
            SocketAddr::V6(a) => {
                let v6 = &mut *(&raw mut storage).cast::<libc::sockaddr_in6>();
                v6.sin6_family = libc::AF_INET6 as _;
                v6.sin6_port = a.port().to_be();
                v6.sin6_addr.s6_addr = a.ip().octets();
                size_of::<libc::sockaddr_in6>()
            }
        };
        (storage, size as libc::socklen_t)
    }
}

/// A connection to the guest's listener from a port that is noted before the guest can see it.
fn connect(dir: &Path, to: SocketAddr) -> io::Result<(TcpStream, PortNote)> {
    let (from, to) = (raw(SocketAddr::new(to.ip(), 0)), raw(to));
    // SAFETY: each address goes with its own size, and the fd is owned at once.
    unsafe {
        let family = libc::c_int::from(from.0.ss_family);
        let fd = libc::socket(family, libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK, 0);
        check(fd)?;
        let stream = TcpStream::from(OwnedFd::from_raw_fd(fd));
        check(libc::bind(fd, (&raw const from.0).cast(), from.1))?;
        let note = PortNote::new(dir, stream.local_addr()?)?;
        if let Err(e) = check(libc::connect(fd, (&raw const to.0).cast(), to.1)) {
            if e.raw_os_error() != Some(libc::EINPROGRESS) {
                return Err(e);
            }
            // Keep the entire transport responsive even on a full launchd backlog.
            let mut poll = libc::pollfd { fd, events: libc::POLLOUT, revents: 0 };
            if libc::poll(&mut poll, 1, 100) != 1 {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if let Some(e) = stream.take_error()? {
                return Err(e);
            }
        }
        let _ = stream.set_nodelay(true);
        Ok((stream, note))
    }
}

struct Flow {
    stream: TcpStream,
    _note: PortNote,
    /// Until when iOS may accept it.
    pending: Option<Instant>,
    seq: u32,
    /// What iOS has taken, which is what the PC is told.
    ack: u32,
    /// What the PC still takes.
    credit: u32,
    /// From the PC and not yet taken by iOS: [`WINDOW`] at most, as the PC waits then.
    inbox: Vec<u8>,
    /// The PC has closed it and hears no more of it. Until when iOS may still take the inbox.
    gone: Option<Instant>,
}

#[derive(Default)]
pub(super) struct Mux {
    dir: PathBuf,
    flows: BTreeMap<Ports, Flow>,
    /// The start of a frame whose rest is still to come.
    partial: Vec<u8>,
    /// Frames for the PC, in order.
    pub out: VecDeque<Vec<u8>>,
    /// The mux that the PC asked for: version 1 or 2. 0: it has not asked yet.
    version: u32,
    /// The PC's iPhone software is connected.
    pub active: bool,
    tx: u16,
    rx: u16,
    lines: u8,
}

impl Mux {
    pub fn new(dir: &Path) -> Self {
        Self { dir: dir.into(), ..Self::default() }
    }

    /// The cable is out, or another PC asks. Every connection ends.
    pub fn reset(&mut self) {
        *self = Self::new(&self.dir);
    }

    fn say(&mut self, text: std::fmt::Arguments) {
        if self.lines < LINES {
            self.lines += 1;
            logi!("usb-mux: {text}");
        }
    }

    /// The size of the mux header.
    fn head(&self) -> usize {
        if self.version == 1 {
            8
        } else {
            16
        }
    }

    fn push(&mut self, ports: Ports, seq: u32, ack: u32, flags: u8, data: &[u8]) {
        let size = self.head() + HEADER + data.len();
        let mut packet = Vec::with_capacity(size);
        packet.extend(6u32.to_be_bytes());
        packet.extend((size as u32).to_be_bytes());
        if self.version != 1 {
            packet.extend(MAGIC.to_be_bytes());
            packet.extend(self.tx.to_be_bytes());
            packet.extend(self.rx.to_be_bytes());
            self.tx = self.tx.wrapping_add(1);
        }
        packet.extend(ports.0.to_be_bytes());
        packet.extend(ports.1.to_be_bytes());
        packet.extend(seq.to_be_bytes());
        packet.extend(ack.to_be_bytes());
        packet.extend([0x50, flags]);
        packet.extend(((WINDOW >> 8) as u16).to_be_bytes());
        packet.extend([0; 4]);
        packet.extend(data);
        self.out.push_back(packet);
    }

    /// Something for the PC on a connection that it has not closed.
    fn send(&mut self, ports: Ports, flags: u8, data: &[u8]) {
        let Some(flow) = self.flows.get_mut(&ports).filter(|flow| flow.gone.is_none()) else { return };
        let (seq, ack) = (flow.seq, flow.ack);
        flow.seq = seq.wrapping_add(data.len() as u32 + u32::from(flags & SYN != 0));
        flow.credit = flow.credit.saturating_sub(data.len() as u32);
        self.push(ports, seq, ack, flags, data);
    }

    /// The end of a connection. In good order too the PC hears of it by `RST`, as from an iPhone: Apple's own software
    /// takes no notice of a `FIN`, and its program would wait for ever.
    fn end(&mut self, ports: Ports, why: &str) {
        self.send(ports, RST | ACK, &[]);
        if let Some(flow) = self.flows.remove(&ports) {
            // (both sides count from 1)
            let (up, down) = (flow.ack.wrapping_sub(1), flow.seq.saturating_sub(1));
            self.say(format_args!("TCP {}: {why}, after {up} bytes to iOS and {down} to the PC", ports.0));
        }
    }

    /// Takes what one USB transfer brought: frames, or parts of them.
    pub fn receive(&mut self, bytes: &[u8]) {
        let mut data = std::mem::take(&mut self.partial);
        data.extend_from_slice(bytes);
        let mut at = 0;
        while data.len() - at >= 8 {
            let size = word(&data[at + 4..]) as usize;
            if !(8..=MAX_FRAME).contains(&size) {
                loge!("usb-mux: the PC sent something that is no mux frame ({size} bytes)");
                return;
            }
            if data.len() - at < size {
                break;
            }
            self.frame(&data[at..at + size]);
            at += size;
        }
        data.drain(..at);
        self.partial = data;
    }

    fn frame(&mut self, p: &[u8]) {
        let proto = word(p);
        if proto == 0 && p.len() >= 16 {
            // Apple's own software, on Windows and the Mac, asks for version 1, usbmuxd for version 2. Neither works with
            // a phone that answers a newer one than it asked for.
            let version = word(&p[8..]).clamp(1, 2);
            self.reset();
            self.version = version;
            self.out.push_back([0, 20, version, 0, 0].into_iter().flat_map(u32::to_be_bytes).collect());
            if version == 1 {
                self.begin();
            }
            return;
        }
        let whole = p.len() >= self.head() && (self.version == 1 || self.version == 2 && word(&p[8..]) == MAGIC);
        if whole && self.version == 2 {
            self.rx = short(&p[12..]);
        }
        match proto {
            2 if whole && self.version == 2 => self.begin(),
            6 if whole && self.active && p.len() >= self.head() + HEADER => self.segment(&p[self.head()..]),
            _ => self.say(format_args!("{} bytes of protocol {proto} from the PC mean nothing here", p.len())),
        }
    }

    /// The PC opens connections from now on. Version 2 has a frame of its own for that.
    fn begin(&mut self) {
        logi!("usb-mux: the PC's iPhone software is connected (mux v{})", self.version);
        self.active = true;
        self.flows.clear();
        self.tx = 0;
    }

    /// Takes what follows the mux header.
    fn segment(&mut self, p: &[u8]) {
        let ports = (short(&p[2..]), short(p));
        let (seq, ack, flags) = (word(&p[4..]), word(&p[8..]), p[13]);
        let window = u32::from(short(&p[14..])) << 8;
        let offset = usize::from(p[12] >> 4) * 4;
        if flags & RST != 0 {
            self.closed(ports);
            return;
        }
        if flags & SYN != 0 {
            self.flows.remove(&ports);
            if !self.open(ports, seq.wrapping_add(1), window) {
                self.push(ports, 0, seq.wrapping_add(1), RST | ACK, &[]);
            }
            return;
        }
        let data = if offset < HEADER { None } else { p.get(offset..) };
        let Some(flow) = self.flows.get_mut(&ports).filter(|flow| flow.gone.is_none()) else {
            // The last words of a closed connection need no answer, data does.
            if let Some(data) = data.filter(|data| !data.is_empty()) {
                self.push(ports, ack, seq.wrapping_add(data.len() as u32), RST | ACK, &[]);
            }
            return;
        };
        let expected = flow.ack.wrapping_add(flow.inbox.len() as u32);
        let Some(data) = data.filter(|data| {
            flow.pending.is_none() && (data.is_empty() || seq == expected && flow.inbox.len() + data.len() <= WINDOW)
        }) else {
            loge!("usb-mux: the PC broke the order on TCP {}: reset", ports.0);
            self.end(ports, "ended here");
            return;
        };
        if flags & ACK != 0 {
            let sent = flow.seq.wrapping_sub(ack);
            if sent <= 0x00ff_ffff {
                flow.credit = window.saturating_sub(sent);
            }
        }
        if !data.is_empty() {
            flow.inbox.extend_from_slice(data);
            self.writable(ports);
        }
        if flags & FIN != 0 {
            self.closed(ports);
        }
    }

    /// The PC's program has closed the connection. What it sent before that still reaches iOS.
    fn closed(&mut self, ports: Ports) {
        let Some(flow) = self.flows.get_mut(&ports) else { return };
        flow.gone = Some(Instant::now() + TIMEOUT);
        if flow.inbox.is_empty() {
            self.end(ports, "the PC closed it");
        }
    }

    /// `window`: what the PC takes before it says more. Apple's software for Windows says nothing until it has something
    /// to send, and some services of iOS speak first.
    fn open(&mut self, ports: Ports, ack: u32, window: u32) -> bool {
        if self.flows.len() >= MAX_STREAMS {
            return false;
        }
        let Some(addr) = registered(&self.dir, ports.0) else {
            self.say(format_args!("the PC asks for TCP {}, where lockdownd does not listen: refused", ports.0));
            return false;
        };
        match connect(&self.dir, addr) {
            Ok((stream, note)) => {
                let pending = Some(Instant::now() + TIMEOUT);
                let (inbox, gone) = (Vec::new(), None);
                let flow = Flow { stream, _note: note, pending, seq: 0, ack, credit: window, inbox, gone };
                self.flows.insert(ports, flow);
                true
            }
            Err(e) => {
                loge!("usb-mux: iOS's TCP {}: {e}", ports.0);
                false
            }
        }
    }

    /// iOS has accepted the connection from `msg`'s second port to its first.
    pub fn accepted(&mut self, msg: [u8; 4]) {
        let (port, local) = (short(&msg), short(&msg[2..]));
        let Some((&ports, flow)) = self.flows.iter_mut().find(|((service, _), f)| {
            *service == port && f.pending.is_some() && f.stream.local_addr().is_ok_and(|a| a.port() == local)
        }) else {
            return;
        };
        flow.pending = None;
        self.say(format_args!("iOS accepted the PC's connection to TCP {port}"));
        self.send(ports, SYN | ACK, &[]);
    }

    /// Adds what the connections wait for. Returns the timeout for iOS.
    pub fn interests(&self, fds: &mut Vec<libc::pollfd>, ports: &mut Vec<Ports>) -> i32 {
        let mut timeout = -1;
        for (&key, flow) in &self.flows {
            if let Some(deadline) = flow.pending.or(flow.gone) {
                let t = deadline.saturating_duration_since(Instant::now()).as_millis() as i32 + 1;
                if timeout < 0 || t < timeout {
                    timeout = t;
                }
            }
            if flow.pending.is_some() {
                continue;
            }
            let mut events = 0;
            if flow.credit > 0 && flow.gone.is_none() && self.out.len() < QUEUE {
                events |= libc::POLLIN;
            }
            if !flow.inbox.is_empty() {
                events |= libc::POLLOUT;
            }
            if events != 0 {
                ports.push(key);
                fds.push(libc::pollfd { fd: flow.stream.as_raw_fd(), events, revents: 0 });
            }
        }
        timeout
    }

    pub fn ready(&mut self, ports: Ports, revents: libc::c_short) {
        if revents & libc::POLLOUT != 0 {
            self.writable(ports);
        }
        if revents & !libc::POLLOUT != 0 {
            self.readable(ports);
        }
    }

    pub fn expire(&mut self) {
        let now = Instant::now();
        let late = |flow: &Flow| flow.pending.or(flow.gone).is_some_and(|t| t <= now);
        let late: Vec<_> =
            self.flows.iter().filter(|(_, f)| late(f)).map(|(&key, f)| (key, f.gone.is_some())).collect();
        for (ports, gone) in late {
            let what = if gone { "read the rest of" } else { "accepted" };
            loge!("usb-mux: iOS has not {what} the PC's connection to TCP {} in {TIMEOUT:?}", ports.0);
            self.end(ports, "ended here");
        }
    }

    /// Gives iOS what it takes of the inbox and tells the PC how much that was.
    fn writable(&mut self, ports: Ports) {
        let Some(flow) = self.flows.get_mut(&ports) else { return };
        let mut done = 0;
        let mut broken = false;
        while done < flow.inbox.len() && !broken {
            match flow.stream.write(&flow.inbox[done..]) {
                Ok(n) => {
                    done += n;
                    broken = n == 0;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => broken = e.kind() != io::ErrorKind::Interrupted,
            }
        }
        flow.inbox.drain(..done);
        flow.ack = flow.ack.wrapping_add(done as u32);
        if broken {
            self.end(ports, "iOS takes nothing more");
        } else if flow.gone.is_some() && flow.inbox.is_empty() {
            self.end(ports, "the PC closed it");
        } else {
            self.send(ports, ACK, &[]);
        }
    }

    fn readable(&mut self, ports: Ports) {
        let Some(flow) = self.flows.get_mut(&ports) else { return };
        let mut buf = [0u8; PAYLOAD];
        let limit = PAYLOAD.min(flow.credit as usize);
        if limit == 0 {
            return;
        }
        match flow.stream.read(&mut buf[..limit]) {
            Ok(0) => self.end(ports, "iOS closed it"),
            Ok(n) => self.send(ports, ACK, &buf[..n]),
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
            Err(_) => self.end(ports, "iOS reset it"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mux-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        dir
    }

    fn words(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|word| word.to_be_bytes()).collect()
    }

    /// The PC's port 1 and a port of iOS, with the mux that the PC asks for.
    #[derive(Clone, Copy)]
    struct Pc(u32, u16);

    impl Pc {
        fn frame(self, seq: u32, ack: u32, flags: u8, window: u16, data: &[u8]) -> Vec<u8> {
            let mut mux = Mux { version: self.0, ..Mux::default() };
            mux.push((1, self.1), seq, ack, flags, data);
            let mut frame = mux.out.pop_front().unwrap();
            let at = mux.head() + 14;
            frame[at..at + 2].copy_from_slice(&window.to_be_bytes());
            frame
        }

        /// Its greeting, and the answer to it.
        fn start(self, dir: &Path) -> Mux {
            let mut mux = Mux::new(dir);
            let greeting = words(&[0, 20, self.0, 0, 0]);
            let setup = [words(&[2, 17, MAGIC, 0xffff]), vec![7]].concat();
            for early in [&setup, &self.frame(0, 0, SYN, 512, &[])] {
                mux.receive(early);
                assert!(!mux.active && mux.out.is_empty(), "nothing before the version");
            }
            mux.receive(&greeting);
            assert_eq!(mux.out.pop_front().unwrap(), greeting);
            if self.0 == 2 {
                assert!(!mux.active);
                mux.receive(&setup);
            }
            assert!(mux.active && mux.out.is_empty());
            mux
        }

        /// An open connection: iOS's end, and the mux with sequence numbers of 1.
        fn open(self, dir: &Path, listener: &TcpListener) -> (Mux, TcpStream) {
            let mut mux = self.start(dir);
            mux.receive(&self.frame(0, 0, SYN, 512, &[]));
            assert!(mux.out.is_empty(), "the PC hears nothing before lockdownd has it");
            let (guest, peer) = listener.accept().unwrap();
            assert!(dir.join(format!("peer-4-{}", peer.port())).is_file(), "ikernel can tell whose it is");
            mux.accepted([0; 4]);
            assert!(mux.out.is_empty(), "another connection's accept");
            let ([a, b], [c, d]) = (self.1.to_be_bytes(), peer.port().to_be_bytes());
            mux.accepted([a, b, c, d]);
            assert_eq!(next(&mut mux), Some((0, 1, SYN | ACK, vec![])));
            // Windows says nothing to that.
            if self.0 == 2 {
                mux.receive(&self.frame(1, 1, ACK, 512, &[]));
                assert!(mux.out.is_empty());
            }
            (mux, guest)
        }
    }

    /// (sequence number, acknowledged, flags, data) of the next frame for the PC.
    fn next(mux: &mut Mux) -> Option<(u32, u32, u8, Vec<u8>)> {
        let p = mux.out.pop_front()?;
        assert_eq!(word(&p[4..]) as usize, p.len());
        assert!(p.len() < 16384 && !p.len().is_multiple_of(64), "{} bytes", p.len());
        let p = &p[mux.head()..];
        Some((word(&p[4..]), word(&p[8..]), p[13], p[HEADER..].to_vec()))
    }

    /// A listener as launchd's, on record.
    fn listen(dir: &Path) -> (TcpListener, u16) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let (port, fd) = (listener.local_addr().unwrap().port(), listener.as_raw_fd());
        let inode = fs::read_link(format!("/proc/self/fd/{fd}")).unwrap();
        fs::write(dir.join(format!("listen-4-{port}")), format!("{} {fd} {}", std::process::id(), inode.display()))
            .unwrap();
        (listener, port)
    }

    fn turn(mux: &mut Mux) {
        let (mut fds, mut ports) = (Vec::new(), Vec::new());
        mux.interests(&mut fds, &mut ports);
        // SAFETY: the array lives through the call.
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, 1000) };
        for (fd, &key) in fds.iter().zip(&ports) {
            if fd.revents != 0 {
                mux.ready(key, fd.revents);
            }
        }
    }

    /// Apple's service on Windows opens with version 1, an older usbmuxd with the same, and wants no newer one back.
    #[test]
    fn a_pc_gets_the_version_it_asks_for_and_none_that_is_newer_than_ours() {
        let mut mux = Mux::default();
        for (asked, minor, got) in [(1, 0, 1), (2, 0, 2), (1, 8, 1), (3, 0, 2), (0, 0, 1)] {
            mux.receive(&words(&[0, 20, asked, minor, 0]));
            assert_eq!(mux.out.pop_front().unwrap(), words(&[0, 20, got, 0, 0]));
            assert_eq!((mux.active, mux.head()), (got == 1, if got == 1 { 8 } else { 16 }));
        }
        mux.receive(&words(&[0, 16, 1, 0]));
        assert_eq!(mux.out.pop_front().unwrap().len(), 20, "without the last word, as some send it");
        mux.receive(&words(&[0, 12, 2]));
        assert!(mux.out.is_empty() && mux.active, "no greeting");
    }

    #[test]
    fn unknown_and_malformed_never_connect() {
        let dir = folder("unknown");
        for pc in [Pc(1, 5555), Pc(2, 5555)] {
            let mut mux = pc.start(&dir);
            let syn = pc.frame(0, 0, SYN, 512, &[]);
            for i in 0..syn.len() {
                mux.receive(&syn[i..=i]);
                assert_eq!(mux.out.is_empty(), i + 1 < syn.len(), "a frame in pieces is one frame");
            }
            assert_eq!(next(&mut mux), Some((0, 1, RST | ACK, vec![])));
            let mut short_header = syn.clone();
            short_header[mux.head() + 12] = 0;
            mux.receive(&short_header);
            assert_eq!(next(&mut mux).unwrap().2, RST | ACK);
            mux.receive(&pc.frame(9, 9, ACK, 512, b"late"));
            assert_eq!(next(&mut mux), Some((9, 13, RST | ACK, vec![])));
            for flags in [ACK, FIN | ACK, RST] {
                mux.receive(&pc.frame(9, 9, flags, 512, &[]));
                assert!(mux.out.is_empty(), "no answer to the end of a closed connection");
            }
            assert!(mux.flows.is_empty());
            // No frame: forgotten, and the next one counts again.
            mux.receive(&[0xff; 40]);
            mux.receive(&syn);
            assert_eq!(next(&mut mux).unwrap().2, RST | ACK);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn wait_for_real_accept_relay_bidirectionally_then_refuse_stale_fd() {
        let dir = folder("relay");
        for version in [1, 2] {
            let (listener, port) = listen(&dir);
            let pc = Pc(version, port);
            let (mut mux, mut guest) = pc.open(&dir, &listener);
            // iOS may speak first: the PC's first frame has said how much it takes.
            guest.write_all(b"hello").unwrap();
            turn(&mut mux);
            assert_eq!(next(&mut mux), Some((1, 1, ACK, b"hello".to_vec())));
            // Two frames in one transfer, the second one cut.
            let (first, second) = (pc.frame(1, 6, ACK, 512, b"\x16\x03"), pc.frame(3, 6, ACK, 0, b"\x01\0"));
            mux.receive(&[&first[..], &second[..20]].concat());
            assert_eq!(next(&mut mux), Some((6, 3, ACK, vec![])));
            mux.receive(&second[20..]);
            assert_eq!(next(&mut mux), Some((6, 5, ACK, vec![])));
            let mut raw = [0u8; 4];
            guest.read_exact(&mut raw).unwrap();
            assert_eq!(&raw, b"\x16\x03\x01\0");
            guest.write_all(b"opaque").unwrap();
            turn(&mut mux);
            assert!(mux.out.is_empty(), "its window is closed");
            mux.receive(&pc.frame(5, 6, ACK, 512, &[]));
            turn(&mut mux);
            assert_eq!(next(&mut mux), Some((6, 5, ACK, b"opaque".to_vec())));
            // iOS closes in good order, and our port is given back.
            let ours = guest.peer_addr().unwrap().port();
            drop(guest);
            turn(&mut mux);
            assert_eq!(next(&mut mux), Some((12, 5, RST | ACK, vec![])));
            assert!(mux.flows.is_empty() && !dir.join(format!("peer-4-{ours}")).exists());
            drop(listener);
            mux.receive(&pc.frame(0, 0, SYN, 512, &[]));
            assert_eq!(next(&mut mux).unwrap().2, RST | ACK, "the record outlived its socket");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    /// An app's file: the PC is faster than iOS, which reads nothing for a while.
    #[test]
    fn a_large_upload_waits_for_ios_and_arrives_whole() {
        let dir = folder("upload");
        let (listener, port) = listen(&dir);
        let file: Vec<u8> = (0..40_000_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
        // The largest frames: of Apple's service for Windows, and of usbmuxd.
        for (pc, largest) in [(Pc(1, port), 0x7ffc - 28), (Pc(2, port), 48 * 1024 - 36)] {
            let (mut mux, mut guest) = pc.open(&dir, &listener);
            let (mut sent, mut acked, mut waits) = (0usize, 0usize, 0);
            let mut reader: Option<std::thread::JoinHandle<Vec<u8>>> = None;
            while acked < file.len() {
                // No more than the window allows beyond what is acknowledged.
                let n = largest.min(file.len() - sent).min(WINDOW - (sent - acked));
                if n > 0 {
                    mux.receive(&pc.frame(1 + sent as u32, 1, ACK, 512, &file[sent..sent + n]));
                    sent += n;
                } else {
                    waits += 1;
                    // Full: only now does iOS start to read.
                    if reader.is_none() {
                        let mut guest = guest.try_clone().unwrap();
                        let size = file.len();
                        reader = Some(std::thread::spawn(move || {
                            let mut all = vec![0; size];
                            guest.read_exact(&mut all).unwrap();
                            all
                        }));
                    }
                    turn(&mut mux);
                }
                while let Some((_, ack, flags, data)) = next(&mut mux) {
                    assert!(flags == ACK && data.is_empty(), "flags {flags}");
                    acked = ack as usize - 1;
                }
            }
            assert!(waits > 0 && reader.unwrap().join().unwrap() == file);
            // The PC closes right behind its last bytes.
            mux.receive(&pc.frame(1 + sent as u32, 1, FIN | ACK, 512, b"end"));
            assert_eq!(next(&mut mux), Some((1, 1 + sent as u32 + 3, ACK, vec![])));
            assert!(mux.out.is_empty() && mux.flows.is_empty());
            let mut rest = Vec::new();
            guest.read_to_end(&mut rest).unwrap();
            assert_eq!(rest, b"end");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    /// A PC's program that sends and closes: its service sends `RST` at once, with much on the way to iOS.
    #[test]
    fn what_the_pc_sent_before_it_closed_still_reaches_ios() {
        let dir = folder("closed");
        let (listener, port) = listen(&dir);
        for (pc, reads) in [(Pc(1, port), true), (Pc(2, port), true), (Pc(1, port), false)] {
            let (mut mux, mut guest) = pc.open(&dir, &listener);
            let (mut sent, mut acked) = (0u32, 0u32);
            while sent - acked < WINDOW as u32 {
                mux.receive(&pc.frame(1 + sent, 1, ACK, 512, &[sent as u8; 1024]));
                sent += 1024;
                acked = next(&mut mux).unwrap().1 - 1;
            }
            mux.receive(&pc.frame(1 + sent, 1, RST, 0, &[]));
            let timeout = mux.interests(&mut Vec::new(), &mut Vec::new());
            assert!(mux.flows.len() == 1 && (20_000..=30_001).contains(&timeout), "{timeout}");
            if reads {
                let reader = std::thread::spawn(move || {
                    let mut all = Vec::new();
                    guest.read_to_end(&mut all).unwrap();
                    all
                });
                while !mux.flows.is_empty() {
                    turn(&mut mux);
                }
                let got = reader.join().unwrap();
                assert!(
                    got.len() == sent as usize && got.iter().zip(0u32..).all(|(&b, i)| b == (i / 1024 * 1024) as u8)
                );
            } else {
                mux.expire();
                assert_eq!(mux.flows.len(), 1);
                mux.flows.values_mut().next().unwrap().gone = Some(Instant::now());
                mux.expire();
                assert!(mux.flows.is_empty(), "iOS has had its time");
            }
            assert!(mux.out.is_empty(), "the PC has forgotten the connection");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn data_out_of_order_or_beyond_the_window_ends_the_connection() {
        let dir = folder("order");
        let (listener, port) = listen(&dir);
        for (pc, gap) in [(Pc(1, port), true), (Pc(1, port), false), (Pc(2, port), true), (Pc(2, port), false)] {
            let (mut mux, _guest) = pc.open(&dir, &listener);
            if gap {
                mux.receive(&pc.frame(2, 1, ACK, 512, b"gap"));
            } else {
                // iOS takes nothing any more, and the window fills up.
                mux.flows.values_mut().next().unwrap().inbox = vec![0; WINDOW - 1000];
                mux.receive(&pc.frame(1 + WINDOW as u32 - 1000, 1, ACK, 512, &[0; 60_000]));
            }
            assert_eq!(next(&mut mux), Some((1, 1, RST | ACK, vec![])));
            assert!(mux.out.is_empty() && mux.flows.is_empty());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_listener_that_never_accepts_times_out() {
        let dir = folder("late");
        let (_listener, port) = listen(&dir);
        for pc in [Pc(1, port), Pc(2, port)] {
            let mut mux = pc.start(&dir);
            mux.receive(&pc.frame(0, 0, SYN, 512, &[]));
            let timeout = mux.interests(&mut Vec::new(), &mut Vec::new());
            assert!((20_000..=30_001).contains(&timeout), "{timeout}");
            mux.expire();
            assert!(mux.out.is_empty() && mux.flows.len() == 1);
            mux.flows.values_mut().next().unwrap().pending = Some(Instant::now());
            mux.expire();
            assert_eq!(next(&mut mux), Some((0, 1, RST | ACK, vec![])));
            assert!(mux.flows.is_empty());
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
