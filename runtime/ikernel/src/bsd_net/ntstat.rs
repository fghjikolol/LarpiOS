// SPDX-License-Identifier: GPL-3.0-or-later

//! Darwin's network statistics (`com.apple.network.statistics`, XNU's bsd/net/ntstat.h): what every program sent and
//! received, by interface. CommCenter keeps each app's mobile data from it (Settings, Mobile Data). Without an answer
//! here iOS shows 0 KB for every app.
//!
//! XNU has one source for each socket. Here a source is what one program moved in one way ([`KINDS`]) within a stretch of
//! time: the bytes are added up in shared memory where they pass ([`moved`]), and each client gets sources that begin
//! with new traffic and end, with their last counts, when it pauses, after two minutes at the latest, or when the program
//! ends. Clients that poll and clients that only add up what ended both see all of it once.
//!
//! The replies wait on the control socket itself, as in `netsrc.rs`. The record layouts beyond Apple's published header
//! (32 bytes more in the TCP descriptor of version 27) are those of tiann/iDroid's `bsd_net.cpp`.
//!
//! Only with `ONEIOS_NTSTAT=1` (the base S25's row) and without `ikernel-features=-ntstat`: elsewhere the control stays
//! silent. docs/cellular.md, "Mobile data of each app". Host-tested; not booted.

use super::*;
use crate::lock::Lock;
use crate::proc::Info;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicI32, AtomicPtr};
use std::time::{Duration, Instant};

pub(crate) const NAME: &[u8] = b"com.apple.network.statistics";
pub(crate) const CONTROL_ID: u32 = 0x4e53_0002;
const PREFIX: &[u8] = b"\0oneios.nt.";

const ROWS: usize = 1024;
/// The providers of kernel sockets. The others (sockets in a process, QUIC, routes) are known and have nothing.
const TCP: u32 = 2;
const UDP: u32 = 4;
const LAST_PROVIDER: u32 = 10;
/// IFNET and SYSINFO cannot be watched as a whole.
const NOT_WATCHED: [u32; 2] = [6, 7];
/// What a row counts: TCP, UDP over Wi-Fi, then both over mobile data.
const KINDS: u32 = 4;
const CELL: u32 = 2;

const SUCCESS: u32 = 0;
const ERROR: u32 = 1;
const ADD_ALL: u32 = 1002;
const REMOVE: u32 = 1003;
const QUERY: u32 = 1004;
const GET_DESCRIPTION: u32 = 1005;
const GET_UPDATE: u32 = 1007;
const GET_DETAILS: u32 = 1009;
const ADDED: u32 = 10001;
const REMOVED: u32 = 10002;
const DESCRIPTION: u32 = 10003;
const COUNTS: u32 = 10004;
const UPDATE: u32 = 10006;
const DETAILS: u32 = 10008;
const EVERY_SOURCE: u64 = u64::MAX;

const CONTINUATION: u16 = 1 << 1;
const CLOSING: u16 = 1 << 2;
const CLOSED_AFTER_FILTER: u16 = 1 << 4;

const FILTER_INTERFACES: u64 = 0x7_ffff;
const FILTER_NO_ADDED: u64 = 1 << 20;
const FILTER_NO_BORING_CLOSE: u64 = 1 << 28;
const FILTER_NO_BORING_POLL: u64 = 1 << 29;
const FILTER_BY_PID: u64 = 3 << 32; // the socket's own process or the one it works for: one and the same here
const FILTER_BY_UUID: u64 = 3 << 34;

/// How often a client's sources are looked at while there is traffic. Without any, nobody wakes up.
const PERIOD: Duration = Duration::from_secs(20);
/// The longest a source goes on. A video that plays for an hour is counted while it plays.
const LONGEST: Duration = Duration::from_secs(120);
/// Sources in one answer to a client that takes answers in parts, as in XNU.
const PART: usize = 50;

#[repr(C)]
struct Row {
    /// Another program's since. The counts begin at 0 with it.
    generation: AtomicU32,
    /// 0: nobody.
    pid: AtomicI32,
    /// Every client ended its source: the next byte wakes them.
    quiet: AtomicU32,
    /// Received bytes and packets, sent bytes and packets.
    counts: [AtomicU64; 4],
    owner: UnsafeCell<Owner>,
}

/// Whose row it is, under [`Table::lock`].
#[repr(C)]
#[derive(Clone, Copy)]
struct Owner {
    kind: u32,
    /// Rows are given out in this order.
    order: u64,
    who: Who,
}

/// The program of a row and the last connection it opened there.
#[repr(C)]
#[derive(Clone, Copy)]
struct Who {
    started_us: u64,
    uid: u32,
    name: [u8; 17],
    uuid: [u8; 16],
    local: [u8; 28],
    remote: [u8; 28],
}

#[repr(C)]
struct Table {
    lock: shm::Lock,
    /// Bumped where a quiet row moves; the clients' threads sleep on it.
    events: AtomicU32,
    /// Nothing is counted before somebody asks.
    watched: AtomicU32,
    rows: [Row; ROWS],
    lists: UnsafeCell<Lists>,
}

// SAFETY: everything in a cell is only used under the shared lock.
unsafe impl Sync for Table {}

#[repr(C)]
struct Lists {
    order: u64,
    clients: [Opened; 32],
    links: [Link; 2],
}

impl Table {
    /// Runs `f` with what the lock guards.
    fn locked<T>(&self, f: impl FnOnce(&mut Lists) -> T) -> T {
        let _hold = shm::Hold::new(&self.lock);
        // SAFETY: the lock is held until `f` returns.
        f(unsafe { &mut *self.lists.get() })
    }
}

impl Row {
    /// Under the table's lock.
    fn owner(&self) -> Owner {
        // SAFETY: the caller holds the lock, and the copy outlives it.
        unsafe { *self.owner.get() }
    }

    /// Under the table's lock. Its program still runs.
    fn lives(&self) -> bool {
        let pid = self.pid.load(Ordering::Relaxed);
        pid != 0 && info(pid).is_some_and(|i| !i.exited && i.started_us == self.owner().who.started_us)
    }
}

/// A program that opened the control, and when (seconds): one that does so again and again is crashing.
#[repr(C)]
#[derive(Clone, Copy)]
struct Opened {
    name: [u8; 17],
    pid: i32,
    at: [u32; 2],
}

/// The host's counters of `en0` and `pdp_ip0`, which begin again when a modem or Wi-Fi link is made anew.
#[repr(C)]
#[derive(Clone, Copy)]
struct Link {
    last: [u64; 4],
    before: [u64; 4],
}

static TABLE: AtomicPtr<Table> = AtomicPtr::new(ptr::null_mut());
/// What a descriptor of this process counts for ([`Flow`]).
static FD_FLOW: [AtomicU64; FD_CACHE_BITS as usize] = [const { AtomicU64::new(0) }; FD_CACHE_BITS as usize];

fn table() -> Option<&'static Table> {
    // SAFETY: null, or the shared table made before the first fork and never freed.
    unsafe { TABLE.load(Ordering::Acquire).as_ref() }
}

/// Called once before the first guest fork.
pub(crate) fn init() {
    let asked = std::env::var("ONEIOS_NTSTAT").is_ok_and(|v| v == "1");
    if asked && crate::features::on(crate::features::Feature::Ntstat) {
        TABLE.store(shm::make::<Table>(1), Ordering::Release);
        logf!("ikernel: ntstat: the network statistics of every program are kept");
    }
}

pub(crate) fn on() -> bool {
    table().is_some()
}

#[cfg(not(test))]
fn info(pid: i32) -> Option<Info> {
    crate::proc::info_with_path(pid, &mut [])
}

