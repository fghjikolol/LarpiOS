// SPDX-License-Identifier: MIT
//! Cool, Balanced and Fast (`perf-mode`): one choice for the clocks, the GPU's floor and iOS's frame rate, changed while
//! iOS runs (the OneiOS app's `perf_mode.request`, or iOS's own Low Power Mode) and saved for the next session.
//!
//! Each part keeps its owner; this file only tells them what is wanted:
//! - the switch script's CPU cap (`oneios_switch.sh --cpu-cap`) alone writes `scaling_max_freq` and the GPU's maximum.
//!   It reads two shares of the tops from `session/power.state` and takes the stricter of them and its heat steps, so a
//!   mode can never lift a heat step, and the return undoes them with the rest of the clocks.
//! - [`super::kgsl_boost::KgslBoost`] holds the GPU's floor during touches and animations, and says here when one runs
//!   and when its frames come late ([`Effort`]): the CPU's share is higher then, and for four seconds after.
//! - ikernel starts fewer frames (`IDFP` on the panel link): 60 a second in Cool, and on a still screen in Balanced.
//! - [`super::net_uplink`] gives the Wi-Fi chip its power saving back while the screen is off.
//!
//! `perf-mode=off` (every phone but the base Galaxy S25) with the other settings at 0 starts nothing here.
//! docs/s25.md, "Base S25: Cool, Balanced and Fast"; docs/switches.md. Host-tested; not booted.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use xh_core::{loge, logi};

use super::panel::PowerMode;

/// The file the switch script reads, beside `return.request`.
pub const STATE_NAME: &str = "power.state";
/// Below this share of a top the script takes no order from here (its own bound too).
pub const MIN_PCT: u32 = 25;
/// How long without a touch, pen or key makes the screen a still one. Longer than a scroll takes to settle.
pub const STILL_AFTER_MS: u32 = 4_000;
/// The choices of `screen-off-nap`, in minutes.
pub const NAP_MAX_MIN: u32 = 240;
/// How often the reasons against a nap are looked at, only while the screen is off and naps are on.
const NAP_LOOK: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PerfMode {
    /// No mode: nothing here limits anything.
    #[default]
    Off,
    Cool,
    Balanced,
    Fast,
}

impl PerfMode {
    pub const NAMES: [&'static str; 4] = ["off", "cool", "balanced", "fast"];

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "off" => Self::Off,
            "cool" => Self::Cool,
            "balanced" => Self::Balanced,
            "fast" => Self::Fast,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        Self::NAMES[self as usize]
    }
}

/// The GPU's floor during a burst, in percent of its top clock: where a burst starts, and the most that late frames
/// raise it to. KGSL's own governor still goes above either when the GPU is busy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FloorRange {
    pub start: u32,
    pub most: u32,
}

/// The most frames iOS starts in a second: in use, and on a screen without input for `after_ms`. 0: the panel's rate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FramePace {
    pub active: u32,
    pub still: u32,
    pub after_ms: u32,
}

/// What is on the screen asks of the CPU.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Effort {
    /// Nobody touches it, and nothing that they started still moves.
    #[default]
    Rest,
    /// A touch or an animation.
    Used,
    /// The same, and its frames stay late at every step of the GPU's floor.
    Late,
}

/// What the settings, the mode, Low Power Mode and the screen come to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    /// Shares of the CPU policies' and the GPU's tops.
    pub cpu_pct: u32,
    pub gpu_pct: u32,
    /// None: the phone's own floor.
    pub floor: Option<FloorRange>,
    /// The interactive threads' `uclamp.min`, in percent of the phone's.
    pub ui_pct: u32,
    pub pace: FramePace,
    /// The Wi-Fi chip may save power.
    pub radio_saving: bool,
}

/// The settings of the session (xnuhost.conf, the phone's row).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub mode: PerfMode,
    /// `still-screen-fps`: 0 off.
    pub still_fps: u32,
    /// `screen-off-saver`.
    pub screen_off_saver: bool,
    /// `screen-off-nap`, minutes: 0 off.
    pub nap_min: u32,
}

impl Settings {
    /// Whether there is anything to do: without it a session is as it was before this file.
    pub fn any(&self) -> bool {
        self.mode != PerfMode::Off || self.still_fps != 0 || self.screen_off_saver || self.nap_min != 0
    }

