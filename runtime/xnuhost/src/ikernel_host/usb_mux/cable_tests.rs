// SPDX-License-Identifier: MIT
//! The iPhone link with something at both ends: iOS's lockdownd is a stand-in, the PC a few frames or, where Linux has
//! a virtual cable (`dummy_hcd`), the real usbmuxd and the tools of libimobiledevice (docs/usb.md, "Tests").
use super::*;
use std::collections::VecDeque;
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const SERIAL: &str = "00008150000123456789ABCD";
const UDID: &str = "00008150-000123456789ABCD";

fn until<T>(what: &str, seconds: u64, mut test: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(seconds);
    loop {
        if let Some(value) = test() {
            return value;
        }
        assert!(Instant::now() < end, "not in {seconds} s: {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

/// What ikernel does when iOS listens: the device's ID, then the record of the listener.
fn ios_listens(dir: &Path, (port, record): &(u16, String)) {
    fs::write(dir.join("udid"), SERIAL).unwrap();
    fs::write(dir.join(format!("listen-4-{port}")), record).unwrap();
}

/// A service of iOS on a port, and ikernel's record of it. It says what it accepts in `dir`.
fn service(dir: &Path, port: u16, serve: fn(TcpStream)) -> (u16, String) {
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
fn lockdownd(mut stream: TcpStream) {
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

fn pattern(i: u32) -> u8 {
    (i.wrapping_mul(2_654_435_761) >> 24) as u8
}

/// A service for files: takes one (its size first), says what it got, and sends one of the same size.
fn files(mut stream: TcpStream) {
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

/// The transfers from and to the PC as datagrams.
struct Sockets {
    input: UnixDatagram,
    output: UnixDatagram,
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
        let mut bytes = vec![0; transfers::SIZE];
        let n = self.input.recv(&mut bytes)?;
        sink(&bytes[..n]);
        Ok(())
    }
}

fn folder(name: &str) -> PathBuf {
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
    for pc in [&pc, &from_phone] {
        pc.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    }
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
    until("the controller is ours", 10, || (ours() == "a600000.dwc3").then_some(()));
    assert_eq!(fs::read_to_string(root.join("gadgets/oneios/strings/0x409/serialnumber")).unwrap(), SERIAL);
    assert_eq!(fs::read_to_string(root.join("gadgets/g1/UDC")).unwrap().trim(), "");

    let words = |words: &[u32]| words.iter().flat_map(|w| w.to_be_bytes()).collect::<Vec<u8>>();
    let receive = |got: &mut [u8]| from_phone.recv(got).unwrap();
    for turn in 0..2 {
        c3.write_all(&event(2, [0; 8])).unwrap();
        until("iOS hears of the PC", 10, || at.dir.join("active").exists().then_some(()));
        pc.send(&words(&[0, 20, 2, 0, 0])).unwrap();
        let n = receive(&mut got);
        assert_eq!(got[..n], words(&[0, 20, 2, 0, 0]));
        pc.send(&[words(&[2, 17, 0xfeed_face, 0xffff]), vec![7]].concat()).unwrap();
        // SYN from the PC's port 5 to lockdownd, its first bytes, and lockdownd's answer to them.
        let segment = |seq: u32, flags: u8, data: &[u8]| {
            let ports = 5 << 16 | u32::from(LOCKDOWN);
            let ack = u32::from(flags & 16 != 0);
            let head = words(&[6, 36 + data.len() as u32, 0xfeed_face, 0, ports, seq, ack]);
            [&head[..], &[0x50, flags, 2, 0, 0, 0, 0, 0], data].concat()
        };
        pc.send(&segment(0, 2, &[])).unwrap();
        let n = receive(&mut got);
        assert_eq!((n, got[29]), (36, 2 | 16), "SYN and ACK");
        let ask = b"<key>Request</key><string>QueryType</string>";
        pc.send(&segment(1, 16, &[&(ask.len() as u32).to_be_bytes()[..], ask].concat())).unwrap();
        let mut large = [0; 4096];
        let n = receive(&mut large);
        assert_eq!((n, u32::from_be_bytes(large[24..28].try_into().unwrap())), (36, 5 + ask.len() as u32));
        // (the length and the text may come in two)
        let mut said = Vec::new();
        while !String::from_utf8_lossy(&said).contains("</plist>") {
            let n = receive(&mut large);
            said.extend_from_slice(&large[36..n]);
        }
        assert!(String::from_utf8_lossy(&said).contains("com.apple.mobile.lockdown"));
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

/// A connection through usbmuxd to a port of the phone, as iTunes makes it.
fn usbmuxd_connect(port: u16) -> Option<UnixStream> {
    let ask = |stream: &mut UnixStream, body: &str| -> Option<String> {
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
    let mut stream = UnixStream::connect("/var/run/usbmuxd").ok()?;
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
    let services = [service(&places.dir, LOCKDOWN, lockdownd), service(&places.dir, 50_000, files)];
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
        let device = format!("/dev/bus/usb/{:03}/{:03}", port.0, port.seen("devnum").unwrap().parse::<u32>().unwrap());
        let usb = fs::OpenOptions::new().read(true).write(true).open(device).unwrap();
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

        for plug in 1..=3 {
            // udev starts it anew with every iPhone.
            let _usbmuxd = Usbmuxd(Command::new("usbmuxd").args(["-f", "--no-preflight"]).spawn().unwrap());
            until("usbmuxd lists it", 20, || (run("idevice_id", &["-l"]) == UDID).then_some(()));
            assert_eq!(run("ideviceinfo", &["-s", "-k", "DeviceName"]), "The cable test");
            // An app goes to the phone and comes back.
            let size = 48_000_000u32;
            let data: Vec<u8> = (0..size).map(pattern).collect();
            let mut service = until("the service for files", 5, || usbmuxd_connect(50_000));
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
