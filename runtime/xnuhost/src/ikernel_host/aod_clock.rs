// SPDX-License-Identifier: MIT
//! The host's own clock for the Always-On Display (`aod-clock=off|auto|always`).
//!
//! iOS leaves its Always-On Display to a part of the panel that only an iPhone has, the FlipBook, and turns its side of
//! the display off. Where SpringBoard's library (`userland/boot-guard/oneios_always_on.m`) keeps iOS drawing, this file
//! has nothing to do. Without it ikernel keeps the panel in AOD (`brightness::resolve_power`, the hold), but iOS believes
//! that the display is off and draws no more: the picture is whatever it left there, black after a fade, and its clock
//! would stand still. With `auto` this file draws the time once that has lasted for a moment (`PATIENCE`), and also when
//! iOS's picture stays black without that; with `always` from the start of AOD. It uses the two paths a locked session has
//! anyway: the GPU host lets go of the panel as for a display off (`KgslBoost::take_panel`), and the picture goes through the
//! dumb buffers as a frame drawn on the CPU does (`Panel::host_picture`). One picture a minute.
//!
//! The panel belongs to one side at a time. [`AodClock::power`] runs before the GPU host hears of a wake. It clears the
//! panel under the lock that every take and every picture here holds, so nothing of the clock can land on iOS's lock
//! screen or flash up as the panel gets brighter.
//!
//! docs/hardware.md, "The host's clock in Always-On Display". Host-tested; not booted.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use xh_core::{loge, logi};

use super::panel::PowerMode;

/// `aod-clock`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AodClockMode {
    #[default]
    Off,
    /// Once iOS has turned its display off, or shows nothing.
    Auto,
    /// From the start of AOD: iOS's own picture is not shown.
    Always,
}

impl AodClockMode {
    pub const NAMES: [&'static str; 3] = ["off", "auto", "always"];

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "off" => Self::Off,
            "auto" => Self::Auto,
            "always" => Self::Always,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        Self::NAMES[self as usize]
    }
}

// ---- the time -------------------------------------------------------------------------------------------------------

/// What the clock says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reading {
    pub hour: u32,
    pub minute: u32,
    pub month: u32,
    pub day: u32,
    pub battery: Option<u32>,
}

/// The proleptic Gregorian date of a day counted from 1970-01-01 (Howard Hinnant's `civil_from_days`).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month as u32, (doy - (153 * mp + 2) / 5 + 1) as u32)
}

/// The day number of a date (`days_from_civil`).
fn days(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = i64::from((month + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// A time zone from a TZif file: its changes, and the rule for the time after the last of them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Zone {
    /// (from when, seconds east of UTC)
    changes: Vec<(i64, i64)>,
    first: i64,
    rule: Option<Rule>,
}

/// The two halves of a POSIX TZ string (`CET-1CEST,M3.5.0,M10.5.0/3`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rule {
    standard: i64,
    summer: Option<(i64, When, When)>,
}

/// `Mmonth.week.weekday/time`: seconds after the start of that day.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct When {
    month: u32,
    week: u32,
    weekday: i64,
    at: i64,
}

impl When {
    /// This change's second in `year`, by the clock of the side it ends.
    fn second(&self, year: i64) -> i64 {
        let first = days(year, self.month, 1);
        // 1970-01-01 was a Thursday.
        let mut day = first + (self.weekday - (first + 4).rem_euclid(7)).rem_euclid(7) + 7 * (i64::from(self.week) - 1);
        let next = if self.month == 12 { days(year + 1, 1, 1) } else { days(year, self.month + 1, 1) };
        while day >= next {
            day -= 7;
        }
        day * 86_400 + self.at
    }
}

impl Rule {
    fn parse(text: &str) -> Option<Self> {
        fn name(s: &str) -> Option<&str> {
            if let Some(rest) = s.strip_prefix('<') {
                return rest.split_once('>').map(|(_, rest)| rest);
            }
            let end = s.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(s.len());
            (end >= 3).then(|| &s[end..])
        }
        /// `[+-]h[h][:mm[:ss]]` in seconds.
        fn time(s: &str) -> Option<(i64, &str)> {
            let end = s.find(|c: char| !(c.is_ascii_digit() || c == ':' || c == '+' || c == '-')).unwrap_or(s.len());
            let (text, rest) = s.split_at(end);
            let (sign, text) = match text.strip_prefix('-') {
                Some(t) => (-1, t),
                None => (1, text.strip_prefix('+').unwrap_or(text)),
            };
            let mut seconds = 0;
            let mut unit = 3600;
            for part in text.split(':') {
                seconds += part.parse::<i64>().ok()? * unit;
                unit /= 60;
            }
            Some((sign * seconds, rest))
        }
        fn when(s: &str) -> Option<When> {
            let (day, at) = match s.split_once('/') {
                Some((day, at)) => (day, time(at)?.0),
                None => (s, 7200),
            };
            let mut n = day.strip_prefix('M')?.split('.').map(|p| p.parse::<u32>().ok());
            let (month, week, weekday) = (n.next()??, n.next()??, n.next()??);
            ((1..=12).contains(&month) && (1..=5).contains(&week) && weekday < 7).then_some(When {
                month,
                week,
                weekday: i64::from(weekday),
                at,
            })
        }
        let (west, rest) = time(name(text)?)?;
        let standard = -west;
        if rest.is_empty() {
            return Some(Rule { standard, summer: None });
        }
        let rest = name(rest)?;
        let (offset, rest) = match rest.strip_prefix(',') {
            Some(_) => (standard + 3600, rest),
            None => time(rest).map(|(west, rest)| (-west, rest))?,
        };
        let (from, to) = rest.strip_prefix(',')?.split_once(',')?;
        Some(Rule { standard, summer: Some((offset, when(from)?, when(to)?)) })
    }

