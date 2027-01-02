// SPDX-License-Identifier: GPL-3.0-or-later

//! Background work on a few of the slower cores.
//!
//! On an iPhone XNU runs the threads of QoS background and maintenance on the efficiency cores alone, and with them every
//! thread of a program that launchd starts as a background daemon. Here such a thread only has a high nice, which is an
//! order and no limit: while nothing else runs, indexing, analyzing and syncing fill every core at the full clock. The
//! phone then shows a load near 100 % that nobody asked for, gets hot, and the limits for the heat slow down what is on
//! the screen.
//!
//! Where the phone's row asks for it (`ONEIOS_BACKGROUND_CORES=N`) these threads share N of the slower cores. Off with
//! `ikernel-features=-background-cores`.
//!
//! Most of iOS's daemons are adaptive ones, which XNU keeps in the background unless a program in use waits for them.
//! Here they have every core until they work for long (`proc/busy.rs`), and again when one waits (`proc/needed.rs`).
//!
//! The others may wait for a background thread. XNU then gives the holder of an unfair lock the priority of whoever waits
//! for it, and libdispatch raises a worker that more urgent work waits behind (bsdthread_ctl's overrides). Both are done
//! here too (`threads::lend_to_holder`, `threads::lend_override`), and a raised thread has every core again.

use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use crate::features::{self, Feature};
use crate::start_order::{self, both, same, set_of, Affinity, LINUX};
use crate::{home_cores, proc};

/// POSIX_SPAWN_PROC_TYPE_DAEMON_BACKGROUND, of a launchd job with `ProcessType` Background: background work alone.
const kDaemonBackground: u32 = 0x500;
/// From here on a nice is one of QoS background or maintenance (`threads::nice_for_qos`). Only the background threads of
/// backboardd and SpringBoard have a better one, and keep every core.
const kBackgroundNice: i32 = 10;

struct Cores {
    few: libc::cpu_set_t,
    all: libc::cpu_set_t,
}

/// Empty without the feature.
static CORES: OnceLock<Cores> = OnceLock::new();
/// The program put itself into the background: setpriority(PRIO_DARWIN_PROCESS, 0, PRIO_DARWIN_BG).
static ASKED: AtomicBool = AtomicBool::new(false);
/// Whether each thread of the program is a background one.
static WHOLE: AtomicBool = AtomicBool::new(false);

pub fn on() -> bool {
    CORES.get().is_some()
}

/// How many threads of background work can run at once.
pub fn count() -> Option<u64> {
    // SAFETY: plain bits.
    CORES.get().map(|cores| unsafe { libc::CPU_COUNT(&cores.few) } as u64)
}

pub(crate) fn few() -> Option<&'static libc::cpu_set_t> {
    CORES.get().map(|cores| &cores.few)
}

/// The first `n` of the slower cores. At least two, and two others are left.
fn split(n: usize, slower: &libc::cpu_set_t, all: libc::cpu_set_t) -> Option<Cores> {
    let cpus: Vec<usize> = both(slower, &all).take(n).collect();
    (n >= 2 && cpus.len() == n && both(&all, &all).count() >= n + 2)
        .then(|| Cores { few: set_of(cpus.into_iter()), all })
}

/// Called in the first process.
pub fn init() {
    let wanted = std::env::var("ONEIOS_BACKGROUND_CORES").ok().and_then(|n| n.parse().ok()).unwrap_or(0);
    // The nice says which threads these are, and only qos-policy makes it follow what they ask for.
    if wanted == 0 || !features::on(Feature::BackgroundCores) || !features::on(Feature::QosPolicy) {
        return;
    }
    if home_cores::chosen_by_hand() {
        logf!("ikernel: background-cores: off, --p-cores or --e-cores chooses the cores");
        return;
    }
    let Some(cores) = home_cores::slower_cores().and_then(|(slower, all)| split(wanted, &slower, all)) else {
        logf!("ikernel: background-cores: off, this phone has no %u slower cores to spare", wanted as u32);
        return;
    };
    // SAFETY: plain bits.
    let (few, all) = unsafe { (libc::CPU_COUNT(&cores.few), libc::CPU_COUNT(&cores.all)) };
    if CORES.set(cores).is_ok() {
        logf!("ikernel: background-cores: on, background work gets %d of %d cores", few, all);
    }
}