    /// Low Power Mode is Cool, whatever was chosen; without a mode it changes nothing.
    fn effective(&self, low_power: bool) -> PerfMode {
        if low_power && self.mode != PerfMode::Off {
            PerfMode::Cool
        } else {
            self.mode
        }
    }

    pub fn plan(&self, low_power: bool, screen: PowerMode, effort: Effort) -> Plan {
        let dark = screen != PowerMode::On;
        let mode = self.effective(low_power);
        // Percent of One UI's own tops at the switch, by `Effort`. At rest Balanced holds the S25's Prime pair near 2.9 of
        // 4.47 GHz and the Performance cores near 2.3 of 3.53, Cool near the S26 Ultra's session tops (2.44 and 2.11 GHz),
        // which are the only ones of this kind a phone here has run with. Until 2027-01-02 those were the ceilings in use
        // too, and a base S25's screen was reported under 30 frames a second. 85 % leaves out the last, costly steps
        // (3.8 and 3.0 GHz).
        let (lit, off, gpu_pct, floor, ui_pct) = match mode {
            PerfMode::Off => ([100; 3], 100, 100, None, 100),
            PerfMode::Cool => ([55, 65, 65], 45, 70, Some(FloorRange { start: 35, most: 55 }), 66),
            PerfMode::Balanced => ([65, 85, 100], 50, 100, Some(FloorRange { start: 50, most: 100 }), 100),
            PerfMode::Fast => ([100; 3], 60, 100, Some(FloorRange { start: 75, most: 100 }), 100),
        };
        let pace = match mode {
            PerfMode::Cool => FramePace { active: 60, still: 60, after_ms: STILL_AFTER_MS },
            PerfMode::Fast => FramePace::default(),
            _ if self.still_fps != 0 => FramePace { active: 0, still: self.still_fps, after_ms: STILL_AFTER_MS },
            _ => FramePace::default(),
        };
        Plan {
            cpu_pct: if dark && self.screen_off_saver { off } else { lit[effort as usize] },
            gpu_pct,
            floor,
            ui_pct,
            pace,
            radio_saving: dark && self.screen_off_saver,
        }
    }
}

/// What the OneiOS app shows (`telemetry.json`, `perf_mode`).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Report {
    pub available: bool,
    pub mode: &'static str,
    /// The mode in effect: Cool while Low Power Mode is on.
    pub effective: &'static str,
    pub low_power: bool,
    /// Naps can be chosen (the session has the switch's helper for them).
    pub nap_available: bool,
    pub nap_minutes: u32,
}

/// What must not be paused, stamped by whoever runs it.
#[derive(Clone, Copy, Debug)]
#[repr(usize)]
pub enum Use {
    Sound,
    Microphone,
    Location,
}

const USES: [&str; 3] = ["sound is playing", "the microphone is in use", "an app follows the location"];
static LAST_USE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// The gap between two songs, or two fixes, is not an end.
const USE_RECENT_NS: u64 = 15_000_000_000;
/// More than this many bytes a second is a transfer someone waits for.
const TRANSFER_BPS: u64 = 48 * 1024;

pub fn used(what: Use) {
    LAST_USE[what as usize].store(xh_core::time::monotonic_ns(), Ordering::Relaxed);
}

fn recent_use(now_ns: u64, last: [u64; 3]) -> Option<&'static str> {
    (0..3).find(|&i| last[i] != 0 && now_ns.saturating_sub(last[i]) < USE_RECENT_NS).map(|i| USES[i])
}

/// The bytes of every interface that leads out of the phone (`/proc/net/dev`).
fn net_bytes(dev: &str) -> u64 {
    dev.lines()
        .filter_map(|l| l.split_once(':'))
        .filter(|(name, _)| {
            let name = name.trim();
            name.starts_with("wlan") || name.starts_with("rmnet") || name.starts_with("swlan")
        })
        .filter_map(|(_, rest)| {
            let n: Vec<u64> = rest.split_ascii_whitespace().filter_map(|w| w.parse().ok()).collect();
            Some(n.first()? + n.get(8)?)
        })
        .sum()
}

