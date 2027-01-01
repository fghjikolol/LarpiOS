// SPDX-License-Identifier: MIT
//! The iPhone link with something at both ends: iOS's lockdownd is a stand-in, the PC a few frames, [`Apple`] or, where
//! Linux has a virtual cable (`dummy_hcd`), the real usbmuxd and the tools of libimobiledevice (docs/usb.md, "Tests").
use super::*;
use std::collections::VecDeque;
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

pub(super) const SERIAL: &str = "00008150000123456789ABCD";
pub(super) const UDID: &str = "00008150-000123456789ABCD";

pub(super) fn until<T>(what: &str, seconds: u64, mut test: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(seconds);
    loop {
        if let Some(value) = test() {
            return value;
        }
        assert!(Instant::now() < end, "not in {seconds} s: {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

/// What ikernel does when iOS listens: the device's ID with lockdownd's port, then the record of the listener.
pub(super) fn ios_listens(dir: &Path, (port, record): &(u16, String)) {
    if *port == LOCKDOWN {
        fs::write(dir.join("udid"), SERIAL).unwrap();
    }
    fs::write(dir.join(format!("listen-4-{port}")), record).unwrap();
}

/// A service of iOS on a port, and ikernel's record of it. It says what it accepts in `dir`.
pub(super) fn service(dir: &Path, port: u16, serve: fn(TcpStream)) -> (u16, String) {
    let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let fd = listener.as_raw_fd();
    let inode = fs::read_link(format!("/proc/self/fd/{fd}")).unwrap();
    let record = format!("{} {fd} {}", std::process::id(), inode.display());
    let dir = dir.to_owned();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            // lockdownd has it, as ikernel says after the accept.
            let peer = stream.peer_addr().unwrap().port();
            assert!(dir.join(format!("peer-4-{peer}")).exists(), "lockdownd refuses a stranger");
            let note = [port.to_be_bytes(), peer.to_be_bytes()].concat();
            UnixDatagram::unbound().unwrap().send_to(&note, dir.join("accepted")).unwrap();
            thread::spawn(move || serve(stream));
        }
    });
    (port, record)
}

/// lockdownd for one connection: says what it is, and the device's name.
pub(super) fn lockdownd(mut stream: TcpStream) {
    let mut size = [0; 4];
    while stream.read_exact(&mut size).is_ok() {
        let mut request = vec![0; u32::from_be_bytes(size) as usize];
        stream.read_exact(&mut request).unwrap();
        let request = String::from_utf8_lossy(&request).into_owned();
        let field = |key: &str| {
            let rest = request.split(&format!("<key>{key}</key>")).nth(1)?;
            Some(rest.split("<string>").nth(1)?.split("</string>").next()?.to_owned())
        };
        let (kind, name) = (field("Request").unwrap(), field("Key").unwrap_or_default());
        println!("lockdownd: {kind} {name}");
        let answer = match (kind.as_str(), name.as_str()) {
            ("QueryType", _) => "<key>Type</key><string>com.apple.mobile.lockdown</string>",
            (_, "DeviceName") => "<key>Value</key><string>The cable test</string>",
            (_, "UniqueDeviceID") => "<key>Value</key><string>00008150-000123456789ABCD</string>",
            _ => "<key>Error</key><string>MissingValue</string>",
        };
        let reply = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict><key>Request</key>\
             <string>{kind}</string>{answer}</dict></plist>"
        );
        stream.write_all(&(reply.len() as u32).to_be_bytes()).unwrap();
        stream.write_all(reply.as_bytes()).unwrap();
    }
}

pub(super) fn pattern(i: u32) -> u8 {
    (i.wrapping_mul(2_654_435_761) >> 24) as u8
}

/// A service for files: takes one (its size first), says what it got, and sends one of the same size.
pub(super) fn files(mut stream: TcpStream) {
    let mut size = [0; 4];
    if stream.read_exact(&mut size).is_err() {
        return;
    }
    let size = u32::from_be_bytes(size);
    let (mut at, mut same, mut buf) = (0, true, vec![0; 1 << 16]);
    while at < size {
        let n = match stream.read(&mut buf) {
            Ok(n) if n > 0 => n,
            _ => return, // the cable came out
        };
        same &= buf[..n].iter().zip(at..).all(|(&b, i)| b == pattern(i));
        at += n as u32;
        // iOS is slower than the cable.
        if at % 7 == 0 {
            thread::sleep(Duration::from_micros(300));
        }
    }
    let _ = stream.write_all(&[u8::from(same)]);
    let _ = stream.write_all(&(0..size).map(pattern).collect::<Vec<_>>());
}

