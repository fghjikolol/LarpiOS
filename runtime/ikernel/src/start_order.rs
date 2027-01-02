// SPDX-License-Identifier: GPL-3.0-or-later

//! Who runs first while iOS starts (iDroid #5682, `kernel/start_order.{h,cpp}`, Arlia Étoile, GPL-3.0-or-later).
//!
//! launchd starts its daemons along with SpringBoard, and for the first minute they keep every core busy. SpringBoard's
//! main thread then waits for its turn, and for the answers of a few servers that wait for theirs: the Home Screen is
//! there and does not react. For that minute the daemons that only sync, index or analyze, whose work nothing on the
//! screen waits for, share two of the slower cores, and the servers go first.
//!
//! Given every core then, those daemons fill them all for another minute or more, together, and heat the phone. So after
//! the first minute each gets the slower cores only (with `background_cores` the few of them that background work has),
//! after everybody else, until it is quiet by itself. One that a program in use waits for is let go at once
//! (`proc/needed.rs`).
//!
//! It goes by name: what a daemon will do, and who will wait for it, is not known at its start. One that is missing from
//! the lists runs as before. Where the phone's row asks for it (`ONEIOS_START_ORDER=1`), and off with
//! `ikernel-features=-start-order`.

use core::ffi::c_void;
use core::mem::zeroed;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicPtr, AtomicU32, AtomicU8, Ordering};
use std::sync::OnceLock;

use crate::features::{self, Feature};
use crate::global::Global;
use crate::lock::Lock;
use crate::proc::needed::{self, Held};
use crate::{background_cores, home_cores, shm, threads};

const kStartMs: i64 = 60_000;
/// A daemon that starts after the first minute, but before this, comes last as well.
const kLateMs: i64 = 180_000;
/// How often one looks whether it is quiet.
const kLookMs: i64 = 5_000;
/// The end for those that never are.
const kLongestMs: i64 = 600_000;
/// The same on the few cores of `background_cores`, where the work takes longer.
const kLongestOnFewMs: i64 = 1_800_000;

/// Of every thread of a server SpringBoard waits for, at least.
const kNiceFirst: i32 = -4;
/// Of every thread of a daemon that is still busy with the start's work.
const kNiceLast: i32 = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Part {
    Usual = 0,
    First,
    Later,
    /// A `Later` one after the first minute.
    Last,
}

/// SpringBoard's main thread asks these, or needs them to start what it asks. (backboardd is ahead of them all the time:
/// `threads::ProcessSchedTier::CompositorOrShell`.)
const FIRST: &[&[u8]] = &[
    b"notifyd",
    b"runningboardd",
    b"cfprefsd",
    b"lsd",
    b"launchd",
    b"biomed", // backboardd waits for this one and the next
    b"localizationswitcherd",
    b"chronod",
];

/// Not here: apsd, whose pushes and calls should come through at once, and geod: audiomxd asks it before it answers
/// anybody, and SpringBoard waits for that through liveactivitiesd. Nor sharingd, which iDroid has here: it answers other
/// devices over AirDrop, which iDroid does not have and which give up after a few seconds, and it makes the share sheet.
const LATER: &[&[u8]] = &[
    b"CallHistorySyncHelper",
    b"IMDPersistenceAgent",
    b"SafariBookmarksSyncAgent",
    b"ScreenTimeAgent",
    b"TrustedPeersHelper",
    b"accountsd",
    b"akd",
    b"amsaccountsd",
    b"appleaccountd",
    b"appstored",
    b"asd",
    b"assistantd",
    b"calaccessd",
    b"cdpd",
    b"cloudd",
    b"cloudphotod",
    b"contactsd",
    b"contextstored",
    b"coreduetd",
    b"coreidvd",
    b"corespeechd",
    b"dataaccessd",
    b"dmd",
    b"duetexpertd",
    b"eligibilityd",
    b"facetimemessagestored",
    b"fileproviderd",
    b"financed",
    b"findmydeviced",
    b"findmylocated",
    b"generativeexperiencesd",
    b"healthd",
    b"homed",
    b"identityservicesd",
    b"imagent",
    b"itunesstored",
    b"jetpackassetd",
    b"linkd",
    b"localspeechrecognition",
    b"locationd",
    b"mapssyncd",
    b"mediaanalysisd",
    b"mobileassetd",
    b"mstreamd",
    b"nsurlsessiond",
    b"passd",
    b"photoanalysisd",
    b"rapportd",
    b"remindd",
    b"searchd",
    b"searchpartyd",
    b"siriactionsd",
    b"sirittsd",
    b"spaceattributiond",
    b"storekitd",
    b"syncdefaultsd",
];

