// SPDX-License-Identifier: GPL-3.0-or-later

//! After iDroid's `tests/host/startordertest.cpp` and `startorderexectest.cpp`.

use std::cell::{Cell, RefCell};

use super::*;

fn cpus(list: &[usize]) -> libc::cpu_set_t {
    set_of(list.iter().copied())
}

fn listed(set: &libc::cpu_set_t) -> Vec<usize> {
    both(set, set).collect()
}

/// Four slower cores and four faster ones.
fn phone() -> Cores {
    Cores { slower: cpus(&[0, 1, 2, 3]), all: cpus(&[0, 1, 2, 3, 4, 5, 6, 7]) }
}

// A thread's cores as Linux keeps them: what was asked for, within what the cpuset allows.
thread_local! {
    static CPUSET: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    static MASK: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    static SETS: Cell<u32> = const { Cell::new(0) };
    /// A core that goes away once a thread is confined.
    static GONE: Cell<Option<usize>> = const { Cell::new(None) };
}

fn fake_get(_: libc::pid_t) -> Option<libc::cpu_set_t> {
    Some(MASK.with_borrow(|m| cpus(m)))
}

fn fake_set(_: libc::pid_t, want: &libc::cpu_set_t) -> bool {
    let want = listed(want);
    if want.len() == 2 {
        if let Some(gone) = GONE.get() {
            CPUSET.with_borrow_mut(|c| c.retain(|c| *c != gone));
        }
    }
    let now: Vec<usize> = CPUSET.with_borrow(|c| c.iter().copied().filter(|c| want.contains(c)).collect());
    if now.is_empty() {
        return false;
    }
    MASK.set(now);
    SETS.set(SETS.get() + 1);
    true
}

const FAKE: Affinity = Affinity { get: fake_get, set: fake_set };

fn allow(cpuset: &[usize], mask: &[usize]) {
    CPUSET.set(cpuset.to_vec());
    MASK.set(mask.to_vec());
    SETS.set(0);
}

fn mask() -> Vec<usize> {
    MASK.with_borrow(Clone::clone)
}

#[test]
fn a_program_s_part_goes_by_its_whole_name() {
    assert_eq!(part_of(b"/usr/sbin/notifyd"), Part::First);
    assert_eq!(part_of(b"/usr/libexec/localizationswitcherd"), Part::First);
    assert_eq!(part_of(b"/sbin/launchd"), Part::First);
    assert_eq!(part_of(b"/usr/libexec/searchd"), Part::Later);
    for usual in [
        b"/System/Library/CoreServices/SpringBoard.app/SpringBoard".as_slice(),
        b"/usr/libexec/backboardd", // ahead of all by its class (threads.rs)
        b"/usr/libexec/geod",       // audiomxd waits for it
        b"/usr/libexec/sharingd",   // AirDrop and the share sheet
        b"/usr/sbin/audiomxd",
        b"/usr/libexec/searchd2",
        b"/searchd/x",
        b"searchd",
        b"/",
        b"",
    ] {
        assert_eq!(part_of(usual), Part::Usual, "{}", String::from_utf8_lossy(usual));
    }
    assert!(FIRST.iter().all(|n| !LATER.contains(n)));
}

#[test]
fn the_start_has_an_end() {
    assert_eq!(left_of(1000, 1000, kStartMs), kStartMs);
    assert_eq!(left_of(1000, 1000 + kStartMs - 1, kStartMs), 1);
    assert_eq!(left_of(1000, 1000 + kStartMs, kStartMs), 0);
    assert_eq!(left_of(1000, 1000 + kStartMs, kLateMs), kLateMs - kStartMs, "a late daemon still comes last");
    assert_eq!(left_of(1000, 1000 + kLateMs, kLateMs), 0);
    assert_eq!(left_of(2000, 1000, kStartMs), 0, "a time before it");
    assert!(quiet(99, kLookMs) && !quiet(100, kLookMs), "quiet under 2 % of a core");
}

