// SPDX-License-Identifier: GPL-3.0-or-later

//! How the phone's network looks to NECP's clients: one look at it serves every program, and nobody waits for it with
//! a lock in hand.
//!
//! A look asks Linux for its interfaces and addresses over netlink. The kernel answers under its RTNL mutex, which
//! Android's Wi-Fi driver can keep for seconds. iKernel looked with NECP's lock held, and every thread of the program
//! that closed a file waited for that lock: on a Galaxy S25 Ultra the phone stood still for half a minute at a time
//! (#718, `kernel lock ... held > 5 s` is `G_NECP_LOCK` in the 0.1.129 that it ran).
//!
//! Every program with a client also looked for itself every three seconds, a hundred of them on a phone that does
//! nothing. Now the newest look lies in shared memory, and who finds it too old renews it on a thread of its own.

use super::*;
use core::ffi::c_void;

/// A program that asks gets a look at once. Older than this, it is renewed behind the answer, and a change is told.
const RECENT_NS: u64 = 250_000_000;
/// Good enough for the three-second check.
const CHECK_NS: u64 = 2_500_000_000;
/// Older than this, a program that asks has to wait for a new one.
const USABLE_NS: u64 = 10_000_000_000;

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub(super) struct Look {
    /// CLOCK_MONOTONIC when it began. One that had to wait never replaces one that began later.
    pub begun_ns: u64,
    pub routes: NecpRoutes,
    pub dns_hash: u32,
}

impl Look {
    /// Asks Linux. This is what can take seconds.
    fn take() -> Self {
        let begun_ns = now_ns();
        let mut routes = bsd_if::net_necp_interfaces();
        let root = Path::new(OsStr::from_bytes(path::root().to_bytes()));
        if !necp_uplink_ready(&routes, root) {
            routes.primary = 0;
        }
        let dns_hash = if routes.primary != 0 { host_dns4_hash() } else { 0 };
        Self { begun_ns, routes, dns_hash }
    }

    /// iOS's own tunnels lie in shared memory: never older than now.
    fn with_tunnels(mut self) -> Self {
        let routes = &mut self.routes;
        (routes.tunnel_families, routes.tunnel_route_generation, routes.tunnel_ipv4) = utun::necp_routes();
        self
    }
}

#[repr(C)]
struct Shared {
    lock: shm::Lock,
    last: Look,
    /// When a program last set out to renew it.
    asked_ns: u64,
}

static SHARED: AtomicPtr<Shared> = AtomicPtr::new(ptr::null_mut());

/// Once, before the first guest fork.
pub(super) fn init() {
    let p = crate::proc::shared_slot(c"necp-look", size_of::<Shared>()).cast::<Shared>();
    assert!(!p.is_null());
    SHARED.store(p, Ordering::Release);
}

fn with_shared<T>(f: impl FnOnce(&mut Shared) -> T) -> Option<T> {
    let p = SHARED.load(Ordering::Acquire);
    if p.is_null() {
        return None;
    }
    // SAFETY: the slot lives as long as the session, and its lock guards the rest of it.
    unsafe {
        let _hold = shm::Hold::new(&(*p).lock);
        Some(f(&mut *p))
    }
}