fn whole(spawn_type: u32) -> bool {
    on() && (spawn_type == kDaemonBackground || ASKED.load(Ordering::Relaxed))
}

/// A program starts, before its main thread gets its nice. What the one before asked for stays with the process, as in
/// XNU.
pub fn begin() {
    proc::leave_few();
    WHOLE.store(whole(proc::spawn_type()), Ordering::Release);
}

/// setpriority(PRIO_DARWIN_PROCESS, 0, PRIO_DARWIN_BG or 0).
pub fn set_process(background: bool) {
    if on() && ASKED.swap(background, Ordering::Relaxed) != background {
        WHOLE.store(whole(proc::spawn_type()), Ordering::Release);
        crate::threads::apply_nice_again();
    }
}

/// The nice of a thread whose usual one is `usual`.
pub fn nice(usual: i32) -> i32 {
    if WHOLE.load(Ordering::Acquire) {
        usual.max(kBackgroundNice)
    } else {
        usual
    }
}

/// Thread `tid` of this process has the nice `nice` now: background work goes to its cores, and back to all of them when
/// it is that no longer. What the start confined keeps its two cores until it is over (`start_order`).
pub fn place(tid: libc::pid_t, nice: i32) {
    if let Some(cores) = CORES.get() {
        if !start_order::confined() {
            place_on(cores, tid, nice >= kBackgroundNice || proc::on_few(), &LINUX);
        }
    }
}

/// Whether a thread of any process is on no other cores than those of background work.
pub(crate) fn is_there(tid: libc::pid_t) -> bool {
    CORES.get().is_some_and(|cores| (LINUX.get)(tid).is_some_and(|now| same(&set_of(both(&now, &cores.few)), &now)))
}

/// Every thread of the process `pid` to the cores of background work, or back those that do none.
pub(crate) fn place_process(pid: libc::pid_t, few: bool) {
    let Some(cores) = CORES.get() else { return };
    let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else { return };
    for tid in tasks.flatten().filter_map(|t| t.file_name().to_string_lossy().parse::<libc::pid_t>().ok()) {
        // SAFETY: getpriority only reads the thread's nice.
        let nice = || unsafe { libc::getpriority(libc::PRIO_PROCESS, tid as libc::id_t) };
        place_on(cores, tid, few || nice() >= kBackgroundNice, &LINUX);
    }
}

fn place_on(cores: &Cores, tid: libc::pid_t, background: bool, sys: &Affinity) {
    let Some(now) = (sys.get)(tid) else { return };
    let here = set_of(both(&now, &cores.few));
    let inside = same(&here, &now);
    if background && !inside {
        // Android may withhold some of them. A single core for all of it is too few.
        // SAFETY: plain bits.
        if unsafe { libc::CPU_COUNT(&here) } >= 2 {
            (sys.set)(tid, &here);
        }
    } else if !background && inside {
        (sys.set)(tid, &cores.all);
    }
}

