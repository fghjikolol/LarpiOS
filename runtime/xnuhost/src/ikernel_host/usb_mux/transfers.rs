// SPDX-License-Identifier: MIT
//! The transfers from and to the PC, with neither a thread nor a wait: Linux AIO on the FunctionFS endpoints, as adbd has
//! it. There are some only while a PC uses the configuration, and the kernel ends them all when it stops. So no byte of
//! one connection is taken for the next one's, which a thread that waits in a read cannot promise, and a PC that reads
//! nothing holds up nothing.
use std::collections::VecDeque;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

/// One transfer. A larger one asks the kernel for more memory in one piece than it may have left beside iOS.
pub(super) const SIZE: usize = 16384;
/// So many are on their way at once in each direction, and arrive in order.
const COUNT: usize = 4;

/// The PC's end of the cable.
pub(super) trait Link: Send {
    /// Readable when a transfer has ended.
    fn fd(&self) -> RawFd;
    /// A PC uses the configuration from now on. Returns the size of its packets.
    fn begin(&mut self) -> usize;
    /// Asks for what the PC sends next, and sends it the frames of `out`, as many as go now. False: the kernel has just
    /// refused (no memory, or the PC is gone, as a control endpoint is about to say). Try again, but not at once.
    fn go(&mut self, out: &mut VecDeque<Vec<u8>>) -> bool;
    /// Takes the transfers that have ended, and hands over what came. An error: the PC did not get a frame.
    fn take(&mut self, sink: &mut dyn FnMut(&[u8])) -> io::Result<()>;
}

/// `struct iocb`, little endian.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Iocb {
    data: u64,
    key: u32,
    rw_flags: i32,
    opcode: u16,
    reqprio: i16,
    fildes: u32,
    buf: u64,
    nbytes: u64,
    offset: i64,
    reserved: u64,
    flags: u32,
    resfd: u32,
}
const _: () = assert!(size_of::<Iocb>() == 64);

/// `struct io_event`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct IoEvent {
    data: u64,
    obj: u64,
    res: i64,
    res2: i64,
}

const PREAD: u16 = 0;
const PWRITE: u16 = 1;

pub(super) struct Transfers {
    context: usize,
    /// An eventfd that counts the ended ones.
    done: OwnedFd,
    input: File,
    output: File,
    /// The first [`COUNT`] are for reading.
    buffers: Vec<Vec<u8>>,
    /// The buffers that the kernel does not have, to read into and to write from.
    idle: [VecDeque<usize>; 2],
    packet_size: usize,
    /// Counts the PCs. What an earlier one left behind is not this one's.
    turn: u32,
    /// A read has ended with an error, which is how the kernel refuses it.
    refused: bool,
}

impl Transfers {
    /// Both are opened with `O_NONBLOCK`: without a PC a transfer is refused then, and does not wait for one.
    pub fn new(input: File, output: File) -> io::Result<Self> {
        let mut context = 0usize;
        // SAFETY: fresh descriptors, owned at once, and a context id that lives through the call.
        let done = unsafe {
            let fd = libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let done = OwnedFd::from_raw_fd(fd);
            if libc::syscall(libc::SYS_io_setup, 2 * COUNT, &raw mut context) < 0 {
                return Err(io::Error::last_os_error());
            }
            done
        };
        let buffers = (0..2 * COUNT).map(|i| vec![0; if i < COUNT { SIZE } else { 0 }]).collect();
        let idle = [(0..COUNT).collect(), (COUNT..2 * COUNT).collect()];
        Ok(Self { context, done, input, output, buffers, idle, packet_size: 64, turn: 0, refused: false })
    }