    fn offset(&self, now: i64) -> i64 {
        let Some((summer, from, to)) = &self.summer else { return self.standard };
        let year = civil((now + self.standard).div_euclid(86_400)).0;
        let (from, to) = (from.second(year) - self.standard, to.second(year) - summer);
        let is_summer = if from < to { (from..to).contains(&now) } else { !(to..from).contains(&now) };
        if is_summer {
            *summer
        } else {
            self.standard
        }
    }
}

impl Zone {
    /// A zone of one offset.
    fn fixed(east: i64) -> Self {
        Zone { first: east, ..Zone::default() }
    }

    /// RFC 8536; the 64-bit part of version 2 and later, or the only one of version 1.
    pub fn parse(file: &[u8]) -> Option<Self> {
        fn be32(b: &[u8], at: usize) -> Option<usize> {
            Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize)
        }
        /// (isutcnt, isstdcnt, leapcnt, timecnt, typecnt, charcnt)
        fn counts(b: &[u8]) -> Option<[usize; 6]> {
            if b.get(..4)? != b"TZif" {
                return None;
            }
            let mut n = [0; 6];
            for (i, n) in n.iter_mut().enumerate() {
                *n = be32(b, 20 + 4 * i)?;
                if *n > 100_000 {
                    return None;
                }
            }
            Some(n)
        }
        let n = counts(file)?;
        let (mut body, mut n, mut wide) = (file.get(44..)?, n, 4);
        if file[4] >= b'2' {
            let [utc, std, leap, times, types, chars] = n;
            let second = file.get(44 + times * 5 + types * 6 + chars + leap * 8 + std + utc..)?;
            n = counts(second)?;
            (body, wide) = (second.get(44..)?, 8);
        }
        let [utc, std, leap, times, types, chars] = n;
        let kinds = body.get(times * (wide + 1)..)?;
        let offset = |kind: usize| (kind < types).then(|| be32(kinds, kind * 6).map(|v| i64::from(v as u32 as i32)))?;
        let mut zone = Zone { first: offset(0)?, ..Zone::default() };
        for i in 0..times {
            let at = body.get(i * wide..(i + 1) * wide)?;
            let at = if wide == 8 {
                i64::from_be_bytes(at.try_into().ok()?)
            } else {
                i64::from(i32::from_be_bytes(at.try_into().ok()?))
            };
            zone.changes.push((at, offset(usize::from(*body.get(times * wide + i)?))?));
        }
        if wide == 8 {
            let end = times * 9 + types * 6 + chars + leap * 12 + std + utc;
            let rule = body.get(end..)?.strip_prefix(b"\n").and_then(|r| r.split(|&c| c == b'\n').next());
            zone.rule = rule.and_then(|r| std::str::from_utf8(r).ok()).and_then(Rule::parse);
        }
        Some(zone)
    }

    /// Seconds east of UTC at `now`.
    pub fn offset(&self, now: i64) -> i64 {
        match self.changes.iter().rposition(|&(from, _)| from <= now) {
            Some(last) if last + 1 == self.changes.len() => {
                self.rule.map_or(self.changes[last].1, |rule| rule.offset(now))
            }
            Some(i) => self.changes[i].1,
            None if self.changes.is_empty() => self.rule.map_or(self.first, |rule| rule.offset(now)),
            None => self.first,
        }
    }
}

/// iOS's own zone, from its root on the host: the link its clock service keeps names one of the system's zone files.
fn ios_zone(root: &Path) -> Option<Zone> {
    let link = std::fs::read_link(root.join("private/var/db/timezone/localtime")).ok()?;
    let name = link.to_str()?.rsplit_once("zoneinfo/")?.1.to_owned();
    if name.split('/').any(|part| part.is_empty() || part.starts_with('.')) {
        return None;
    }
    ["usr/share/zoneinfo.default", "usr/share/zoneinfo", "private/var/db/timezone/zoneinfo"]
        .iter()
        .find_map(|dir| Zone::parse(&std::fs::read(root.join(dir).join(&name)).ok()?))
}

/// Android's zone as an offset now, where iOS's cannot be read.
fn android_zone(now: i64) -> Zone {
    // SAFETY: a zeroed tm and a valid time; localtime_r is thread safe.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        let t = now as libc::time_t;
        if libc::localtime_r(&t, &mut tm).is_null() {
            return Zone::default();
        }
        Zone::fixed(tm.tm_gmtoff)
    }
}

fn read_clock(now: i64, zone: &Zone, battery: Option<u32>) -> Reading {
    let local = now + zone.offset(now);
    let (_, month, day) = civil(local.div_euclid(86_400));
    let second = local.rem_euclid(86_400) as u32;
    Reading { hour: second / 3600, minute: second / 60 % 60, month, day, battery }
}

// ---- the picture ----------------------------------------------------------------------------------------------------

type Point = (f32, f32);

/// One line of a sign: its corners in a box one high (y down). Curves are many short lines.
type Line = Vec<Point>;

fn curve(center: Point, radius: Point, from: f32, to: f32) -> Line {
    let steps = (((to - from).abs() / 7.5).ceil() as usize).max(1);
    (0..=steps)
        .map(|i| {
            let a = (from + (to - from) * i as f32 / steps as f32).to_radians();
            (center.0 + radius.0 * a.cos(), center.1 + radius.1 * a.sin())
        })
        .collect()
}

fn joined(parts: impl IntoIterator<Item = Line>) -> Line {
    parts.into_iter().flatten().collect()
}