#[cfg(not(test))]
fn self_pid() -> i32 {
    crate::proc::self_pid()
}

#[cfg(test)]
use tests::{info, self_pid};

fn seconds() -> u32 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: writes a local timespec.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC_COARSE, &mut ts) };
    ts.tv_sec as u32
}

// ---- counting -------------------------------------------------------------------------------------------------------

/// A descriptor's place: `row + 1` in bits 0..16, its generation above; 0: not looked at yet.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Flow(u64);

impl Flow {
    /// Not a socket whose bytes count.
    const NONE: u64 = 1 << 63;
    /// Only for 16 s: a datagram socket without a peer goes where the default route does.
    const TIMED: u64 = 1 << 62;
    /// The row is another program's, on whose behalf this process has the socket.
    const DELEGATED: u64 = 1 << 61;

    fn stamp() -> u64 {
        u64::from(seconds() >> 4 & 0x1fff) << 48
    }

    fn holds(self) -> bool {
        self.0 != 0 && (self.0 & Self::TIMED == 0 || self.0 & 0x1fff << 48 == Self::stamp())
    }

    fn row(self, table: &Table) -> Option<&Row> {
        let row = table.rows.get((self.0 as u16 as usize).checked_sub(1)?)?;
        (row.generation.load(Ordering::Relaxed) == (self.0 >> 16) as u32
            && (self.0 & Self::DELEGATED != 0 || row.pid.load(Ordering::Relaxed) == self_pid()))
        .then_some(row)
    }
}

pub(super) fn forget(fd: c_int) {
    if let Some(slot) = FD_FLOW.get(fd as usize) {
        slot.store(0, Ordering::Relaxed);
    }
}

/// `bytes` passed through `fd`: every read and write of a guest socket comes here. After the first one a descriptor
/// costs a few loads and two additions.
pub(crate) fn moved(fd: c_int, sent: bool, bytes: u64) {
    let Some(table) = table().filter(|t| bytes != 0 && t.watched.load(Ordering::Relaxed) != 0) else { return };
    let Some(slot) = FD_FLOW.get(fd as usize) else { return };
    let mut flow = Flow(slot.load(Ordering::Relaxed));
    if !flow.holds() || (flow.0 & Flow::NONE == 0 && flow.row(table).is_none()) {
        flow = classify(table, fd);
        slot.store(flow.0, Ordering::Relaxed);
    }
    let Some(row) = flow.row(table) else { return };
    let packets = bytes.div_ceil(1460);
    let at = usize::from(sent) * 2;
    row.counts[at].fetch_add(bytes, Ordering::SeqCst);
    row.counts[at + 1].fetch_add(packets, Ordering::Relaxed);
    if row.quiet.load(Ordering::SeqCst) != 0 && row.quiet.swap(0, Ordering::SeqCst) != 0 {
        shm::wake_all(&table.events);
    }
}

fn classify(table: &Table, fd: c_int) -> Flow {
    let (Some(AF_INET | AF_INET6), Some(ty @ (SOCK_STREAM | SOCK_DGRAM))) =
        (get_socket_int(fd, SO_DOMAIN), get_socket_int(fd, SO_TYPE))
    else {
        return Flow(Flow::NONE);
    };
    let name = |which: unsafe extern "C" fn(c_int, *mut sockaddr, *mut socklen_t) -> c_int| {
        // SAFETY: the kernel writes at most the size of a zeroed sockaddr_storage.
        unsafe {
            let mut ss: sockaddr_storage = zeroed();
            let mut len = size_of::<sockaddr_storage>() as socklen_t;
            (which(fd, ptr::from_mut(&mut ss).cast(), &mut len) == 0).then_some(ss)
        }
    };
    let Some(local) = name(getsockname) else { return Flow(Flow::NONE) };
    let peer = name(getpeername);
    let udp = ty == SOCK_DGRAM;
    let timed = if udp || peer.is_none() { Flow::TIMED | Flow::stamp() } else { 0 };
    let index = match &peer {
        Some(peer) => connection_interface(fd, &local, peer),
        None => match source_ipv4(&local) {
            Some(ip) => Ok(bsd_if::net_ifindex_for_ipv4(ip)),
            None => bound_ifindex(fd).map(|i| if i != 0 { i } else { bsd_if::net_primary_ifindex() }),
        },
    };
    let kind = u32::from(udp)
        + match index {
            Ok(bsd_if::IFINDEX_WIFI) => 0,
            Ok(bsd_if::IFINDEX_CELL) => CELL,
            _ => return Flow(Flow::NONE | timed),
        };
    let me = self_pid();
    let pid = socket_attrs::delegated_pid(fd).unwrap_or(me);
    let ends = (darwin_name(Some(&local)), darwin_name(peer.as_ref()));
    let delegated = if pid == me { 0 } else { Flow::DELEGATED };
    match take_row(table, pid, kind, ends) {
        Some((row, generation)) => Flow((row as u64 + 1) | u64::from(generation) << 16 | timed | delegated),
        None => Flow(Flow::NONE | Flow::TIMED | Flow::stamp()),
    }
}

