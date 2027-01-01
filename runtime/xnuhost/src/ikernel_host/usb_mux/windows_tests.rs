// SPDX-License-Identifier: MIT
//! The iPhone link for a real Windows PC without a phone: its USB device is served over USB/IP, and Apple's own driver and
//! service are the other end (docs/usb.md, "Tests").
use super::cable_tests::*;
use super::*;
use std::collections::VecDeque;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// What `gadget.rs` and the kernel show a PC at USB 2 speed, as Linux reads it on the virtual cable.
const DEVICE: [u8; 18] = [18, 1, 0, 2, 0, 0, 0, 64, 0xac, 0x05, 0xa8, 0x12, 2, 24, 1, 2, 3, 3];
const CONFIGURATIONS: [&[u8]; 3] = [
    &[9, 2, 18, 0, 1, 1, 4, 0x80, 250, 9, 4, 0, 0, 0, 6, 1, 1, 5],
    &[9, 2, 18, 0, 1, 2, 6, 0x80, 250, 9, 4, 0, 0, 0, 6, 1, 1, 7],
    &[
        9, 2, 41, 0, 2, 3, 8, 0x80, 250, 9, 4, 0, 0, 0, 6, 1, 1, 9, 9, 4, 1, 0, 2, 0xff, 0xfe, 2, 10, 7, 5, 0x81, 2, 0,
        2, 0, 7, 5, 0x02, 2, 0, 2, 0,
    ],
];
const STRINGS: [&str; 10] = [
    "Apple Inc.",
    "iPhone",
    SERIAL,
    "PTP",
    "PTP",
    "iPod USB Interface",
    "PTP",
    "PTP + Apple Mobile Device",
    "PTP",
    "Apple USB Multiplexor",
];

/// The device of one USB/IP client.
struct Device {
    /// The client.
    pc: TcpStream,
    /// The mux's endpoints.
    pipe: PcSockets,
    /// The control endpoints of the functions, for what the kernel tells them.
    functions: [UnixStream; 3],
    configuration: u8,
    /// The client's requests for a transfer from the phone: their numbers and sizes.
    asked: VecDeque<(u32, usize)>,
}

impl Device {
    /// Answers the client's attach. Then it is a cable until the client hangs up, which is the phone unplugged.
    fn serve(&mut self) {
        let end = self.attached();
        println!("== the USB/IP client has gone: {end:?}");
        self.tell(3);
        self.configuration = 0;
        self.asked.clear();
        // What was still on its way to the PC is lost.
        while self.pipe.receive(Duration::from_millis(200)).is_some() {}
    }

    fn attached(&mut self) -> io::Result<()> {
        let mut request = [0; 40];
        self.pc.read_exact(&mut request)?;
        assert_eq!(request[..4], [1, 0x11, 0x80, 3], "USB/IP 1.1.1, an import");
        let mut reply = vec![1, 0x11, 0, 3, 0, 0, 0, 0];
        let mut text = |text: &[u8], size| reply.extend(text.iter().copied().chain(std::iter::repeat(0)).take(size));
        text(b"/sys/devices/oneios", 256);
        text(&request[8..], 32);
        reply.extend(words(&[1, 2, 3])); // bus, device, high speed
        reply.extend([5, 0xac, 0x12, 0xa8, 0x18, 2, 0, 0, 0, 0, 3, 1]);
        self.pc.write_all(&reply)?;
        println!("== a USB/IP client has attached the phone");
        loop {
            let phone = if self.asked.is_empty() { -1 } else { self.pipe.1.as_raw_fd() };
            let mut fds = [self.pc.as_raw_fd(), phone].map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
            // SAFETY: two pollfds that live through the call.
            unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
            if fds[1].revents != 0 {
                let frame = self.pipe.receive(Duration::from_secs(1)).unwrap();
                let (number, size) = self.asked.pop_front().unwrap();
                assert!(frame.len() <= size, "{} bytes into a transfer of {size}", frame.len());
                self.done(number, 0, frame.len(), &frame)?;
            }
            if fds[0].revents != 0 {
                self.request()?;
            }
        }
    }

    /// Ends a transfer: `status` is 0 or a negative errno.
    fn done(&mut self, number: u32, status: i32, size: usize, data: &[u8]) -> io::Result<()> {
        let head = words(&[3, number, 0, 0, 0, status as u32, size as u32, 0, u32::MAX, 0, 0, 0]);
        self.pc.write_all(&[&head[..], data].concat())
    }