    fn submit(&mut self, write: bool, i: usize) -> bool {
        let buffer = &mut self.buffers[i];
        let mut one = Iocb {
            data: u64::from(self.turn) << 32 | i as u64,
            opcode: if write { PWRITE } else { PREAD },
            fildes: if write { &self.output } else { &self.input }.as_raw_fd() as u32,
            buf: buffer.as_mut_ptr() as u64,
            nbytes: buffer.len() as u64,
            flags: 1, // IOCB_FLAG_RESFD
            resfd: self.done.as_raw_fd() as u32,
            ..Iocb::default()
        };
        let mut list = [&raw mut one];
        // SAFETY: the kernel copies the block. The buffer stays as it is until `take` or `drop` has seen its end.
        unsafe { libc::syscall(libc::SYS_io_submit, self.context, 1, list.as_mut_ptr()) == 1 }
    }

    /// Asks for as much as there are buffers. False: refused.
    fn ask(&mut self) -> bool {
        while let Some(&i) = self.idle[0].front() {
            if !self.submit(false, i) {
                return false;
            }
            self.idle[0].pop_front();
        }
        true
    }

    /// One frame is one transfer, and one that ends on a packet's end is followed by an empty packet, or the PC would
    /// wait for more. False: refused.
    fn send(&mut self, out: &mut VecDeque<Vec<u8>>) -> bool {
        while let &[i, after, ..] = &*self.idle[1].make_contiguous() {
            let Some(frame) = out.pop_front() else { break };
            let full = frame.len().is_multiple_of(self.packet_size);
            self.buffers[i] = frame;
            if !self.submit(true, i) {
                out.push_front(std::mem::take(&mut self.buffers[i]));
                return false;
            }
            self.idle[1].pop_front();
            if full {
                self.buffers[after].clear();
                if !self.submit(true, after) {
                    // The PC has gone, or sees the end with the next frame.
                    return false;
                }
                self.idle[1].pop_front();
            }
        }
        true
    }
}

impl Link for Transfers {
    fn fd(&self) -> RawFd {
        self.done.as_raw_fd()
    }

    fn begin(&mut self) -> usize {
        self.turn = self.turn.wrapping_add(1);
        self.refused = false;
        let mut desc = [0u8; 9];
        // SAFETY: FUNCTIONFS_ENDPOINT_DESC = _IOR('g', 130, struct usb_endpoint_descriptor): nine bytes, of the speed
        // that the PC has chosen.
        let known = unsafe { libc::ioctl(self.output.as_raw_fd(), 0x80096782u32 as _, desc.as_mut_ptr()) } >= 0;
        self.packet_size = match u16::from_le_bytes([desc[4], desc[5]]) {
            size @ (64 | 512 | 1024) if known => size.into(),
            _ => 64,
        };
        self.packet_size
    }

    fn go(&mut self, out: &mut VecDeque<Vec<u8>>) -> bool {
        !std::mem::take(&mut self.refused) && self.ask() && self.send(out)
    }

    fn take(&mut self, sink: &mut dyn FnMut(&[u8])) -> io::Result<()> {
        let mut count = 0u64;
        let mut events = [IoEvent::default(); 2 * COUNT];
        // SAFETY: both calls write no more than the sizes they get, and neither waits.
        let n = unsafe {
            libc::read(self.done.as_raw_fd(), (&raw mut count).cast(), 8);
            let none = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            libc::syscall(libc::SYS_io_getevents, self.context, 0, 2 * COUNT, events.as_mut_ptr(), &raw const none)
        };
        let mut result = Ok(());
        for event in &events[..usize::try_from(n).unwrap_or(0)] {
            let (i, now) = (event.data as u32 as usize, (event.data >> 32) as u32 == self.turn);
            self.idle[usize::from(i >= COUNT)].push_back(i);
            if !now {
                continue;
            }
            if i < COUNT {
                self.refused |= event.res < 0;
                sink(&self.buffers[i][..usize::try_from(event.res).unwrap_or(0)]);
            } else if event.res != self.buffers[i].len() as i64 {
                result = Err(if event.res < 0 {
                    io::Error::from_raw_os_error(-event.res as i32)
                } else {
                    io::Error::other("a short USB transfer")
                });
            }
        }
        result
    }
}