fn now_ns() -> u64 {
    let mut ts = timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a writable timespec.
    unsafe { clock_gettime(CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

fn publish(look: &Look) {
    with_shared(|shared| {
        if look.begun_ns >= shared.last.begun_ns {
            shared.last = *look;
        }
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    Use,
    UseAndRenew,
    Wait,
}

/// What a program does with a look that began at `begun` (0: there is none).
fn answer(now: u64, begun: u64) -> Answer {
    match now.saturating_sub(begun) {
        _ if begun == 0 => Answer::Wait,
        0..=RECENT_NS => Answer::Use,
        ..=USABLE_NS => Answer::UseAndRenew,
        _ => Answer::Wait,
    }
}

/// The unit tests change the network and ask at once, so there every look is a new one and nothing waits for a thread,
/// but for the test of just that.
#[cfg(test)]
static AS_ON_A_PHONE: AtomicBool = AtomicBool::new(false);

fn on_the_spot() -> bool {
    #[cfg(test)]
    return !AS_ON_A_PHONE.load(Ordering::Relaxed);
    #[cfg(not(test))]
    false
}

/// For a program that asks. Never with G_NECP_LOCK held.
pub(super) fn usable() -> Look {
    if !on_the_spot() {
        if let Some(last) = with_shared(|shared| shared.last) {
            let answer = answer(now_ns(), last.begun_ns);
            if answer == Answer::UseAndRenew {
                renew(RECENT_NS);
            }
            if answer != Answer::Wait {
                return last.with_tunnels();
            }
        }
    }
    let look = Look::take();
    publish(&look);
    look
}

/// For the three-second check, which runs on the thread of the program's timers and never waits. None: one is on its way.
pub(super) fn for_check() -> Option<Look> {
    if !on_the_spot() {
        if let Some(last) = with_shared(|shared| shared.last) {
            if last.begun_ns != 0 && now_ns().saturating_sub(last.begun_ns) <= CHECK_NS {
                return Some(last.with_tunnels());
            }
        }
    }
    renew(CHECK_NS);
    None
}

/// Whether this program is to look: nobody set out to within `every_ns`.
fn claim(shared: &mut Shared, now: u64, every_ns: u64) -> bool {
    let free = every_ns == 0 || shared.asked_ns == 0 || now.saturating_sub(shared.asked_ns) >= every_ns;
    if free {
        shared.asked_ns = now;
    }
    free
}

/// The thread under way, as host pid << 32 | how often it was asked, 0 for none. A fork's child has none.
static RUNNING: AtomicU64 = AtomicU64::new(0);

/// Notes one more wish. True: no thread of this process is under way to fulfil it.
fn wish(running: &AtomicU64, pid: u64) -> bool {
    let next = |was: u64| Some(if was >> 32 == pid { was + 1 } else { pid << 32 | 1 });
    running.fetch_update(Ordering::SeqCst, Ordering::SeqCst, next).is_ok_and(|was| was >> 32 != pid)
}

/// Looks and tells this program's clients, on a thread that may wait. `every_ns`: unless some program did so that
/// recently (0: in any case, the network has changed).
pub(super) fn renew(every_ns: u64) {
    if !with_shared(|shared| claim(shared, now_ns(), every_ns)).unwrap_or(true) && !on_the_spot() {
        return;
    }
    // SAFETY: getpid has no precondition.
    let pid = unsafe { getpid() } as u64;
    if !wish(&RUNNING, pid) {
        return;
    }
    if on_the_spot() || !start_thread() {
        look_and_tell(ptr::null_mut());
    }
}

fn start_thread() -> bool {
    // SAFETY: plain calls on locals. The thread is detached: nobody waits for its end.
    unsafe {
        let mut attr: pthread_attr_t = zeroed();
        if pthread_attr_init(&mut attr) != 0 {
            return false;
        }
        let mut thread = 0;
        let made = pthread_attr_setdetachstate(&mut attr, PTHREAD_CREATE_DETACHED) == 0
            && crate::signals::create_host_thread(&mut thread, &attr, look_and_tell, ptr::null_mut()) == 0;
        pthread_attr_destroy(&mut attr);
        made
    }
}

extern "C" fn look_and_tell(_: *mut c_void) -> *mut c_void {
    loop {
        let seen = RUNNING.load(Ordering::SeqCst);
        let look = Look::take();
        publish(&look);
        {
            let _lock = lock::Hold::new(&G_NECP_LOCK);
            // SAFETY: under the lock.
            unsafe { install_look(&look) };
        }
        // Asked again meanwhile: this look may have begun before the change that is meant.
        if RUNNING.compare_exchange(seen, 0, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
            return ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_waits_only_where_there_is_no_look_to_work_with() {
        let now = 60_000_000_000;
        assert_eq!(answer(now, 0), Answer::Wait);
        assert_eq!(answer(now, now), Answer::Use);
        assert_eq!(answer(now, now + 5), Answer::Use, "begun after the clock was read");
        assert_eq!(answer(now, now - RECENT_NS), Answer::Use);
        assert_eq!(answer(now, now - RECENT_NS - 1), Answer::UseAndRenew);
        assert_eq!(answer(now, now - USABLE_NS), Answer::UseAndRenew);
        assert_eq!(answer(now, now - USABLE_NS - 1), Answer::Wait);
    }

    #[test]
    fn one_program_looks_for_all_and_a_change_is_looked_at_by_each() {
        // SAFETY: all-zero is the slot as it is made.
        let mut shared: Shared = unsafe { zeroed() };
        let now = 60_000_000_000;
        assert!(claim(&mut shared, now, CHECK_NS));
        assert!(!claim(&mut shared, now + CHECK_NS - 1, CHECK_NS), "the second program of the same moment");
        assert!(claim(&mut shared, now + 1, 0), "the network changed");
        // Whoever set out may have been killed: the next one looks after the same time.
        assert!(claim(&mut shared, now + 1 + CHECK_NS, CHECK_NS));
    }

    #[test]
    fn one_thread_serves_every_wish_of_a_process_and_a_child_starts_its_own() {
        let running = AtomicU64::new(0);
        assert!(wish(&running, 7));
        let seen = running.load(Ordering::SeqCst);
        assert!(!wish(&running, 7), "the thread under way is asked once more");
        assert!(running.compare_exchange(seen, 0, Ordering::SeqCst, Ordering::SeqCst).is_err(), "so it goes on");
        assert!(wish(&running, 8), "a fork's child inherits the word, not the thread");
        let seen = running.load(Ordering::SeqCst);
        assert!(running.compare_exchange(seen, 0, Ordering::SeqCst, Ordering::SeqCst).is_ok());
        assert!(wish(&running, 8));
    }

    /// A look that waited for the kernel ends after one that began later: it must not bring the old network back.
    #[test]
    fn an_older_look_never_replaces_a_newer_one() {
        if !super::super::tests::isolated_necp_monitor() {
            return;
        }
        let fd = necp_open();
        assert_eq!(fd.err, 0);
        let fd = fd.v0 as c_int;
        let address = |last| u32::from_ne_bytes([192, 168, 1, last]);
        let look = |begun_ns, last| Look {
            begun_ns,
            routes: NecpRoutes { primary: INTERFACE_INDEX, wifi_addr: address(last), ..Default::default() },
            dns_hash: 1,
        };
        // SAFETY: the isolated child owns the descriptor and its mapping.
        unsafe {
            let hold = lock::Hold::new(&G_NECP_LOCK);
            let state = necp_descriptor(fd).unwrap().state.0;
            let seen = || (*state).inner.routes.wifi_addr;
            install_look(&look(20, 5));
            assert_eq!(seen(), address(5));
            install_look(&look(10, 9));
            assert_eq!(seen(), address(5));
            install_look(&look(30, 6));
            assert_eq!(seen(), address(6));
            drop(hold);
            net_fd_closed(fd);
            close(fd);
        }
    }

    #[test]
    fn a_look_serves_the_next_programs_and_is_renewed_behind_them() {
        if !super::super::tests::isolated_necp_monitor() {
            return;
        }
        init();
        AS_ON_A_PHONE.store(true, Ordering::Relaxed);
        let first = usable();
        assert!(first.begun_ns != 0);
        assert_eq!(usable().begun_ns, first.begun_ns, "the next program gets the same");
        assert_eq!(for_check().unwrap().begun_ns, first.begun_ns);
        let newer_than = |begun_ns| {
            let start = std::time::Instant::now();
            loop {
                let last = with_shared(|shared| shared.last.begun_ns).unwrap();
                if last > begun_ns && RUNNING.load(Ordering::SeqCst) == 0 {
                    return last;
                }
                assert!(start.elapsed().as_secs() < 20, "no thread looked");
                std::thread::yield_now();
            }
        };
        // The network changed: a thread looks, whatever lies there.
        renew(0);
        newer_than(first.begun_ns);
        // Half a second later a program is served at once, and a thread looks.
        let age = |by: u64| {
            with_shared(|shared| {
                shared.last.begun_ns = now_ns() - by;
                shared.asked_ns = now_ns() - by;
                shared.last.begun_ns
            })
            .unwrap()
        };
        let old = age(2 * RECENT_NS);
        assert_eq!(usable().begun_ns, old);
        newer_than(old);
        // The check never waits, and only one program looks for it.
        let old = age(2 * CHECK_NS);
        assert!(for_check().is_none());
        newer_than(old);
        let old = age(2 * CHECK_NS);
        with_shared(|shared| shared.asked_ns = now_ns());
        assert!(for_check().is_none());
        assert_eq!((RUNNING.load(Ordering::SeqCst), with_shared(|s| s.last.begun_ns)), (0, Some(old)));
        // One that nobody renewed for long is no answer.
        let old = age(2 * USABLE_NS);
        assert!(usable().begun_ns > old);
    }

    /// The fault of #718: while one thread looks, another closes a file.
    #[test]
    fn nobody_waits_for_a_look_with_the_lock_held() {
        if !super::super::tests::isolated_necp_monitor() {
            return;
        }
        let fd = necp_open().v0 as c_int;
        // SAFETY: as above. The closure stands for the kernel that does not answer.
        unsafe {
            let hold = lock::Hold::new(&G_NECP_LOCK);
            let (hold, ()) = without_lock(hold, || {
                let other = std::thread::spawn(|| {
                    let file = eventfd(0, EFD_CLOEXEC);
                    net_fd_closed(file);
                    close(file)
                });
                assert_eq!(other.join().unwrap(), 0);
            });
            drop(hold);
            net_fd_closed(fd);
            close(fd);
        }
    }
}