/// A Linux address as Darwin's `sockaddr_in` or `sockaddr_in6`; unspecified without one.
fn darwin_name(ss: Option<&sockaddr_storage>) -> [u8; 28] {
    let mut out = [0; 28];
    out[..2].copy_from_slice(&[16, 2]);
    let Some(ss) = ss else { return out };
    // SAFETY: the family names the layout.
    unsafe {
        match c_int::from(ss.ss_family) {
            AF_INET => {
                let sin = &*ptr::from_ref(ss).cast::<sockaddr_in>();
                out[2..4].copy_from_slice(&sin.sin_port.to_ne_bytes());
                out[4..8].copy_from_slice(&sin.sin_addr.s_addr.to_ne_bytes());
            }
            AF_INET6 => {
                let sin = &*ptr::from_ref(ss).cast::<sockaddr_in6>();
                let ip = Ipv6Addr::from(sin.sin6_addr.s6_addr);
                out[2..4].copy_from_slice(&sin.sin6_port.to_ne_bytes());
                match ip.to_ipv4_mapped() {
                    Some(ip) => out[4..8].copy_from_slice(&ip.octets()),
                    None => {
                        out[..2].copy_from_slice(&[28, 30]);
                        out[8..24].copy_from_slice(&ip.octets());
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// The row of `pid` for `kind`: its own, a free one, or that of the program that has been gone the longest.
fn take_row(table: &Table, pid: i32, kind: u32, ends: ([u8; 28], [u8; 28])) -> Option<(usize, u32)> {
    let info = info(pid).filter(|i| !i.exited)?;
    let who = Who {
        started_us: info.started_us,
        uid: info.cred.euid,
        name: info.comm,
        uuid: info.uuid,
        local: ends.0,
        remote: ends.1,
    };
    table.locked(|lists| {
        let rows = &table.rows;
        let pid_of = |row: &Row| row.pid.load(Ordering::Relaxed);
        let own = rows.iter().position(|row| {
            let owner = row.owner();
            pid_of(row) == pid && owner.kind == kind && owner.who.started_us == info.started_us
        });
        let at = own.or_else(|| rows.iter().position(|row| pid_of(row) == 0)).or_else(|| {
            let gone = rows.iter().enumerate().filter(|(_, row)| !row.lives());
            gone.min_by_key(|(_, row)| row.owner().order).map(|(i, _)| i)
        })?;
        let row = &rows[at];
        let mut owner = Owner { who, ..row.owner() };
        if own.is_none() {
            row.pid.store(0, Ordering::SeqCst);
            row.generation.fetch_add(1, Ordering::SeqCst);
            row.counts.iter().for_each(|c| c.store(0, Ordering::SeqCst));
            row.quiet.store(1, Ordering::SeqCst);
            lists.order += 1;
            (owner.kind, owner.order) = (kind, lists.order);
        }
        // SAFETY: the lock is held.
        unsafe { *row.owner.get() = owner };
        row.pid.store(pid, Ordering::SeqCst);
        Some((at, row.generation.load(Ordering::SeqCst)))
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counts {
    rx: u64,
    rx_packets: u64,
    tx: u64,
    tx_packets: u64,
}

impl Counts {
    fn of(row: &Row) -> Self {
        let n = |i: usize| row.counts[i].load(Ordering::SeqCst);
        Counts { rx: n(0), rx_packets: n(1), tx: n(2), tx_packets: n(3) }
    }

    fn since(self, base: Self) -> Self {
        Counts {
            rx: self.rx.saturating_sub(base.rx),
            rx_packets: self.rx_packets.saturating_sub(base.rx_packets),
            tx: self.tx.saturating_sub(base.tx),
            tx_packets: self.tx_packets.saturating_sub(base.tx_packets),
        }
    }

    fn bytes(self) -> u64 {
        self.rx + self.tx
    }
}

// ---- the clients ----------------------------------------------------------------------------------------------------

struct Watch {
    provider: u32,
    filter: u64,
    pid: i32,
    uuid: [u8; 16],
}

struct Source {
    id: u64,
    row: usize,
    generation: u32,
    kind: u32,
    pid: i32,
    who: Who,
    /// The row's counts where this source begins, and at the last look.
    base: Counts,
    seen: Counts,
    /// In the last report to the client.
    told: Option<Counts>,
    begun: Instant,
    begun_ticks: u64,
    part: u64,
}

struct Client {
    fd: c_int,
    inode: u64,
    watches: Vec<Watch>,
    sources: Vec<Source>,
    /// Where the row's next source begins: (row, generation, counts).
    ended: Vec<(usize, u32, Counts)>,
    next: u64,
    updates: bool,
    details: bool,
    context: u64,
    part: u64,
}

static LOCK: Lock = Lock::new();
static CLIENTS: Global<Vec<Client>> = Global::new(Vec::new());
static WATCHING: AtomicBool = AtomicBool::new(false);

pub(crate) fn before_fork() {
    LOCK.lock();
}

/// The parent's clients and its thread are not the child's.
pub(crate) fn after_fork(child: bool) {
    if child {
        // SAFETY: LOCK is held across the fork.
        unsafe { (*CLIENTS.get()).clear() };
        WATCHING.store(false, Ordering::Relaxed);
    }
    LOCK.unlock();
}

fn inode(fd: c_int) -> Option<u64> {
    // SAFETY: fstat writes a local stat.
    unsafe {
        let mut st: libc::stat = zeroed();
        (libc::fstat(fd, &mut st) == 0).then_some(st.st_ino as u64)
    }
}

/// CTLIOCGINFO. None: the control answers nobody, as without `ONEIOS_NTSTAT`. That is also what a program gets which
/// opened it in three processes within ten minutes: if it cannot live with an answer, it can without.
pub(crate) fn control_id(name: &[u8]) -> Option<u32> {
    let table = table().filter(|_| name == NAME)?;
    let me = info(self_pid())?;
    let now = seconds().max(1);
    let answered = table.locked(|lists| {
        let programs = &mut lists.clients;
        let at = programs.iter().position(|p| p.pid != 0 && p.name == me.comm);
        let program = &mut programs[at.or_else(|| programs.iter().position(|p| p.pid == 0))?];
        if program.pid != me.pid {
            if at.is_none() {
                *program = Opened { name: me.comm, pid: 0, at: [0; 2] };
            } else if program.at[0] != 0 && now.wrapping_sub(program.at[0]) < 600 {
                return None;
            }
            program.pid = me.pid;
            program.at = [program.at[1], now];
        }
        Some(CONTROL_ID)
    });
    if answered.is_none() {
        logf!("ikernel: ntstat: no statistics for %s (it started three times in ten minutes)", me.comm.as_ptr());
    }
    answered
}

pub(super) fn connect_control(fd: c_int, address: &[u8]) -> Sys {
    let result = netsrc::connect_self(fd, address, PREFIX);
    if result.err == 0 {
        // Replies are charged to the sender, which is this socket too.
        let room: c_int = 1 << 20;
        let len = size_of::<c_int>() as socklen_t;
        // SAFETY: a plain integer option. The second is the bounded form for a process without the capability.
        unsafe {
            if setsockopt(fd, SOL_SOCKET, libc::SO_SNDBUFFORCE, ptr::from_ref(&room).cast(), len) != 0 {
                setsockopt(fd, SOL_SOCKET, SO_SNDBUF, ptr::from_ref(&room).cast(), len);
            }
        }
    }
    result
}

pub(super) fn is_fd(fd: c_int) -> bool {
    netsrc::is_self(fd, PREFIX)
}

/// XNU asks for the entitlement, which root does not need.
#[cfg(not(test))]
fn allowed() -> bool {
    let exe = cbuf(unsafe { &*crate::g_exe_path.get() });
    crate::proc::cred_copy().euid == 0
        || crate::trap::entitlement(exe, c"com.apple.private.network.statistics", &mut [0; 8])
}

#[cfg(test)]
fn allowed() -> bool {
    true
}

pub(super) fn send_vectors(fd: c_int, vectors: &[iovec]) -> Sys {
    let mut request = [0u8; 512];
    let mut used = 0;
    for v in vectors {
        if v.iov_len > request.len() - used {
            return Sys::fail(d::err(EMSGSIZE));
        }
        if v.iov_len != 0 && !copy_in(request[used..].as_mut_ptr().cast(), v.iov_base as u64, v.iov_len) {
            return Sys::fail(d::EFAULT_);
        }
        used += v.iov_len;
    }
    let request = &request[..used];
    let (Some(table), Some(inode)) = (table(), inode(fd)) else { return Sys::fail(d::EINVAL_) };
    if used < 16 {
        return Sys::fail(d::EINVAL_);
    }
    let _hold = lock::Hold::new(&LOCK);
    // SAFETY: LOCK guards the list.
    let clients = unsafe { &mut *CLIENTS.get() };
    let at = clients.iter().position(|c| c.inode == inode).unwrap_or_else(|| {
        clients.push(Client {
            fd,
            inode,
            watches: Vec::new(),
            sources: Vec::new(),
            ended: Vec::new(),
            next: 1,
            updates: false,
            details: false,
            context: 0,
            part: 0,
        });
        clients.len() - 1
    });
    let client = &mut clients[at];
    client.fd = fd;
    client.request(table, request);
    let watched = !client.watches.is_empty();
    if watched && !WATCHING.swap(true, Ordering::Relaxed) && !start_watching() {
        WATCHING.store(false, Ordering::Relaxed);
    }
    Sys::ok(used as u64)
}

/// A message under construction, in the order of ntstat.h's structures.
struct Message(Vec<u8>);

impl Message {
    fn new(kind: u32, context: u64, flags: u16) -> Self {
        Message(Vec::with_capacity(1024)).u64(context).u32(kind).bytes(&[0; 2]).bytes(&flags.to_ne_bytes())
    }

    fn bytes(mut self, bytes: &[u8]) -> Self {
        self.0.extend_from_slice(bytes);
        self
    }

    fn u32(self, v: u32) -> Self {
        self.bytes(&v.to_ne_bytes())
    }

    fn u64(self, v: u64) -> Self {
        self.bytes(&v.to_ne_bytes())
    }

    fn zeros(mut self, n: usize) -> Self {
        self.0.resize(self.0.len() + n, 0);
        self
    }

    /// `nstat_counts`, 112 bytes.
    fn counts(mut self, c: Counts, kind: u32) -> Self {
        let on = |here: bool| if here { c } else { Counts::default() };
        let (cell, wifi) = (on(kind & CELL != 0), on(kind & CELL == 0));
        for v in [c.rx_packets, c.rx, c.tx_packets, c.tx, cell.rx, cell.tx, wifi.rx, wifi.tx, 0, 0] {
            self = self.u64(v);
        }
        self.zeros(8 * 4)
    }

    /// `nstat_detailed_counts`, 448 bytes: in all, mobile data, Wi-Fi of an access point, four more ways.
    fn detailed_counts(mut self, c: Counts, kind: u32) -> Self {
        for way in 0..7 {
            let here = match way {
                0 => true,
                1 => kind & CELL != 0,
                2 => kind & CELL == 0,
                _ => false,
            };
            let c = if here { c } else { Counts::default() };
            self = self.u64(c.rx_packets).u64(c.rx).u64(c.tx_packets).u64(c.tx).zeros(24);
        }
        self.zeros(3 * 8 + 4 * 4 + 16)
    }

    /// `nstat_tcp_descriptor` (376 bytes with the fields of version 27) or `nstat_udp_descriptor` (280).
    fn descriptor(self, s: &Source) -> Self {
        let cell = s.kind & CELL != 0;
        let index = if cell { bsd_if::IFINDEX_CELL } else { bsd_if::IFINDEX_WIFI };
        // CELLULAR | EXPENSIVE, or WIFI | WIFI_INFRA, and NON_LOCAL.
        let properties = 0x1000 | if cell { 0x44 } else { 0x0001_0008 };
        let pid = s.pid as u32;
        let ids = self.u64(u64::from(pid)).u64(u64::from(pid)).u64(s.begun_ticks).u64(crate::commpage::absolute_time());
        let name = |m: Message| m.bytes(&s.who.name).zeros(64 - s.who.name.len());
        let uuids = |m: Message| m.bytes(&s.who.uuid).bytes(&s.who.uuid).zeros(32);
        if s.provider() == TCP {
            const ESTABLISHED: u32 = 4;
            let m = ids.zeros(16 + 24).u32(index).u32(ESTABLISHED).zeros(9 * 4).u32(pid).u32(pid);
            let m = uuids(name(m.bytes(&s.who.local).bytes(&s.who.remote).zeros(16)));
            m.u32(u32::MAX).u32(s.who.uid).u32(0).u32(properties).zeros(4 + 32)
        } else {
            let m = ids.zeros(24).bytes(&s.who.local).bytes(&s.who.remote).u32(index).zeros(3 * 4).u32(pid);
            uuids(name(m).u32(pid)).u32(u32::MAX).u32(s.who.uid).u32(properties).zeros(4)
        }
    }

    fn send(mut self, fd: c_int) -> bool {
        let len = self.0.len() as u16;
        self.0[12..14].copy_from_slice(&len.to_ne_bytes());
        // SAFETY: one datagram from a live buffer, without waiting.
        unsafe { send(fd, self.0.as_ptr().cast(), self.0.len(), MSG_DONTWAIT | MSG_NOSIGNAL) >= 0 }
    }
}

impl Source {
    fn provider(&self) -> u32 {
        if self.kind & 1 == 0 {
            TCP
        } else {
            UDP
        }
    }

    fn row<'a>(&self, table: &'a Table) -> Option<&'a Row> {
        Some(&table.rows[self.row]).filter(|r| r.generation.load(Ordering::SeqCst) == self.generation)
    }

    /// Its counts now; of a program whose row is gone, those of the last look.
    fn counts(&self, table: &Table) -> Counts {
        self.row(table).map_or(self.seen, Counts::of).since(self.base)
    }

    fn report(&mut self, fd: c_int, table: &Table, kind: u32, context: u64, flags: u16) -> bool {
        let counts = self.counts(table);
        let m = Message::new(kind, context, flags).u64(self.id).u64(0);
        let m = match kind {
            COUNTS => m.counts(counts, self.kind),
            DESCRIPTION => m.u32(self.provider()).zeros(4).descriptor(self),
            UPDATE => m.counts(counts, self.kind).u32(self.provider()).zeros(4).descriptor(self),
            _ => m.detailed_counts(counts, self.kind).u32(self.provider()).zeros(4).descriptor(self),
        };
        let sent = m.send(fd);
        if sent && kind != DESCRIPTION {
            self.told = Some(counts);
        }
        sent
    }
}

impl Watch {
    fn takes(&self, pid: i32, kind: u32, who: &Who) -> bool {
        let properties = 0x1000 | if kind & CELL != 0 { 0x44 } else { 0x0001_0008 };
        let interfaces = self.filter & FILTER_INTERFACES;
        self.provider == if kind & 1 == 0 { TCP } else { UDP }
            && (interfaces == 0 || interfaces & properties != 0)
            && (self.filter & FILTER_BY_PID == 0 || self.pid == pid)
            && (self.filter & FILTER_BY_UUID == 0 || self.uuid == who.uuid)
    }
}

impl Client {
    fn filter(&self, provider: u32) -> u64 {
        self.watches.iter().find(|w| w.provider == provider).map_or(0, |w| w.filter)
    }

    fn request(&mut self, table: &Table, request: &[u8]) {
        let u64_at = |at: usize| request.get(at..at + 8).map(|b| u64::from_ne_bytes(b.try_into().unwrap()));
        let u32_at = |at: usize| request.get(at..at + 4).map(|b| u32::from_ne_bytes(b.try_into().unwrap()));
        let context = u64_at(0).unwrap();
        let kind = u32_at(8).unwrap();
        let flags = u16::from_ne_bytes(request[14..16].try_into().unwrap());
        let answer = match kind {
            ADD_ALL => match (u64_at(16), u32_at(32)) {
                (Some(filter), Some(provider)) => self.watch(
                    table,
                    Watch {
                        provider,
                        filter,
                        pid: u32_at(36).unwrap_or(0) as i32,
                        uuid: request.get(40..56).map_or([0; 16], |b| b.try_into().unwrap()),
                    },
                ),
                _ => Err(d::EINVAL_),
            },
            REMOVE => match u64_at(16).and_then(|id| self.sources.iter().position(|s| s.id == id)) {
                Some(at) => {
                    let s = self.sources.remove(at);
                    let _ = Message::new(REMOVED, 0, 0).u64(s.id).send(self.fd);
                    // The program's next traffic is another source, as its next socket would be. It is not woken for:
                    // a client that wants nothing of a program would be busy with every packet.
                    self.ended.retain(|e| e.0 != s.row);
                    self.ended.push((s.row, s.generation, Counts::of(&table.rows[s.row])));
                    Ok(None)
                }
                None => Err(d::ENOENT_),
            },
            QUERY | GET_DESCRIPTION | GET_UPDATE | GET_DETAILS => match u64_at(16) {
                Some(id) => self.query(table, kind, id, context, flags),
                None => Err(d::EINVAL_),
            },
            // One source by its addresses, an interface, the system's report: silence, as before.
            _ => Ok(None),
        };
        match answer {
            Ok(Some(flags)) => drop(Message::new(SUCCESS, context, flags).send(self.fd)),
            Ok(None) => {}
            Err(e) => drop(Message::new(ERROR, context, 0).u32(e as u32).zeros(4).bytes(request).send(self.fd)),
        }
    }

    fn watch(&mut self, table: &Table, watch: Watch) -> Result<Option<u16>, c_int> {
        if !(1..=LAST_PROVIDER).contains(&watch.provider) {
            return Err(d::ENOENT_);
        }
        if NOT_WATCHED.contains(&watch.provider) {
            return Err(d::ENOTSUP_);
        }
        if !allowed() {
            return Err(d::EPERM_);
        }
        if matches!(watch.provider, TCP | UDP) {
            self.updates |= watch.filter & FILTER_NO_ADDED != 0;
            // What moved before was another client's to count, or this one's in an earlier life.
            table.locked(|_| {
                for (i, row) in table.rows.iter().enumerate() {
                    let udp = watch.provider == UDP;
                    if row.pid.load(Ordering::Relaxed) == 0 || row.owner().kind & 1 != u32::from(udp) {
                        continue;
                    }
                    if !self.sources.iter().any(|s| s.row == i) && !self.ended.iter().any(|e| e.0 == i) {
                        self.ended.push((i, row.generation.load(Ordering::SeqCst), Counts::of(row)));
                    }
                    row.quiet.store(1, Ordering::SeqCst);
                }
            });
            self.watches.retain(|w| w.provider != watch.provider);
            self.watches.push(watch);
            table.watched.store(1, Ordering::SeqCst);
        }
        Ok(Some(0))
    }

    fn query(&mut self, table: &Table, kind: u32, id: u64, context: u64, flags: u16) -> Result<Option<u16>, c_int> {
        let reply = match kind {
            QUERY => COUNTS,
            GET_DESCRIPTION => DESCRIPTION,
            GET_UPDATE => UPDATE,
            _ => DETAILS,
        };
        self.updates |= kind == GET_UPDATE;
        self.details |= kind == GET_DETAILS;
        if id != EVERY_SOURCE {
            let fd = self.fd;
            let source = self.sources.iter_mut().find(|s| s.id == id).ok_or(d::ENOENT_)?;
            source.report(fd, table, reply, context, 0);
            return Ok(None);
        }
        let parts = flags & CONTINUATION != 0 && context != 0;
        if !parts || self.context != context {
            self.look(table, false);
            (self.context, self.part) = (context, self.part + 1);
        }
        let mut told = 0;
        for i in 0..self.sources.len() {
            let filter = self.filter(self.sources[i].provider());
            let s = &mut self.sources[i];
            if s.part == self.part {
                continue;
            }
            if parts && told == PART {
                return Ok(Some(CONTINUATION));
            }
            s.part = self.part;
            let boring = reply != DESCRIPTION && s.told == Some(s.counts(table));
            if !(boring && filter & FILTER_NO_BORING_POLL != 0) && s.report(self.fd, table, reply, 0, 0) {
                told += 1;
            }
        }
        self.context = 0;
        Ok(Some(0))
    }

    /// New sources for rows with new traffic, and with `tick` the end of those that paused, went on for long or lost
    /// their program. True while there are any.
    fn look(&mut self, table: &Table, tick: bool) -> bool {
        let fd = self.fd;
        for mut s in std::mem::take(&mut self.sources) {
            let row = s.row(table);
            let counts = row.map_or(s.seen, Counts::of);
            let over = row.is_none_or(|r| !table.locked(|_| r.lives()));
            if !over && !(tick && (counts == s.seen || s.begun.elapsed() >= LONGEST)) {
                if tick {
                    s.seen = counts;
                }
                self.sources.push(s);
                continue;
            }
            s.seen = counts;
            let filter = self.filter(s.provider());
            let boring = s.told == Some(counts.since(s.base)) && filter & FILTER_NO_BORING_CLOSE != 0;
            let told = boring
                || if self.details {
                    s.report(fd, table, DETAILS, 0, CLOSING)
                } else if self.updates {
                    s.report(fd, table, UPDATE, 0, CLOSING)
                } else {
                    s.report(fd, table, COUNTS, 0, CLOSING) && s.report(fd, table, DESCRIPTION, 0, CLOSING)
                };
            let flags = if boring { CLOSED_AFTER_FILTER } else { 0 };
            if !told || !Message::new(REMOVED, 0, flags).u64(s.id).send(fd) {
                self.sources.push(s); // its queue is full: later
                continue;
            }
            // `counts` was read before the report. What came in between is the next source's, and was told: begin there.
            let end = s.told.map_or(counts, |told| Counts {
                rx: s.base.rx + told.rx,
                rx_packets: s.base.rx_packets + told.rx_packets,
                tx: s.base.tx + told.tx,
                tx_packets: s.base.tx_packets + told.tx_packets,
            });
            self.ended.retain(|e| e.0 != s.row);
            self.ended.push((s.row, s.generation, end));
            if !over {
                table.rows[s.row].quiet.store(1, Ordering::SeqCst);
            }
        }
        for (i, row) in table.rows.iter().enumerate() {
            let pid = row.pid.load(Ordering::SeqCst);
            let generation = row.generation.load(Ordering::SeqCst);
            if pid == 0 || self.sources.iter().any(|s| s.row == i && s.generation == generation) {
                continue;
            }
            let base = self.ended.iter().find(|e| e.0 == i && e.1 == generation).map_or(Counts::default(), |e| e.2);
            if Counts::of(row).since(base).bytes() == 0 {
                continue;
            }
            let Owner { kind, who, .. } = table.locked(|_| row.owner());
            if row.generation.load(Ordering::SeqCst) != generation
                || !self.watches.iter().any(|w| w.takes(pid, kind, &who))
            {
                continue;
            }
            let s = Source {
                id: self.next,
                row: i,
                generation,
                kind,
                pid,
                who,
                base,
                seen: base,
                told: None,
                begun: Instant::now(),
                begun_ticks: crate::commpage::absolute_time(),
                part: 0,
            };
            let quiet = self.filter(s.provider()) & FILTER_NO_ADDED != 0;
            if quiet || Message::new(ADDED, 0, 0).u64(s.id).u32(s.provider()).zeros(4).send(fd) {
                self.next += 1;
                self.sources.push(s);
            }
        }
        !self.sources.is_empty()
    }
}

/// Looks after this process's clients: at once when a quiet program moves something, every [`PERIOD`] while there is
/// traffic, otherwise not at all. Ends with the last client.
extern "C" fn watch_clients(_: *mut c_void) -> *mut c_void {
    let Some(table) = table() else { return ptr::null_mut() };
    let mut last = Instant::now();
    loop {
        let events = table.events.load(Ordering::Acquire);
        let tick = last.elapsed() >= PERIOD;
        if tick {
            last = Instant::now();
        }
        let live = {
            let _hold = lock::Hold::new(&LOCK);
            // SAFETY: LOCK guards the list.
            let clients = unsafe { &mut *CLIENTS.get() };
            clients.retain(|c| inode(c.fd) == Some(c.inode));
            if clients.is_empty() {
                WATCHING.store(false, Ordering::Relaxed);
                return ptr::null_mut();
            }
            clients.iter_mut().fold(false, |live, c| c.look(table, tick) || live)
        };
        if !live {
            last = Instant::now();
        }
        let left = PERIOD.saturating_sub(last.elapsed()).max(Duration::from_millis(100));
        shm::wait(&table.events, events, if live { left.as_nanos() as i64 } else { -1 }, None);
    }
}

fn start_watching() -> bool {
    // SAFETY: a detached host thread without arguments (create_host_thread masks the guest's signals).
    unsafe {
        let mut attr = core::mem::MaybeUninit::<libc::pthread_attr_t>::uninit();
        if libc::pthread_attr_init(attr.as_mut_ptr()) != 0 {
            return false;
        }
        let mut tid = core::mem::MaybeUninit::<libc::pthread_t>::uninit();
        let ok = libc::pthread_attr_setdetachstate(attr.as_mut_ptr(), libc::PTHREAD_CREATE_DETACHED) == 0 && {
            #[cfg(not(test))]
            let rc =
                crate::signals::create_host_thread(tid.as_mut_ptr(), attr.as_ptr(), watch_clients, ptr::null_mut());
            #[cfg(test)]
            let rc = libc::pthread_create(tid.as_mut_ptr(), attr.as_ptr(), watch_clients, ptr::null_mut());
            rc == 0
        };
        libc::pthread_attr_destroy(attr.as_mut_ptr());
        ok
    }
}

// ---- the interfaces' own counters -----------------------------------------------------------------------------------

/// What `en0` (0) or `pdp_ip0` (1), the host's interface `name`, carried in this session's life of the host: received
/// packets and bytes, sent packets and bytes. Never less than before, though the host begins at 0 with every new link.
pub(crate) fn link_counters(which: usize, name: &[u8]) -> [u64; 4] {
    let Some(table) = table() else { return [0; 4] };
    let now = std::fs::read_to_string("/proc/net/dev").ok().and_then(|text| parse_counters(&text, before_nul(name)));
    table.locked(|lists| lists.links[which].add(now))
}

impl Link {
    fn add(&mut self, now: Option<[u64; 4]>) -> [u64; 4] {
        if let Some(now) = now {
            if now.iter().zip(self.last).any(|(now, last)| *now < last) {
                for (before, last) in self.before.iter_mut().zip(self.last) {
                    *before += last;
                }
            }
            self.last = now;
        }
        core::array::from_fn(|i| self.before[i] + self.last[i])
    }
}

/// One line of /proc/net/dev: received bytes, packets and six more, then sent bytes and packets.
fn parse_counters(text: &str, name: &[u8]) -> Option<[u64; 4]> {
    let name = std::str::from_utf8(name).ok().filter(|n| !n.is_empty())?;
    let line = text.lines().find_map(|l| l.trim_start().strip_prefix(name)?.strip_prefix(':'))?;
    let n: Vec<u64> = line.split_whitespace().map_while(|w| w.parse().ok()).collect();
    (n.len() >= 10).then(|| [n[1], n[0], n[9], n[8]])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::os::fd::AsRawFd;
    use std::sync::Mutex;

    static PEOPLE: Mutex<Option<HashMap<i32, Info>>> = Mutex::new(None);
    static ONE: Mutex<()> = Mutex::new(());
    const ME: i32 = 100;

    pub(super) fn self_pid() -> i32 {
        ME
    }

    pub(super) fn info(pid: i32) -> Option<Info> {
        PEOPLE.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(&pid).copied()
    }

    fn runs(pid: i32, name: &str, started_us: u64) {
        let mut comm = [0; 17];
        comm[..name.len()].copy_from_slice(name.as_bytes());
        // SAFETY: a plain record of integers.
        let mut cred: crate::proc::Cred = unsafe { zeroed() };
        cred.euid = 501;
        let info = Info { pid, started_us, comm, uuid: [pid as u8; 16], ppid: 1, pgid: pid, cred, exited: false };
        PEOPLE.lock().unwrap().get_or_insert_with(HashMap::new).insert(pid, info);
    }

    fn ends(pid: i32) {
        PEOPLE.lock().unwrap().as_mut().unwrap().remove(&pid);
    }

    /// An empty table, one test at a time.
    fn start() -> (std::sync::MutexGuard<'static, ()>, &'static Table) {
        let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        {
            let _guard = shm::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            shm::init();
        }
        TABLE.store(shm::make::<Table>(1), Ordering::Release);
        *PEOPLE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        runs(ME, "me", 1);
        (one, table().unwrap())
    }

    fn client(fd: c_int) -> Client {
        Client {
            fd,
            inode: 0,
            watches: Vec::new(),
            sources: Vec::new(),
            ended: Vec::new(),
            next: 1,
            updates: false,
            details: false,
            context: 0,
            part: 0,
        }
    }

    /// The client's end of a control socket, and iOS's.
    fn pair() -> (std::os::unix::net::UnixDatagram, std::os::unix::net::UnixDatagram) {
        let (a, b) = std::os::unix::net::UnixDatagram::pair().unwrap();
        b.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        (a, b)
    }

    fn next(ios: &std::os::unix::net::UnixDatagram) -> Option<(u32, u16, Vec<u8>)> {
        let mut m = vec![0; 2048];
        let n = ios.recv(&mut m).ok()?;
        m.truncate(n);
        assert_eq!(u16::from_ne_bytes(m[12..14].try_into().unwrap()) as usize, n);
        Some((u32_of(&m, 8), u16::from_ne_bytes(m[14..16].try_into().unwrap()), m))
    }

    fn u32_of(m: &[u8], at: usize) -> u32 {
        u32::from_ne_bytes(m[at..at + 4].try_into().unwrap())
    }

    fn u64_of(m: &[u8], at: usize) -> u64 {
        u64::from_ne_bytes(m[at..at + 8].try_into().unwrap())
    }

    fn add_all(context: u64, provider: u32, filter: u64) -> Vec<u8> {
        let m = Message::new(ADD_ALL, context, 0).u64(filter).u64(0).u32(provider).u32(0).zeros(16);
        assert_eq!(m.0.len(), 56);
        m.0
    }

    fn ask(kind: u32, context: u64, id: u64, flags: u16) -> Vec<u8> {
        Message::new(kind, context, flags).u64(id).0
    }

    /// `rx` and `tx` more bytes of a program's row.
    fn more(table: &Table, pid: i32, kind: u32, rx: u64, tx: u64) -> usize {
        let (at, _) = take_row(table, pid, kind, (darwin_name(None), darwin_name(None))).unwrap();
        for (i, n) in [rx, u64::from(rx > 0), tx, u64::from(tx > 0)].into_iter().enumerate() {
            table.rows[at].counts[i].fetch_add(n, Ordering::SeqCst);
        }
        at
    }

    #[test]
    fn an_apps_mobile_data_reaches_a_client_that_polls() {
        let (_one, table) = start();
        runs(200, "Safari", 5);
        more(table, 200, CELL, 9_999, 9_999); // before anybody asked
        let (host, ios) = pair();
        let mut c = client(host.as_raw_fd());
        for (provider, answer) in [(TCP, SUCCESS), (UDP, SUCCESS), (3, SUCCESS), (8, SUCCESS), (6, ERROR), (11, ERROR)]
        {
            c.request(table, &add_all(77, provider, 0));
            let (kind, _, m) = next(&ios).unwrap();
            assert_eq!((kind, u64_of(&m, 0)), (answer, 77), "{provider}");
        }
        assert!(next(&ios).is_none());

        more(table, 200, CELL, 50_000, 2_000);
        more(table, 200, 1, 300, 100);
        c.request(table, &ask(GET_UPDATE, 9, EVERY_SOURCE, 0));
        let added: Vec<_> = (0..2).map(|_| next(&ios).unwrap()).collect();
        assert!(added.iter().all(|a| a.0 == ADDED && a.2.len() == 32));
        assert_eq!((u32_of(&added[0].2, 24), u32_of(&added[1].2, 24)), (TCP, UDP));
        let (kind, _, m) = next(&ios).unwrap();
        assert_eq!((kind, m.len(), u64_of(&m, 16)), (UPDATE, 152 + 376, u64_of(&added[0].2, 16)));
        // nstat_counts: in all, over mobile data, over Wi-Fi.
        assert_eq!((u64_of(&m, 40), u64_of(&m, 56)), (50_000, 2_000));
        assert_eq!((u64_of(&m, 64), u64_of(&m, 72), u64_of(&m, 80), u64_of(&m, 88)), (50_000, 2_000, 0, 0));
        let tcp = &m[152..];
        assert_eq!((u64_of(tcp, 0), u32_of(tcp, 72), u32_of(tcp, 116), u32_of(tcp, 120)), (200, 5, 200, 200));
        assert_eq!((&tcp[196..203], &tcp[260..276]), (&b"Safari\0"[..], &[200u8; 16][..]));
        assert_eq!((u32_of(tcp, 328), u32_of(tcp, 336)), (501, 0x1044));
        let (kind, _, m) = next(&ios).unwrap();
        assert_eq!((kind, m.len()), (UPDATE, 152 + 280));
        assert_eq!((u64_of(&m, 64), u64_of(&m, 80), u64_of(&m, 88)), (0, 300, 100));
        let udp = &m[152..];
        assert_eq!(
            (u32_of(udp, 112), u32_of(udp, 128), u32_of(udp, 196), u32_of(udp, 272)),
            (4, 200, 200, 0x0001_1008)
        );
        assert_eq!(&udp[132..139], b"Safari\0");
        let (kind, _, m) = next(&ios).unwrap();
        assert_eq!((kind, u64_of(&m, 0)), (SUCCESS, 9));
        assert!(next(&ios).is_none());

        // One source alone, in its other forms; none for a number nobody was given.
        for (kind, reply, len) in
            [(QUERY, COUNTS, 144), (GET_DESCRIPTION, DESCRIPTION, 40 + 376), (GET_DETAILS, DETAILS, 488 + 376)]
        {
            c.request(table, &ask(kind, 5, 1, 0));
            let (kind, _, m) = next(&ios).unwrap();
            assert_eq!((kind, m.len(), u64_of(&m, 0)), (reply, len, 5));
            if reply == DETAILS {
                // nstat_media_stats: 56 bytes for each way.
                assert_eq!((u64_of(&m, 40), u64_of(&m, 96), u64_of(&m, 152)), (50_000, 50_000, 0));
            }
        }
        c.request(table, &ask(QUERY, 6, 99, 0));
        let (kind, _, m) = next(&ios).unwrap();
        assert_eq!((kind, u32_of(&m, 16), m.len()), (ERROR, d::ENOENT_ as u32, 24 + 24));
    }

    /// Whoever adds up the last counts of every source gets each byte once.
    #[test]
    fn sources_end_with_a_pause_after_a_while_and_with_the_program() {
        let (_one, table) = start();
        runs(200, "YouTube", 5);
        let (host, ios) = pair();
        let mut c = client(host.as_raw_fd());
        c.request(table, &add_all(1, TCP, 0));
        assert_eq!(next(&ios).unwrap().0, SUCCESS);
        let mut total = 0;
        let mut last = |ios: &std::os::unix::net::UnixDatagram| {
            let mut kinds = Vec::new();
            while let Some((kind, flags, m)) = next(ios) {
                kinds.push((kind, flags));
                if kind == COUNTS && flags & CLOSING != 0 {
                    total += u64_of(&m, 64);
                }
            }
            (kinds, total)
        };
        assert!(!c.look(table, true));
        let at = more(table, 200, CELL, 1_000, 10);
        assert!(c.look(table, true));
        assert_eq!(last(&ios), (vec![(ADDED, 0)], 0));
        more(table, 200, CELL, 500, 0);
        assert!(c.look(table, true) && c.look(table, false));
        assert_eq!(last(&ios).0, []);
        // Nothing since the last look: the end, and the next byte is heard of.
        table.rows[at].quiet.store(0, Ordering::SeqCst);
        assert!(!c.look(table, true));
        let end = vec![(COUNTS, CLOSING), (DESCRIPTION, CLOSING), (REMOVED, 0)];
        assert_eq!(last(&ios), (end.clone(), 1_500));
        assert_eq!(table.rows[at].quiet.load(Ordering::SeqCst), 1);
        // A stream that never pauses is told of while it goes on.
        more(table, 200, CELL, 7, 0);
        assert!(c.look(table, false));
        assert_eq!(last(&ios).0, [(ADDED, 0)]);
        c.sources[0].begun = Instant::now().checked_sub(LONGEST).unwrap_or(c.sources[0].begun);
        if c.sources[0].begun.elapsed() >= LONGEST {
            more(table, 200, CELL, 3, 0);
            assert!(!c.look(table, true));
            assert_eq!(last(&ios), (end.clone(), 1_510));
            more(table, 200, CELL, 1, 0);
            assert!(c.look(table, true));
            last(&ios);
        }
        // The program ends before the next look, and another one gets its row at last.
        more(table, 200, CELL, 90, 0);
        ends(200);
        assert!(!c.look(table, false));
        let (kinds, sum) = last(&ios);
        assert_eq!((kinds, sum % 100), (end, if sum > 1_600 { 1 } else { 97 }));
        runs(200, "Mail", 6);
        let other = more(table, 200, CELL, 4, 0);
        assert_ne!(other, at);
        assert!(c.look(table, false));
        assert_eq!(last(&ios).0, [(ADDED, 0)]);
    }

    #[test]
    fn a_long_list_comes_in_parts_and_filters_hold() {
        let (_one, table) = start();
        let (host, ios) = pair();
        let mut c = client(host.as_raw_fd());
        // Only mobile data, no word of new sources, nothing that did not change.
        c.request(table, &add_all(1, TCP, 4 | FILTER_NO_ADDED | FILTER_NO_BORING_POLL | FILTER_NO_BORING_CLOSE));
        assert_eq!(next(&ios).unwrap().0, SUCCESS);
        for pid in 1_000..1_070 {
            runs(pid, "app", 1);
            more(table, pid, CELL, 5, 5);
            more(table, pid, 0, 5, 5); // Wi-Fi
        }
        let mut told = std::collections::HashSet::new();
        for (count, flags) in [(PART, CONTINUATION), (20, 0)] {
            c.request(table, &ask(GET_UPDATE, 3, EVERY_SOURCE, CONTINUATION));
            for _ in 0..count {
                let (kind, _, m) = next(&ios).unwrap();
                assert_eq!((kind, u64_of(&m, 64)), (UPDATE, 5));
                assert!(told.insert(u64_of(&m, 16)));
            }
            let (kind, success, _) = next(&ios).unwrap();
            assert_eq!((kind, success), (SUCCESS, flags));
        }
        c.request(table, &ask(GET_UPDATE, 4, EVERY_SOURCE, CONTINUATION));
        assert_eq!(next(&ios).unwrap().0, SUCCESS);
        c.look(table, true);
        c.look(table, true);
        for _ in 0..70 {
            let (kind, flags, _) = next(&ios).unwrap();
            assert_eq!((kind, flags), (REMOVED, CLOSED_AFTER_FILTER));
        }
        assert!(next(&ios).is_none() && c.sources.is_empty());
    }

    #[test]
    fn a_full_table_gives_the_row_of_who_left_first() {
        let (_one, table) = start();
        for i in 0..ROWS as i32 {
            runs(2_000 + i, "app", 1);
            more(table, 2_000 + i, 0, 1, 1);
        }
        runs(1, "launchd", 1);
        let nowhere = (darwin_name(None), darwin_name(None));
        assert!(take_row(table, 1, 0, nowhere).is_none());
        ends(2_010);
        ends(2_003);
        assert_eq!(take_row(table, 1, 0, nowhere), Some((3, 2)));
        assert_eq!((Counts::of(&table.rows[3]).bytes(), table.rows[3].quiet.load(Ordering::SeqCst)), (0, 1));
        // The same number, another program.
        runs(2_500, "app", 9);
        assert_eq!(take_row(table, 2_500, 0, nowhere).unwrap().0, 10);
        assert!(take_row(table, 9_999, 0, nowhere).is_none());
    }

    #[test]
    fn a_program_that_keeps_starting_goes_without() {
        let (_one, _table) = start();
        assert!(control_id(b"com.apple.other").is_none());
        for (pid, answered) in [(1, true), (1, true), (2, true), (3, false), (4, false)] {
            ends(ME);
            runs(ME, "CommCenter", 1);
            PEOPLE.lock().unwrap().as_mut().unwrap().get_mut(&ME).unwrap().pid = pid;
            assert_eq!(control_id(NAME).is_some(), answered, "{pid}");
        }
        runs(ME, "symptomsd", 1);
        assert_eq!(control_id(NAME), Some(CONTROL_ID));
    }

    #[test]
    fn only_what_leaves_the_phone_is_counted() {
        let (_one, table) = start();
        table.watched.store(1, Ordering::SeqCst);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut a = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut b, _) = listener.accept().unwrap();
        a.write_all(b"loopback").unwrap();
        b.read_exact(&mut [0; 8]).unwrap();
        moved(a.as_raw_fd(), true, 8);
        assert!(FD_FLOW[a.as_raw_fd() as usize].load(Ordering::Relaxed) & Flow::NONE != 0);
        let file = std::fs::File::open("/proc/self/exe").unwrap();
        moved(file.as_raw_fd(), false, 4_096);
        assert_eq!(FD_FLOW[file.as_raw_fd() as usize].load(Ordering::Relaxed), Flow::NONE);
        forget(file.as_raw_fd());
        assert!(table.rows.iter().all(|r| r.pid.load(Ordering::Relaxed) == 0));

        // A descriptor that is known costs no look at the socket: its row counts, and a quiet one wakes the clients.
        let (at, generation) = take_row(table, ME, CELL, (darwin_name(None), darwin_name(None))).unwrap();
        let slot = &FD_FLOW[file.as_raw_fd() as usize];
        slot.store((at as u64 + 1) | u64::from(generation) << 16, Ordering::Relaxed);
        moved(file.as_raw_fd(), false, 3_000);
        moved(file.as_raw_fd(), true, 10);
        let counts = Counts { rx: 3_000, rx_packets: 3, tx: 10, tx_packets: 1 };
        assert_eq!((Counts::of(&table.rows[at]), table.events.load(Ordering::SeqCst)), (counts, 1));
        // Another program's descriptor of the same number is looked at again.
        table.rows[at].pid.store(300, Ordering::SeqCst);
        moved(file.as_raw_fd(), true, 10);
        assert_eq!((Counts::of(&table.rows[at]), slot.load(Ordering::Relaxed)), (counts, Flow::NONE));
        forget(file.as_raw_fd());
    }

    #[test]
    fn addresses_are_darwins() {
        let v4 = darwin_name(Some(&storage("10.1.2.3:443")));
        assert_eq!(&v4[..8], &[16, 2, 1, 187, 10, 1, 2, 3]);
        let mapped = darwin_name(Some(&storage("[::ffff:10.1.2.3]:443")));
        assert_eq!(mapped, v4);
        let v6 = darwin_name(Some(&storage("[2001:db8::7]:53")));
        assert_eq!((&v6[..4], v6[23]), (&[28, 30, 0, 53][..], 7));
        assert_eq!(&darwin_name(None)[..2], &[16, 2]);
    }

    fn storage(text: &str) -> sockaddr_storage {
        // SAFETY: both structures fit in sockaddr_storage.
        unsafe {
            let mut ss: sockaddr_storage = zeroed();
            match text.parse().unwrap() {
                std::net::SocketAddr::V4(a) => {
                    let sin = &mut *ptr::from_mut(&mut ss).cast::<sockaddr_in>();
                    (sin.sin_family, sin.sin_port) = (AF_INET as _, a.port().to_be());
                    sin.sin_addr.s_addr = u32::from_ne_bytes(a.ip().octets());
                }
                std::net::SocketAddr::V6(a) => {
                    let sin = &mut *ptr::from_mut(&mut ss).cast::<sockaddr_in6>();
                    (sin.sin6_family, sin.sin6_port) = (AF_INET6 as _, a.port().to_be());
                    sin.sin6_addr.s6_addr = a.ip().octets();
                }
            }
            ss
        }
    }

    #[test]
    fn an_interface_never_counts_backwards() {
        let text = "Inter-|   Receive\n face |bytes    packets\n    lo: 5 1 0 0 0 0 0 0 5 1 0 0 0 0 0 0\n\
                    rmnet_data1: 1000 10 0 0 0 0 0 0 200 2 0 0 0 0 0 0\nrmnet_data10:7 7 0 0 0 0 0 0 7 7 0 0 0 0 0 0\n";
        assert_eq!(parse_counters(text, b"rmnet_data1"), Some([10, 1000, 2, 200]));
        assert_eq!(parse_counters(text, b"rmnet_data10"), Some([7, 7, 7, 7]));
        assert_eq!((parse_counters(text, b"rmnet_data"), parse_counters(text, b"")), (None, None));
        let mut link = Link { last: [0; 4], before: [0; 4] };
        assert_eq!(link.add(Some([10, 1000, 2, 200])), [10, 1000, 2, 200]);
        assert_eq!(link.add(Some([1, 100, 1, 50])), [11, 1100, 3, 250]);
        assert_eq!(link.add(None), [11, 1100, 3, 250]);
        assert_eq!(link.add(Some([2, 200, 1, 60])), [12, 1200, 3, 260]);
    }

    /// Through the control socket itself, with the thread that watches.
    #[test]
    fn the_control_socket_answers_and_hears_of_new_traffic() {
        let (_one, table) = start();
        // SAFETY: a fresh socket; ownership goes to the UnixDatagram.
        let ios = unsafe {
            let fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC, 0);
            assert!(fd >= 0);
            <std::os::unix::net::UnixDatagram as std::os::fd::FromRawFd>::from_raw_fd(fd)
        };
        ios.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let fd = ios.as_raw_fd();
        set_inert_ctl(fd, true);
        let address = [32u8, 32, 2, 0, 2, 0, 0x53, 0x4e, 0, 0, 0, 0];
        assert_eq!(connect_control(fd, &address), Sys::ok(0));
        assert!(is_fd(fd) && !netsrc::is_fd(fd));
        super::super::tests::with_guest_page(|page| {
            let request = add_all(1, TCP, 0);
            // SAFETY: the page is mapped guest memory.
            unsafe { ptr::copy_nonoverlapping(request.as_ptr(), page, request.len()) };
            let vector = iovec { iov_base: page.cast(), iov_len: request.len() };
            assert_eq!(control_send(fd, &[vector]), Some(Sys::ok(request.len() as u64)));
        });
        assert_eq!(next(&ios).unwrap().0, SUCCESS);
        runs(200, "Maps", 1);
        let at = more(table, 200, CELL, 0, 0);
        table.rows[at].counts[0].fetch_add(10, Ordering::SeqCst);
        table.rows[at].quiet.store(0, Ordering::SeqCst);
        shm::wake_all(&table.events);
        let (kind, _, m) = next(&ios).unwrap();
        assert_eq!((kind, u32_of(&m, 24)), (ADDED, TCP));
        set_inert_ctl(fd, false);
        drop(ios);
        // The thread sees that its client is gone, and ends.
        let end = Instant::now() + Duration::from_secs(10);
        while WATCHING.load(Ordering::Relaxed) && Instant::now() < end {
            shm::wake_all(&table.events);
            std::thread::yield_now();
        }
        assert!(!WATCHING.load(Ordering::Relaxed));
    }
}