impl Drop for Transfers {
    fn drop(&mut self) {
        // SAFETY: our context. It returns when the kernel has given every buffer back.
        unsafe { libc::syscall(libc::SYS_io_destroy, self.context) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::os::unix::fs::FileExt;

    fn wait(link: &Transfers) {
        let mut poll = libc::pollfd { fd: link.fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one pollfd.
        assert_eq!(unsafe { libc::poll(&mut poll, 1, 5000) }, 1);
    }

    /// Files stand in for the endpoints: AIO is the same system calls for them.
    #[test]
    fn transfers_go_both_ways_in_order_and_an_earlier_pc_leaves_nothing() {
        let path = |name: &str| std::env::temp_dir().join(format!("usb-{name}-{}", std::process::id()));
        let (from, to) = (path("from-the-pc"), path("to-the-pc"));
        let pc = File::create(&from).unwrap();
        let output = OpenOptions::new().create(true).append(true).open(&to).unwrap();
        let mut link = Transfers::new(File::open(&from).unwrap(), output).unwrap();
        let frames = || VecDeque::from([vec![1; 100], vec![2; 128], vec![3; 7], vec![4; 9], vec![5; 64], vec![6; 1]]);
        let mut sent = Vec::new();
        for (turn, text) in [&b"from the PC"[..], b"and once more"].into_iter().enumerate() {
            pc.write_all_at(text, 0).unwrap();
            assert_eq!(link.begin(), 64);
            let (mut out, mut got) = (frames(), Vec::new());
            while !out.is_empty() || link.idle.iter().any(|idle| idle.len() < COUNT) {
                assert!(out.is_empty() || link.go(&mut out));
                wait(&link);
                link.take(&mut |bytes| got.push(bytes.to_vec())).unwrap();
            }
            assert!(got.len() >= COUNT && got.iter().all(|one| one == text), "turn {turn}");
            sent.extend(frames().into_iter().flatten());
            assert_eq!(std::fs::read(&to).unwrap(), sent);
        }
        // A PC's last words come when the next one is there already.
        assert!(link.go(&mut VecDeque::new()));
        link.begin();
        wait(&link);
        link.take(&mut |_| panic!("that was for the one before")).unwrap();
        assert_eq!(link.idle[0].len(), COUNT);
        for path in [from, to] {
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn a_refusal_is_no_reason_to_ask_at_once_again() {
        // An empty pipe refuses a read, and a full one a write, as an endpoint does without a PC.
        let mut ends = [0; 2];
        // SAFETY: two fresh descriptors, owned at once.
        let (input, output) = unsafe {
            assert_eq!(libc::pipe2(ends.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC), 0);
            (File::from_raw_fd(ends[0]), File::from_raw_fd(ends[1]))
        };
        let full = output.try_clone().unwrap();
        let mut link = Transfers::new(input, output).unwrap();
        for _ in 0..3 {
            assert!(link.go(&mut VecDeque::new()));
            wait(&link);
            link.take(&mut |bytes| assert!(bytes.is_empty())).unwrap();
            assert!(!link.go(&mut VecDeque::new()), "not at once");
            assert_eq!(link.idle.clone().map(|idle| idle.len()), [COUNT; 2]);
        }
        while (&full).write(&[0; 4096]).is_ok() {}
        // Only the write is refused: nothing was asked for since.
        assert!(link.send(&mut VecDeque::from([vec![1, 2, 3]])));
        wait(&link);
        assert!(link.take(&mut |_| ()).is_err());
        // A descriptor that the kernel takes no transfer for at all: the frame is still there.
        let folder = || File::open(std::env::temp_dir()).unwrap();
        let mut link = Transfers::new(folder(), folder()).unwrap();
        let mut out = VecDeque::from([vec![1, 2, 3]]);
        assert!(!link.go(&mut out) && !link.send(&mut out));
        assert_eq!(out, [vec![1, 2, 3]]);
    }
}