#[test]
fn a_daemon_gets_two_slower_cores_then_all_of_them_then_every_core() {
    let phone = phone();
    allow(&[0, 1, 2, 3, 4, 5, 6, 7], &[0, 1, 2, 3, 4, 5, 6, 7]);
    let few = confine(&phone, &FAKE).expect("confined");
    assert_eq!(mask(), [0, 1]);
    assert!(move_thread(&few, &phone.slower, 0, &FAKE), "the first minute is over");
    assert_eq!(mask(), [0, 1, 2, 3]);
    assert!(!move_thread(&few, &phone.slower, 0, &FAKE), "once");
    assert!(move_thread(&phone.slower, &phone.all, 0, &FAKE), "it is quiet");
    assert_eq!(mask(), [0, 1, 2, 3, 4, 5, 6, 7]);
    SETS.set(0);
    assert!(!move_thread(&phone.slower, &phone.all, 0, &FAKE) && SETS.get() == 0, "one that is not confined is let be");
    // One of the two is off at the release.
    allow(&[0, 1, 2, 3, 4, 5, 6, 7], &[1]);
    assert!(move_thread(&few, &phone.all, 0, &FAKE));
    assert_eq!(mask().len(), 8);
    // Android withholds the faster ones: it gets what there is, and is not taken for a confined one again.
    allow(&[0, 1, 2, 3], &[0, 1]);
    assert!(move_thread(&phone.slower, &phone.all, 0, &FAKE));
    assert_eq!(mask(), [0, 1, 2, 3]);
    assert!(!move_thread(&phone.slower, &phone.all, 0, &FAKE));
    // Every core counts as a slower one, as in the test below.
    allow(&[0, 1, 2, 3], &[0, 1]);
    let every = cpus(&[0, 1, 2, 3]);
    assert!(move_thread(&every, &every, 0, &FAKE) && mask() == [0, 1, 2, 3]);
    assert!(!move_thread(&every, &every, 0, &FAKE));
}

#[test]
fn cores_somebody_chose_stay_and_android_s_limits_hold() {
    let phone = phone();
    for chosen in [&[4usize, 5, 6, 7][..], &[0, 1, 2, 3]] {
        allow(&[0, 1, 2, 3, 4, 5, 6, 7], chosen);
        assert!(confine(&phone, &FAKE).is_none());
        assert_eq!(mask(), chosen);
    }
    // Within a cpuset: two that it allows, and back to all of them.
    allow(&[1, 2, 3, 4, 5], &[1, 2, 3, 4, 5]);
    let few = confine(&phone, &FAKE).expect("confined");
    assert_eq!(listed(&few), [1, 2]);
    assert!(move_thread(&few, &phone.all, 0, &FAKE));
    assert_eq!(mask(), [1, 2, 3, 4, 5]);
    // Only one of the slower ones is allowed: nothing changes.
    allow(&[3, 4, 5, 6, 7], &[3, 4, 5, 6, 7]);
    assert!(confine(&phone, &FAKE).is_none());
    assert_eq!((mask(), SETS.get()), (vec![3, 4, 5, 6, 7], 0));
    // One is taken away meanwhile: undone.
    allow(&[0, 1, 2, 3, 4, 5, 6, 7], &[0, 1, 2, 3, 4, 5, 6, 7]);
    GONE.set(Some(1));
    assert!(confine(&phone, &FAKE).is_none());
    GONE.set(None);
    assert_eq!(mask(), [0, 2, 3, 4, 5, 6, 7]);
}

#[test]
fn a_server_goes_first_and_a_busy_daemon_last() {
    if !crate::kevent::tests::isolated_kevent_test() {
        return;
    }
    let with = |part: Part, usual| {
        PART.store(part as u8, Ordering::Release);
        nice(usual)
    };
    assert_eq!([with(Part::Usual, 6), with(Part::Usual, -8)], [6, -8]);
    assert_eq!([with(Part::First, 6), with(Part::First, -8)], [kNiceFirst, -8]);
    assert_eq!([with(Part::Later, 6), with(Part::Later, 0)], [6, 0], "in the first minute the two cores do it");
    assert_eq!([with(Part::Last, -4), with(Part::Last, 15)], [kNiceLast, 15]);
}