    fn request(&mut self) -> io::Result<()> {
        let mut head = [0; 48];
        self.pc.read_exact(&mut head)?;
        let field = |i: usize| word(&head[4 * i..]);
        let (kind, number, from_phone, endpoint, size) =
            (field(0), field(1), field(3) != 0, field(4), field(6) as usize);
        if kind == 2 {
            // The client takes a request back.
            let before = self.asked.len();
            self.asked.retain(|&(asked, _)| asked != field(5));
            let status = if self.asked.len() < before { -libc::ECONNRESET } else { 0 };
            return self.pc.write_all(&words(&[4, number, 0, 0, 0, status as u32, 0, 0, 0, 0, 0, 0]));
        }
        assert_eq!(kind, 1);
        let mut data = vec![0; if from_phone { 0 } else { size }];
        self.pc.read_exact(&mut data)?;
        match (endpoint, from_phone) {
            (0, _) => match self.control(head[40..].try_into().unwrap()) {
                Some(mut answer) => {
                    answer.truncate(size);
                    let n = if from_phone { answer.len() } else { size };
                    self.done(number, 0, n, &answer)
                }
                None => self.done(number, -libc::EPIPE, 0, &[]),
            },
            (1, true) => {
                self.asked.push_back((number, size));
                Ok(())
            }
            (2, false) => {
                // (an empty packet that ends a transfer is no transfer here)
                if size > 0 {
                    self.pipe.send(&data);
                }
                self.done(number, 0, size, &[])
            }
            _ => self.done(number, -libc::EPIPE, 0, &[]),
        }
    }

    /// The answer to a request to the device, or none where the phone stalls.
    fn control(&mut self, setup: [u8; 8]) -> Option<Vec<u8>> {
        let [kind, request, index, value, interface, ..] = setup;
        let answer = match (kind, request, value) {
            (0x80, 6, 1) => Some(DEVICE.to_vec()),
            (0x80, 6, 2) => CONFIGURATIONS.get(usize::from(index)).map(|c| c.to_vec()),
            (0x80, 6, 3) if index == 0 => Some(vec![4, 3, 9, 4]),
            (0x80, 6, 3) => STRINGS.get(usize::from(index) - 1).map(|text| {
                let text: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
                [&[2 + text.len() as u8, 3][..], &text].concat()
            }),
            (0x80, 6, 6) => Some(vec![10, 6, 0, 2, 0, 0, 0, 64, 1, 0]),
            (0x80, 8, _) => Some(vec![self.configuration]),
            (0x80..=0x82, 0, _) => Some(vec![0, 0]),
            (0x81, 10, _) => Some(vec![0]),
            (0, 9, _) if index <= 3 => {
                self.tell(3);
                self.configuration = index;
                self.tell(2);
                Some(vec![])
            }
            // FunctionFS starts a function again for it.
            (1, 11, _) if interface == 0 || self.configuration == 3 => {
                self.tell(2);
                Some(vec![])
            }
            (2, 1, _) => Some(vec![]),
            // What `answer` says.
            (0xc0, 0x45, _) => Some(vec![3, 3, 3, 0]),
            (0x40, 0x40, _) => Some(vec![]),
            _ => None,
        };
        println!("request {setup:02x?}: {}", if answer.is_some() { "answered" } else { "refused" });
        answer
    }

    /// The kernel's word for the function of the chosen configuration: 2 in use, 3 no more.
    fn tell(&mut self, event: u8) {
        if let Some(i) = self.configuration.checked_sub(1) {
            let _ = self.functions[usize::from(i)].write_all(&[0, 0, 0, 0, 0, 0, 0, 0, event, 0, 0, 0]);
        }
    }
}

/// The connections that a program on the PC makes through Apple's service.
fn program(port: u16) -> TcpStream {
    let connect = || usbmuxd_connect(TcpStream::connect(("127.0.0.1", 27015)).ok()?, port);
    until(&format!("a connection to TCP {port} through Apple's service"), 20, connect)
}