/// Why iOS must keep running although the screen is off. Reads two small files, only while naps are on and the screen
/// has been off for long enough.
#[derive(Default)]
pub struct NapWatch {
    /// The counters of the last look, and when that was.
    net: Mutex<Option<(u64, u64)>>,
}

impl NapWatch {
    pub fn blocked(&self) -> Option<&'static str> {
        let read = |p: &str| std::fs::read_to_string(p).unwrap_or_default();
        self.decide(
            &read("/sys/class/power_supply/battery/status"),
            net_bytes(&read("/proc/net/dev")),
            LAST_USE.each_ref().map(|l| l.load(Ordering::Relaxed)),
            xh_core::time::monotonic_ns(),
        )
    }

    fn decide(&self, battery: &str, bytes: u64, uses: [u64; 3], now_ns: u64) -> Option<&'static str> {
        let before = lock(&self.net).replace((bytes, now_ns));
        // At the charger there is nothing to save, and an alarm at the bedside rings on time. An unreadable state counts
        // as one: iOS then runs on, as without naps.
        if battery.trim() != "Discharging" {
            return Some("the charger is in");
        }
        if let Some(why) = recent_use(now_ns, uses) {
            return Some(why);
        }
        let Some((old, then)) = before else { return Some("measuring the network") };
        let ms = (now_ns.saturating_sub(then) / 1_000_000).max(1);
        (bytes.saturating_sub(old) * 1000 / ms > TRANSFER_BPS).then_some("a transfer is running")
    }
}

/// Whoever acts on a plan, and the reasons against a nap.
pub struct Sinks {
    pub tune: Box<dyn Fn(&Plan) + Send + Sync>,
    pub radio: Box<dyn Fn(bool) + Send + Sync>,
    /// Why iOS must not be paused now (sound, a charger, a download...), or None.
    pub nap_blocked: Box<dyn Fn() -> Option<&'static str> + Send + Sync>,
}

struct State {
    set: Settings,
    low_power: bool,
    screen: PowerMode,
    dark_since: Option<Instant>,
    effort: Effort,
    /// The last touch or animation is over, and this is when its share of the CPU ends too.
    rest_at: Option<Instant>,
    changed: bool,
    stop: bool,
}

impl State {
    /// How long until something is due without a change from outside.
    fn due_in(&self, now: Instant) -> Option<Duration> {
        let nap = (self.set.nap_min != 0 && self.dark_since.is_some()).then_some(NAP_LOOK);
        let rest = self.rest_at.map(|at| at.saturating_duration_since(now));
        [nap, rest].into_iter().flatten().min()
    }

    /// The effort that counts at `now`.
    fn effort_at(&mut self, now: Instant) -> Effort {
        if self.rest_at.is_some_and(|at| now >= at) {
            (self.effort, self.rest_at) = (Effort::Rest, None);
        }
        self.effort
    }
}

struct Inner {
    file: Option<PathBuf>,
    sinks: Sinks,
    state: Mutex<State>,
    wake: Condvar,
}