fn part_of(path: &[u8]) -> Part {
    if path.first() != Some(&b'/') {
        return Part::Usual;
    }
    let name = path.rsplit(|b| *b == b'/').next().unwrap_or_default();
    if FIRST.contains(&name) {
        Part::First
    } else if LATER.contains(&name) {
        Part::Later
    } else {
        Part::Usual
    }
}

/// Of the whole system, in the shared arena.
#[repr(C)]
struct Shared {
    /// `coarse_ms()` at the system's start.
    began: AtomicI64,
    /// For the log: how many went first, and how many shared the two cores.
    first: AtomicU32,
    later: AtomicU32,
}

/// The cores a thread may be given.
struct Cores {
    slower: libc::cpu_set_t,
    all: libc::cpu_set_t,
}

/// Null without a start order.
static SHARED: AtomicPtr<Shared> = AtomicPtr::new(core::ptr::null_mut());
static CORES: OnceLock<Cores> = OnceLock::new();

static PART: AtomicU8 = AtomicU8::new(Part::Usual as u8);
/// The process that `waiter_main` runs in.
static WAITER: AtomicI32 = AtomicI32::new(0);
/// Whether it is launchd, whose waiter tells the log what the first minute did.
static LAUNCHD: AtomicBool = AtomicBool::new(false);
/// What this process is confined to. Set before `CONFINED`, under `ENDING`.
static FEW: Global<libc::cpu_set_t> = Global::new(unsafe {
    // SAFETY: a cpu_set_t is plain bits.
    zeroed()
});
/// Whether a thread may still be confined. It outlives `PART` until every thread was released: a fork during the release
/// takes the confinement along.
static CONFINED: AtomicBool = AtomicBool::new(false);
/// Held while threads get their usual place back: what reads a thread's cores or state before `end()` returns must not
/// write them after it, over those of the program that comes next.
static ENDING: Lock = Lock::new();

struct Ending;
impl Ending {
    fn hold() -> Self {
        ENDING.lock();
        Self
    }
}
impl Drop for Ending {
    fn drop(&mut self) {
        ENDING.unlock();
    }
}

fn shared() -> Option<&'static Shared> {
    // SAFETY: null, or a block of the arena, which is never freed.
    unsafe { SHARED.load(Ordering::Acquire).as_ref() }
}

fn clock_ms(clock: libc::clockid_t) -> i64 {
    // SAFETY: clock_gettime fills the local.
    unsafe {
        let mut ts: libc::timespec = zeroed();
        libc::clock_gettime(clock, &mut ts);
        ts.tv_sec as i64 * 1000 + ts.tv_nsec as i64 / 1_000_000
    }
}

fn coarse_ms() -> i64 {
    clock_ms(libc::CLOCK_MONOTONIC_COARSE)
}

fn wait_ms(ms: i64) {
    std::thread::sleep(std::time::Duration::from_millis(ms.max(0) as u64));
}

fn left_of(start: i64, now: i64, length: i64) -> i64 {
    let left = start + length - now;
    if left > 0 && left <= length {
        left
    } else {
        0
    }
}

fn left_ms(length: i64) -> i64 {
    shared().map_or(0, |s| left_of(s.began.load(Ordering::Relaxed), coarse_ms(), length))
}

/// Under 2 % of a core.
fn quiet(cpu_ms: i64, wall_ms: i64) -> bool {
    cpu_ms * 50 < wall_ms
}

/// How a thread's cores are read and set.
pub(crate) struct Affinity {
    pub get: fn(libc::pid_t) -> Option<libc::cpu_set_t>,
    pub set: fn(libc::pid_t, &libc::cpu_set_t) -> bool,
}

pub(crate) const LINUX: Affinity = Affinity { get: home_cores::affinity, set: home_cores::set_affinity };

pub(crate) fn same(a: &libc::cpu_set_t, b: &libc::cpu_set_t) -> bool {
    // SAFETY: plain bits.
    unsafe { libc::CPU_EQUAL(a, b) }
}

pub(crate) fn both(a: &libc::cpu_set_t, b: &libc::cpu_set_t) -> impl Iterator<Item = usize> {
    let (a, b) = (*a, *b);
    // SAFETY: plain bits, every index below CPU_SETSIZE.
    (0..libc::CPU_SETSIZE as usize).filter(move |c| unsafe { libc::CPU_ISSET(*c, &a) && libc::CPU_ISSET(*c, &b) })
}

pub(crate) fn set_of(cpus: impl Iterator<Item = usize>) -> libc::cpu_set_t {
    // SAFETY: plain bits, every index below CPU_SETSIZE.
    unsafe {
        let mut set: libc::cpu_set_t = zeroed();
        cpus.for_each(|c| libc::CPU_SET(c, &mut set));
        set
    }
}

/// Two of the slower cores a thread may use, or none where there are no two.
fn few_of(cores: &Cores, allowed: &libc::cpu_set_t) -> Option<libc::cpu_set_t> {
    let few: Vec<usize> = both(&cores.slower, allowed).take(2).collect();
    (few.len() == 2).then(|| set_of(few.into_iter()))
}

