// SPDX-License-Identifier: GPL-3.0-or-later

//! Who keeps whom waiting.
//!
//! An app that freezes mostly waits for the answer of a daemon, which may wait for another one. iOS tells that to nobody
//! here: its watchdog ends an app only when it changes its place on the screen. So a thread that waits too long for one
//! answer says whom it asked, and says again when it goes on. The main thread of an app also says so when it waits for a
//! lock, a semaphore or a queue of its own program, and where it stands.
//!
//! The host keeps the last of these lines for the OneiOS app in iOS, "Long Waits" (`ikernel_host/long_waits.rs`), so
//! that a freeze has a name without a log. Off with `ikernel-features=-long-waits`.
//!
//! Long before that, a daemon that somebody at the screen waits for comes forward (`proc/needed.rs`).

use core::ffi::{c_char, c_int};
use core::sync::atomic::{AtomicU32, AtomicU8, Ordering};

use crate::features::{self, Feature};
use crate::global::cbuf;
use crate::ipc::{self, Receiver};
use crate::proc::needed;
use crate::{background_cores, proc, signals};

/// The main thread of an app: what is on the screen stands still.
const kSlowAppNs: i64 = 3_000_000_000;
/// Any other thread. Daemons ask each other for things that take a while.
const kSlowNs: i64 = 8_000_000_000;
/// After so long who was asked comes forward: the main thread of a program in use, and any other thread. Most answers
/// are there sooner, and a start of iOS has thousands of them.
const kNeedMainNs: i64 = 100_000_000;
const kNeedNs: i64 = 300_000_000;
/// It stays there for a while (`needed::kLastsMs`), and is asked again so long as the wait goes on, so many times.
const kNeedAgainNs: i64 = 5_000_000_000;
const kAsks: u8 = 12;
/// The lines of one program, and how many stacks go with them.
const kLines: u32 = 8;
const kStacks: u32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum For {
    /// The answer to message `id`, which went to this port (and its generation).
    Answer { port: u32, gen: u32, id: u32 },
    /// A lock, a semaphore or a queue of the program's own.
    Own,
}

/// One wait of the calling thread. It costs a look at the clock, and further calls of the kernel only when it is long.
pub(crate) struct Watch {
    what: Option<For>,
    began: i64,
    /// When who was asked is to come forward, in ns from `began`. 0: nobody is.
    need: i64,
    asks: u8,
    /// Where this process says whom the thread waits for ([`needed::waits_for`]).
    noted: Option<usize>,
    /// When to say it. 0: not at all.
    limit: i64,
    said: bool,
}

static LINES: AtomicU32 = AtomicU32::new(0);
static STACKS: AtomicU32 = AtomicU32::new(0);
/// Of this process: 0 not looked at, 1 an app, 2 anything else.
static KIND: AtomicU8 = AtomicU8::new(0);

fn now_ns() -> i64 {
    // SAFETY: clock_gettime fills the local.
    unsafe {
        let mut ts: libc::timespec = core::mem::zeroed();
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
        ts.tv_sec as i64 * 1_000_000_000 + ts.tv_nsec as i64
    }
}

/// An app that can be on the screen, not an extension or a service inside its bundle.
fn is_app(path: &[u8]) -> bool {
    let has = |part: &[u8]| path.windows(part.len()).any(|w| w == part);
    has(b".app/") && !has(b".appex/") && !has(b".xpc/") && !has(b"/SpringBoard.app/")
}

/// The last part of a program's path.
fn name_of(path: &[u8]) -> &[u8] {
    path.rsplit(|b| *b == b'/').next().unwrap_or(path)
}

fn own_path() -> &'static [u8] {
    // SAFETY: the path of this process's program, which is set before its first thread runs.
    cbuf(unsafe { &*crate::g_exe_path.get() }).to_bytes()
}

fn in_app() -> bool {
    if KIND.load(Ordering::Relaxed) == 0 {
        KIND.store(if is_app(own_path()) { 1 } else { 2 }, Ordering::Relaxed);
    }
    KIND.load(Ordering::Relaxed) == 1
}

/// Another program runs in this process now.
pub(crate) fn begin_program() {
    KIND.store(0, Ordering::Relaxed);
    LINES.store(0, Ordering::Relaxed);
    STACKS.store(0, Ordering::Relaxed);
}

fn tid() -> libc::pid_t {
    // SAFETY: gettid has no precondition.
    unsafe { libc::syscall(libc::SYS_gettid) as libc::pid_t }
}

fn on_main_thread() -> bool {
    // SAFETY: getpid has no precondition.
    tid() == unsafe { libc::getpid() }
}