pub struct PerfControl {
    inner: Arc<Inner>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// `session/power.state`: "<CPU %> <GPU %> <1: iOS may be paused> <words for the log>".
fn state_line(plan: &Plan, mode: PerfMode, low_power: bool, screen: PowerMode, effort: Effort, nap: bool) -> String {
    let screen = match screen {
        PowerMode::On => "on",
        PowerMode::Aod => "aod",
        PowerMode::Off => "off",
    };
    let low = if low_power { "/low-power" } else { "" };
    let effort = match effort {
        Effort::Used if screen == "on" => "/used",
        Effort::Late if screen == "on" => "/late",
        _ => "",
    };
    format!(
        "{} {} {} {}{}/{}{}\n",
        plan.cpu_pct.clamp(MIN_PCT, 100),
        plan.gpu_pct.clamp(MIN_PCT, 100),
        u8::from(nap),
        mode.as_str(),
        low,
        screen,
        effort
    )
}

/// The script reads the file while it is written, so it always sees a whole one: a temp file and a rename.
fn write_state(path: &Path, line: &str) -> io::Result<()> {
    let tmp = path.with_extension("state.tmp");
    std::fs::write(&tmp, line)?;
    std::fs::rename(&tmp, path)
}

impl Inner {
    /// Waits for a change (or, while naps are on and the screen is off, for the next look), then acts on it.
    fn run(&self) {
        let mut plan: Option<Plan> = None;
        let mut line = String::new();
        let mut write_failed = false;
        let mut blocked: Option<&'static str> = None;
        loop {
            let (set, low_power, screen, dark_since, effort) = {
                let mut st = lock(&self.state);
                while !st.changed && !st.stop {
                    if let Some(wait) = st.due_in(Instant::now()) {
                        let (s, r) = self.wake.wait_timeout(st, wait).unwrap_or_else(|e| e.into_inner());
                        st = s;
                        if r.timed_out() {
                            break;
                        }
                    } else {
                        st = self.wake.wait(st).unwrap_or_else(|e| e.into_inner());
                    }
                }
                if st.stop {
                    return;
                }
                st.changed = false;
                let effort = st.effort_at(Instant::now());
                (st.set, st.low_power, st.screen, st.dark_since, effort)
            };
            let next = set.plan(low_power, screen, effort);
            // A longer dark time than asked, and nothing that needs iOS running.
            let due = set.nap_min != 0
                && screen == PowerMode::Off
                && dark_since.is_some_and(|t| t.elapsed() >= Duration::from_secs(u64::from(set.nap_min) * 60));
            let reason = if due { (self.sinks.nap_blocked)() } else { None };
            if due && reason != blocked {
                logi!("ikernel: perf mode: naps {}", reason.map_or("allowed".into(), |r| format!("wait: {r}")));
            }
            blocked = reason;
            let nap = due && reason.is_none();
            // The file first: a nap must end before anything else is started for a lit screen.
            let text = state_line(&next, set.effective(low_power), low_power, screen, effort, nap);
            if text != line {
                if let Some(path) = &self.file {
                    match write_state(path, &text) {
                        Ok(()) => write_failed = false,
                        Err(e) if !write_failed => {
                            write_failed = true;
                            loge!("ikernel: perf mode: {}: {} (said once)", path.display(), e);
                        }
                        Err(_) => {}
                    }
                }
                line = text;
            }
            if plan != Some(next) {
                let before = plan.replace(next);
                if before.is_none_or(|p| p.radio_saving != next.radio_saving) {
                    (self.sinks.radio)(next.radio_saving);
                }
                // The screen alone changes no more than the ceilings and the radio.
                let tuned = |p: Plan| (p.floor, p.ui_pct, p.pace);
                if before.is_none_or(|p| tuned(p) != tuned(next)) {
                    (self.sinks.tune)(&next);
                    logi!(
                        "ikernel: perf mode: {}{}: CPU {} %, GPU {} % of their tops, floor {}, frames {}/{} a second",
                        set.effective(low_power).as_str(),
                        if low_power { " (Low Power Mode)" } else { "" },
                        next.cpu_pct,
                        next.gpu_pct,
                        next.floor.map_or("the phone's".into(), |f| format!("{} to {} %", f.start, f.most)),
                        next.pace.active,
                        next.pace.still
                    );
                }
            }
        }
    }
}

impl PerfControl {
    /// None when the settings ask for nothing. `session`: the folder the switch reads.
    pub fn start(set: Settings, session: Option<&Path>, sinks: Sinks) -> Option<Arc<PerfControl>> {
        if !set.any() {
            return None;
        }
        let inner = Arc::new(Inner {
            file: session.map(|d| d.join(STATE_NAME)),
            sinks,
            state: Mutex::new(State {
                set,
                low_power: false,
                screen: PowerMode::On,
                dark_since: None,
                effort: Effort::Rest,
                rest_at: None,
                changed: true,
                stop: false,
            }),
            wake: Condvar::new(),
        });
        let me = inner.clone();
        let thread = match std::thread::Builder::new().name("xh-ik-perf".into()).spawn(move || me.run()) {
            Ok(t) => t,
            Err(e) => {
                loge!("ikernel: perf mode: no thread: {}", e);
                return None;
            }
        };
        Some(Arc::new(PerfControl { inner, thread: Mutex::new(Some(thread)) }))
    }

    fn change(&self, f: impl FnOnce(&mut State)) {
        let mut st = lock(&self.inner.state);
        f(&mut st);
        st.changed = true;
        self.inner.wake.notify_one();
    }