/// Runs in WSL 1 on a PC with Apple's software and usbip-win2, which share the loopback interface.
#[test]
#[ignore = "needs a Windows PC with Apple's software, and a USB/IP client on it (docs/usb.md, Tests)"]
fn a_real_windows_pc_finds_the_iphone_over_usbip() {
    let root = folder("windows");
    let at = Places { dir: root.join("link"), gadgets: root.join("gadgets"), controllers: root.join("udc") };
    for folder in [&at.dir, &at.gadgets.join("g1"), &at.gadgets.join("oneios/strings/0x409")] {
        fs::create_dir_all(folder).unwrap();
    }
    fs::write(at.gadgets.join("g1/UDC"), "usbip").unwrap();
    let pairs: [(UnixStream, UnixStream); 3] = std::array::from_fn(|_| UnixStream::pair().unwrap());
    let (to_phone, input) = UnixDatagram::pair().unwrap();
    let (from_phone, output) = UnixDatagram::pair().unwrap();
    let (stop, signal) = UnixStream::pair().unwrap();
    let (functions, controls): (Vec<_>, Vec<_>) = pairs.into_iter().unzip();
    let wires = Wires {
        stop: signal,
        controls: controls.into_iter().map(|c| File::from(OwnedFd::from(c))).collect::<Vec<_>>().try_into().unwrap(),
        link: Box::new(Sockets { input, output }),
        accepted: UnixDatagram::bind(at.dir.join("accepted")).unwrap(),
        listeners: watch(&at.dir).unwrap(),
    };
    let gadget = Arc::new(Mutex::new(Gadget::new(at.clone(), "").unwrap()));
    let (dir, owner) = (at.dir.clone(), gadget.clone());
    let session = thread::spawn(move || serve(&dir, wires, &owner));
    let mut ports = [LOCKDOWN; 4];
    for (i, program) in [lockdownd as fn(TcpStream), files, speaker, listener].into_iter().enumerate().rev() {
        let service = service(&at.dir, if i == 0 { LOCKDOWN } else { 0 }, program);
        ports[i] = service.0;
        ios_listens(&at.dir, &service);
    }

    let server = TcpListener::bind("127.0.0.1:3240").unwrap();
    println!("== waiting for a USB/IP client");
    let (pc, _) = server.accept().unwrap();
    let mut device = Device {
        pc,
        pipe: PcSockets(to_phone, from_phone),
        functions: functions.try_into().unwrap(),
        configuration: 0,
        asked: VecDeque::new(),
    };
    let (again, plugged) = mpsc::channel();
    thread::spawn(move || loop {
        device.serve();
        device.pc = server.accept().unwrap().0;
        let _ = again.send(());
    });
    // The service lists the phone, and a program gets through to lockdownd.
    let listed = || {
        let began = Instant::now();
        until("Apple's service lists the phone", 300, || {
            usbmuxd_connect(TcpStream::connect(("127.0.0.1", 27015)).ok()?, LOCKDOWN)
        });
        println!("== Apple's service lists the phone and connects to it, {:.1} s after", began.elapsed().as_secs_f64());
    };
    listed();

    // An app goes to the phone and comes back.
    let size = 48_000_000u32;
    let data: Vec<u8> = (0..size).map(pattern).collect();
    let mut service = program(ports[1]);
    let began = Instant::now();
    service.write_all(&size.to_be_bytes()).unwrap();
    service.write_all(&data).unwrap();
    let up = began.elapsed();
    let mut back = vec![0; 1 + data.len()];
    service.read_exact(&mut back).unwrap();
    assert!(back[0] == 1 && back[1..] == data);
    let speed = |time: Duration| f64::from(size) / 1e6 / time.as_secs_f64();
    println!("== {:.0} MB/s to the phone, {:.0} MB/s back", speed(up), speed(began.elapsed() - up));
    assert_eq!(service.read(&mut [0]).unwrap(), 0, "the program hears that iOS has closed");
    // A service that speaks first, to a program that does not read at once.
    let mut service = program(ports[2]);
    thread::sleep(Duration::from_secs(1));
    let mut speech = Vec::new();
    service.read_to_end(&mut speech).unwrap();
    assert!(speech == data[..SPEECH as usize]);
    println!("== a service that speaks first is heard to the end");
    // A program that closes right behind its last bytes.
    let mut service = program(ports[3]);
    service.write_all(&data).unwrap();
    drop(service);
    until("iOS has all that the PC sent", 120, || (HEARD.load(Ordering::Relaxed) == size).then_some(()));
    println!("== iOS has all that a program sent before it closed");
    // The same after the cable was out.
    println!("== detach the phone and attach it again");
    plugged.recv_timeout(Duration::from_secs(300)).expect("a second plug-in");
    listed();
    // Time for other programs on the PC to look at it.
    println!("== here for other programs");
    thread::sleep(Duration::from_secs(std::env::var("STAY").map_or(0, |s| s.parse().unwrap())));
    stop.shutdown(std::net::Shutdown::Both).unwrap();
    session.join().unwrap().unwrap();
    println!("== passed");
}
