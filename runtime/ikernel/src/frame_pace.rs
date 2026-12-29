// SPDX-License-Identifier: GPL-3.0-or-later

//! The most frames iOS starts in a second ('IDFP' on the panel link, xnuhost's `perf-mode` and `still-screen-fps`).
//!
//! 24B156's render server composites at every refresh of the panel whether or not anything moved: an S24 Ultra left
//! alone on its Home Screen showed 119.6 frames a second and used two whole cores for them
//! (docs/port-handoff/ikernel-thermal-efficiency.md, 4). Its CADisplayTimer takes the rate once, from the display's
//! properties, so a slower rate cannot be told to it later. SwapBegin is where a frame starts: a caller held there
//! draws nothing meanwhile, exactly as when the worker still has the frame before it (`iokit::pace_swap_begin`).
//!
//! Frames are held on a fixed grid of the asked rate, so what does move without a touch (a video, a spinner) moves
//! evenly. A touch, pen, key or wheel ends the wait at once and the rate for as long as the host asked. A wait is never
//! longer than one frame of the asked rate (42 ms at the least rate taken). Without a record from the host nothing here
//! runs: one relaxed load a frame.

use core::ffi::{c_uint, c_ulonglong};
use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

use crate::global::Global;
use crate::hostlink::input;

/// The least rate taken: a film's.
const LEAST_FPS: u32 = 24;
const LOG_NS: u64 = 60_000_000_000;

#[derive(Clone, Copy, Debug, Default)]
struct Pace {
    /// The most frames in a second while the screen is used and without input for `after_ns`; 0: the panel's rate.
    active: u32,
    still: u32,
    after_ns: u64,
    last_input_ns: u64,
    /// The grid's next start; 0: the next frame sets it.
    due_ns: u64,
    held: u64,
    logged_ns: u64,
}

static ON: AtomicBool = AtomicBool::new(false);
static PACE: Global<Mutex<Pace>> = Global::new(Mutex::new(Pace {
    active: 0,
    still: 0,
    after_ns: 0,
    last_input_ns: 0,
    due_ns: 0,
    held: 0,
    logged_ns: 0,
}));
static WAKE: Global<Condvar> = Global::new(Condvar::new());

fn lock() -> MutexGuard<'static, Pace> {
    // SAFETY: replaced only in reset_after_fork, in a child with one thread.
    unsafe { &*PACE.get() }.lock().unwrap_or_else(|e| e.into_inner())
}
fn wake() -> &'static Condvar {
    // SAFETY: as lock.
    unsafe { &*WAKE.get() }
}

fn now_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a valid timespec.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

impl Pace {
    /// The least time between two starts now, 0 without a limit under the panel's own rate.
    fn period(&self, now_ns: u64, hz: i32) -> u64 {
        let still = self.still != 0 && now_ns.saturating_sub(self.last_input_ns) >= self.after_ns;
        let fps = match (self.active, still) {
            (0, false) => return 0,
            (n, false) => n,
            (0, true) => self.still,
            (n, true) => n.min(self.still),
        };
        if hz <= 0 || fps >= hz as u32 {
            return 0;
        }
        1_000_000_000 / u64::from(fps.max(LEAST_FPS))
    }

    /// How long the frame that wants to start at `now_ns` waits; 0: it starts, and the grid moves on.
    fn wait_ns(&mut self, now_ns: u64, hz: i32) -> u64 {
        let period = self.period(now_ns, hz);
        if period == 0 {
            self.due_ns = 0;
            return 0;
        }
        // A grid further away than one frame belongs to a slower rate than this one.
        let due = if self.due_ns > now_ns + period { now_ns + period } else { self.due_ns };
        if due > now_ns {
            self.due_ns = due;
            return due - now_ns;
        }
        // Keep the grid through a late frame, start a new one after a pause.
        self.due_ns = if now_ns - due < period { due + period } else { now_ns + period };
        0
    }
}