/// A sign's width and lines. Angles run clockwise from the right, as y grows downward.
fn sign(c: char) -> (f32, Vec<Line>) {
    let top = (0.30, 0.30);
    match c {
        '0' => {
            let ring = [curve(top, (0.24, 0.25), 180.0, 360.0), curve((0.30, 0.70), (0.24, 0.25), 0.0, 180.0)];
            (0.60, vec![joined(ring.into_iter().chain([vec![(0.06, 0.30)]]))])
        }
        '1' => (0.42, vec![vec![(0.06, 0.24), (0.29, 0.05), (0.29, 0.95)]]),
        '2' => (0.60, vec![joined([curve(top, (0.24, 0.25), 195.0, 395.0), vec![(0.06, 0.95), (0.55, 0.95)]])]),
        '3' => (
            0.60,
            vec![joined([
                curve((0.29, 0.275), (0.215, 0.225), 200.0, 450.0),
                curve((0.29, 0.725), (0.245, 0.225), 270.0, 520.0),
            ])],
        ),
        '4' => (0.62, vec![vec![(0.44, 0.95), (0.44, 0.05), (0.05, 0.68), (0.57, 0.68)]]),
        '5' => (
            0.60,
            vec![joined([
                vec![(0.50, 0.05), (0.13, 0.05), (0.095, 0.46)],
                curve((0.285, 0.655), (0.25, 0.295), 225.0, 505.0),
            ])],
        ),
        '6' => {
            let stem = vec![(0.44, 0.05), (0.27, 0.27), (0.13, 0.48), (0.075, 0.60)];
            (0.60, vec![stem, curve((0.30, 0.675), (0.24, 0.275), 0.0, 360.0)])
        }
        '7' => (0.58, vec![vec![(0.05, 0.05), (0.53, 0.05), (0.20, 0.95)]]),
        '8' => (
            0.60,
            vec![curve((0.30, 0.265), (0.20, 0.215), 0.0, 360.0), curve((0.30, 0.715), (0.245, 0.235), 0.0, 360.0)],
        ),
        '9' => {
            let stem = vec![(0.16, 0.95), (0.33, 0.73), (0.47, 0.52), (0.525, 0.40)];
            (0.60, vec![stem, curve((0.30, 0.325), (0.24, 0.275), 0.0, 360.0)])
        }
        ':' => (0.24, vec![vec![(0.12, 0.33), (0.12, 0.33)], vec![(0.12, 0.72), (0.12, 0.72)]]),
        '/' => (0.44, vec![vec![(0.38, 0.03), (0.06, 0.97)]]),
        '%' => (
            0.84,
            vec![
                curve((0.20, 0.25), (0.14, 0.19), 0.0, 360.0),
                curve((0.64, 0.75), (0.14, 0.19), 0.0, 360.0),
                vec![(0.62, 0.06), (0.22, 0.94)],
            ],
        ),
        _ => (0.50, Vec::new()),
    }
}

/// The room between two signs, in their height.
const GAP: f32 = 0.13;

fn text_width(text: &str) -> f32 {
    text.chars().map(|c| sign(c).0 + GAP).sum::<f32>() - GAP
}

fn distance(p: Point, a: Point, b: Point) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length = dx * dx + dy * dy;
    let t = if length == 0.0 { 0.0 } else { (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / length).clamp(0.0, 1.0) };
    (p.0 - a.0 - t * dx).hypot(p.1 - a.1 - t * dy)
}

/// An RGBA picture (ikernel's frame format), black.
pub struct Picture {
    pub pixels: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

impl Picture {
    fn new(width: u32, height: u32) -> Self {
        Picture { pixels: vec![0; width as usize * height as usize * 4], width, height }
    }

    /// `text` in the middle of `center.0`, its top at `center.1`, `high` pixels high, lines of `thick` of that.
    fn text(&mut self, text: &str, center: Point, high: f32, thick: f32, grey: u8) {
        let half = high * thick / 2.0;
        let mut left = center.0 - text_width(text) * high / 2.0;
        for c in text.chars() {
            let (wide, lines) = sign(c);
            let place = |p: Point| (left + p.0 * high, center.1 + p.1 * high);
            for line in &lines {
                for pair in line.windows(2) {
                    self.stroke(place(pair[0]), place(pair[1]), half * if c == ':' { 1.35 } else { 1.0 }, grey);
                }
            }
            left += (wide + GAP) * high;
        }
    }