impl Watch {
    pub(crate) const fn new() -> Self {
        Self { what: None, began: 0, need: 0, asks: 0, noted: None, limit: 0, said: false }
    }

    /// The thread is about to wait. Only the first word counts.
    pub(crate) fn begin(&mut self, what: For) {
        if self.what.is_some() {
            return;
        }
        let first = on_main_thread();
        let main = first && in_app();
        // What other threads wait for in their own program is their life: a worker without work does nothing else.
        if what == For::Own && !main {
            return;
        }
        if what != For::Own && background_cores::on() {
            self.need = if first && needed::in_use() { kNeedMainNs } else { kNeedNs };
        }
        if features::on(Feature::LongWaits) {
            self.limit = if main { kSlowAppNs } else { kSlowNs };
        }
        if self.need | self.limit != 0 {
            self.what = Some(what);
            self.began = now_ns();
        }
    }

    /// The next of the two moments, in ns from `began`.
    fn next(&self) -> Option<i64> {
        [self.need, self.limit].into_iter().filter(|at| *at != 0).min().filter(|_| self.what.is_some())
    }

    /// How long to wait in one go where `left` ns are wanted (below 0: until woken).
    pub(crate) fn slice(&self, left: i64) -> i64 {
        let Some(next) = self.next() else { return left };
        let until = (self.began + next - now_ns()).max(1_000_000);
        if left < 0 {
            until
        } else {
            left.min(until)
        }
    }

    /// After each go. No lock may be held.
    pub(crate) fn look(&mut self) {
        let Some(what) = self.what else { return };
        let now = now_ns();
        let waited = now - self.began;
        if self.need != 0 && waited >= self.need {
            // launchd holds the port until the daemon runs: it is asked again then, as is one that goes on waiting.
            let again = match what {
                For::Answer { port, gen, .. } => match ipc::receiver_of(port, gen) {
                    Receiver::Task { pid, .. } if pid > 1 && needed::in_use() => {
                        needed::need(pid);
                        kNeedAgainNs
                    }
                    // Nobody at the screen waits for this process. Whoever does later needs that one as well.
                    Receiver::Task { pid, .. } if pid > 1 => {
                        self.noted = needed::waits_for(pid);
                        0
                    }
                    _ => kNeedNs,
                },
                For::Own => 0,
            };
            self.asks += 1;
            self.need = if again == 0 || self.asks == kAsks { 0 } else { waited + again };
        }
        if self.limit == 0 || waited < self.limit {
            return;
        }
        if waited > 2 * self.limit {
            // iOS had suspended the program in between: nobody kept it waiting.
            self.began = now;
            return;
        }
        self.limit = 0;
        if LINES.fetch_add(1, Ordering::Relaxed) < kLines {
            self.said = true;
            say(what, waited);
        }
    }
}

fn say(what: For, waited: i64) {
    let (me, pid, tid) = (name_of(own_path()), proc::self_pid(), tid());
    let main = on_main_thread();
    let thread = if main { c"main thread" } else { c"thread" };
    let seconds = (waited / 1_000_000_000) as c_int;
    let (me_len, me) = (me.len().min(64) as c_int, me.as_ptr().cast::<c_char>());
    match what {
        For::Own => logf!(
            "ikernel: long wait: %.*s (pid %d, %s %d) has waited %d s for a lock or a queue of its own",
            me_len,
            me,
            pid,
            thread.as_ptr(),
            tid,
            seconds
        ),
        For::Answer { port, gen, id } => {
            let mut path = [0u8; 1024];
            let (asked, other, read): (&[u8], i32, bool) = match ipc::receiver_of(port, gen) {
                // launchd keeps the port of a service until its program takes it.
                Receiver::Task { pid: 1, .. } if pid != 1 => (b"a service that is not running", 1, false),
                Receiver::Task { pid: other, read } if other == pid => (b"itself", other, read),
                Receiver::Task { pid: other, read } if proc::path_of(other, &mut path) => {
                    (name_of(cbuf(&path).to_bytes()), other, read)
                }
                Receiver::Task { pid: other, read } => (b"a program", other, read),
                Receiver::Nobody => (b"nobody", 0, false),
                Receiver::Gone => (b"a program that has ended", 0, true),
            };
            logf!(
                "ikernel: long wait: %.*s (pid %d, %s %d) has waited %d s for an answer of %.*s (pid %d), which %s \
                 message %#x",
                me_len,
                me,
                pid,
                thread.as_ptr(),
                tid,
                seconds,
                asked.len().min(64) as c_int,
                asked.as_ptr().cast::<c_char>(),
                other,
                if read { c"has read".as_ptr() } else { c"has not read".as_ptr() },
                id
            );
        }
    }
    if main && in_app() && STACKS.fetch_add(1, Ordering::Relaxed) < kStacks {
        signals::log_own_stack();
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        if let Some(at) = self.noted {
            needed::has_answer(at);
        }
        if !self.said {
            return;
        }
        let me = name_of(own_path());
        let tenths = (now_ns() - self.began) / 100_000_000;
        logf!(
            "ikernel: long wait: %.*s (pid %d, thread %d) went on after %d.%d s",
            me.len().min(64) as c_int,
            me.as_ptr().cast::<c_char>(),
            proc::self_pid(),
            tid(),
            (tenths / 10) as c_int,
            (tenths % 10) as c_int
        );
    }
}