/// The host's record: at most this many frames, from the next one on.
pub fn set(active: u32, still: u32, after_ms: u32) {
    let mut p = lock();
    p.active = active;
    p.still = still;
    p.after_ns = u64::from(after_ms) * 1_000_000;
    ON.store(active != 0 || still != 0, Ordering::Relaxed);
    drop(p);
    wake().notify_all();
    logf!(
        "ikernel: frame pace: at most %u frames a second in use, %u after %u ms without input (0: the panel's rate)",
        active as c_uint,
        still as c_uint,
        after_ms as c_uint
    );
}

/// Whether an input record means that someone uses the screen. A sensor's sample does not.
fn is_use(kind: input::Kind) -> bool {
    matches!(kind, input::kTouch | input::kKey | input::kWheel | input::kPen | input::kTrackpad | input::kPointer)
}

pub fn input(kind: input::Kind) {
    if !ON.load(Ordering::Relaxed) || !is_use(kind) {
        return;
    }
    let now = now_ns();
    let mut p = lock();
    let was_still = now.saturating_sub(p.last_input_ns) >= p.after_ns;
    p.last_input_ns = now;
    drop(p);
    if was_still {
        wake().notify_all();
    }
}

/// SwapBegin: returns when the frame may start.
pub fn begin(hz: i32, powered: impl Fn() -> bool) {
    if !ON.load(Ordering::Relaxed) {
        return;
    }
    let mut p = lock();
    let mut waited = false;
    while powered() {
        let now = now_ns();
        let wait = p.wait_ns(now, hz);
        if wait == 0 {
            break;
        }
        if !waited {
            waited = true;
            p.held += 1;
        }
        p = wake().wait_timeout(p, Duration::from_nanos(wait)).unwrap_or_else(|e| e.into_inner()).0;
    }
    let now = now_ns();
    if p.held == 0 || now.saturating_sub(p.logged_ns) < LOG_NS {
        return;
    }
    let first = p.logged_ns == 0;
    let held = std::mem::take(&mut p.held);
    p.logged_ns = now;
    drop(p);
    if !first {
        logf!("ikernel: frame pace: %llu frames held back in the last minute or more", held as c_ulonglong);
    }
}