/// A service that speaks first, and more than a PC takes at once. Then it closes.
pub(super) fn speaker(mut stream: TcpStream) {
    let _ = stream.write_all(&(0..SPEECH).map(pattern).collect::<Vec<_>>());
}
pub(super) const SPEECH: u32 = 300_000;

/// A slow service that listens until the PC closes, and says in [`HEARD`] how many bytes that were, all in order.
pub(super) fn listener(mut stream: TcpStream) {
    let (mut at, mut buf) = (0u32, vec![0; 5000]);
    while let Ok(n @ 1..) = stream.read(&mut buf) {
        assert!(buf[..n].iter().zip(at..).all(|(&b, i)| b == pattern(i)));
        at += n as u32;
        thread::sleep(Duration::from_micros(200));
    }
    HEARD.fetch_add(at, Ordering::Relaxed);
}
pub(super) static HEARD: AtomicU32 = AtomicU32::new(0);

pub(super) fn words(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_be_bytes()).collect()
}

pub(super) fn word(p: &[u8]) -> u32 {
    u32::from_be_bytes(p[..4].try_into().unwrap())
}

/// A PC's end of the two endpoints.
pub(super) trait Pipe {
    fn send(&self, transfer: &[u8]);
    /// One transfer, or none within `timeout`.
    fn receive(&self, timeout: Duration) -> Option<Vec<u8>>;
}

/// A connection of a PC with Apple's own software, by the rules that its service for Windows (540.0) goes by. It is
/// stricter than usbmuxd: version 1 and no other, one frame in each transfer, exactly the flags it expects, and nothing
/// out of order or beyond what it allowed. What it would not hear, or would close a connection for, fails the test.
struct Apple<'a> {
    pipe: &'a dyn Pipe,
    ports: u32, // the PC's, and iOS's
    /// The number of the next byte to iOS, and the first one that iOS does not take yet.
    next: u32,
    limit: u32,
    /// The number of the next byte from iOS.
    expected: u32,
    /// What the PC's program has not read.
    unread: Vec<u8>,
    over: bool,
}

impl<'a> Apple<'a> {
    const WINDOW: usize = 0x20000;

    fn greet(pipe: &dyn Pipe) {
        pipe.send(&words(&[0, 20, 1, 0, 0]));
        let reply = pipe.receive(Duration::from_secs(10)).expect("no answer: the phone is never listed");
        assert!(reply.len() >= 16 && reply[..16] == words(&[0, reply.len() as u32, 1, 0]), "{reply:?}");
    }

    fn connect(pipe: &'a dyn Pipe, ours: u16, port: u16) -> Self {
        let ports = u32::from(ours) << 16 | u32::from(port);
        let mut it = Self { pipe, ports, next: 0, limit: 0, expected: 0, unread: Vec::new(), over: false };
        it.send(0x02, &[]);
        it.next = 1;
        let tcp = it.hear(Duration::from_secs(10)).expect("no answer to a connection");
        assert_eq!((tcp[13], tcp.len()), (0x12, 20), "anything but SYN and ACK is a refusal");
        it.limit = word(&tcp[8..]) + (u32::from(tcp[14]) << 16 | u32::from(tcp[15]) << 8);
        it.expected = word(&tcp[4..]) + 1;
        // Nothing is said to that.
        it
    }

    fn send(&mut self, flags: u8, data: &[u8]) {
        let size = 28 + data.len() as u32;
        let window = (Self::WINDOW - self.unread.len()) as u32 >> 8;
        let head = words(&[
            6,
            size,
            self.ports,
            self.next,
            self.expected,
            0x5000_0000 | u32::from(flags) << 16 | window,
            size,
        ]);
        self.pipe.send(&[&head[..], data].concat());
        self.next = self.next.wrapping_add(data.len() as u32);
    }