    /// A line with round ends. Only its own surroundings are looked at; where two lines meet the brighter one counts.
    fn stroke(&mut self, a: Point, b: Point, half: f32, grey: u8) {
        let edge = |v: f32, most: u32| (v.max(0.0) as u32).min(most) as usize;
        let xs = edge(a.0.min(b.0) - half - 1.0, self.width)..edge(a.0.max(b.0) + half + 2.0, self.width);
        for y in edge(a.1.min(b.1) - half - 1.0, self.height)..edge(a.1.max(b.1) + half + 2.0, self.height) {
            for x in xs.clone() {
                let cover = (half + 0.5 - distance((x as f32 + 0.5, y as f32 + 0.5), a, b)).clamp(0.0, 1.0);
                if cover > 0.0 {
                    let at = (y * self.width as usize + x) * 4;
                    let value = (cover * f32::from(grey)) as u8;
                    for channel in &mut self.pixels[at..at + 3] {
                        *channel = (*channel).max(value);
                    }
                }
            }
        }
    }
}

/// Where the clock stands in this minute, off the middle in thousandths of the panel's width: it wanders so that no
/// pixel stays lit for an hour. Both ways take different times, so the same place comes back after days.
fn wander(minute: i64) -> (i64, i64) {
    let swing = |period: i64, most: i64| {
        let at = minute.rem_euclid(2 * period);
        (if at < period { at } else { 2 * period - at }) * 2 * most / period - most
    };
    (swing(37, 45), swing(53, 90))
}

/// The clock's picture: the time where iOS has it, below it the day, the month and the battery.
pub fn picture(width: u32, height: u32, r: &Reading, minute: i64) -> Picture {
    let mut p = Picture::new(width, height);
    let (w, h) = (width as f32, height as f32);
    let (dx, dy) = wander(minute);
    let x = w / 2.0 + dx as f32 * w / 1000.0;
    let y = h * 0.17 + dy as f32 * w / 1000.0;
    // Five signs across two thirds of the narrow side.
    let high = w.min(h) * 0.66 / text_width("00:00");
    p.text(&format!("{:02}:{:02}", r.hour, r.minute), (x, y), high, 0.085, 200);
    let mut below = format!("{}/{}", r.day, r.month);
    if let Some(battery) = r.battery {
        below += &format!("   {battery}%");
    }
    p.text(&below, (x, y + high * 1.32), high * 0.19, 0.12, 130);
    p
}

// ---- the panel ------------------------------------------------------------------------------------------------------

/// What the clock needs from the session.
pub struct Sinks {
    /// How much of iOS's picture can be seen: (lit, looked at) points. None: nobody can say.
    pub lit: Box<dyn Fn() -> Option<(u32, u32)> + Send + Sync>,
    /// The GPU host lets go of the panel (true), or may use it again.
    pub take: Box<dyn Fn(bool) + Send + Sync>,
    /// A black panel, once the clock has shown there.
    pub clear: Box<dyn Fn() + Send + Sync>,
    /// Puts a picture on the panel; false while the GPU host still has it.
    pub show: Box<dyn Fn(&Picture) -> bool + Send + Sync>,
    /// The size to draw in, None without a panel.
    pub size: Box<dyn Fn() -> Option<(u32, u32)> + Send + Sync>,
    /// iOS's display is really off now, whatever the panel shows (naps, power saving).
    pub ios_off: Box<dyn Fn() + Send + Sync>,
    pub battery: Box<dyn Fn() -> Option<u32> + Send + Sync>,
    /// Unix time in nanoseconds.
    pub now: Box<dyn Fn() -> i128 + Send + Sync>,
}

/// How long the GPU host gets to let go of the panel.
const TAKE_WAIT: Duration = Duration::from_millis(1_000);
const TAKE_LOOK: Duration = Duration::from_millis(10);
/// When iOS's own picture is looked at, in milliseconds of AOD: while iOS settles into it, then every five minutes.
const LOOKS: [u64; 4] = [2_500, 6_000, 12_000, 30_000];
const LOOK_EVERY: Duration = Duration::from_secs(300);
/// Fewer lit points than one in this many are no clock: iOS's alone is more than one in a hundred.
const LIT_ONE_IN: u32 = 2_000;

/// What the clock waits for before it takes iOS's place. Its picture was seen for a moment before iOS's own Always-On
/// Display came (a base S25, 2027-01-02): iOS turns its display off and on again on the way there.
#[derive(Clone, Copy)]
struct Patience {
    /// How long iOS's display is off.
    hold: Duration,
    /// A black picture is looked at a second time after this.
    again: Duration,
}

const PATIENCE: Patience = Patience { hold: Duration::from_secs(4), again: Duration::from_secs(2) };

#[derive(Default)]
struct State {
    on: bool,
    aod: bool,
    /// Since when iOS has its display off with AOD on ([`super::brightness_link::POWER_HELD`]).
    held: Option<Instant>,
    /// iOS's picture was looked at twice and is black.
    black: bool,
    /// The clock has the panel.
    taken: bool,
    stop: bool,
    /// When this AOD began, how often its picture was looked at, and when it was black for the first time.
    since: Option<Instant>,
    looks: usize,
    dark: Option<Instant>,
}

impl State {
    fn enter(&mut self, mode: PowerMode) {
        let aod = mode == PowerMode::Aod;
        self.on = mode != PowerMode::Off;
        if !aod {
            self.held = None;
        }
        if aod != self.aod {
            (self.aod, self.black, self.looks, self.dark) = (aod, false, 0, None);
            self.since = aod.then(Instant::now);
        }
    }

    /// The next look at iOS's picture.
    fn look_at(&self, patience: Patience) -> Option<Instant> {
        let since = self.since?;
        if let Some(dark) = self.dark {
            return Some(dark + patience.again);
        }
        Some(match LOOKS.get(self.looks) {
            Some(&ms) => since + Duration::from_millis(ms),
            None => {
                let last = Duration::from_millis(LOOKS[LOOKS.len() - 1]);
                since + last + LOOK_EVERY * (self.looks - LOOKS.len() + 1) as u32
            }
        })
    }
}

struct Inner {
    mode: AodClockMode,
    root: PathBuf,
    sinks: Sinks,
    patience: Patience,
    state: Mutex<State>,
    wake: Condvar,
}

/// The clock of one session.
pub struct AodClock {
    inner: Arc<Inner>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Inner {
    fn wanted(&self, st: &State) -> bool {
        let off_for_long = st.held.is_some_and(|since| since.elapsed() >= self.patience.hold);
        st.aod && (off_for_long || st.black || self.mode == AodClockMode::Always)
    }

    /// Until the clock is wanted (true) or the session ends. Looks at iOS's picture now and then while that shows.
    fn wait<'a>(&'a self, mut st: MutexGuard<'a, State>) -> (MutexGuard<'a, State>, bool) {
        while !st.stop && !self.wanted(&st) {
            // (with its display off iOS draws nothing that could be looked at)
            let off = st.held.filter(|_| st.aod);
            let Some(due) = off.map(|since| since + self.patience.hold).or_else(|| st.look_at(self.patience)) else {
                st = self.wake.wait(st).unwrap_or_else(|e| e.into_inner());
                continue;
            };
            if let Some(left) = due.checked_duration_since(Instant::now()).filter(|left| !left.is_zero()) {
                st = self.wake.wait_timeout(st, left).unwrap_or_else(|e| e.into_inner()).0;
                continue;
            }
            if off.is_some() {
                continue;
            }
            let again = st.dark.take().is_some();
            if !again {
                st.looks += 1;
            }
            let (since, looks) = (st.since, st.looks);
            drop(st); // a wake never waits for this
            let seen = (self.sinks.lit)();
            st = lock(&self.state);
            let Some((lit, of)) = seen else { continue };
            let black = lit < of / LIT_ONE_IN;
            if st.since == since && st.aod {
                // The first look may come between iOS's fade and its next picture.
                st.black = black && again;
                st.dark = (black && !again).then(Instant::now);
                if black || again || looks == 1 {
                    logi!("ikernel: aod clock: iOS's picture has {lit} lit points of {of}");
                }
            }
        }
        let on = !st.stop;
        (st, on)
    }