/// Waits for something of the program's own through `go`, which gets the longest time in ns (None: until woken) and
/// gives an errno, 0 when woken. `timeout` is the time the program asked for.
pub(crate) fn own(timeout: Option<u64>, mut go: impl FnMut(Option<u64>) -> c_int) -> c_int {
    let mut watch = Watch::new();
    watch.begin(For::Own);
    let left = timeout.map_or(-1, |ns| ns.min(i64::MAX as u64) as i64);
    let first = watch.slice(left);
    if first == left {
        return go(timeout);
    }
    let err = go(Some(first as u64));
    if err != libc::ETIMEDOUT {
        return err;
    }
    watch.look();
    go(timeout.map(|ns| ns - first as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apps_are_told_from_what_runs_behind_them() {
        for (path, app) in [
            (&b"/Applications/Camera.app/Camera"[..], true),
            (b"/private/var/containers/Bundle/Application/0A/Reddit.app/Reddit", true),
            (b"/System/Library/CoreServices/SpringBoard.app/SpringBoard", false),
            (b"/Applications/Photos.app/PlugIns/PhotosShare.appex/PhotosShare", false),
            (b"/System/Library/Frameworks/WebKit.framework/XPCServices/A.app/B.xpc/B", false),
            (b"/usr/libexec/sharingd", false),
        ] {
            assert_eq!(is_app(path), app, "{}", String::from_utf8_lossy(path));
        }
        assert_eq!(name_of(b"/usr/libexec/sharingd"), b"sharingd");
        assert_eq!(name_of(b"launchd"), b"launchd");
    }

    fn watch(ago_ms: i64, limit_ms: i64) -> Watch {
        let (began, limit) = (now_ns() - ago_ms * 1_000_000, limit_ms * 1_000_000);
        Watch { what: Some(For::Own), began, need: 0, asks: 0, noted: None, limit, said: false }
    }

    /// A wait is cut into two goes at most, and never made longer.
    #[test]
    fn only_a_watched_wait_is_cut() {
        let idle = Watch::new();
        assert_eq!((idle.slice(-1), idle.slice(5)), (-1, 5));
        let mut w = watch(0, 60_000);
        assert!((59_000_000_000..=60_000_000_000).contains(&w.slice(-1)));
        assert_eq!(w.slice(2_000_000), 2_000_000);
        w.look();
        assert!(!w.said, "too early");
        let late = watch(70_000, 60_000);
        assert_eq!(late.slice(-1), 1_000_000, "a wake in between leaves the rest");
        w.need = 5_000_000_000;
        assert!(w.slice(-1) <= 5_000_000_000, "first the one that was asked");
        w.need = 0;
        w.limit = 0;
        assert_eq!((w.slice(-1), w.slice(7)), (-1, 7), "said");
    }

    /// What iOS had suspended did not wait for anybody.
    #[test]
    fn a_suspended_program_begins_again() {
        let mut w = watch(1_000_000, 60_000);
        w.look();
        assert!(!w.said && now_ns() - w.began < 10_000_000_000);
        assert!(w.slice(-1) > 50_000_000_000);
    }

    /// Another thread's wait for its own program is nobody's business, and only a first word counts.
    #[test]
    fn workers_wait_in_peace() {
        let mut w = Watch::new();
        w.begin(For::Own);
        assert!(w.what.is_none());
        let asked = For::Answer { port: 7, gen: 1, id: 400 };
        w.begin(asked);
        w.begin(For::Answer { port: 8, gen: 1, id: 400 });
        assert_eq!((w.what, w.limit), (Some(asked), kSlowNs));
    }

    #[test]
    fn a_wait_for_itself_keeps_its_time_and_its_end() {
        let mut goes = Vec::new();
        let end = own(Some(5_000_000), |ns| {
            goes.push(ns);
            libc::ETIMEDOUT
        });
        assert_eq!((end, goes), (libc::ETIMEDOUT, vec![Some(5_000_000)]));
        assert_eq!(own(None, |ns| if ns.is_none() { 0 } else { libc::EINVAL }), 0);
    }
}