    /// The TCP part of the next frame for this connection. The last words on an earlier one are no matter.
    fn hear(&self, timeout: Duration) -> Option<Vec<u8>> {
        loop {
            let frame = self.pipe.receive(timeout)?;
            let whole = frame.len() >= 28 && word(&frame) == 6 && word(&frame[4..]) as usize == frame.len();
            assert!(whole, "a transfer that is not one frame: {} bytes, {:?}", frame.len(), &frame[..8]);
            if word(&frame[8..]) == self.ports.rotate_left(16) {
                return Some(frame[8..].to_vec());
            }
        }
    }

    /// Takes what the phone says next. False: nothing within `timeout`.
    fn take(&mut self, timeout: Duration) -> bool {
        let Some(tcp) = self.hear(timeout) else { return false };
        if tcp[13] & 4 != 0 {
            self.over = true;
            return true;
        }
        assert_eq!(tcp[13], 0x10, "no other flags are heard");
        assert_eq!(word(&tcp[4..]), self.expected, "out of order");
        self.limit = word(&tcp[8..]) + (u32::from(tcp[14]) << 16 | u32::from(tcp[15]) << 8);
        self.unread.extend_from_slice(&tcp[20..]);
        self.expected = self.expected.wrapping_add(tcp.len() as u32 - 20);
        assert!(self.unread.len() <= Self::WINDOW, "more than it allowed");
        true
    }

    /// What the PC's program writes.
    fn write(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            let n = (self.limit.wrapping_sub(self.next) as usize).min(0x7ffc - 28).min(data.len());
            if n == 0 {
                assert!(self.take(Duration::from_secs(10)) && !self.over, "iOS takes nothing more");
                continue;
            }
            self.send(0x10, &data[..n]);
            data = &data[n..];
        }
    }

    /// What the PC's program reads.
    fn read(&mut self, size: usize) -> Vec<u8> {
        let mut all = Vec::with_capacity(size);
        while all.len() < size {
            if self.unread.is_empty() {
                assert!(!self.over && self.take(Duration::from_secs(10)), "only {} of {size} bytes", all.len());
                continue;
            }
            let n = self.unread.len().min(size - all.len());
            all.extend(self.unread.drain(..n));
            self.send(0x10, &[]);
        }
        all
    }

    /// The program closes.
    fn close(mut self) {
        if !self.over {
            self.send(0x04, &[]);
        }
    }
}

/// Everything that Apple's service does with a phone: `ports` are lockdownd's and those of [`files`], [`speaker`] and
/// [`listener`].
fn apple_works_with_it(pipe: &dyn Pipe, ports: [u16; 4], size: u32) {
    let data: Vec<u8> = (0..size).map(pattern).collect();
    Apple::greet(pipe);
    // It asks lockdownd who the phone is, and lists the phone then.
    let mut lockdownd = Apple::connect(pipe, 1, ports[0]);
    for (key, answer) in [("DeviceName", "The cable test"), ("UniqueDeviceID", UDID)] {
        let ask = format!("<key>Key</key><string>{key}</string><key>Request</key><string>GetValue</string>");
        lockdownd.write(&[&(ask.len() as u32).to_be_bytes()[..], ask.as_bytes()].concat());
        let size = word(&lockdownd.read(4));
        assert!(String::from_utf8(lockdownd.read(size as usize)).unwrap().contains(answer));
    }
    lockdownd.close();
    // A large file goes there and back.
    let mut service = Apple::connect(pipe, 2, ports[1]);
    service.write(&size.to_be_bytes());
    service.write(&data);
    assert!(service.read(1) == [1] && service.read(size as usize) == data);
    while !service.over {
        assert!(service.take(Duration::from_secs(10)), "the service has closed, and the program never hears of it");
    }
    // The phone speaks first, and the program does not read at once.
    let mut service = Apple::connect(pipe, 3, ports[2]);
    while service.unread.len() < Apple::WINDOW {
        assert!(service.take(Duration::from_secs(10)), "only {} bytes", service.unread.len());
    }
    assert!(!service.take(Duration::from_millis(200)), "nothing more before the program has read something");
    assert!(service.read(SPEECH as usize) == data[..SPEECH as usize]);
    service.close();
    // The program closes behind its last bytes.
    let (before, mut service) = (HEARD.load(Ordering::Relaxed), Apple::connect(pipe, 4, ports[3]));
    service.write(&data);
    service.close();
    until("iOS has all that the PC sent", 60, || (HEARD.load(Ordering::Relaxed) == before + size).then_some(()));
    while pipe.receive(Duration::from_millis(100)).is_some() {}
}

