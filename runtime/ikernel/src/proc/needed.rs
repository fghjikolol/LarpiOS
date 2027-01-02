// SPDX-License-Identifier: GPL-3.0-or-later

//! A daemon that a program in use waits for comes out of the background.
//!
//! XNU calls it importance: a question of the app on the screen takes the daemon it goes to off the efficiency cores
//! until the answer is there, and so on to whom that one asks. `start_order.rs` and `busy.rs` hold daemons back here, for
//! up to half an hour after iOS's start, on three slow cores and behind everybody else. Without importance an app waits
//! there with them: the share sheet of Photos asks `coreduetd`, `contactsd`, `linkd` and what analyzes the library, and the
//! app stands still until the last one has answered.
//!
//! So one that is asked is let go: at once, when an app in use wants an answer and iOS's first minute is over. Before,
//! while the Home Screen needs the cores, only when somebody has waited for the answer for longer than a moment
//! (`waits.rs`). It is not sent back while the questions go on.

use core::sync::atomic::{AtomicU32, Ordering};

use super::{by_pid, self_ptr, shm, table_ptr, Proc};
use crate::{background_cores, threads};

/// How long after a question the daemon counts as needed. One is rarely the only one.
const kLastsMs: i64 = 10_000;
/// The log names so many for each program that asks.
const kLines: u32 = 12;
static LINES: AtomicU32 = AtomicU32::new(0);

/// Who holds a daemon back (`Proc::held_back`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum Held {
    No = 0,
    /// `start_order.rs`, for iOS's first minute.
    FirstMinute = 1,
    /// The same after it, until the daemon is quiet.
    Last = 2,
}

fn now_ms() -> i64 {
    // SAFETY: clock_gettime fills the local.
    unsafe {
        let mut ts: libc::timespec = core::mem::zeroed();
        libc::clock_gettime(libc::CLOCK_MONOTONIC_COARSE, &mut ts);
        ts.tv_sec as i64 * 1000 + ts.tv_nsec as i64 / 1_000_000
    }
}

impl Proc {
    /// A program in use waits for its answers, or did a moment ago.
    pub(super) fn is_needed(&self) -> bool {
        self.needed.load(Ordering::Acquire) > now_ms()
    }

    /// Whether its answers come late because of us, other than for iOS's first minute.
    fn is_behind(&self) -> bool {
        self.on_few.load(Ordering::Acquire) || self.held_back.load(Ordering::Acquire) == Held::Last as u8
    }
}

fn me() -> Option<&'static Proc> {
    // SAFETY: this process's live slot of the shared table.
    (!table_ptr().is_null()).then(|| unsafe { &*self_ptr() })
}

/// Whether somebody at the screen waits while this process waits: an app that is not in the background, SpringBoard or
/// the compositor, and a daemon that one of them needs.
pub(crate) fn in_use() -> bool {
    let Some(me) = me() else { return false };
    // task_role_t: TASK_BACKGROUND_APPLICATION, TASK_THROTTLE_APPLICATION, TASK_DARWINBG_APPLICATION
    (threads::current_process_is_on_screen() && !matches!(me.task_role, 2 | 5 | 8)) || me.is_needed()
}

/// The process in slot `task` was asked for an answer. Its pid, if that should bring it forward: to be told to
/// [`need`] once the caller holds no lock.
pub(crate) fn behind(task: i32) -> Option<i32> {
    let t = table_ptr();
    if t.is_null() || !background_cores::on() {
        return None;
    }
    // SAFETY: a slot of the shared table, of which only atomics and the pid are read. At worst another process that took
    // the slot is let go.
    let p: &Proc = unsafe { (&(*t).procs).get(usize::try_from(task).ok()?)? };
    (p.is_behind() && in_use()).then_some(p.pid)
}

/// Somebody at the screen needs the answer of `pid`.
pub(crate) fn need(pid: i32) {
    let t = table_ptr();
    if t.is_null() || pid <= 1 {
        return;
    }
    // SAFETY: the lock guards the slot; what is used after it is an atomic of the shared table, which stays mapped.
    let (was_on_few, was_held, host, comm, seq) = unsafe {
        let _hold = shm::Hold::new(&(*t).lock);
        let p = by_pid(t, pid);
        if p.is_null() || (*p).exited || (*p).host_pid <= 0 || p == self_ptr() {
            return;
        }
        let p: &Proc = &*p;
        p.needed.store(now_ms() + kLastsMs, Ordering::Release);
        let held = p.held_back.load(Ordering::Acquire) != Held::No as u8;
        (p.on_few.swap(false, Ordering::AcqRel), held, p.host_pid, p.comm, &p.need_seq)
    };
    if was_on_few {
        background_cores::place_process(host, false);
    }
    if was_held {
        shm::wake_all(seq); // start_order's thread there
    }
    if (was_on_few || was_held) && LINES.fetch_add(1, Ordering::Relaxed) < kLines {
        // SAFETY: this process's live slot.
        let mine = unsafe { (*self_ptr()).comm };
        logf!("ikernel: importance: %s waits for %s (pid %d): it comes forward", mine.as_ptr(), comm.as_ptr(), pid);
    }
}