/// Three of the eight cores of a Galaxy S25.
#[cfg(test)]
pub(crate) fn on_for_test() {
    let set = |n: usize| set_of(0..n);
    assert!(CORES.set(split(3, &set(6), set(8)).unwrap()).is_ok());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::threads::{nice_for_qos, ProcessSchedTier};
    use std::cell::{Cell, RefCell};

    fn cpus(list: &[usize]) -> libc::cpu_set_t {
        set_of(list.iter().copied())
    }

    fn listed(set: &libc::cpu_set_t) -> Vec<usize> {
        both(set, set).collect()
    }

    thread_local! {
        static CPUSET: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
        static MASK: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
        static SETS: Cell<u32> = const { Cell::new(0) };
    }

    // As Linux does it: what was asked for, within what the cpuset allows.
    const FAKE: Affinity = Affinity {
        get: |_| Some(MASK.with_borrow(|m| cpus(m))),
        set: |_, want| {
            MASK.set(CPUSET.with_borrow(|c| c.iter().copied().filter(|c| listed(want).contains(c)).collect()));
            SETS.set(SETS.get() + 1);
            true
        },
    };

    fn start(cpuset: &[usize], mask: &[usize]) {
        CPUSET.set(cpuset.to_vec());
        MASK.set(mask.to_vec());
        SETS.set(0);
    }

    fn mask() -> Vec<usize> {
        MASK.with_borrow(Clone::clone)
    }

    const ALL: [usize; 8] = [0, 1, 2, 3, 4, 5, 6, 7];

    /// Six slower cores and two faster ones, as in the Galaxy S25.
    fn s25() -> Cores {
        split(3, &cpus(&[0, 1, 2, 3, 4, 5]), cpus(&ALL)).expect("three of six")
    }

    #[test]
    fn background_work_gets_some_of_the_slower_cores() {
        assert_eq!(listed(&s25().few), [0, 1, 2]);
        let slower = cpus(&[0, 1, 2, 3]);
        for (n, all) in [(0, 8), (1, 8), (5, 8), (4, 5)] {
            assert!(split(n, &slower, cpus(&ALL[..all])).is_none(), "{n} of {all}");
        }
        assert!(split(2, &slower, cpus(&ALL[..4])).is_some());
    }

    #[test]
    fn a_thread_goes_there_and_back_with_its_nice() {
        let cores = s25();
        start(&ALL, &ALL);
        place_on(&cores, 0, false, &FAKE);
        assert_eq!((mask(), SETS.get()), (ALL.to_vec(), 0), "others are not touched");
        place_on(&cores, 0, true, &FAKE);
        place_on(&cores, 0, true, &FAKE);
        assert_eq!((mask(), SETS.get()), (vec![0, 1, 2], 1), "once");
        place_on(&cores, 0, false, &FAKE);
        assert_eq!(mask(), ALL);
        // SpringBoard's main thread on the faster cores after a touch.
        start(&ALL, &[6, 7]);
        place_on(&cores, 0, false, &FAKE);
        assert_eq!((mask(), SETS.get()), (vec![6, 7], 0));
        // Android's limits hold, and one core alone is too few.
        start(&[1, 2, 3, 4], &[1, 2, 3, 4]);
        place_on(&cores, 0, true, &FAKE);
        assert_eq!(mask(), [1, 2]);
        place_on(&cores, 0, false, &FAKE);
        assert_eq!(mask(), [1, 2, 3, 4]);
        start(&[2, 3, 4], &[2, 3, 4]);
        place_on(&cores, 0, true, &FAKE);
        assert_eq!((mask(), SETS.get()), (vec![2, 3, 4], 0));
    }

    #[test]
    fn the_nice_tells_background_work() {
        use ProcessSchedTier::*;
        for tier in [Default, ForegroundApp, BackgroundPoster] {
            for (qos, background) in [(1, true), (2, true), (3, false), (4, false), (5, false), (6, false), (0, false)]
            {
                assert_eq!(nice_for_qos(tier, qos, false) >= kBackgroundNice, background, "{tier:?} {qos}");
            }
            assert!(nice_for_qos(tier, 2, true) < kBackgroundNice, "libdispatch's manager");
        }
        assert!(nice_for_qos(CompositorOrShell, 2, false) < kBackgroundNice);
    }

    #[test]
    fn a_background_daemon_is_background_work_as_a_whole() {
        if !crate::kevent::tests::isolated_kevent_test() {
            return;
        }
        assert!(!whole(kDaemonBackground), "not without the feature");
        assert!(CORES.set(s25()).is_ok());
        let nices = || [nice(-4), nice(0), nice(15)];
        for (spawn_type, all) in
            [(0x500, true), (0x600, false), (0x400, false), (0x300, false), (0x100, false), (0, false)]
        {
            assert_eq!(whole(spawn_type), all, "{spawn_type:#x}");
            WHOLE.store(all, Ordering::Release);
            assert_eq!(nices(), if all { [10, 10, 15] } else { [-4, 0, 15] });
        }
        // One that puts itself there, and comes back.
        set_process(true);
        assert_eq!((nices(), count()), ([10, 10, 15], Some(3)));
        set_process(false);
        assert_eq!(nices(), [-4, 0, 15]);
    }
}