/// The transfers from and to the PC as datagrams.
pub(super) struct Sockets {
    pub input: UnixDatagram,
    pub output: UnixDatagram,
}

impl Link for Sockets {
    fn fd(&self) -> std::os::fd::RawFd {
        self.input.as_raw_fd()
    }
    fn begin(&mut self) -> usize {
        64
    }
    fn go(&mut self, out: &mut VecDeque<Vec<u8>>) -> bool {
        for frame in out.drain(..) {
            self.output.send(&frame).unwrap();
        }
        true
    }
    fn take(&mut self, sink: &mut dyn FnMut(&[u8])) -> io::Result<()> {
        let mut bytes = vec![0; 1 << 16];
        let n = self.input.recv(&mut bytes)?;
        bytes[..n].chunks(transfers::SIZE).for_each(sink);
        Ok(())
    }
}

/// The PC's ends of them: to the phone, and from it.
pub(super) struct PcSockets(pub UnixDatagram, pub UnixDatagram);

impl Pipe for PcSockets {
    fn send(&self, transfer: &[u8]) {
        assert_eq!(self.0.send(transfer).unwrap(), transfer.len());
    }
    fn receive(&self, timeout: Duration) -> Option<Vec<u8>> {
        let mut transfer = vec![0; 1 << 16];
        self.1.set_read_timeout(Some(timeout)).unwrap();
        let n = self.1.recv(&mut transfer).ok()?;
        transfer.truncate(n);
        Some(transfer)
    }
}