    fn run(&self) {
        let mut st = lock(&self.state);
        loop {
            let on;
            (st, on) = self.wait(st);
            if !on {
                return;
            }
            let Some((width, height)) = (self.sinks.size)() else {
                loge!("ikernel: aod clock: no panel to draw on");
                return;
            };
            logi!(
                "ikernel: aod clock: iOS {}, the host shows the time",
                match (st.held, st.black) {
                    (Some(_), _) => "turned its display off",
                    (_, true) => "shows nothing",
                    _ => "is in AOD",
                }
            );
            st.taken = true;
            (self.sinks.take)(true);
            (self.sinks.ios_off)();
            let mut tries = TAKE_WAIT.as_millis() / TAKE_LOOK.as_millis();
            let mut shown = None;
            let mut next: Option<(i64, Picture)> = None;
            // Not only `wanted`: a hold that ended and began again in between needs the panel taken again.
            while !st.stop && st.taken {
                let now = (self.sinks.now)();
                let seconds = now.div_euclid(1_000_000_000) as i64;
                let minute = seconds.div_euclid(60);
                let mut wait = Duration::from_nanos((60_000_000_000 - now.rem_euclid(60_000_000_000)) as u64);
                if shown != Some(minute) {
                    // Drawn under the lock: a wake waits for the end of this one picture (milliseconds), and gets the
                    // panel after it.
                    if next.as_ref().is_none_or(|(of, _)| *of != minute) {
                        let zone = ios_zone(&self.root).unwrap_or_else(|| android_zone(seconds));
                        let reading = read_clock(seconds, &zone, (self.sinks.battery)());
                        next = Some((minute, picture(width, height, &reading, minute)));
                    }
                    if next.as_ref().is_some_and(|(_, picture)| (self.sinks.show)(picture)) {
                        (shown, next) = (Some(minute), None);
                    } else if tries == 0 {
                        loge!("ikernel: aod clock: the panel was not free within {} ms", TAKE_WAIT.as_millis());
                        (shown, next) = (Some(minute), None); // the next minute tries again
                    } else {
                        tries -= 1;
                        wait = TAKE_LOOK;
                    }
                }
                st = self.wake.wait_timeout(st, wait).unwrap_or_else(|e| e.into_inner()).0;
            }
        }
    }
}

impl AodClock {
    /// None with `aod-clock=off`. `root`: iOS's files on the host, for its time zone.
    pub fn start(mode: AodClockMode, root: &Path, sinks: Sinks) -> Option<Arc<Self>> {
        Self::begin(mode, root, sinks, PATIENCE)
    }

    fn begin(mode: AodClockMode, root: &Path, sinks: Sinks, patience: Patience) -> Option<Arc<Self>> {
        if mode == AodClockMode::Off {
            return None;
        }
        let inner = Arc::new(Inner {
            mode,
            root: root.to_owned(),
            sinks,
            patience,
            state: Mutex::new(State::default()),
            wake: Condvar::new(),
        });
        let worker = inner.clone();
        std::thread::Builder::new()
            .name("xh-ik-aodclk".into())
            .spawn(move || worker.run())
            .map_err(|e| loge!("ikernel: aod clock: no thread: {e}"))
            .ok()?;
        logi!("ikernel: aod clock: {} (the host's own clock in Always-On Display)", mode.as_str());
        Some(Arc::new(AodClock { inner }))
    }

    /// The display's state from the panel link, before anyone else acts on it. True: the clock has the panel, so the GPU
    /// host is not to be told that it may show.
    pub fn power(&self, mode: PowerMode) -> bool {
        self.change(mode, None)
    }

    /// The same state from the brightness link, which also knows whether iOS turned its display off (`held`). The two
    /// links are separate: either may be the first with a change.
    pub fn power_held(&self, mode: PowerMode, held: bool) -> bool {
        self.change(mode, Some(held))
    }

    fn change(&self, mode: PowerMode, held: Option<bool>) -> bool {
        let mut st = lock(&self.inner.state);
        st.enter(mode);
        if let Some(held) = held {
            st.held = if held && st.aod { st.held.or_else(|| Some(Instant::now())) } else { None };
        }
        if st.taken && !self.inner.wanted(&st) {
            st.taken = false;
            (self.inner.sinks.clear)();
            if st.on {
                (self.inner.sinks.take)(false);
            }
        }
        let ours = st.taken;
        drop(st);
        self.inner.wake.notify_all();
        ours
    }

