// SPDX-License-Identifier: GPL-3.0-or-later

//! Contacts while iOS's display is off or in its Always-On Display, or on its way there.
//!
//! An iPhone's touch panel takes no contacts then: SpringBoard sets it to "tap to wake" with the first step of the way
//! (`SBBacklightController`). This phone's contacts went through. A swipe up during the fade unlocked an iOS that went
//! on falling asleep: the Home Screen it came to took no touch, and a second later the display was off.
//!
//! Now such a contact is not iOS's. Two taps, or a swipe up from the lower edge, press the side button, as the touch
//! panel's own double tap does. iOS gets the swipe once its display is on, so that it unlocks as on an iPhone. What iOS
//! is doing comes from SpringBoard itself ([`brightness::away_word`]); a phone without that has nothing of this.

use super::*;
use crate::brightness;

/// How much of a swipe is kept. A longer one loses every other point.
const PATH: usize = 48;
const TAP_NS: u64 = 350_000_000;
const SECOND_TAP_NS: u64 = 500_000_000;
const SWIPE_NS: u64 = 1_500_000_000;
/// Of the panel's height: what a tap may move, what a swipe has to, and how far up it may begin.
const TAP_REACH: f32 = 0.02;
const SWIPE_REACH: f32 = 0.08;
const SWIPE_FROM: f32 = 0.75;
/// A wake that iOS has not answered for so long: contacts are its own again until it says something new.
const NO_ANSWER_NS: u64 = 3_000_000_000;

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(super) struct Point {
    pub x: f32,
    pub y: f32,
    pub ns: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Verdict {
    /// iOS's own contact.
    Deliver,
    /// iOS's contact, but it fell asleep with the finger on the glass.
    Cancel,
    Drop,
    /// Press the side button.
    Wake,
    /// The finger is still there and iOS is awake: the contact begins at this point, and goes on with this report.
    Enter(Point),
    /// The swipe is over. iOS gets it when its display is on.
    Replay(Vec<Point>),
}

pub(super) struct Away {
    /// The fingers, one bit each, whose contact is not iOS's.
    ours: u8,
    /// The one finger's way, empty with more than one.
    path: [Point; PATH],
    len: usize,
    swiped: bool,
    last_tap: Option<Point>,
    /// The state in which the side button was pressed, and when.
    asked: Option<(u32, u64)>,
    /// The state that iOS did not leave for a press.
    deaf: u32,
}

impl Away {
    pub(super) const fn new() -> Self {
        Self {
            ours: 0,
            path: [Point { x: 0.0, y: 0.0, ns: 0 }; PATH],
            len: 0,
            swiped: false,
            last_tap: None,
            asked: None,
            deaf: 0,
        }
    }

    /// One report of a finger. `word`: [`brightness::away_word`]. `aspect`: the panel's width by its height.
    pub(super) fn contact(&mut self, word: u32, finger: u32, phase: u32, at: Point, aspect: f32) -> Verdict {
        let bit = 1u8 << (finger & 7);
        if let Some((asked, ns)) = self.asked {
            if asked != word {
                self.asked = None;
            } else if phase == 0 && at.ns.saturating_sub(ns) > NO_ANSWER_NS {
                self.asked = None;
                self.deaf = word;
                logf!("ikernel: input: iOS did not wake for its side button: contacts are its own again");
            }
        }
        let away = brightness::is_away(word) && self.deaf != word;
        if phase == 0 {
            if !away {
                self.ours &= !bit;
                return Verdict::Deliver;
            }
            let alone = self.ours == 0;
            self.ours |= bit;
            self.len = 0;
            self.swiped = false;
            if alone {
                self.note(at);
            } else {
                self.last_tap = None;
            }
            return Verdict::Drop;
        }
        if self.ours & bit == 0 {
            if away && phase == 1 {
                self.ours |= bit;
                self.len = 0;
                return Verdict::Cancel;
            }
            return Verdict::Deliver;
        }
        if phase == 1 {
            let before = self.path[self.len.saturating_sub(1)];
            if !away {
                self.ours &= !bit;
                let from = match self.len {
                    0 => at,
                    _ if self.swiped => self.path[0],
                    _ => before,
                };
                self.len = 0;
                return Verdict::Enter(from);
            }
            if self.len == 0 {
                return Verdict::Drop;
            }
            self.note(at);
            if !self.swiped && self.is_swipe(aspect) {
                self.swiped = true;
                self.last_tap = None;
                return self.wake(word, at.ns);
            }
            return Verdict::Drop;
        }
        self.ours &= !bit;
        if self.len == 0 || phase != 2 {
            self.last_tap = None;
            return Verdict::Drop;
        }
        self.note(at);
        let path = self.path[..std::mem::take(&mut self.len)].to_vec();
        if self.swiped {
            return Verdict::Replay(path);
        }
        let near = |a: Point, b: Point, reach: f32| ((a.x - b.x) * aspect).abs() <= reach && (a.y - b.y).abs() <= reach;
        let start = path[0];
        if at.ns.saturating_sub(start.ns) > TAP_NS || !path.iter().all(|&p| near(p, start, TAP_REACH)) {
            self.last_tap = None;
            return Verdict::Drop;
        }
        let second = self.last_tap.take().is_some_and(|last| {
            start.ns.saturating_sub(last.ns) <= SECOND_TAP_NS && near(start, last, 5.0 * TAP_REACH)
        });
        if second && away {
            return self.wake(word, at.ns);
        }
        self.last_tap = Some(at);
        Verdict::Drop
    }

    /// Once for each time that iOS sleeps: a second press would put it to sleep again.
    fn wake(&mut self, word: u32, ns: u64) -> Verdict {
        if self.asked.is_some() {
            return Verdict::Drop;
        }
        self.asked = Some((word, ns));
        Verdict::Wake
    }

    fn note(&mut self, at: Point) {
        if self.len == PATH {
            for i in 0..PATH / 2 {
                self.path[i] = self.path[2 * i];
            }
            self.len = PATH / 2;
        }
        self.path[self.len] = at;
        self.len += 1;
    }

    fn is_swipe(&self, aspect: f32) -> bool {
        let (from, to) = (self.path[0], self.path[self.len - 1]);
        let up = from.y - to.y;
        from.y >= SWIPE_FROM
            && up >= SWIPE_REACH
            && ((to.x - from.x) * aspect).abs() <= up
            && to.ns.saturating_sub(from.ns) <= SWIPE_NS
    }
}

/// The touchscreen's report from the host, as iOS's touch panel would see it. True: nothing is left to do for it.
pub(super) fn taken(st: &mut HidState, screen: usize, report: &hostlink::Input) -> bool {
    let word = brightness::away_word();
    if word == 0 || report.a >= 5 {
        return false;
    }
    let ns = if report.time_ns != 0 { report.time_ns } else { now_ns() };
    let at = Point { x: report.x.clamp(0.0, 1.0), y: report.y.clamp(0.0, 1.0), ns };
    let aspect = kPanelWidth() as f32 / kPanelHeight().max(1) as f32;
    match st.away.contact(word, report.a, report.b, at, aspect) {
        Verdict::Deliver => return false,
        Verdict::Drop => {}
        Verdict::Cancel => touch_from_host(st, screen, report.a, 3, at.x, at.y, report.time_ns),
        Verdict::Wake => {
            if let Some(buttons) = hid_service_for_idx(st, kUsagePageConsumer, kUsageConsumerControl) {
                for down in [true, false] {
                    enqueue_key(&mut st.hid[buttons], kUsagePageConsumer, kUsagePower, down, 0);
                }
                logf!("ikernel: input: a touch while iOS's display sleeps: its side button pressed");
            }
        }
        Verdict::Enter(from) => {
            st.fingers[report.a as usize].source = report.source;
            touch_from_host(st, screen, report.a, 0, from.x, from.y, 0);
            return false;
        }
        Verdict::Replay(path) => replay(path),
    }
    true
}

const kUsagePower: u32 = 0x30;
/// The replayed finger: one that no panel's first contact has.
const REPLAYED: u32 = 4;

/// Gives iOS the swipe at its own pace once the display is on.
fn replay(path: Vec<Point>) {
    let path = Box::into_raw(Box::new(path));
    // SAFETY: the thread owns the path; if none starts it is freed here.
    unsafe {
        let mut attr: libc::pthread_attr_t = core::mem::zeroed();
        let mut thread = 0;
        let made = libc::pthread_attr_init(&mut attr) == 0
            && libc::pthread_attr_setdetachstate(&mut attr, libc::PTHREAD_CREATE_DETACHED) == 0
            && crate::signals::create_host_thread(&mut thread, &attr, replay_main, path.cast()) == 0;
        libc::pthread_attr_destroy(&mut attr);
        if !made {
            drop(Box::from_raw(path));
        }
    }
}

extern "C" fn replay_main(path: *mut c_void) -> *mut c_void {
    // SAFETY: made for this thread.
    let path = *unsafe { Box::from_raw(path.cast::<Vec<Point>>()) };
    // SpringBoard tells of a wake when it begins. Its Lock Screen takes a swipe a moment later.
    if brightness::wait_until_back(2_000_000_000) {
        std::thread::sleep(std::time::Duration::from_millis(200));
        play(&path);
        logf!("ikernel: input: the swipe that woke iOS: %zu points given to it", path.len());
    }
    core::ptr::null_mut()
}

fn play(path: &[Point]) {
    let mut before = path[0].ns;
    for (i, p) in path.iter().enumerate() {
        std::thread::sleep(std::time::Duration::from_nanos(p.ns.saturating_sub(before).min(100_000_000)));
        before = p.ns;
        let mut st = hid_lock();
        let Some(screen) = hid_service_for_idx(&st, kUsagePageDigitizer, kUsageTouchScreen) else { return };
        let phase = match i {
            0 => 0,
            _ if i + 1 == path.len() => 2,
            _ => 1,
        };
        st.fingers[REPLAYED as usize].source = -1;
        touch_from_host(&mut st, screen, REPLAYED, phase, p.x, p.y, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;
    const AWAKE: u32 = 2;
    const ASLEEP: u32 = 3;
    const S25: f32 = 1080.0 / 2340.0;

    fn p(x: f32, y: f32, ms: u64) -> Point {
        Point { x, y, ns: ms * MS }
    }

    #[test]
    fn contacts_are_ios_own_while_its_display_is_on() {
        let mut a = Away::new();
        for (phase, ms) in [(0, 0), (1, 8), (2, 60)] {
            assert_eq!(a.contact(AWAKE, 0, phase, p(0.5, 0.9, ms), S25), Verdict::Deliver);
        }
    }

    #[test]
    fn a_swipe_from_the_lower_edge_wakes_once_and_reaches_ios_when_it_is_awake() {
        // Lifted before iOS is there: the whole swipe is given to it later.
        let mut a = Away::new();
        assert_eq!(a.contact(ASLEEP, 0, 0, p(0.5, 0.99, 0), S25), Verdict::Drop);
        assert_eq!(a.contact(ASLEEP, 0, 1, p(0.5, 0.95, 20), S25), Verdict::Drop);
        assert_eq!(a.contact(ASLEEP, 0, 1, p(0.52, 0.88, 40), S25), Verdict::Wake);
        assert_eq!(a.contact(ASLEEP, 0, 1, p(0.52, 0.70, 60), S25), Verdict::Drop, "one press only");
        let path = vec![p(0.5, 0.99, 0), p(0.5, 0.95, 20), p(0.52, 0.88, 40), p(0.52, 0.70, 60), p(0.52, 0.5, 90)];
        assert_eq!(a.contact(ASLEEP, 0, 2, p(0.52, 0.5, 90), S25), Verdict::Replay(path));
        // The finger is still there when iOS is: the contact begins where the swipe did and goes on.
        assert_eq!(a.contact(5, 0, 0, p(0.4, 0.98, 5_000), S25), Verdict::Drop);
        assert_eq!(a.contact(5, 0, 1, p(0.4, 0.85, 5_100), S25), Verdict::Wake);
        assert_eq!(a.contact(6, 0, 1, p(0.4, 0.6, 5_300), S25), Verdict::Enter(p(0.4, 0.98, 5_000)));
        assert_eq!(a.contact(6, 0, 1, p(0.4, 0.5, 5_310), S25), Verdict::Deliver);
        assert_eq!(a.contact(6, 0, 2, p(0.4, 0.5, 5_320), S25), Verdict::Deliver);
    }

    #[test]
    fn two_taps_wake_and_nothing_else_does() {
        let tap = |a: &mut Away, x: f32, y: f32, ms: u64, long: u64| {
            assert_eq!(a.contact(ASLEEP, 0, 0, p(x, y, ms), S25), Verdict::Drop);
            a.contact(ASLEEP, 0, 2, p(x, y, ms + long), S25)
        };
        let mut a = Away::new();
        assert_eq!(tap(&mut a, 0.5, 0.5, 0, 80), Verdict::Drop);
        assert_eq!(tap(&mut a, 0.52, 0.51, 250, 80), Verdict::Wake);
        // The third tap of an eager finger must not put iOS to sleep again.
        assert_eq!(tap(&mut a, 0.5, 0.5, 400, 80), Verdict::Drop);
        assert_eq!(tap(&mut a, 0.5, 0.5, 600, 80), Verdict::Drop);
        for second in [(0.5, 0.5, 700), (0.5, 0.8, 250)] {
            let mut a = Away::new();
            assert_eq!(tap(&mut a, 0.5, 0.5, 0, 80), Verdict::Drop);
            assert_eq!(tap(&mut a, second.0, second.1, second.2, 80), Verdict::Drop, "too late or too far off");
        }
        let mut a = Away::new();
        assert_eq!(tap(&mut a, 0.5, 0.5, 0, 500), Verdict::Drop);
        assert_eq!(tap(&mut a, 0.5, 0.5, 600, 80), Verdict::Drop, "a held finger is no tap");
        // A swipe that begins higher up, goes down or sideways, and a hand with two fingers.
        for (from, to) in [((0.5, 0.6), (0.5, 0.3)), ((0.5, 0.8), (0.5, 0.95)), ((0.1, 0.9), (0.9, 0.8))] {
            let mut a = Away::new();
            a.contact(ASLEEP, 0, 0, p(from.0, from.1, 0), S25);
            assert_eq!(a.contact(ASLEEP, 0, 1, p(to.0, to.1, 50), S25), Verdict::Drop);
            assert_eq!(a.contact(ASLEEP, 0, 2, p(to.0, to.1, 60), S25), Verdict::Drop);
        }
        let mut a = Away::new();
        a.contact(ASLEEP, 0, 0, p(0.3, 0.98, 0), S25);
        a.contact(ASLEEP, 1, 0, p(0.6, 0.98, 5), S25);
        for finger in [0, 1] {
            assert_eq!(a.contact(ASLEEP, finger, 1, p(0.3, 0.7, 50), S25), Verdict::Drop);
            assert_eq!(a.contact(ASLEEP, finger, 2, p(0.3, 0.7, 60), S25), Verdict::Drop);
        }
    }

    #[test]
    fn a_contact_ends_when_ios_falls_asleep_and_begins_when_it_wakes() {
        let mut a = Away::new();
        assert_eq!(a.contact(AWAKE, 0, 0, p(0.5, 0.5, 0), S25), Verdict::Deliver);
        assert_eq!(a.contact(ASLEEP, 0, 1, p(0.5, 0.5, 10), S25), Verdict::Cancel);
        assert_eq!(a.contact(ASLEEP, 0, 1, p(0.5, 0.2, 20), S25), Verdict::Drop);
        // Woken by something else with the finger down: from where it is, not from where it was.
        assert_eq!(a.contact(4, 0, 1, p(0.5, 0.3, 30), S25), Verdict::Enter(p(0.5, 0.3, 30)));
        assert_eq!(a.contact(4, 0, 2, p(0.5, 0.3, 40), S25), Verdict::Deliver);
        // The lift of a contact that iOS has stays its own.
        assert_eq!(a.contact(4, 1, 0, p(0.5, 0.5, 50), S25), Verdict::Deliver);
        assert_eq!(a.contact(5, 1, 2, p(0.5, 0.5, 60), S25), Verdict::Deliver);
    }

    #[test]
    fn an_ios_that_does_not_answer_gets_its_contacts_back() {
        let mut a = Away::new();
        a.contact(ASLEEP, 0, 0, p(0.5, 0.99, 0), S25);
        assert_eq!(a.contact(ASLEEP, 0, 1, p(0.5, 0.8, 50), S25), Verdict::Wake);
        a.contact(ASLEEP, 0, 2, p(0.5, 0.8, 60), S25);
        assert_eq!(a.contact(ASLEEP, 0, 0, p(0.5, 0.5, 2_000), S25), Verdict::Drop);
        a.contact(ASLEEP, 0, 2, p(0.5, 0.5, 2_050), S25);
        for (phase, ms) in [(0, 3_200), (1, 3_210), (2, 3_220)] {
            assert_eq!(a.contact(ASLEEP, 0, phase, p(0.5, 0.5, ms), S25), Verdict::Deliver);
        }
        assert_eq!(a.contact(5, 0, 0, p(0.5, 0.5, 9_000), S25), Verdict::Drop, "its next sleep counts again");
    }

    #[test]
    fn a_long_swipe_keeps_its_ends() {
        let mut a = Away::new();
        a.contact(ASLEEP, 0, 0, p(0.5, 1.0, 0), S25);
        for i in 1..200u16 {
            a.contact(ASLEEP, 0, 1, p(0.5, 1.0 - f32::from(i) / 400.0, u64::from(i) * 5), S25);
        }
        let Verdict::Replay(path) = a.contact(ASLEEP, 0, 2, p(0.5, 0.5, 1_000), S25) else { panic!() };
        assert!(path.len() <= PATH && path[0] == p(0.5, 1.0, 0) && path[path.len() - 1] == p(0.5, 0.5, 1_000));
        assert!(path.windows(2).all(|w| w[0].ns < w[1].ns && w[0].y > w[1].y));
    }
}