/// Confines the calling thread, which the process's others inherit it from, and tells to what. Not where somebody chose
/// cores for it (`--p-cores`, `--e-cores`): asking for every core tells that from the cores that Android withholds by
/// itself (a cpuset, a core that is off), which it goes on withholding.
fn confine(cores: &Cores, sys: &Affinity) -> Option<libc::cpu_set_t> {
    let was = (sys.get)(0)?;
    let few = few_of(cores, &was)?;
    if !(sys.set)(0, &cores.all) {
        return None;
    }
    if !(sys.get)(0).is_some_and(|all| same(&all, &was)) {
        (sys.set)(0, &was);
        return None;
    }
    if !(sys.set)(0, &few) {
        return None;
    }
    // One of the two may have been taken away meanwhile: a single core for them all is too few.
    if (sys.get)(0).is_some_and(|now| same(&now, &few)) {
        return Some(few);
    }
    (sys.set)(0, &cores.all);
    None
}

/// Gives a thread the cores `to` if it is still confined to some of `few`; whether it has others now. (Android may go on
/// withholding what `to` adds.)
fn move_thread(few: &libc::cpu_set_t, to: &libc::cpu_set_t, tid: libc::pid_t, sys: &Affinity) -> bool {
    let Some(now) = (sys.get)(tid) else { return false };
    // (one of the two may be off)
    let confined = same(&set_of(both(&now, few)), &now) && !same(&now, to);
    confined && (sys.set)(tid, to) && (sys.get)(tid).is_some_and(|got| !same(&got, &now))
}

/// Every thread of the process. A confined one may start another meanwhile: again until none is.
fn move_all(few: &libc::cpu_set_t, to: &libc::cpu_set_t) {
    for _ in 0..16 {
        let Ok(tasks) = std::fs::read_dir("/proc/self/task") else { return };
        let moved = tasks
            .flatten()
            .filter_map(|t| t.file_name().to_string_lossy().parse::<libc::pid_t>().ok())
            .filter(|tid| move_thread(few, to, *tid, &LINUX))
            .count();
        if moved == 0 {
            return;
        }
    }
}

fn is(part: Part) -> bool {
    PART.load(Ordering::Acquire) == part as u8
}

/// Whether this process has the cores that its place in the start gives it.
pub(crate) fn confined() -> bool {
    CONFINED.load(Ordering::Acquire)
}

/// The nice of a thread that runs the program's code, where the usual one is `usual`.
pub fn nice(usual: i32) -> i32 {
    if is(Part::First) {
        usual.min(kNiceFirst)
    } else if is(Part::Last) {
        usual.max(kNiceLast)
    } else {
        usual
    }
}

/// `last`: no thread is confined after it.
fn end_part(last: bool) {
    let _hold = Ending::hold();
    let was = PART.swap(Part::Usual as u8, Ordering::AcqRel);
    needed::held_back(Held::No);
    if was == Part::First as u8 || was == Part::Last as u8 {
        threads::apply_nice_again();
    }
    if CONFINED.load(Ordering::Acquire) {
        if let Some(cores) = CORES.get() {
            // (the two are among the slower ones, for a thread that was not eased)
            move_all(&cores.slower, &cores.all);
        }
    }
    if last && CONFINED.swap(false, Ordering::AcqRel) && background_cores::on() {
        threads::apply_nice_again(); // its background threads to their cores
    }
}

/// The first minute is over: every slower core, or those of background work, and after everybody else.
fn ease() {
    let _hold = Ending::hold();
    let (later, last) = (Part::Later as u8, Part::Last as u8);
    if PART.compare_exchange(later, last, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return;
    }
    needed::held_back(Held::Last);
    threads::apply_nice_again();
    if let Some(cores) = CORES.get() {
        // SAFETY: written under ENDING, which is held.
        move_all(unsafe { &*FEW.get() }, background_cores::few().unwrap_or(&cores.slower));
    }
}

fn wait_until_quiet() {
    let cpu_ms = || clock_ms(libc::CLOCK_PROCESS_CPUTIME_ID);
    let (mut cpu, mut at) = (cpu_ms(), coarse_ms());
    let longest = if background_cores::on() { kLongestOnFewMs } else { kLongestMs };
    while is(Part::Last) && left_ms(longest) != 0 {
        if needed::sleep_unless_needed(kLookMs) {
            return;
        }
        let (cpu_now, now) = (cpu_ms(), coarse_ms());
        if quiet(cpu_now - cpu, now - at) {
            return;
        }
        (cpu, at) = (cpu_now, now);
    }
}