    /// Nothing comes to the panel after this. The thread ends by itself: the way back never waits for a look at iOS's
    /// picture.
    pub fn stop(&self) {
        lock(&self.inner.state).stop = true;
        self.inner.wake.notify_all();
    }
}

impl Drop for AodClock {
    fn drop(&mut self) {
        self.stop();
    }
}

/// How many points of a BGRA picture are lit, of those looked at: every eighth in every eighth row.
#[cfg(any(test, target_os = "android"))]
fn count_lit(pixels: &[u8], width: usize) -> (u32, u32) {
    // Darker than this no eye finds it at AOD's brightness.
    const DARK: u8 = 24;
    let (mut lit, mut of) = (0, 0);
    for row in pixels.chunks_exact(width * 4).step_by(8) {
        for p in row.as_chunks::<4>().0.iter().step_by(8) {
            of += 1;
            lit += u32::from(p[0].max(p[1]).max(p[2]) > DARK);
        }
    }
    (lit, of)
}

/// [`Sinks::lit`] from the GPU host's one-shot snapshot (`runtime/ikernel-gpuhost/PROTOCOL.md`).
#[cfg(target_os = "android")]
pub fn lit_points() -> Option<(u32, u32)> {
    use std::io::Read;
    use std::os::android::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixStream};
    let address = SocketAddr::from_abstract_name(b"oneios-screen-snapshot").ok()?;
    let mut stream = UnixStream::connect_addr(&address).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(3))).ok()?;
    let mut head = [0u8; 24];
    stream.read_exact(&mut head).ok()?;
    let word = |i: usize| u32::from_le_bytes(head[4 * i..4 * i + 4].try_into().unwrap()) as usize;
    let (width, height, size) = (word(1), word(2), word(5));
    if &head[..4] != b"OSSP" || word(3) != 2 || !(1..=8192).contains(&width) || size != width * height * 4 {
        return None;
    }
    let mut pixels = vec![0; size];
    stream.read_exact(&mut pixels).ok()?;
    Some(count_lit(&pixels, width))
}

#[cfg(not(target_os = "android"))]
pub fn lit_points() -> Option<(u32, u32)> {
    None
}