/// `start_order.rs` says whether it holds this process back.
pub(crate) fn held_back(how: Held) {
    if let Some(me) = me() {
        me.held_back.store(how as u8, Ordering::Release);
    }
}

/// Sleeps for `ms`, or until somebody needs this process (true).
pub(crate) fn sleep_unless_needed(ms: i64) -> bool {
    let Some(me) = me() else { return false };
    let until = now_ms() + ms;
    loop {
        let seq = me.need_seq.load(Ordering::Acquire);
        if me.is_needed() {
            return true;
        }
        let left = until - now_ms();
        if left <= 0 {
            return false;
        }
        shm::wait(&me.need_seq, seq, left * 1_000_000, None);
    }
}

/// Another program runs in this process now.
pub(crate) fn begin_program() {
    if let Some(me) = me() {
        me.needed.store(0, Ordering::Release);
        me.held_back.store(Held::No as u8, Ordering::Release);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    const DAEMON: i32 = 133;

    /// As [`need`] does it from another process.
    pub(crate) fn somebody_needs_this_one() {
        let me = me().unwrap();
        me.needed.store(now_ms() + kLastsMs, Ordering::Release);
        shm::wake_all(&me.need_seq);
    }

    /// The daemon in slot 1 of the table, next to this process in slot 0.
    fn daemon() -> &'static Proc {
        shm::init();
        super::super::init_first(1);
        // SAFETY: a fresh table, and a slot that nobody uses.
        unsafe {
            let p = core::ptr::addr_of_mut!((*table_ptr()).procs[1]);
            core::ptr::write_bytes(p, 0, 1);
            ((*p).used, (*p).pid, (*p).host_pid) = (true, DAEMON, i32::MAX - 7);
            &*p
        }
    }

    #[test]
    fn an_app_in_use_brings_the_daemon_forward_that_it_asks() {
        if !crate::kevent::tests::isolated_kevent_test() {
            return;
        }
        let p = daemon();
        p.on_few.store(true, Ordering::Release);
        threads::select_process_tier(b"/Applications/Photos.app/Photos");
        assert_eq!(behind(1), None, "not without the cores of background work");
        background_cores::on_for_test();
        assert_eq!(behind(1), Some(DAEMON));
        assert_eq!((behind(-1), behind(1 << 20), behind(0)), (None, None, None));
        // Held back by the start: only after its first minute.
        p.on_few.store(false, Ordering::Release);
        for (how, pid) in [(Held::No, None), (Held::FirstMinute, None), (Held::Last, Some(DAEMON))] {
            p.held_back.store(how as u8, Ordering::Release);
            assert_eq!(behind(1), pid, "{how:?}");
        }
        // SAFETY: this process's own slot, and no other thread of the test.
        let role = |role| unsafe { (*self_ptr()).task_role = role };
        role(2);
        assert_eq!(behind(1), None, "the app is in the background");
        role(1);
        threads::select_process_tier(b"/usr/libexec/sharingd");
        assert_eq!(behind(1), None, "a daemon that nobody waits for");
        me().unwrap().needed.store(now_ms() + 5_000, Ordering::Release);
        assert_eq!(behind(1), Some(DAEMON), "and one that somebody waits for");

        p.on_few.store(true, Ordering::Release);
        let seq = p.need_seq.load(Ordering::Acquire);
        need(DAEMON);
        assert!(p.is_needed() && !p.on_few.load(Ordering::Acquire) && p.need_seq.load(Ordering::Acquire) != seq);
        assert!(p.needed.load(Ordering::Acquire) <= now_ms() + kLastsMs);
        for nobody in [0, 1, 99] {
            need(nobody);
        }
        begin_program();
        assert!(!me().unwrap().is_needed());
    }

    #[test]
    fn a_daemon_that_is_held_back_hears_of_it_at_once() {
        if !crate::kevent::tests::isolated_kevent_test() {
            return;
        }
        daemon();
        let began = Instant::now();
        assert!(!sleep_unless_needed(60));
        assert!(began.elapsed() >= Duration::from_millis(50), "(the clock is a coarse one)");
        std::thread::scope(|scope| {
            let sleeper = scope.spawn(|| sleep_unless_needed(60_000));
            std::thread::sleep(Duration::from_millis(20));
            somebody_needs_this_one();
            assert!(sleeper.join().unwrap());
        });
        assert!(sleep_unless_needed(60_000) && began.elapsed() < Duration::from_secs(30), "it still is");
    }
}