/// In a fork's child: the frames and the panel link are the parent's.
pub fn reset_after_fork() {
    ON.store(false, Ordering::Relaxed);
    // SAFETY: the child has one thread. The old lock and condition are forgotten, not dropped.
    unsafe {
        core::ptr::write(PACE.get(), Mutex::new(Pace::default()));
        core::ptr::write(WAKE.get(), Condvar::new());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;
    const TICK: u64 = 8_333_333;

    /// CoreAnimation's timer ticks at 120 Hz. A frame takes `work`; ticks that come while it is held or drawn are lost.
    fn frames(p: &mut Pace, from: u64, len: u64, work: u64) -> Vec<u64> {
        let mut starts = Vec::new();
        let mut tick = from;
        while tick < from + len {
            let mut now = tick;
            loop {
                match p.wait_ns(now, 120) {
                    0 => break,
                    w => now += w,
                }
            }
            starts.push(now);
            let done = now + work;
            while tick <= done {
                tick += TICK;
            }
        }
        starts
    }

    #[test]
    fn a_still_screen_starts_sixty_even_frames_a_second() {
        let mut p = Pace { still: 60, after_ns: 4_000 * MS, last_input_ns: 1_000 * MS, ..Pace::default() };
        // In use: every tick of the panel.
        let used = frames(&mut p, 1_100 * MS, 1_000 * MS, 3 * MS);
        assert!((119..=121).contains(&used.len()), "{}", used.len());
        // Still: half of them, as even as the panel shows them.
        let still = frames(&mut p, 6_000 * MS, 1_000 * MS, 3 * MS);
        assert!((59..=61).contains(&still.len()), "{}", still.len());
        for w in still.windows(2) {
            assert!((w[1] - w[0]).abs_diff(16_666_666) <= 9 * MS, "{:?}", w);
        }
        let mean = (still[still.len() - 1] - still[0]) / (still.len() as u64 - 1);
        assert!(mean.abs_diff(16_666_666) < MS, "{mean}");
        // A touch: the next frame starts at once.
        assert!(p.wait_ns(7_010 * MS, 120) > 0 || p.wait_ns(7_010 * MS + 1, 120) > 0);
        p.last_input_ns = 7_011 * MS;
        assert_eq!(p.wait_ns(7_011 * MS, 120), 0);
        assert_eq!(p.wait_ns(7_011 * MS + TICK, 120), 0);
    }

    #[test]
    fn cool_holds_sixty_in_use_too_and_a_slow_panel_is_left_alone() {
        let mut p = Pace { active: 60, still: 60, after_ns: 4_000 * MS, last_input_ns: 1_000 * MS, ..Pace::default() };
        assert!((59..=61).contains(&frames(&mut p, 1_001 * MS, 1_000 * MS, 3 * MS).len()));
        for hz in [60, 48, 0, -1] {
            assert_eq!(p.period(1_001 * MS, hz), 0, "{hz}");
        }
        // Frames slower than the limit are never held.
        let mut p = Pace { active: 60, ..Pace::default() };
        assert_eq!([0, 20, 41, 62].map(|t| p.wait_ns(1_000 * MS + t * MS, 120)), [0; 4]);
    }

    #[test]
    fn a_wait_is_short_whatever_is_asked() {
        for (active, still) in [(1, 0), (0, 1), (7, 3), (24, 24)] {
            let mut p = Pace { active, still, ..Pace::default() };
            assert_eq!(p.wait_ns(10_000 * MS, 120), 0);
            assert!(p.wait_ns(10_000 * MS + 1, 120) <= 41_666_667, "{active} {still}");
        }
        // The rate went up while a frame of the slow one was due: no longer than one of the new.
        let mut p = Pace { active: 24, ..Pace::default() };
        p.wait_ns(10_000 * MS, 120);
        p.active = 60;
        assert!(p.wait_ns(10_001 * MS, 120) <= 16_666_667);
    }

    #[test]
    fn only_a_person_uses_the_screen() {
        for kind in [input::kTouch, input::kKey, input::kWheel, input::kPen, input::kTrackpad, input::kPointer] {
            assert!(is_use(kind), "{kind}");
        }
        for kind in [input::kSensor, input::kDeviceMotion, input::kCompassMotion, input::kDisconnected] {
            assert!(!is_use(kind), "{kind}");
        }
    }

    /// The statics are shared by the process: one test uses them.
    #[test]
    fn a_touch_ends_a_held_frame_at_once() {
        // Nothing asked: SwapBegin does not even take the lock.
        begin(120, || true);
        set(0, 24, 0);
        begin(120, || true); // sets the grid
        let t = now_ns();
        begin(120, || true);
        assert!(now_ns() - t >= 30 * MS, "held for a frame of 24 a second");
        // Off or dark: never held.
        let t = now_ns();
        begin(120, || false);
        assert!(now_ns() - t < 20 * MS);
        // Still for a long time, and a frame is held for 40 ms: a touch after 5 of them starts it.
        set(0, 24, 4_000);
        {
            let mut p = lock();
            p.last_input_ns = 1;
            p.due_ns = now_ns() + 40 * MS;
        }
        std::thread::scope(|s| {
            let held = s.spawn(|| {
                let t = now_ns();
                begin(120, || true);
                now_ns() - t
            });
            std::thread::park_timeout(Duration::from_millis(5));
            input(input::kTouch);
            assert!(held.join().unwrap() < 38 * MS);
        });
        set(0, 60, 4_000);
        input(input::kSensor);
        assert_ne!(lock().last_input_ns, 0);
        lock().last_input_ns = 0;
        input(input::kSensor);
        assert_eq!(lock().last_input_ns, 0);
        input(input::kKey);
        assert_ne!(lock().last_input_ns, 0);
        reset_after_fork();
        assert!(!ON.load(Ordering::Relaxed));
        set(0, 0, 0);
        assert!(!ON.load(Ordering::Relaxed));
    }
}