pub(super) fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("usb-link-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

/// The session's loop with pipes in place of FunctionFS: what the PC asks before and after it chooses, a connection
/// through to lockdownd, and the cable out and in again.
#[test]
fn a_pc_is_answered_connects_and_comes_back() {
    let root = folder("pipes");
    let at = Places { dir: root.join("link"), gadgets: root.join("gadgets"), controllers: root.join("udc") };
    fs::create_dir_all(&at.dir).unwrap();
    fs::create_dir_all(at.gadgets.join("g1")).unwrap();
    fs::write(at.gadgets.join("g1/UDC"), "a600000.dwc3").unwrap();
    fs::create_dir_all(at.gadgets.join("oneios/strings/0x409")).unwrap();
    let ours = || fs::read_to_string(root.join("gadgets/oneios/UDC")).unwrap_or_default();
    let file = |stream: UnixStream| File::from(OwnedFd::from(stream));
    let pair = || UnixStream::pair().unwrap();
    let ((mut c1, e1), (_c2, e2), (mut c3, e3)) = (pair(), pair(), pair());
    let (pc, input) = UnixDatagram::pair().unwrap();
    let (from_phone, output) = UnixDatagram::pair().unwrap();
    let pipe = PcSockets(pc, from_phone);
    for control in [&c1, &c3] {
        control.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    }
    let (stop, signal) = pair();
    let wires = Wires {
        stop: signal,
        controls: [file(e1), file(e2), file(e3)],
        link: Box::new(Sockets { input, output }),
        accepted: UnixDatagram::bind(at.dir.join("accepted")).unwrap(),
        listeners: watch(&at.dir).unwrap(),
    };
    let gadget = Arc::new(Mutex::new(Gadget::new(at.clone(), "").unwrap()));
    let (dir, owner) = (at.dir.clone(), gadget.clone());
    let session = thread::spawn(move || serve(&dir, wires, &owner));

    let event = |kind: u8, setup: [u8; 8]| [&setup[..], &[kind, 0, 0, 0]].concat();
    let mut got = [0; 64];
    // Windows asks for the mode before it chooses a configuration: the first function hears it then.
    for (control, length, reply) in [(&mut c1, 4u8, &[3u8, 3, 3, 0][..]), (&mut c3, 3, &[3, 3, 3])] {
        control.write_all(&event(4, [0xc0, 0x45, 0, 0, 0, 0, length, 0])).unwrap();
        let n = control.read(&mut got).unwrap();
        assert_eq!(&got[..n], reply);
    }
    assert_eq!(ours(), "", "iOS does not listen yet: Android keeps the controller");
    ios_listens(&at.dir, &service(&at.dir, 0, lockdownd));
    thread::sleep(Duration::from_millis(50));
    assert_eq!(ours(), "", "that was another port");
    ios_listens(&at.dir, &service(&at.dir, LOCKDOWN, lockdownd));
    let mut ports = [LOCKDOWN; 4];
    for (port, serve) in ports[1..].iter_mut().zip([files as fn(TcpStream), speaker, listener]) {
        let service = service(&at.dir, 0, serve);
        *port = service.0;
        ios_listens(&at.dir, &service);
    }
    until("the controller is ours", 10, || (ours() == "a600000.dwc3").then_some(()));
    assert_eq!(fs::read_to_string(root.join("gadgets/oneios/strings/0x409/serialnumber")).unwrap(), SERIAL);
    assert_eq!(fs::read_to_string(root.join("gadgets/g1/UDC")).unwrap().trim(), "");

    let receive = || pipe.receive(Duration::from_secs(10)).unwrap();
    for turn in 0..3 {
        c3.write_all(&event(2, [0; 8])).unwrap();
        until("iOS hears of the PC", 10, || at.dir.join("active").exists().then_some(()));
        // A PC with Apple's software, one with usbmuxd, and Apple's again.
        if turn != 1 {
            apple_works_with_it(&pipe, ports, 3_000_000);
        } else {
            pipe.send(&words(&[0, 20, 2, 0, 0]));
            assert_eq!(receive(), words(&[0, 20, 2, 0, 0]));
            pipe.send(&[words(&[2, 17, 0xfeed_face, 0xffff]), vec![7]].concat());
            // SYN from the PC's port 5 to lockdownd, its first bytes, and lockdownd's answer to them.
            let segment = |seq: u32, flags: u8, data: &[u8]| {
                let ports = 5 << 16 | u32::from(LOCKDOWN);
                let ack = u32::from(flags & 16 != 0);
                let head = words(&[6, 36 + data.len() as u32, 0xfeed_face, 0, ports, seq, ack]);
                [&head[..], &[0x50, flags, 2, 0, 0, 0, 0, 0], data].concat()
            };
            pipe.send(&segment(0, 2, &[]));
            let got = receive();
            assert_eq!((got.len(), got[29]), (36, 2 | 16), "SYN and ACK");
            let ask = b"<key>Request</key><string>QueryType</string>";
            pipe.send(&segment(1, 16, &[&(ask.len() as u32).to_be_bytes()[..], ask].concat()));
            let got = receive();
            assert_eq!((got.len(), word(&got[24..])), (36, 5 + ask.len() as u32));
            // (the length and the text may come in two)
            let mut said = Vec::new();
            while !String::from_utf8_lossy(&said).contains("</plist>") {
                said.extend_from_slice(&receive()[36..]);
            }
            assert!(String::from_utf8_lossy(&said).contains("com.apple.mobile.lockdown"));
        }
        c3.write_all(&event(3, [0; 8])).unwrap();
        until("iOS hears that the PC is gone", 10, || (!at.dir.join("active").exists()).then_some(()));
        let notes =
            fs::read_dir(&at.dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("peer-"));
        assert_eq!(notes.count(), 0, "turn {turn}: no port is ours any more");
    }
    stop.shutdown(std::net::Shutdown::Both).unwrap();
    session.join().unwrap().unwrap();
    gadget.lock().unwrap().restore().unwrap();
    assert_eq!(fs::read_to_string(root.join("gadgets/g1/UDC")).unwrap().trim(), "a600000.dwc3");
    drop(gadget);
    fs::remove_dir_all(root).unwrap();
}

/// A connection through usbmuxd or Apple's service, at the other end of `stream`, to a port of the phone, as iTunes makes
/// it.
pub(super) fn usbmuxd_connect<S: Read + Write>(mut stream: S, port: u16) -> Option<S> {
    let ask = |stream: &mut S, body: &str| -> Option<String> {
        let plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict>{body}<key>ClientVersionString</key>\
             <string>t</string><key>ProgName</key><string>t</string></dict></plist>"
        );
        let head = [16 + plist.len() as u32, 1, 8, 1].map(u32::to_le_bytes).concat();
        stream.write_all(&[&head[..], plist.as_bytes()].concat()).ok()?;
        let mut head = [0; 16];
        stream.read_exact(&mut head).ok()?;
        let mut reply = vec![0; u32::from_le_bytes(head[..4].try_into().unwrap()) as usize - 16];
        stream.read_exact(&mut reply).ok()?;
        String::from_utf8(reply).ok()
    };
    let integer = |text: &str, key: &str| {
        let rest = text.split(&format!("<key>{key}</key>")).nth(1)?;
        rest.split("<integer>").nth(1)?.split("</integer>").next()?.parse::<u32>().ok()
    };
    let list = ask(&mut stream, "<key>MessageType</key><string>ListDevices</string>")?;
    let device = integer(&list, "DeviceID")?;
    let connect = format!(
        "<key>MessageType</key><string>Connect</string><key>DeviceID</key><integer>{device}</integer>\
         <key>PortNumber</key><integer>{}</integer>",
        port.to_be()
    );
    (integer(&ask(&mut stream, &connect)?, "Number")? == 0).then_some(stream)
}