/// The battery's charge in percent.
pub fn battery_percent() -> Option<u32> {
    let text = std::fs::read_to_string("/sys/class/power_supply/battery/capacity").ok()?;
    text.trim().parse().ok().filter(|p| *p <= 100)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::mpsc;

    /// 2026-12-31 01:35:20 UTC.
    const NOW: i64 = 1_798_680_920;

    fn tzif(changes: &[(i64, u8)], kinds: &[i32], rule: &str) -> Vec<u8> {
        fn part(changes: &[(i64, u8)], kinds: &[i32], wide: bool) -> Vec<u8> {
            let mut b = b"TZif2".to_vec();
            b.resize(20, 0);
            for n in [0, 0, 0, changes.len(), kinds.len(), 4] {
                b.extend((n as u32).to_be_bytes());
            }
            for (at, _) in changes {
                match wide {
                    true => b.extend(at.to_be_bytes()),
                    false => b.extend((*at as i32).to_be_bytes()),
                }
            }
            b.extend(changes.iter().map(|c| c.1));
            for offset in kinds {
                b.extend(offset.to_be_bytes());
                b.extend([0, 0]);
            }
            b.extend(b"ABC\0");
            b
        }
        let mut file = part(changes, kinds, false);
        file.extend(part(changes, kinds, true));
        file.extend(format!("\n{rule}\n").bytes());
        file
    }

    #[test]
    fn dates_and_zones_match_the_calendar() {
        for (day, date) in [
            (0, (1970, 1, 1)),
            (-1, (1969, 12, 31)),
            (11_016, (2000, 2, 29)),
            (20_818, (2026, 12, 31)),
            (20_819, (2027, 1, 1)),
        ] {
            assert_eq!(civil(day), date);
            assert_eq!(days(date.0, date.1, date.2), day);
        }
        // Vietnam: no summer time, only the rule after the last change, or no change at all.
        let zone = Zone::parse(&tzif(&[(171_820_800, 1)], &[28_800, 25_200], "<+07>-7")).unwrap();
        assert_eq!((zone.offset(0), zone.offset(NOW)), (28_800, 25_200));
        let r = read_clock(NOW, &zone, Some(84));
        assert_eq!(r, Reading { hour: 8, minute: 35, month: 12, day: 31, battery: Some(84) });
        // The day changes with the zone, not with UTC.
        let r = read_clock(NOW + 16 * 3600, &zone, None);
        assert_eq!((r.hour, r.minute, r.month, r.day), (0, 35, 1, 1));
        // Summer time by the rule: Berlin 2027 from 28 March 01:00 to 31 October 01:00 UTC, New York by its own clock.
        let berlin = Zone::parse(&tzif(&[], &[3600], "CET-1CEST,M3.5.0,M10.5.0/3")).unwrap();
        for (at, hours) in [(1_806_195_599, 1), (1_806_195_600, 2), (1_824_944_399, 2), (1_824_944_400, 1)] {
            assert_eq!(berlin.offset(at), hours * 3600, "{at}");
        }
        let new_york = Zone::parse(&tzif(&[], &[-18_000], "EST5EDT,M3.2.0,M11.1.0")).unwrap();
        for (at, hours) in [(1_805_007_599, -5), (1_805_007_600, -4), (1_825_567_199, -4), (1_825_567_200, -5)] {
            assert_eq!(new_york.offset(at), hours * 3600, "{at}");
        }
        // South of the equator the year begins and ends in summer.
        let sydney = Zone::parse(&tzif(&[], &[36_000], "AEST-10AEDT,M10.1.0,M4.1.0/3")).unwrap();
        assert_eq!((sydney.offset(NOW), sydney.offset(1_814_400_000)), (39_600, 36_000));
        // Not a zone file, or half of one.
        assert!(Zone::parse(b"").is_none() && Zone::parse(b"TZif").is_none());
        let whole = tzif(&[(0, 0)], &[3600], "CET-1");
        for cut in [30, 50, 90, 120] {
            assert!(Zone::parse(&whole[..cut]).is_none(), "{cut}");
        }
        for wrong in ["", "X-1", "CET", "CET-1CEST,J60,J300", "CET-1CEST,M13.1.0,M1.1.0"] {
            assert!(Rule::parse(wrong).is_none(), "{wrong}");
        }
    }

    #[test]
    fn the_zone_is_the_one_ios_uses() {
        let root = std::env::temp_dir().join(format!("oneios-aod-zone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (link, zones) = (root.join("private/var/db/timezone"), root.join("usr/share/zoneinfo.default/Asia"));
        std::fs::create_dir_all(&link).unwrap();
        std::fs::create_dir_all(&zones).unwrap();
        std::fs::write(zones.join("Ho_Chi_Minh"), tzif(&[], &[25_200], "<+07>-7")).unwrap();
        assert!(ios_zone(&root).is_none(), "no link yet");
        std::os::unix::fs::symlink("/var/db/timezone/zoneinfo/Asia/Ho_Chi_Minh", link.join("localtime")).unwrap();
        assert_eq!(ios_zone(&root).unwrap().offset(NOW), 25_200);
        std::fs::remove_file(link.join("localtime")).unwrap();
        std::os::unix::fs::symlink("/var/db/timezone/zoneinfo/../../../etc/passwd", link.join("localtime")).unwrap();
        assert!(ios_zone(&root).is_none(), "not out of the folder");
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Every sign stays inside the panel in every minute, few pixels are lit, and no place stays lit.
    #[test]
    fn the_picture_is_dark_and_wanders() {
        let reading = Reading { hour: 20, minute: 8, month: 12, day: 28, battery: Some(100) };
        let (w, h) = (270usize, 585usize);
        let mut lit_minutes = vec![0u16; w * h];
        for minute in 0..720 {
            let p = picture(w as u32, h as u32, &reading, minute);
            assert_eq!(p.pixels.len(), w * h * 4);
            let mut lit = 0;
            for (i, px) in p.pixels.as_chunks::<4>().0.iter().enumerate() {
                assert!(px[0] == px[1] && px[1] == px[2] && px[3] == 0);
                if px[0] != 0 {
                    let (x, y) = (i % w, i / w);
                    assert!((4..w - 4).contains(&x) && (4..h / 2).contains(&y), "{minute}: {x} {y}");
                    lit += 1;
                    lit_minutes[i] += 1;
                }
            }
            assert!(lit * 100 < w * h * 8 && lit * 100 > w * h, "{minute}: {lit}");
        }
        // The same digits for twelve hours: no pixel is lit for half of it.
        assert!(*lit_minutes.iter().max().unwrap() < 360, "{:?}", lit_minutes.iter().max());
        // Every digit is a sign of its own.
        let one = |c: char| {
            let mut p = Picture::new(60, 60);
            p.text(&c.to_string(), (30.0, 5.0), 50.0, 0.1, 255);
            p.pixels
        };
        let all: std::collections::HashSet<_> = "0123456789:/%".chars().map(one).collect();
        assert_eq!(all.len(), 13);
        assert!(one(' ').iter().all(|&v| v == 0));
    }

    #[test]
    fn a_black_picture_has_no_lit_points() {
        let mut bgra = vec![0u8; 640 * 480 * 4];
        for p in bgra.as_chunks_mut::<4>().0 {
            p[3] = 255; // the fourth byte is no light
        }
        assert_eq!(count_lit(&bgra, 640), (0, 4800));
        for y in 100..140 {
            for x in 200..400 {
                bgra[(y * 640 + x) * 4 + 1] = 90;
            }
        }
        assert_eq!(count_lit(&bgra, 640), (125, 4800));
    }

    struct Rig {
        clock: Arc<AodClock>,
        events: mpsc::Receiver<String>,
        now: Arc<Mutex<i128>>,
        free: Arc<AtomicBool>,
        lit: Arc<AtomicU32>,
    }

    impl Rig {
        fn new(mode: AodClockMode) -> Self {
            let (sent, events) = mpsc::channel();
            let sent = Arc::new(Mutex::new(sent));
            let now = Arc::new(Mutex::new(i128::from(NOW) * 1_000_000_000));
            let (free, lit) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicU32::new(500)));
            let say = move |sent: &Arc<Mutex<mpsc::Sender<String>>>, what: &str| {
                let _ = lock(sent).send(what.into());
            };
            let (a, b, c, d, e) = (sent.clone(), sent.clone(), sent.clone(), sent.clone(), sent);
            let (clock_now, can_show, points) = (now.clone(), free.clone(), lit.clone());
            let sinks = Sinks {
                lit: Box::new(move || {
                    say(&d, "look");
                    match points.load(Ordering::Relaxed) {
                        u32::MAX => None,
                        n => Some((n, 40_000)),
                    }
                }),
                take: Box::new(move |take| say(&a, if take { "take" } else { "give" })),
                clear: Box::new(move || say(&e, "clear")),
                show: Box::new(move |p| {
                    let ok = can_show.load(Ordering::Relaxed);
                    if ok {
                        say(&b, &format!("show {}x{}", p.width, p.height));
                    }
                    ok
                }),
                size: Box::new(|| Some((90, 195))),
                ios_off: Box::new(move || say(&c, "ios off")),
                battery: Box::new(|| Some(50)),
                now: Box::new(move || *lock(&clock_now)),
            };
            let clock = AodClock::begin(mode, Path::new("/nonexistent"), sinks, Self::PATIENCE).unwrap();
            Rig { clock, events, now, free, lit }
        }

        const PATIENCE: Patience = Patience { hold: Duration::from_millis(200), again: Duration::from_millis(300) };

        fn next(&self) -> String {
            self.events.recv_timeout(Duration::from_secs(10)).unwrap()
        }

        fn quiet(&self) {
            assert!(self.events.recv_timeout(Duration::from_millis(80)).is_err());
        }

        fn showing(&self) {
            assert_eq!([self.next(), self.next(), self.next()], ["take", "ios off", "show 90x195"]);
        }
    }

    #[test]
    fn the_clock_shows_from_ios_display_off_to_the_wake() {
        assert!(AodClockMode::NAMES.iter().all(|n| AodClockMode::parse(n).unwrap().as_str() == *n));
        assert!(AodClockMode::parse("on").is_none());
        let rig = Rig::new(AodClockMode::Auto);
        let both = |mode, held| (rig.clock.power_held(mode, held), rig.clock.power(mode));
        // iOS's own AOD is left alone, and so is a display that is simply off.
        for mode in [PowerMode::Aod, PowerMode::Off, PowerMode::On, PowerMode::Aod] {
            assert_eq!(both(mode, false), (false, false));
            rig.quiet();
        }
        // iOS turns its display off and on again on its way into its own AOD: no clock in between.
        for _ in 0..3 {
            rig.clock.power_held(PowerMode::Aod, true);
            rig.quiet();
            assert_eq!(both(PowerMode::Aod, false), (false, false));
            rig.quiet();
        }
        let began = Instant::now();
        rig.clock.power_held(PowerMode::Aod, true);
        rig.showing();
        assert!(began.elapsed() >= Rig::PATIENCE.hold);
        // One picture a minute. The panel link's AOD does not give it to the GPU host.
        assert_eq!(both(PowerMode::Aod, true), (true, true));
        rig.quiet();
        *lock(&rig.now) += 60_000_000_000;
        rig.clock.power(PowerMode::Aod);
        assert_eq!(rig.next(), "show 90x195");
        rig.quiet();
        // The wake: black, then the GPU host's, once, whichever link comes first.
        assert_eq!(both(PowerMode::On, false), (false, false));
        assert_eq!([rig.next(), rig.next()], ["clear", "give"]);
        rig.quiet();
        // A new AOD of iOS's is iOS's again. A GPU host that is slow to let go is waited for.
        assert_eq!(both(PowerMode::Aod, false), (false, false));
        rig.quiet();
        rig.free.store(false, Ordering::Relaxed);
        rig.clock.power_held(PowerMode::Aod, true);
        assert_eq!([rig.next(), rig.next()], ["take", "ios off"]);
        rig.quiet();
        rig.free.store(true, Ordering::Relaxed);
        assert_eq!(rig.next(), "show 90x195");
        // iOS goes on with its own AOD, without a wake.
        assert_eq!(both(PowerMode::Aod, false), (false, false));
        assert_eq!([rig.next(), rig.next()], ["clear", "give"]);
        // Off for good: nobody shows anything.
        rig.clock.power_held(PowerMode::Aod, true);
        rig.showing();
        assert_eq!(both(PowerMode::Off, false), (false, false));
        assert_eq!(rig.next(), "clear");
        rig.quiet();
        rig.clock.stop();
    }

    #[test]
    fn a_black_picture_of_ios_gives_way_to_the_clock() {
        let rig = Rig::new(AodClockMode::Auto);
        rig.lit.store(3, Ordering::Relaxed);
        let began = Instant::now();
        rig.clock.power(PowerMode::Aod);
        assert_eq!(rig.next(), "look");
        assert!(began.elapsed() >= Duration::from_millis(LOOKS[0]));
        rig.quiet();
        assert_eq!(rig.next(), "look", "once is not enough");
        rig.showing();
        assert!(!rig.clock.power(PowerMode::On));
        assert_eq!([rig.next(), rig.next()], ["clear", "give"]);
        // iOS's next picture was only late.
        rig.clock.power(PowerMode::Aod);
        assert_eq!(rig.next(), "look");
        rig.lit.store(500, Ordering::Relaxed);
        assert_eq!(rig.next(), "look");
        rig.quiet();
        rig.clock.power(PowerMode::On);
        // Nobody can say: iOS's picture stays.
        rig.lit.store(u32::MAX, Ordering::Relaxed);
        rig.clock.power(PowerMode::Aod);
        assert_eq!(rig.next(), "look");
        rig.quiet();
        rig.clock.stop();
    }

    #[test]
    fn always_needs_no_reason() {
        let rig = Rig::new(AodClockMode::Always);
        rig.clock.power(PowerMode::Aod);
        rig.showing();
        assert!(!rig.clock.power(PowerMode::Off));
        assert_eq!(rig.next(), "clear");
        rig.quiet();
        assert!(AodClock::start(AodClockMode::Off, Path::new("/"), {
            Sinks {
                lit: Box::new(|| None),
                take: Box::new(|_| ()),
                clear: Box::new(|| ()),
                show: Box::new(|_| false),
                size: Box::new(|| None),
                ios_off: Box::new(|| ()),
                battery: Box::new(|| None),
                now: Box::new(|| 0),
            }
        })
        .is_none());
    }

    /// Writes the clock as it looks on the base S25 to a file (`ONEIOS_AOD_CLOCK_PPM=PATH`).
    #[test]
    #[ignore = "a picture to look at"]
    fn picture_to_look_at() {
        let path = std::env::var("ONEIOS_AOD_CLOCK_PPM").unwrap();
        let mut out = Vec::new();
        for (i, (hour, minute, day, month, battery)) in
            [(8, 35, 31, 12, 84), (12, 46, 27, 9, 100), (20, 17, 5, 8, 63)].into_iter().enumerate()
        {
            let r = Reading { hour, minute, month, day, battery: Some(battery) };
            let p = picture(1080, 2340, &r, i as i64 * 20);
            out.push(p);
        }
        let mut ppm = b"P6\n3240 2340\n255\n".to_vec();
        for y in 0..2340 {
            for p in &out {
                for px in p.pixels[y * 1080 * 4..(y + 1) * 1080 * 4].as_chunks::<4>().0 {
                    ppm.extend_from_slice(&px[..3]);
                }
            }
        }
        std::fs::write(path, ppm).unwrap();
    }
}
