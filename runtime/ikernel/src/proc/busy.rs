// SPDX-License-Identifier: GPL-3.0-or-later

//! Daemons that work for long share the cores of background work (`background_cores.rs`).
//!
//! Two of three of iOS's daemons are adaptive. XNU keeps such a one in the background, on the efficiency cores, unless a
//! program in use waits for its answer. Indexing after an update, a library that is analyzed or a sync that starts over
//! and over then costs an iPhone little. Here each of them has every core, and together they fill them all.
//!
//! So launchd's process looks at what they do: one that takes nearly half a core or more for eight seconds goes to those
//! few cores until it is quiet, or until a program in use waits for its answer (`needed.rs`). A long job that nobody waits
//! for goes on there, next to fewer others.

use core::sync::atomic::Ordering;
use std::sync::Mutex;

use super::{cbuf, find, kMaxProcs, shm, table_ptr, Proc};
use crate::background_cores;

const kLookNs: i64 = 4_000_000_000;
/// Of one core, over a look.
const kBusyPercent: i64 = 45;
const kQuietPercent: i64 = 10;
/// Busy looks in a row before it goes.
const kLooks: u8 = 2;
/// The log names so many of them in a session.
const kNamed: u32 = 60;

/// POSIX_SPAWN_PROC_TYPE_DAEMON_STANDARD and _DAEMON_ADAPTIVE. The interactive ones (sound, touch, the camera, calls) and
/// the apps are left alone, and the background ones are there already.
fn may_wait(spawn_type: u32, path: &[u8]) -> bool {
    matches!(spawn_type, 0x300 | 0x600)
        && [b".app/".as_slice(), b".appex/", b".xpc/"].iter().all(|kind| find(path, kind).is_none())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Step {
    Stay,
    /// To the few cores. Every look again while it is there: threads that were being made came after the first time.
    Keep,
    Release,
}

/// A daemon as the last look left it.
#[derive(Clone, Copy, Debug)]
struct Seen {
    pid: i32,
    host: i32,
    cpu_ns: i64,
    at: i64,
    busy: u8,
    few: bool,
}

impl Seen {
    fn step(&mut self, cpu_ns: i64, now: i64) -> (Step, i64) {
        let percent = (cpu_ns - self.cpu_ns) * 100 / (now - self.at).max(1);
        (self.cpu_ns, self.at) = (cpu_ns, now);
        self.busy = if percent >= kBusyPercent { (self.busy + 1).min(kLooks) } else { 0 };
        let step = match (self.few, percent < kQuietPercent) {
            (true, true) => Step::Release,
            (true, false) => Step::Keep,
            (false, _) if self.busy == kLooks => Step::Keep,
            (false, _) => Step::Stay,
        };
        (step, percent)
    }
}

/// The CPU time of a process with the threads that ended.
fn cpu_ns(host: libc::pid_t) -> Option<i64> {
    // MAKE_PROCESS_CPUCLOCK(pid, CPUCLOCK_SCHED), linux/posix-timers.h
    let clock = (!host << 3) | 2;
    // SAFETY: clock_gettime fills the local, or fails for a process that is gone.
    unsafe {
        let mut ts: libc::timespec = core::mem::zeroed();
        (libc::clock_gettime(clock, &mut ts) == 0).then(|| ts.tv_sec as i64 * 1_000_000_000 + ts.tv_nsec as i64)
    }
}

struct State {
    last: i64,
    seen: Vec<Seen>,
    named: u32,
}
static STATE: Mutex<State> = Mutex::new(State { last: 0, seen: Vec::new(), named: 0 });

/// Marks the daemon, if it still is the one that was looked at.
fn mark(slot: usize, was: &Seen, few: bool) -> bool {
    let t = table_ptr();
    // SAFETY: the lock guards the slot; on_few is an atomic of the shared table.
    unsafe {
        let _hold = shm::Hold::new(&(*t).lock);
        let p: &Proc = &(&(*t).procs)[slot];
        let same = p.used && !p.exited && p.pid == was.pid && p.host_pid == was.host && !(few && p.is_needed());
        if same {
            p.on_few.store(few, Ordering::Release);
        }
        same
    }
}

/// Only launchd's process calls this, from its look at the memory every second.
pub(super) fn look(now: i64) {
    if !background_cores::on() {
        return;
    }
    let Ok(mut state) = STATE.try_lock() else { return };
    let state = &mut *state;
    if now - state.last < kLookNs {
        return;
    }
    state.last = now;
    let mut daemons: Vec<(usize, i32, i32, [u8; 17], bool)> = Vec::with_capacity(kMaxProcs);
    let t = table_ptr();
    // SAFETY: copies scalars under the table's lock.
    unsafe {
        let _hold = shm::Hold::new(&(*t).lock);
        for (k, p) in (*t).procs.iter().enumerate() {
            if p.used && !p.exited && p.host_pid > 0 && p.pid > 1 && may_wait(p.spawn_type, cbuf(&p.path).to_bytes()) {
                daemons.push((k, p.pid, p.host_pid, p.comm, p.is_needed()));
            }
        }
    }
    let was = std::mem::take(&mut state.seen);
    for (slot, pid, host, comm, needed) in daemons {
        let Some(cpu) = cpu_ns(host) else { continue };
        // Who is needed was let go (`needed.rs`), and is looked at anew once it is not.
        let known = was.iter().find(|s| s.pid == pid && s.host == host && !needed);
        let mut one = known.copied().unwrap_or(Seen { pid, host, cpu_ns: cpu, at: now, busy: 0, few: false });
        if known.is_some() {
            let (step, percent) = one.step(cpu, now);
            let first = !one.few;
            match step {
                Step::Stay => {}
                // While iOS starts `start_order` keeps many of them there, and lets them go.
                Step::Keep if first && background_cores::is_there(host) => {}
                Step::Keep => {
                    one.few = mark(slot, &one, true);
                    if one.few {
                        background_cores::place_process(host, true);
                        if first && state.named < kNamed {
                            state.named += 1;
                            logf!(
                                "ikernel: background-cores: %s (pid %d) is busy for long (%d %% of a core): it shares them now",
                                comm.as_ptr(),
                                pid,
                                percent as i32
                            );
                        }
                    }
                }
                Step::Release => {
                    one.few = false;
                    if mark(slot, &one, false) {
                        background_cores::place_process(host, false);
                    }
                }
            }
        }
        state.seen.push(one);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: i64 = 1_000_000_000;

    #[test]
    fn adaptive_daemons_may_wait_and_what_is_in_use_may_not() {
        for path in [
            b"/usr/libexec/searchd".as_slice(),
            b"/System/Library/PrivateFrameworks/CloudKitDaemon.framework/Support/cloudd",
        ] {
            assert!(may_wait(0x600, path) && may_wait(0x300, path));
            // none, an app, interactive, background, a driver
            for spawn_type in [0, 0x100, 0x400, 0x500, 0x700] {
                assert!(!may_wait(spawn_type, path), "{spawn_type:#x}");
            }
        }
        for path in [
            b"/Applications/MobileSafari.app/MobileSafari".as_slice(),
            b"/System/Library/Frameworks/WebKit.framework/XPCServices/com.apple.WebKit.WebContent.xpc/com.apple.WebKit.WebContent",
            b"/private/var/containers/Bundle/Application/X/Y.app/PlugIns/Z.appex/Z",
        ] {
            assert!(!may_wait(0x600, path));
        }
    }

    #[test]
    fn a_daemon_goes_after_two_busy_looks_and_comes_back_when_it_is_quiet() {
        let mut d = Seen { pid: 40, host: 4000, cpu_ns: 0, at: 0, busy: 0, few: false };
        let (mut cpu, mut now) = (0, 0);
        let mut look = |d: &mut Seen, percent: i64| {
            now += 4 * S;
            cpu += 4 * S * percent / 100;
            let (step, got) = d.step(cpu, now);
            assert_eq!(got, percent);
            d.few = match step {
                Step::Stay => d.few,
                Step::Keep => true,
                Step::Release => false,
            };
            step
        };
        // An answer that takes a whole look, and then nothing.
        assert_eq!([look(&mut d, 100), look(&mut d, 0), look(&mut d, 90)], [Step::Stay; 3]);
        // Work that goes on.
        assert_eq!([look(&mut d, 300), look(&mut d, 30), look(&mut d, 9)], [Step::Keep, Step::Keep, Step::Release]);
        assert_eq!([look(&mut d, 44), look(&mut d, 45), look(&mut d, 45)], [Step::Stay, Step::Stay, Step::Keep]);
        // Another one's turn: the same moment twice does no harm.
        assert_eq!(d.step(cpu, now).1, 0);
    }

    #[test]
    fn a_process_s_time_has_all_its_threads() {
        // SAFETY: getpid has no precondition.
        let me = unsafe { libc::getpid() };
        let before = cpu_ns(me).unwrap();
        std::thread::spawn(|| {
            let end = std::time::Instant::now() + std::time::Duration::from_millis(30);
            while std::time::Instant::now() < end {}
        })
        .join()
        .unwrap();
        assert!(cpu_ns(me).unwrap() - before > 5_000_000, "a thread that ended counts");
        assert_eq!(cpu_ns(0x3fff_fff0), None);
    }
}