    /// `IDPW`: runs on the panel link's thread, so it only notes the change.
    pub fn display_power(&self, screen: PowerMode) {
        self.change(|st| {
            st.screen = screen;
            st.dark_since = match screen {
                PowerMode::Off => st.dark_since.or_else(|| Some(Instant::now())),
                _ => None,
            };
        });
    }

    /// From the GPU boost's thread: a touch or an animation runs (`Used`, `Late`), or the last one ended (`Rest`). The end
    /// counts [`STILL_AFTER_MS`] later: a page that is being read gets the next touch in full, and the switch's watcher,
    /// which looks twice a second, no ceiling to write between two touches.
    pub fn effort(&self, effort: Effort) {
        let mut st = lock(&self.inner.state);
        if effort == Effort::Rest {
            if st.effort != Effort::Rest && st.rest_at.is_none() {
                st.rest_at = Some(Instant::now() + Duration::from_millis(u64::from(STILL_AFTER_MS)));
                self.inner.wake.notify_one();
            }
            return;
        }
        st.rest_at = None;
        if std::mem::replace(&mut st.effort, effort) != effort {
            st.changed = true;
            self.inner.wake.notify_one();
        }
    }

    pub fn report(&self) -> Report {
        let st = lock(&self.inner.state);
        Report {
            available: st.set.mode != PerfMode::Off,
            mode: st.set.mode.as_str(),
            effective: st.set.effective(st.low_power).as_str(),
            low_power: st.low_power,
            nap_available: self.inner.file.is_some(),
            nap_minutes: st.set.nap_min,
        }
    }