/// On this machine's own cores (more than two, to show anything), with the thread that ends it.
#[test]
fn a_daemon_is_confined_until_its_time_is_up_and_an_exec_gives_the_cores_back() {
    if !crate::kevent::tests::isolated_kevent_test() {
        return;
    }
    let _ipc = shm::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    shm::init();
    let own = home_cores::affinity(0).unwrap();
    let mine = listed(&own);
    if mine.len() < 2 {
        return;
    }
    // As on the phone, not every core is a slower one (where there are more than the two that it takes).
    let slower = if mine.len() > 2 { cpus(&mine[..mine.len() - 1]) } else { own };
    assert!(CORES.set(Cores { slower, all: own }).is_ok());
    let s = shm::make::<Shared>(1);
    let began = |ago: i64| unsafe { (*s).began.store(coarse_ms() - ago, Ordering::Relaxed) };
    let now = || listed(&home_cores::affinity(0).unwrap());

    begin(b"/usr/libexec/searchd");
    assert_eq!(now(), mine, "no start noted, no order");
    began(0);
    SHARED.store(s, Ordering::Release);
    begin(b"/usr/libexec/geod");
    assert!(is(Part::Usual) && now() == mine);

    begin(b"/usr/libexec/searchd");
    assert!(is(Part::Later) && CONFINED.load(Ordering::Acquire));
    assert_eq!(now(), mine[..2]);
    // The threads it makes are confined with it.
    assert_eq!(std::thread::spawn(now).join().unwrap(), mine[..2]);
    end();
    assert!(is(Part::Usual) && !CONFINED.load(Ordering::Acquire));
    assert_eq!(now(), mine, "another program takes its place");

    // The first minute is over: every slower core, for a thread that was there before too, and all of them at the end.
    begin(b"/usr/libexec/searchd");
    let (at, end_of) = (std::sync::Barrier::new(2), std::sync::Barrier::new(2));
    std::thread::scope(|scope| {
        let other = scope.spawn(|| {
            let two = now();
            at.wait();
            end_of.wait();
            let eased = now();
            at.wait();
            end_of.wait();
            (two, eased, now())
        });
        at.wait();
        ease();
        assert!(is(Part::Last) && now() == listed(&slower));
        end_of.wait();
        at.wait();
        end();
        assert!(is(Part::Usual) && now() == mine);
        end_of.wait();
        assert_eq!(other.join().unwrap(), (mine[..2].to_vec(), listed(&slower), mine.clone()));
    });

    // A fork's child of a confined process is not one of these, and does not wait for a thread of its parent.
    begin(b"/usr/libexec/searchd");
    assert_eq!(now(), mine[..2]);
    ENDING.lock();
    after_fork();
    assert!(is(Part::Usual) && now() == mine);
    drop(Ending::hold());

    // After the first minute only the late ones are still put last.
    began(kStartMs + 10_000);
    begin(b"/usr/sbin/notifyd");
    assert!(is(Part::Usual));
    began(kLateMs + 10_000);
    begin(b"/usr/libexec/searchd");
    assert!(is(Part::Usual) && now() == mine);
    // SAFETY: two words of the arena.
    unsafe { assert_eq!(((*s).first.load(Ordering::Relaxed), (*s).later.load(Ordering::Relaxed)), (0, 3)) };
}

/// The thread that ends the part is told when a program in use waits for the daemon (`proc/needed.rs`).
#[test]
fn a_daemon_that_is_needed_goes_on_at_once() {
    if !crate::kevent::tests::isolated_kevent_test() {
        return;
    }
    let _ipc = shm::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    shm::init();
    crate::proc::init_first(1);
    let own = home_cores::affinity(0).unwrap();
    let mine = listed(&own);
    if mine.len() < 2 {
        return;
    }
    assert!(CORES.set(Cores { slower: own, all: own }).is_ok());
    let s = shm::make::<Shared>(1);
    // SAFETY: a word of the arena.
    unsafe { (*s).began.store(coarse_ms(), Ordering::Relaxed) };
    SHARED.store(s, Ordering::Release);
    let wait_for = |what: &str, done: &dyn Fn() -> bool| {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !done() {
            assert!(std::time::Instant::now() < end, "{what}");
            std::thread::yield_now();
        }
    };
    begin(b"/usr/libexec/contactsd");
    assert!(is(Part::Later) && confined());
    needed::tests::somebody_needs_this_one();
    wait_for("the first minute is over for it", &|| is(Part::Usual) && !confined());
    wait_for("its thread ended", &|| WAITER.load(Ordering::Acquire) == 0);
    assert_eq!(listed(&home_cores::affinity(0).unwrap()), mine);
}