extern "C" fn waiter_main(_: *mut c_void) -> *mut c_void {
    // SAFETY: prctl reads a literal.
    unsafe { libc::prctl(libc::PR_SET_NAME, c"start-order".as_ptr()) };
    {
        let _hold = Ending::hold();
        if let Some(cores) = CORES.get().filter(|_| CONFINED.load(Ordering::Acquire)) {
            move_thread(&cores.slower, &cores.all, 0, &LINUX);
        }
    }
    let mut needed = false;
    while !needed {
        match left_ms(kStartMs) {
            0 => break,
            left if is(Part::Later) => needed = needed::sleep_unless_needed(left),
            left => wait_ms(left),
        }
    }
    if let Some(s) = shared().filter(|_| LAUNCHD.load(Ordering::Acquire)) {
        logf!(
            "ikernel: start-order: the first minute is over: %u servers went first, %u daemons shared two cores",
            s.first.load(Ordering::Relaxed),
            s.later.load(Ordering::Relaxed)
        );
    }
    if !needed {
        ease();
        wait_until_quiet();
    }
    WAITER.store(0, Ordering::Release);
    end_part(false);
    if CONFINED.load(Ordering::Acquire) {
        wait_ms(1000); // a thread that was being created during the release may only be there now
        end_part(true);
    }
    core::ptr::null_mut()
}

fn start_waiter() -> bool {
    // SAFETY: getpid has no precondition.
    let me = unsafe { libc::getpid() };
    if WAITER.swap(me, Ordering::AcqRel) == me {
        return true;
    }
    // SAFETY: the waiter takes no argument and is never joined.
    unsafe {
        let mut thread: libc::pthread_t = zeroed();
        let e = crate::signals::create_host_thread(&mut thread, core::ptr::null(), waiter_main, core::ptr::null_mut());
        if e != 0 {
            WAITER.store(0, Ordering::Release);
            return false;
        }
        libc::pthread_detach(thread);
    }
    true
}

/// Called in the first process, with the arena mapped: the start begins.
pub fn init() {
    // The nice of a thread is worked out from what it asked for, which only this feature keeps.
    let on = std::env::var("ONEIOS_START_ORDER").is_ok_and(|v| v == "1")
        && features::on(Feature::StartOrder)
        && features::on(Feature::QosPolicy);
    if !on {
        return;
    }
    let Some((slower, all)) = home_cores::slower_cores() else {
        logf!("ikernel: start-order: the cores are all alike: every daemon starts as before");
        return;
    };
    let _ = CORES.set(Cores { slower, all });
    let s = shm::make::<Shared>(1);
    // SAFETY: a fresh, zeroed block of the arena.
    unsafe { (*s).began.store(coarse_ms(), Ordering::Relaxed) };
    SHARED.store(s, Ordering::Release);
    // SAFETY: plain bits.
    let (slow, every) = unsafe { (libc::CPU_COUNT(&slower), libc::CPU_COUNT(&all)) };
    logf!("ikernel: start-order: on, %d of %d cores are the slower ones", slow, every);
}

/// The program at `path` starts in this process, on its first thread, before any other of its own.
pub fn begin(path: &[u8]) {
    let Some(s) = shared() else { return };
    let part = part_of(path);
    let length = if part == Part::Later { kLateMs } else { kStartMs };
    if part == Part::Usual || left_ms(length) == 0 {
        return;
    }
    if part == Part::Later {
        let _hold = Ending::hold();
        let Some(few) = CORES.get().and_then(|cores| confine(cores, &LINUX)) else { return };
        // SAFETY: under ENDING.
        unsafe { *FEW.get() = few };
        CONFINED.store(true, Ordering::Release);
        needed::held_back(Held::FirstMinute);
        s.later.fetch_add(1, Ordering::Relaxed);
    }
    PART.store(part as u8, Ordering::Release);
    if part == Part::First {
        s.first.fetch_add(1, Ordering::Relaxed);
        LAUNCHD.store(path.ends_with(b"/launchd"), Ordering::Release);
        threads::apply_nice_again();
    }
    // Without the thread that ends it, it must not begin. One that was about to end as this began has seen no part, or
    // ends this one: at worst it is over early.
    if !start_waiter() || left_ms(length) == 0 {
        end();
    }
}

/// Before another program replaces this one in the same process, and before cores are chosen for it.
pub fn end() {
    if shared().is_some() {
        end_part(true);
    }
}

/// In a fork's child: it is no daemon of these until it starts one.
pub fn after_fork() {
    PART.store(Part::Usual as u8, Ordering::Release); // (the child's nice is set again after this)
    ENDING.reset(); // its holder is a thread of the parent
    if CONFINED.swap(false, Ordering::AcqRel) {
        if let Some(cores) = CORES.get() {
            move_thread(&cores.slower, &cores.all, 0, &LINUX);
        }
    }
}

#[cfg(test)]
mod tests;