    /// Takes the state file away, so a later reader sees no order of a session that is over. Idempotent.
    pub fn stop(&self) {
        {
            let mut st = lock(&self.inner.state);
            st.stop = true;
            self.inner.wake.notify_all();
        }
        if let Some(t) = lock(&self.thread).take() {
            let _ = t.join();
            if let Some(path) = &self.inner.file {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

impl Drop for PerfControl {
    fn drop(&mut self) {
        self.stop();
    }
}

// ---- what the control link (the OneiOS app, the Low Power Mode helper) asks of the running session -------------------

static SESSION: Mutex<Option<Arc<PerfControl>>> = Mutex::new(None);

/// The session's control, for the requests below (None: the session ended, or has none).
pub fn set_session(control: Option<Arc<PerfControl>>) {
    *lock(&SESSION) = control;
}

fn session() -> Option<Arc<PerfControl>> {
    lock(&SESSION).clone()
}

pub fn report() -> Report {
    session().map(|c| c.report()).unwrap_or_else(|| Report { mode: "off", effective: "off", ..Report::default() })
}

/// The app's choice of a mode. Only where the phone has modes: `off` is a setting for xnuhost.conf, not for the app.
pub fn choose(mode: PerfMode) -> Result<(), &'static str> {
    let Some(control) = session().filter(|c| c.report().available) else {
        return Err("this phone has no performance modes");
    };
    if mode == PerfMode::Off {
        return Err("choose cool, balanced or fast");
    }
    control.change(|st| st.set.mode = mode);
    Ok(())
}

pub fn set_nap(minutes: u32) -> Result<(), &'static str> {
    let Some(control) = session().filter(|c| c.report().nap_available) else {
        return Err("naps need an Android takeover session");
    };
    if minutes > NAP_MAX_MIN {
        return Err("naps start after 1 to 240 minutes, 0 turns them off");
    }
    control.change(|st| st.set.nap_min = minutes);
    Ok(())
}

/// iOS's Low Power Mode, as its helper reports it. False: there is no mode to change.
pub fn set_low_power(on: bool) -> bool {
    let Some(control) = session().filter(|c| c.report().available) else { return false };
    control.change(|st| st.low_power = on);
    true
}

#[cfg(test)]
pub(crate) static TEST_SESSION: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;
    use std::sync::mpsc;

    fn s25() -> Settings {
        Settings { mode: PerfMode::Balanced, still_fps: 60, screen_off_saver: true, nap_min: 0 }
    }

    fn quiet() -> Sinks {
        Sinks { tune: Box::new(|_| {}), radio: Box::new(|_| {}), nap_blocked: Box::new(|| None) }
    }

    fn dir(name: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!("oneios-perf-{}-{name}-{n}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_phone_without_the_settings_has_nothing_of_this() {
        assert!(!Settings::default().any());
        assert!(PerfControl::start(Settings::default(), None, quiet()).is_none());
        let plan = Settings::default().plan(true, PowerMode::Off, Effort::Late);
        assert_eq!((plan.cpu_pct, plan.gpu_pct, plan.floor, plan.ui_pct), (100, 100, None, 100));
        assert_eq!((plan.pace, plan.radio_saving), (FramePace::default(), false));
    }

    #[test]
    fn modes_order_their_limits() {
        let of = |mode, low, screen| Settings { mode, ..s25() }.plan(low, screen, Effort::Rest);
        let [cool, balanced, fast] =
            [PerfMode::Cool, PerfMode::Balanced, PerfMode::Fast].map(|m| of(m, false, PowerMode::On));
        assert!(cool.cpu_pct < balanced.cpu_pct && balanced.cpu_pct < fast.cpu_pct && fast.cpu_pct == 100);
        assert!(cool.gpu_pct < balanced.gpu_pct && balanced.gpu_pct == fast.gpu_pct);
        let start = |p: Plan| p.floor.unwrap().start;
        assert!(start(cool) < start(balanced) && start(balanced) < start(fast));
        // 120 a second stays while the screen is used, except in Cool. Fast never slows down.
        assert_eq!((cool.pace.active, balanced.pace.active, fast.pace.active), (60, 0, 0));
        assert_eq!((cool.pace.still, balanced.pace.still, fast.pace.still), (60, 60, 0));
        for mode in [PerfMode::Cool, PerfMode::Balanced, PerfMode::Fast] {
            let (lit, dark) = (of(mode, false, PowerMode::On), of(mode, false, PowerMode::Off));
            assert!(dark.cpu_pct < lit.cpu_pct && dark.cpu_pct >= MIN_PCT, "{mode:?}");
            assert!(dark.radio_saving && !lit.radio_saving);
            // The floors, frames and threads of a wake are ready before the screen is.
            assert_eq!((dark.floor, dark.ui_pct, dark.pace), (lit.floor, lit.ui_pct, lit.pace));
            assert_eq!(of(mode, false, PowerMode::Aod), dark);
            let floor = lit.floor.unwrap();
            assert!(floor.start <= floor.most && floor.most <= lit.gpu_pct);
        }
        // Low Power Mode is Cool whatever was chosen.
        assert_eq!(of(PerfMode::Fast, true, PowerMode::On), cool);
        // The saver off: a dark screen changes nothing.
        let set = Settings { screen_off_saver: false, ..s25() };
        assert_eq!(set.plan(false, PowerMode::Off, Effort::Rest), set.plan(false, PowerMode::On, Effort::Rest));
    }

    /// The CPU's share is the only thing that a touch moves, and a dark screen has none.
    #[test]
    fn a_used_screen_gets_more_of_the_cpu() {
        let cpu = |mode, screen, effort| Settings { mode, ..s25() }.plan(false, screen, effort).cpu_pct;
        let all = |mode| [Effort::Rest, Effort::Used, Effort::Late].map(|e| cpu(mode, PowerMode::On, e));
        assert_eq!(all(PerfMode::Cool), [55, 65, 65]);
        assert_eq!(all(PerfMode::Balanced), [65, 85, 100]);
        assert_eq!(all(PerfMode::Fast), [100; 3]);
        assert_eq!(cpu(PerfMode::Balanced, PowerMode::Off, Effort::Late), 50);
        let plan = |effort| Plan { cpu_pct: 0, ..s25().plan(false, PowerMode::On, effort) };
        assert_eq!(plan(Effort::Rest), plan(Effort::Late));
    }

    #[test]
    fn names_and_the_scripts_line() {
        for name in PerfMode::NAMES {
            assert_eq!(PerfMode::parse(name).unwrap().as_str(), name);
        }
        assert_eq!(PerfMode::parse("Cool"), None);
        let line = |low, screen, effort, nap| {
            let set = s25();
            state_line(&set.plan(low, screen, effort), set.effective(low), low, screen, effort, nap)
        };
        assert_eq!(line(false, PowerMode::On, Effort::Rest, false), "65 100 0 balanced/on\n");
        assert_eq!(line(false, PowerMode::On, Effort::Used, false), "85 100 0 balanced/on/used\n");
        assert_eq!(line(false, PowerMode::On, Effort::Late, false), "100 100 0 balanced/on/late\n");
        assert_eq!(line(true, PowerMode::Off, Effort::Used, true), "45 70 1 cool/low-power/off\n");
        let low = Plan { cpu_pct: 1, gpu_pct: 400, ..s25().plan(true, PowerMode::Off, Effort::Rest) };
        let text = state_line(&low, PerfMode::Cool, false, PowerMode::On, Effort::Rest, false);
        assert!(text.starts_with("25 100 0 "));
    }

    /// Reads the state file until it says `want` (the worker writes it on its own thread).
    fn expect_line(dir: &Path, want: &str) {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let got = std::fs::read_to_string(dir.join(STATE_NAME)).unwrap_or_default();
            if got.trim_end() == want {
                return;
            }
            assert!(Instant::now() < end, "wanted {want:?}, the file says {got:?}");
            std::thread::park_timeout(Duration::from_millis(5));
        }
    }

    #[test]
    fn the_worker_follows_the_screen_the_app_and_low_power_mode() {
        let _one = lock(&TEST_SESSION);
        let d = dir("worker");
        let (tx, rx) = mpsc::channel();
        let (rtx, rrx) = mpsc::channel();
        let sinks = Sinks {
            tune: Box::new(move |p: &Plan| tx.send(*p).unwrap()),
            radio: Box::new(move |saving| rtx.send(saving).unwrap()),
            nap_blocked: Box::new(|| None),
        };
        let control = PerfControl::start(s25(), Some(&d), sinks).unwrap();
        set_session(Some(control.clone()));
        let wait = Duration::from_secs(10);
        assert_eq!(rx.recv_timeout(wait).unwrap().pace.still, 60);
        assert!(!rrx.recv_timeout(wait).unwrap());
        expect_line(&d, "65 100 0 balanced/on");

        control.display_power(PowerMode::Off);
        assert!(rrx.recv_timeout(wait).unwrap());
        expect_line(&d, "50 100 0 balanced/off");
        control.display_power(PowerMode::On);
        assert!(!rrx.recv_timeout(wait).unwrap());
        expect_line(&d, "65 100 0 balanced/on");

        // A touch, late frames, and the end: not at once, and not at all if the next touch comes before it.
        control.effort(Effort::Used);
        expect_line(&d, "85 100 0 balanced/on/used");
        control.effort(Effort::Late);
        expect_line(&d, "100 100 0 balanced/on/late");
        control.effort(Effort::Used);
        expect_line(&d, "85 100 0 balanced/on/used");
        control.effort(Effort::Rest);
        assert!(lock(&control.inner.state).rest_at.is_some());
        std::thread::park_timeout(Duration::from_millis(50));
        expect_line(&d, "85 100 0 balanced/on/used");
        control.effort(Effort::Used);
        assert!(lock(&control.inner.state).rest_at.is_none());
        control.effort(Effort::Rest);
        control.change(|st| st.rest_at = Some(Instant::now() + Duration::from_millis(80)));
        expect_line(&d, "65 100 0 balanced/on"); // by itself
        control.effort(Effort::Rest);
        assert!(lock(&control.inner.state).rest_at.is_none(), "nothing ended");

        choose(PerfMode::Fast).unwrap();
        expect_line(&d, "100 100 0 fast/on");
        // The screen sent nothing to the GPU's floor or the frames: this is the first tuning since the start.
        assert_eq!(rx.recv_timeout(wait).unwrap().floor.unwrap().start, 75);
        assert!(set_low_power(true));
        expect_line(&d, "55 70 0 cool/low-power/on");
        assert_eq!(rx.recv_timeout(wait).unwrap().pace.active, 60);
        let r = report();
        assert_eq!((r.available, r.mode, r.effective, r.low_power), (true, "fast", "cool", true));
        assert!(set_low_power(false));
        expect_line(&d, "100 100 0 fast/on");

        assert!(choose(PerfMode::Off).is_err());
        assert!(set_nap(NAP_MAX_MIN + 1).is_err());
        set_nap(5).unwrap();
        assert_eq!(report().nap_minutes, 5);

        set_session(None);
        control.stop();
        assert!(!d.join(STATE_NAME).exists(), "no order is left for a session that is over");
        assert!(choose(PerfMode::Cool).is_err() && !set_low_power(true) && set_nap(1).is_err());
        assert_eq!(report(), Report { mode: "off", effective: "off", ..Report::default() });
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_nap_needs_a_long_dark_screen_and_nothing_running() {
        use std::sync::atomic::AtomicBool;
        let d = dir("nap");
        let playing = Arc::new(AtomicBool::new(true));
        let p = playing.clone();
        let sinks =
            Sinks { nap_blocked: Box::new(move || p.load(Ordering::Relaxed).then_some("sound is playing")), ..quiet() };
        let control = PerfControl::start(Settings { nap_min: 1, ..s25() }, Some(&d), sinks).unwrap();
        control.display_power(PowerMode::Off);
        expect_line(&d, "50 100 0 balanced/off");
        // Dark for long enough, but music plays.
        control.change(|st| st.dark_since = Instant::now().checked_sub(Duration::from_secs(61)));
        std::thread::park_timeout(Duration::from_millis(50));
        expect_line(&d, "50 100 0 balanced/off");
        playing.store(false, Ordering::Relaxed);
        expect_line(&d, "50 100 1 balanced/off"); // the next look finds it, without an event
        control.display_power(PowerMode::On);
        expect_line(&d, "65 100 0 balanced/on");
        // A new dark time starts at zero. The always-on clock is not a nap's screen.
        control.display_power(PowerMode::Off);
        expect_line(&d, "50 100 0 balanced/off");
        control.display_power(PowerMode::Aod);
        assert!(lock(&control.inner.state).dark_since.is_none());
        drop(control);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn the_reasons_against_a_nap() {
        let w = NapWatch::default();
        let s = 1_000_000_000u64;
        let look = |battery: &str, bytes, uses, now| w.decide(battery, bytes, uses, now);
        assert_eq!(look("Charging\n", 0, [0; 3], 100 * s), Some("the charger is in"));
        assert_eq!(look("Full\n", 0, [0; 3], 101 * s), Some("the charger is in"));
        assert_eq!(look("", 0, [0; 3], 102 * s), Some("the charger is in"), "not readable: iOS runs on");
        assert_eq!(look("Discharging\n", 5_000, [0; 3], 104 * s), None);
        // Mail and chat in the background are no transfer; a download is.
        assert_eq!(look("Discharging", 5_000 + 60_000, [0; 3], 106 * s), None);
        assert_eq!(look("Discharging", 65_000 + 400_000, [0; 3], 108 * s), Some("a transfer is running"));
        for (i, why) in USES.iter().enumerate() {
            let mut uses = [0; 3];
            uses[i] = 200 * s;
            assert_eq!(look("Discharging", 465_000, uses, 205 * s), Some(*why));
            assert_eq!(look("Discharging", 465_000, uses, 216 * s), None, "over for a while");
        }
        // A phone that just went dark has nothing to compare with yet.
        assert_eq!(NapWatch::default().decide("Discharging", 9, [0; 3], s), Some("measuring the network"));
    }

    #[test]
    fn network_bytes_are_those_of_the_ways_out() {
        let dev = "Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo: 9000 9 0 0 0 0 0 0 9000 9 0 0 0 0 0 0
 wlan0: 100 1 0 0 0 0 0 0 20 1 0 0 0 0 0 0
rmnet_data1:   7 1 0 0 0 0 0 0 3 1 0 0 0 0 0 0
dummy0: 5 1 0 0 0 0 0 0 5 1 0 0 0 0 0 0
";
        assert_eq!(net_bytes(dev), 130);
        assert_eq!(net_bytes(""), 0);
    }

    #[test]
    fn an_unwritable_folder_ends_nothing() {
        let (tx, rx) = mpsc::channel();
        let sinks = Sinks { tune: Box::new(move |p: &Plan| tx.send(p.cpu_pct).unwrap()), ..quiet() };
        let control = PerfControl::start(s25(), Some(Path::new("/nonexistent/oneios")), sinks).unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), 65);
        control.stop();
        control.stop();
    }
}
