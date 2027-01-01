// SPDX-License-Identifier: MIT
//! Device half of USB mux v2: frames of a mux header and a TCP header, network byte order.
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
const MAGIC: u32 = 0xfeedface;
const FIN: u8 = 1;
const SYN: u8 = 2;
const RST: u8 = 4;
const ACK: u8 = 16;
const HEADER: usize = 36;
/// How long iOS may take to accept. launchd starts lockdownd for the first connection, in a busy boot too.
const TIMEOUT: Duration = Duration::from_secs(30);
/// So many lines in the log about single connections of one PC. Some programs open hundreds.
const LINES: u8 = 30;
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
    /// The PC has closed it. It goes with the last byte of the inbox.
    closing: bool,
}

#[derive(Default)]
pub(super) struct Mux {
    dir: PathBuf,
    flows: BTreeMap<Ports, Flow>,
    /// The start of a frame whose rest is still to come.
    partial: Vec<u8>,
    /// Frames for the PC, in order.
    pub out: VecDeque<Vec<u8>>,
    version: bool,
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

    fn push(&mut self, ports: Ports, seq: u32, ack: u32, flags: u8, data: &[u8]) {
        let mut packet = Vec::with_capacity(HEADER + data.len());
        packet.extend(6u32.to_be_bytes());
        packet.extend(((HEADER + data.len()) as u32).to_be_bytes());
        packet.extend(MAGIC.to_be_bytes());
        packet.extend(self.tx.to_be_bytes());
        packet.extend(self.rx.to_be_bytes());
        self.tx = self.tx.wrapping_add(1);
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

    /// Something for the PC on a connection.
    fn send(&mut self, ports: Ports, flags: u8, data: &[u8]) {
        let Some(flow) = self.flows.get_mut(&ports) else { return };
        let (seq, ack) = (flow.seq, flow.ack);
        flow.seq = seq.wrapping_add(data.len() as u32 + u32::from(flags & SYN != 0));
        flow.credit = flow.credit.saturating_sub(data.len() as u32);
        self.push(ports, seq, ack, flags, data);
    }

    /// The end of a connection: `FIN` in good order, `RST` otherwise.
    fn end(&mut self, ports: Ports, flag: u8) {
        self.send(ports, flag | ACK, &[]);
        self.flows.remove(&ports);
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
        if proto == 0 && p.len() >= 20 && word(&p[8..]) >= 2 {
            self.reset();
            self.version = true;
            self.out.push_back([0u32, 20, 2, 0, 0].into_iter().flat_map(u32::to_be_bytes).collect());
            return;
        }
        if !self.version || p.len() < 16 || word(&p[8..]) != MAGIC {
            return;
        }
        self.rx = short(&p[12..]);
        if proto == 2 {
            logi!("usb-mux: the PC's iPhone software is connected (mux v2)");
            self.active = true;
            self.flows.clear();
            self.tx = 0;
        } else if proto == 6 && self.active && p.len() >= HEADER {
            self.segment(p);
        }
    }

    fn segment(&mut self, p: &[u8]) {
        let ports = (short(&p[18..]), short(&p[16..]));
        let (seq, ack, flags) = (word(&p[20..]), word(&p[24..]), p[29]);
        let window = u32::from(short(&p[30..])) << 8;
        let offset = 16 + usize::from(p[28] >> 4) * 4;
        if flags & RST != 0 {
            self.flows.remove(&ports);
            return;
        }
        if flags & SYN != 0 {
            self.flows.remove(&ports);
            if !self.open(ports, seq.wrapping_add(1)) {
                self.push(ports, 0, seq.wrapping_add(1), RST | ACK, &[]);
            }
            return;
        }
        let data = if offset < HEADER { None } else { p.get(offset..) };
        let Some(flow) = self.flows.get_mut(&ports) else {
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
            self.end(ports, RST);
            return;
        };
        if flags & ACK != 0 {
            let sent = flow.seq.wrapping_sub(ack);
            if sent <= 0x00ff_ffff {
                flow.credit = window.saturating_sub(sent);
            }
        }
        flow.closing |= flags & FIN != 0;
        if !data.is_empty() || flow.closing {
            flow.inbox.extend_from_slice(data);
            self.writable(ports);
        }
    }

    fn open(&mut self, ports: Ports, ack: u32) -> bool {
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
                let (inbox, closing) = (Vec::new(), false);
                self.flows.insert(ports, Flow { stream, _note: note, pending, seq: 0, ack, credit: 0, inbox, closing });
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

    /// Adds what the connections wait for. Returns the timeout for iOS's accept.
    pub fn interests(&self, fds: &mut Vec<libc::pollfd>, ports: &mut Vec<Ports>) -> i32 {
        let mut timeout = -1;
        for (&key, flow) in &self.flows {
            if let Some(deadline) = flow.pending {
                let t = deadline.saturating_duration_since(Instant::now()).as_millis() as i32 + 1;
                if timeout < 0 || t < timeout {
                    timeout = t;
                }
                continue;
            }
            let mut events = 0;
            if flow.credit > 0 && !flow.closing && self.out.len() < QUEUE {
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
        let late: Vec<_> =
            self.flows.iter().filter(|(_, f)| f.pending.is_some_and(|t| t <= now)).map(|(&key, _)| key).collect();
        for ports in late {
            loge!("usb-mux: iOS has not accepted the PC's connection to TCP {} in {TIMEOUT:?}", ports.0);
            self.end(ports, RST);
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
            self.end(ports, RST);
        } else if flow.closing && flow.inbox.is_empty() {
            flow.ack = flow.ack.wrapping_add(1);
            self.end(ports, FIN);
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
            Ok(0) => self.end(ports, FIN),
            Ok(n) => self.send(ports, ACK, &buf[..n]),
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
            Err(_) => self.end(ports, RST),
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

    fn start(dir: &Path) -> Mux {
        let mut mux = Mux::new(dir);
        let version: Vec<_> = [0u32, 20, 2, 0, 0].into_iter().flat_map(u32::to_be_bytes).collect();
        let mut setup: Vec<_> = [2u32, 17, MAGIC, 0xffff].into_iter().flat_map(u32::to_be_bytes).collect();
        setup.push(7);
        mux.receive(&setup);
        assert!(!mux.active && mux.out.is_empty(), "nothing before the version");
        mux.receive(&version);
        assert_eq!(mux.out.pop_front().unwrap(), version);
        assert!(!mux.active);
        mux.receive(&setup);
        assert!(mux.active && mux.out.is_empty());
        mux
    }

    /// A frame of the PC on its port 1.
    fn pc(port: u16, seq: u32, ack: u32, flags: u8, window: u16, data: &[u8]) -> Vec<u8> {
        let mut mux = Mux::default();
        mux.push((1, port), seq, ack, flags, data);
        let mut frame = mux.out.pop_front().unwrap();
        frame[30..32].copy_from_slice(&window.to_be_bytes());
        frame
    }

    /// (sequence number, acknowledged, flags, data) of the next frame for the PC.
    fn next(mux: &mut Mux) -> Option<(u32, u32, u8, Vec<u8>)> {
        let p = mux.out.pop_front()?;
        assert_eq!(word(&p[4..]) as usize, p.len());
        assert!(p.len() < 16384 && !p.len().is_multiple_of(64), "{} bytes", p.len());
        Some((word(&p[20..]), word(&p[24..]), p[29], p[HEADER..].to_vec()))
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

    /// An open connection: iOS's end, and the mux with sequence numbers of 1.
    fn open(dir: &Path, listener: &TcpListener, port: u16) -> (Mux, TcpStream) {
        let mut mux = start(dir);
        mux.receive(&pc(port, 0, 0, SYN, 512, &[]));
        assert!(mux.out.is_empty(), "the PC hears nothing before lockdownd has it");
        let (guest, peer) = listener.accept().unwrap();
        assert!(dir.join(format!("peer-4-{}", peer.port())).is_file(), "ikernel can tell whose it is");
        mux.accepted([0; 4]);
        assert!(mux.out.is_empty(), "another connection's accept");
        let ([a, b], [c, d]) = (port.to_be_bytes(), peer.port().to_be_bytes());
        mux.accepted([a, b, c, d]);
        assert_eq!(next(&mut mux), Some((0, 1, SYN | ACK, vec![])));
        mux.receive(&pc(port, 1, 1, ACK, 512, &[]));
        assert!(mux.out.is_empty());
        (mux, guest)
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

    #[test]
    fn unknown_and_malformed_never_connect() {
        let dir = folder("unknown");
        let mut mux = start(&dir);
        let syn = pc(5555, 0, 0, SYN, 512, &[]);
        for i in 0..syn.len() {
            mux.receive(&syn[i..=i]);
            assert_eq!(mux.out.is_empty(), i + 1 < syn.len(), "a frame in pieces is one frame");
        }
        assert_eq!(next(&mut mux), Some((0, 1, RST | ACK, vec![])));
        let mut short_header = syn.clone();
        short_header[28] = 0;
        mux.receive(&short_header);
        assert_eq!(next(&mut mux).unwrap().2, RST | ACK);
        mux.receive(&pc(5555, 9, 9, ACK, 512, b"late"));
        assert_eq!(next(&mut mux), Some((9, 13, RST | ACK, vec![])));
        for flags in [ACK, FIN | ACK, RST] {
            mux.receive(&pc(5555, 9, 9, flags, 512, &[]));
            assert!(mux.out.is_empty(), "no answer to the end of a closed connection");
        }
        assert!(mux.flows.is_empty());
        // No frame: forgotten, and the next one counts again.
        mux.receive(&[0xff; 40]);
        mux.receive(&syn);
        assert_eq!(next(&mut mux).unwrap().2, RST | ACK);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn wait_for_real_accept_relay_bidirectionally_then_refuse_stale_fd() {
        let dir = folder("relay");
        let (listener, port) = listen(&dir);
        let (mut mux, mut guest) = open(&dir, &listener, port);
        // Two frames in one transfer, the second one cut.
        let (first, second) = (pc(port, 1, 1, ACK, 512, b"\x16\x03"), pc(port, 3, 1, ACK, 0, b"\x01\0"));
        mux.receive(&[&first[..], &second[..20]].concat());
        assert_eq!(next(&mut mux), Some((1, 3, ACK, vec![])));
        mux.receive(&second[20..]);
        assert_eq!(next(&mut mux), Some((1, 5, ACK, vec![])));
        let mut raw = [0u8; 4];
        guest.read_exact(&mut raw).unwrap();
        assert_eq!(&raw, b"\x16\x03\x01\0");
        guest.write_all(b"opaque").unwrap();
        turn(&mut mux);
        assert!(mux.out.is_empty(), "its window is closed");
        mux.receive(&pc(port, 5, 1, ACK, 512, &[]));
        turn(&mut mux);
        assert_eq!(next(&mut mux), Some((1, 5, ACK, b"opaque".to_vec())));
        // iOS closes in good order, and our port is given back.
        let ours = guest.peer_addr().unwrap().port();
        drop(guest);
        turn(&mut mux);
        assert_eq!(next(&mut mux), Some((7, 5, FIN | ACK, vec![])));
        assert!(mux.flows.is_empty() && !dir.join(format!("peer-4-{ours}")).exists());
        drop(listener);
        mux.receive(&pc(port, 0, 0, SYN, 512, &[]));
        assert_eq!(next(&mut mux).unwrap().2, RST | ACK, "the record outlived its socket");
        fs::remove_dir_all(dir).unwrap();
    }

    /// An app's file: the PC is faster than iOS, which reads nothing for a while.
    #[test]
    fn a_large_upload_waits_for_ios_and_arrives_whole() {
        let dir = folder("upload");
        let (listener, port) = listen(&dir);
        let (mut mux, mut guest) = open(&dir, &listener, port);
        let file: Vec<u8> = (0..40_000_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
        let (mut sent, mut acked, mut waits) = (0usize, 0usize, 0);
        let mut reader: Option<std::thread::JoinHandle<Vec<u8>>> = None;
        while acked < file.len() {
            // As usbmuxd: no more than the window allows beyond what is acknowledged.
            let n = (48 * 1024 - HEADER).min(file.len() - sent).min(WINDOW - (sent - acked));
            if n > 0 {
                mux.receive(&pc(port, 1 + sent as u32, 1, ACK, 512, &file[sent..sent + n]));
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
        mux.receive(&pc(port, 1 + sent as u32, 1, FIN | ACK, 512, b"end"));
        assert_eq!(next(&mut mux), Some((1, 1 + sent as u32 + 3 + 1, FIN | ACK, vec![])));
        let mut rest = Vec::new();
        guest.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"end");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn data_out_of_order_or_beyond_the_window_ends_the_connection() {
        let dir = folder("order");
        let (listener, port) = listen(&dir);
        for bad in [pc(port, 2, 1, ACK, 512, b"gap"), pc(port, 1, 1, ACK, 512, &[0; 60_000])] {
            let (mut mux, _guest) = open(&dir, &listener, port);
            if word(&bad[4..]) > 1000 {
                // iOS takes nothing any more, and the window fills up.
                mux.flows.values_mut().next().unwrap().inbox = vec![0; WINDOW - 1000];
                mux.receive(&pc(port, 1 + WINDOW as u32 - 1000, 1, ACK, 512, &[0; 60_000]));
            } else {
                mux.receive(&bad);
            }
            assert_eq!(mux.out.pop_back().unwrap()[29], RST | ACK);
            assert!(mux.flows.is_empty());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_listener_that_never_accepts_times_out() {
        let dir = folder("late");
        let (_listener, port) = listen(&dir);
        let mut mux = start(&dir);
        mux.receive(&pc(port, 0, 0, SYN, 512, &[]));
        let timeout = mux.interests(&mut Vec::new(), &mut Vec::new());
        assert!((20_000..=30_001).contains(&timeout), "{timeout}");
        mux.expire();
        assert!(mux.out.is_empty() && mux.flows.len() == 1);
        mux.flows.values_mut().next().unwrap().pending = Some(Instant::now());
        mux.expire();
        assert_eq!(next(&mut mux), Some((0, 1, RST | ACK, vec![])));
        assert!(mux.flows.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