fn run(program: &str, arguments: &[&str]) -> String {
    let out = Command::new(program).args(arguments).stderr(Stdio::inherit()).output().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// The mux's endpoints as Linux shows them to a program: one call is one transfer, as for Apple's driver.
struct Usbfs {
    device: File,
    /// From the phone, and to it.
    endpoints: [u32; 2],
    packet_size: usize,
}

impl Usbfs {
    fn new(port: Port) -> Self {
        let device = port.device();
        let interface = 1u32;
        // SAFETY: USBDEVFS_CLAIMINTERFACE takes the number of an interface.
        assert_eq!(unsafe { libc::ioctl(device.as_raw_fd(), 0x8004_550fu32 as _, &raw const interface) }, 0);
        let (mut endpoints, mut packet_size) = ([0; 2], 0);
        for entry in fs::read_dir(format!("{}/{}-1:3.1", port.path(), port.0)).unwrap().flatten() {
            if entry.file_name().to_string_lossy().starts_with("ep_") {
                let value =
                    |attribute: &str| fs::read_to_string(entry.path().join(attribute)).unwrap().trim().to_owned();
                let number = |attribute: &str| u32::from_str_radix(&value(attribute), 16).unwrap();
                endpoints[usize::from(value("direction") == "out")] = number("bEndpointAddress");
                packet_size = number("wMaxPacketSize") as usize;
            }
        }
        Self { device, endpoints, packet_size }
    }

    fn bulk(&self, endpoint: u32, data: *mut u8, size: usize, timeout: Duration) -> Option<usize> {
        #[repr(C)]
        struct Bulk(u32, u32, u32, *mut u8);
        let mut bulk = Bulk(endpoint, size as u32, timeout.as_millis() as u32, data);
        // SAFETY: USBDEVFS_BULK with a struct usbdevfs_bulktransfer, whose data has the size it says.
        let n = unsafe { libc::ioctl(self.device.as_raw_fd(), 0xc018_5502u32 as _, &raw mut bulk) };
        if n < 0 {
            let error = io::Error::last_os_error();
            assert_eq!(error.raw_os_error(), Some(libc::ETIMEDOUT), "{error}");
        }
        usize::try_from(n).ok()
    }
}

impl Pipe for Usbfs {
    fn send(&self, transfer: &[u8]) {
        let empty = transfer.len().is_multiple_of(self.packet_size).then_some(&transfer[..0]);
        for part in [Some(transfer), empty].into_iter().flatten() {
            let n = self.bulk(self.endpoints[1], part.as_ptr().cast_mut(), part.len(), Duration::from_secs(10));
            assert_eq!(n, Some(part.len()));
        }
    }
    fn receive(&self, timeout: Duration) -> Option<Vec<u8>> {
        let mut transfer = vec![0; 0x8000];
        let n = self.bulk(self.endpoints[0], transfer.as_mut_ptr(), transfer.len(), timeout)?;
        transfer.truncate(n);
        Some(transfer)
    }
}

struct Usbmuxd(Child);
impl Drop for Usbmuxd {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// This machine's end of the cable: the first port of a USB bus. The virtual cable has one bus for SuperSpeed and one for
/// the slower speeds.
#[derive(Clone, Copy)]
struct Port(u8);

impl Port {
    /// Where the phone is.
    fn find() -> Self {
        until("a phone on the cable", 10, || [1, 2].into_iter().map(Self).find(|port| port.seen("idProduct").is_some()))
    }

    fn path(self) -> String {
        format!("/sys/bus/usb/devices/{}-1", self.0)
    }

    /// An attribute of the phone as this machine sees it.
    fn seen(self, attribute: &str) -> Option<String> {
        Some(fs::read_to_string(format!("{}/{attribute}", self.path())).ok()?.trim().to_owned())
    }

    /// Takes the cable out, or puts it back.
    fn cable(self, plugged: bool) {
        let Self(bus) = self;
        let switch = format!("/sys/bus/usb/devices/{bus}-0:1.0/usb{bus}-port1/disable");
        fs::write(switch, if plugged { "0" } else { "1" }).unwrap();
    }

    fn is(self, product: &str) {
        until(&format!("05ac:12a8 or Android: {product}"), 10, || (self.seen("idProduct")? == product).then_some(()));
    }

    /// The phone for a program that speaks USB itself.
    fn device(self) -> File {
        let path = format!("/dev/bus/usb/{:03}/{:03}", self.0, self.seen("devnum").unwrap().parse::<u32>().unwrap());
        fs::OpenOptions::new().read(true).write(true).open(path).unwrap()
    }
}

#[test]
#[ignore = "needs root and Linux's virtual USB cable (docs/usb.md, Tests)"]
fn a_real_usbmuxd_finds_the_iphone_on_a_virtual_cable() {
    let gadgets = Path::new("/sys/kernel/config/usb_gadget");
    let places = Places { dir: "/run/usb-mux".into(), gadgets: gadgets.into(), controllers: "/sys/class/udc".into() };
    let g1 = gadgets.join("g1");
    for folder in ["g1/strings/0x409", "g1/functions/acm.0", "g1/configs/b.1"] {
        fs::create_dir_all(gadgets.join(folder)).unwrap();
    }
    std::os::unix::fs::symlink(g1.join("functions/acm.0"), g1.join("configs/b.1/f1")).unwrap();
    for (file, value) in [("idVendor", "0x04e8"), ("idProduct", "0x6860"), ("UDC", "dummy_udc.0")] {
        fs::write(g1.join(file), value).unwrap();
    }
    let port = Port::find();
    let (android, iphone) = (|| port.is("6860"), || port.is("12a8"));
    android();
    println!("== {} Mbit/s", port.seen("speed").unwrap());
    let ports = [LOCKDOWN, 50_000, 50_001, 50_002];
    let serve: [fn(TcpStream); 4] = [lockdownd, files, speaker, listener];
    let services = std::array::from_fn::<_, 4, _>(|i| service(&places.dir, ports[i], serve[i]));
    for round in 1..=2 {
        println!("== session {round}");
        let session = open(places.clone(), "controller=dummy_udc.0\n").unwrap();
        thread::sleep(Duration::from_millis(300));
        android(); // iOS does not listen yet
                   // Android's init wants its gadget back whenever adbd is ready again, here all the time.
        let (init, g1) = (Arc::new(Mutex::new(())), g1.clone());
        let wants = Arc::downgrade(&init);
        let greedy = thread::spawn(move || {
            while wants.upgrade().is_some() {
                let _ = fs::write(g1.join("UDC"), "dummy_udc.0");
            }
        });
        services.iter().rev().for_each(|service| ios_listens(&places.dir, service));
        iphone();
        thread::sleep(Duration::from_millis(100));
        drop(init);
        greedy.join().unwrap();
        iphone();
        let expected = [("idVendor", "05ac"), ("product", "iPhone"), ("serial", SERIAL), ("bNumConfigurations", "3")];
        for (attribute, value) in expected {
            assert_eq!(until(attribute, 5, || port.seen(attribute)), value);
        }

        // As Windows does it: the mode, then the third configuration, and the mux on interface 1 of it.
        let usb = port.device();
        #[repr(C)]
        struct Control(u8, u8, u16, u16, u16, u32, *mut libc::c_void);
        let mut mode = [9u8; 4];
        let mut request = Control(0xc0, 0x45, 0, 0, 4, 1000, mode.as_mut_ptr().cast());
        // SAFETY: USBDEVFS_CONTROL with a struct usbdevfs_ctrltransfer, whose data has the length it says.
        assert_eq!(unsafe { libc::ioctl(usb.as_raw_fd(), 0xc018_5500u32 as _, &raw mut request) }, 4);
        assert_eq!(mode, [3, 3, 3, 0]);
        let mut unknown = Control(0xc0, 0x77, 0, 0, 4, 1000, mode.as_mut_ptr().cast());
        let began = Instant::now();
        // SAFETY: as above.
        assert_eq!(unsafe { libc::ioctl(usb.as_raw_fd(), 0xc018_5500u32 as _, &raw mut unknown) }, -1);
        assert!(began.elapsed() < Duration::from_millis(500), "an unknown request is refused at once");
        // Windows asks before it chooses a configuration at all.
        let choose = |configuration| fs::write(format!("{}/bConfigurationValue", port.path()), configuration).unwrap();
        choose("-1");
        mode = [9; 4];
        request.6 = mode.as_mut_ptr().cast();
        // SAFETY: as above.
        assert_eq!(unsafe { libc::ioctl(usb.as_raw_fd(), 0xc018_5500u32 as _, &raw mut request) }, 4);
        assert_eq!(mode, [3, 3, 3, 0]);
        drop(usb);
        ["1", "2", "3"].into_iter().for_each(choose);
        let interface = |n: u8, attribute: &str| port.seen(&format!("{}-1:3.{n}/{attribute}", port.0)).unwrap();
        let class = |n| ["bInterfaceClass", "bInterfaceSubClass", "bInterfaceProtocol"].map(|a| interface(n, a));
        assert_eq!((class(0), class(1)), (["06", "01", "01"].map(String::from), ["ff", "fe", "02"].map(String::from)));
        assert_eq!(
            (interface(0, "interface"), interface(1, "interface")),
            ("PTP".into(), "Apple USB Multiplexor".into())
        );
        until("iOS hears of the PC", 5, || places.dir.join("active").exists().then_some(()));
        let began = Instant::now();
        apple_works_with_it(&Usbfs::new(port), ports, 20_000_000);
        println!("== all that Apple's service does, in {:.1} s", began.elapsed().as_secs_f64());

        for plug in 1..=3 {
            // udev starts it anew with every iPhone.
            let _usbmuxd = Usbmuxd(Command::new("usbmuxd").args(["-f", "--no-preflight"]).spawn().unwrap());
            until("usbmuxd lists it", 20, || (run("idevice_id", &["-l"]) == UDID).then_some(()));
            assert_eq!(run("ideviceinfo", &["-s", "-k", "DeviceName"]), "The cable test");
            // An app goes to the phone and comes back.
            let size = 48_000_000u32;
            let data: Vec<u8> = (0..size).map(pattern).collect();
            let connect = || usbmuxd_connect(UnixStream::connect("/var/run/usbmuxd").ok()?, 50_000);
            let mut service = until("the service for files", 5, connect);
            let began = Instant::now();
            service.write_all(&size.to_be_bytes()).unwrap();
            if plug == 2 {
                // The cable comes out in the middle of it.
                let mut upload = service.try_clone().unwrap();
                let sender = thread::spawn(move || upload.write_all(&data).is_err());
                thread::sleep(Duration::from_millis(200));
                port.cable(false);
                assert!(sender.join().unwrap(), "the PC's side ended");
            } else {
                service.write_all(&data).unwrap();
                let up = began.elapsed();
                let mut back = vec![0; 1 + data.len()];
                service.read_exact(&mut back).unwrap();
                assert!(back[0] == 1 && back[1..] == data);
                let speed = |time: Duration| f64::from(size) / 1e6 / time.as_secs_f64();
                println!("== {:.0} MB/s to the phone, {:.0} MB/s back", speed(up), speed(began.elapsed() - up));
                port.cable(false);
            }
            until("iOS hears that the PC is gone", 5, || (!places.dir.join("active").exists()).then_some(()));
            port.cable(true);
            iphone();
        }
        drop(session);
        android();
        assert!(!places.dir.join("port").exists());
        until("the thread has ended", 5, || (!places.dir.join("ready").exists()).then_some(()));
    }
    println!("== passed");
}
