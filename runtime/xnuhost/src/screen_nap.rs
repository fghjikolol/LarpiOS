// SPDX-License-Identifier: MIT
//! Naps with the screen off (`screen-off-nap`): `xnuhost --screen-nap`, a helper on One UI's side. The switch's heat
//! watcher starts it when `session/power.state` says that nothing needs iOS (`ikernel_host/perf_mode.rs`), and it stops
//! every task of the session with the freezer of its cgroup for 25 of every 30 seconds. xnuhost cannot do this itself:
//! it is paused with iOS and would not see the power button.
//!
//! A nap ends at once with a key event of any input device (the side keys, a touch; read, never grabbed), with another
//! order in the state file, when the session is no longer running, and on SIGTERM. A helper that is killed leaves iOS
//! paused: the watcher and the return (`oneios_return.sh`) both let it run again. Android's kernel stays awake
//! throughout; nothing here writes `/sys/power` or takes a wake lock away.
//!
//! Host-tested; not booted.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const STAGE: &str = "/data/local/tmp/oneios";
/// xnuhost's cgroup (oneios_switch.sh, inner_cgroup_setup). Only ever this one.
const FREEZER: &str = "/sys/fs/cgroup/oneios_session/cgroup.freeze";
const EV_KEY: u16 = 1;
const KEY_POWER: usize = 116;
/// `struct input_event` of a 64-bit kernel: a timeval, then type, code and value.
const EVENT: usize = 24;

struct Times {
    /// The longest nap; it ends where a cycle does ([`Times::nap_from`]).
    nap: Duration,
    /// iOS runs for this long between two naps: timers, mail and messages that are due get their turn.
    awake: Duration,
    /// How often the order and the session's state are read again.
    look: Duration,
}

const TIMES: Times =
    Times { nap: Duration::from_secs(25), awake: Duration::from_secs(5), look: Duration::from_secs(1) };

impl Times {
    /// How long a nap from `now` (Unix time) lasts: to the end of the cycle that `now` is in, so that a new minute always
    /// begins with iOS and xnuhost running. The host's clock in Always-On Display changes on time that way.
    fn nap_from(&self, now: Duration) -> Duration {
        let cycle = (self.nap + self.awake).as_nanos();
        let left = cycle - now.as_nanos() % cycle;
        self.nap.min(Duration::from_nanos(left as u64))
    }
}

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

struct Nap<'a> {
    /// `session/power.state`: "<CPU %> <GPU %> <1: iOS may be paused> <words>".
    order: PathBuf,
    /// `control/state`: the switch's word for the session.
    session: PathBuf,
    freezer: PathBuf,
    inputs: Vec<File>,
    times: Times,
    stop: &'a AtomicBool,
    paused: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Slept {
    naps: u32,
    paused: Duration,
    /// Naps that a button or a finger ended.
    woken: u32,
}

/// Whether the bytes read from an input device hold a key event. A sensor's or a counter's values do not count.
fn has_key(events: &[u8]) -> bool {
    events.as_chunks::<EVENT>().0.iter().any(|e| u16::from_ne_bytes([e[16], e[17]]) == EV_KEY)
}

impl Nap<'_> {
    /// Whether iOS may be paused now. A file that cannot be read is a no.
    fn allowed(&self) -> bool {
        let read = |p: &Path| fs::read_to_string(p).unwrap_or_default();
        !self.stop.load(Ordering::Relaxed)
            && read(&self.session).trim() == "running"
            && read(&self.order).split_ascii_whitespace().nth(2) == Some("1")
    }

    fn write(&self, on: bool) -> io::Result<()> {
        // No O_CREAT: a phone without the freezer has no naps.
        OpenOptions::new().write(true).open(&self.freezer)?.write_all(if on { b"1\n" } else { b"0\n" })
    }

    fn pause(&mut self) -> Result<(), String> {
        self.paused = true; // before the write, so that Drop undoes one that half worked
        self.write(true).map_err(|e| format!("{}: {e}", self.freezer.display()))
    }

    fn run_again(&mut self) -> Result<(), String> {
        let mut last = Ok(());
        for _ in 0..5 {
            last = self.write(false);
            if last.is_ok() {
                self.paused = false;
                break;
            }
            std::thread::park_timeout(Duration::from_millis(20));
        }
        last.map_err(|e| format!("iOS could not be let run again: {}: {e}", self.freezer.display()))
    }

    /// Waits until a key event, a signal or the end of `time`. True for a key event.
    fn key_within(&mut self, time: Duration) -> bool {
        let mut fds: Vec<libc::pollfd> =
            self.inputs.iter().map(|f| libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 }).collect();
        let ms = time.as_millis().clamp(1, 60_000) as libc::c_int;
        // SAFETY: `fds` is a valid array of its length for the whole call.
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) } <= 0 {
            return false;
        }
        let mut key = false;
        let mut at = 0;
        self.inputs.retain_mut(|f| {
            let ready = fds[at].revents != 0;
            at += 1;
            if !ready {
                return true;
            }
            let mut buf = [0u8; EVENT * 64];
            loop {
                match f.read(&mut buf) {
                    Ok(0) => return false,
                    Ok(n) => key |= has_key(&buf[..n]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => return true,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    // A device that went away.
                    Err(_) => return false,
                }
            }
        });
        key
    }

    /// Naps until the order ends. iOS runs when this returns, and an error says that naps do not work here.
    fn run(&mut self) -> Result<Slept, String> {
        let mut slept = Slept::default();
        loop {
            // Awake first: whatever was pressed before the devices were opened reaches iOS, and its screen ends the order.
            // A key starts this time again for the same reason.
            let mut since = Instant::now();
            loop {
                if !self.allowed() {
                    return Ok(slept);
                }
                let left = self.times.awake.saturating_sub(since.elapsed());
                if left.is_zero() {
                    break;
                }
                if self.key_within(left.min(self.times.look)) {
                    since = Instant::now();
                }
            }
            if self.inputs.is_empty() {
                return Err("no input device is left to end a nap with".into());
            }
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
            let nap = self.times.nap_from(now);
            self.pause()?;
            let from = Instant::now();
            // The order is read again after the freeze: xnuhost may have written another one just before it stopped.
            while self.allowed() {
                let left = nap.saturating_sub(from.elapsed());
                if left.is_zero() {
                    break;
                }
                if self.key_within(left.min(self.times.look)) {
                    slept.woken += 1;
                    break;
                }
            }
            self.run_again()?;
            slept.naps += 1;
            slept.paused += from.elapsed();
        }
    }
}

impl Drop for Nap<'_> {
    fn drop(&mut self) {
        if self.paused {
            let _ = self.run_again();
        }
    }
}

/// The phone's input devices that have keys, and whether one of them is the power button.
fn open_inputs(dir: &Path) -> (Vec<File>, bool) {
    let mut power = false;
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let Some(n) = name.to_str().and_then(|n| n.strip_prefix("event")) else { continue };
        if n.is_empty() || !n.bytes().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let Ok(file) =
            OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW).open(entry.path())
        else {
            continue;
        };
        let mut keys = [0u8; 16];
        // EVIOCGBIT(EV_KEY) of 16 bytes: the first 128 keys, KEY_POWER among them. SAFETY: at most 16 bytes are written.
        if unsafe { libc::ioctl(file.as_raw_fd(), 0x8010_4521u32 as _, keys.as_mut_ptr()) } < 0 {
            continue;
        }
        power |= keys[KEY_POWER / 8] & (1 << (KEY_POWER % 8)) != 0;
        files.push(file);
    }
    (files, power)
}

pub(crate) fn main(args: &[String]) -> i32 {
    if !args.is_empty() {
        eprintln!("naps: --screen-nap takes nothing more");
        return 2;
    }
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: the handler only stores to an atomic.
        unsafe { libc::signal(signal, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    }
    let (inputs, power) = open_inputs(Path::new("/dev/input"));
    if !power {
        eprintln!("naps: no power button to wake iOS with: none");
        return 1;
    }
    let mut nap = Nap {
        order: Path::new(STAGE).join("session").join("power.state"),
        session: Path::new(STAGE).join("control/state"),
        freezer: FREEZER.into(),
        inputs,
        times: TIMES,
        stop: &STOP,
        paused: false,
    };
    let start = Instant::now();
    match nap.run() {
        Ok(s) => {
            println!(
                "naps: iOS was paused {} times, {} of the last {} s; {} ended by a button or a touch",
                s.naps,
                s.paused.as_secs(),
                start.elapsed().as_secs(),
                s.woken
            );
            0
        }
        Err(e) => {
            eprintln!("naps: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::FromRawFd;
    use std::sync::atomic::AtomicU32;

    /// A session's files, and a pipe as the phone's one input device.
    struct Rig {
        dir: PathBuf,
        keys: Option<File>,
    }

    impl Rig {
        fn new(order: &str) -> (Rig, File) {
            static N: AtomicU32 = AtomicU32::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("oneios-nap-{}-{n}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("freeze"), "0\n").unwrap();
            fs::write(dir.join("state"), "running\n").unwrap();
            let mut fds = [0; 2];
            // SAFETY: two new descriptors, owned by the two files.
            let (input, keys) = unsafe {
                assert_eq!(libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK), 0);
                (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1]))
            };
            let rig = Rig { dir, keys: Some(keys) };
            rig.order(order);
            (rig, input)
        }

        /// As xnuhost does: a whole file each time.
        fn order(&self, line: &str) {
            fs::write(self.dir.join("order.tmp"), format!("{line}\n")).unwrap();
            fs::rename(self.dir.join("order.tmp"), self.dir.join("order")).unwrap();
        }

        fn nap<'a>(&self, input: File, nap_ms: u64, awake_ms: u64, stop: &'a AtomicBool) -> Nap<'a> {
            let ms = Duration::from_millis;
            Nap {
                order: self.dir.join("order"),
                session: self.dir.join("state"),
                freezer: self.dir.join("freeze"),
                inputs: vec![input],
                times: Times { nap: ms(nap_ms), awake: ms(awake_ms), look: ms(5) },
                stop,
                paused: false,
            }
        }

        fn event(&mut self, kind: u16, code: u16) {
            let mut e = [0u8; EVENT];
            e[16..18].copy_from_slice(&kind.to_ne_bytes());
            e[18..20].copy_from_slice(&code.to_ne_bytes());
            e[20] = 1;
            self.keys.as_mut().unwrap().write_all(&e).unwrap();
        }

        fn frozen(&self) -> bool {
            fs::read_to_string(self.dir.join("freeze")).unwrap().starts_with('1')
        }

        fn until(&self, frozen: bool) {
            let end = Instant::now() + Duration::from_secs(10);
            while self.frozen() != frozen {
                assert!(Instant::now() < end, "never {}", if frozen { "paused" } else { "running" });
                std::thread::park_timeout(Duration::from_millis(1));
            }
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    const YES: &str = "50 100 1 balanced/off";
    const NO: &str = "65 100 0 balanced/on";

    #[test]
    fn ios_is_never_paused_without_an_order() {
        for order in [NO, "", "50 100", "50 100 11 x", "1"] {
            let stop = AtomicBool::new(false);
            let (rig, input) = Rig::new(order);
            assert_eq!(rig.nap(input, 20, 5, &stop).run(), Ok(Slept::default()), "{order:?}");
            assert!(!rig.frozen());
        }
        // A session that is on its way out has none either.
        for state in ["starting", "returning", "returned", ""] {
            let stop = AtomicBool::new(false);
            let (rig, input) = Rig::new(YES);
            fs::write(rig.dir.join("state"), state).unwrap();
            assert_eq!(rig.nap(input, 20, 5, &stop).run(), Ok(Slept::default()), "{state:?}");
        }
    }

    #[test]
    fn naps_come_and_go_until_the_screen_lights_up() {
        let stop = AtomicBool::new(false);
        let (rig, input) = Rig::new(YES);
        let mut nap = rig.nap(input, 60, 60, &stop);
        std::thread::scope(|s| {
            let helper = s.spawn(move || nap.run());
            for _ in 0..3 {
                rig.until(true);
                rig.until(false);
            }
            rig.order(NO);
            let slept = helper.join().unwrap().unwrap();
            assert!(slept.naps >= 3 && slept.woken == 0, "{slept:?}");
            assert!(slept.paused >= Duration::from_millis(60 * 2), "{slept:?}");
        });
        assert!(!rig.frozen());
    }

    #[test]
    fn a_new_minute_never_begins_in_a_nap() {
        let s = Duration::from_secs;
        for (now, nap) in [(5, 25), (10, 20), (29, 1), (30, 25), (35, 25), (59, 1), (1_798_680_905, 25)] {
            assert_eq!(TIMES.nap_from(s(now)), s(nap), "{now}");
        }
        assert_eq!(TIMES.nap_from(Duration::from_millis(59_999)), Duration::from_millis(1));
    }

    #[test]
    fn a_button_ends_a_nap_at_once_and_another_input_does_not() {
        let stop = AtomicBool::new(false);
        let (mut rig, input) = Rig::new(YES);
        let mut nap = rig.nap(input, 60_000, 200, &stop);
        std::thread::scope(|s| {
            let helper = s.spawn(move || nap.run());
            rig.until(true);
            rig.event(3, 0); // EV_ABS: a grip sensor
            std::thread::park_timeout(Duration::from_millis(60));
            assert!(rig.frozen());
            let pressed = Instant::now();
            rig.event(EV_KEY, KEY_POWER as u16);
            rig.until(false);
            assert!(pressed.elapsed() < Duration::from_secs(5));
            // iOS stays awake while the button is used, long past the time between two naps.
            for _ in 0..10 {
                std::thread::park_timeout(Duration::from_millis(40));
                rig.event(EV_KEY, KEY_POWER as u16);
                assert!(!rig.frozen());
            }
            rig.order(NO);
            assert_eq!(helper.join().unwrap().unwrap().woken, 1);
        });
    }

    #[test]
    fn the_return_and_a_signal_end_a_nap() {
        for by_signal in [false, true] {
            let stop = AtomicBool::new(false);
            let (rig, input) = Rig::new(YES);
            let mut nap = rig.nap(input, 60_000, 5, &stop);
            std::thread::scope(|s| {
                let helper = s.spawn(move || nap.run());
                rig.until(true);
                if by_signal {
                    stop.store(true, Ordering::Relaxed);
                } else {
                    fs::write(rig.dir.join("state"), "returning\n").unwrap();
                }
                assert_eq!(helper.join().unwrap().unwrap().naps, 1);
            });
            assert!(!rig.frozen());
        }
    }

    #[test]
    fn no_nap_without_a_freezer_or_a_way_to_wake() {
        let stop = AtomicBool::new(false);
        let (rig, input) = Rig::new(YES);
        fs::remove_file(rig.dir.join("freeze")).unwrap();
        assert!(rig.nap(input, 20, 5, &stop).run().unwrap_err().contains("freeze"));
        assert!(!rig.dir.join("freeze").exists(), "the file is never made");

        // The only input device goes away.
        let (mut rig, input) = Rig::new(YES);
        rig.keys = None;
        assert!(rig.nap(input, 20, 5, &stop).run().unwrap_err().contains("input device"));
        assert!(!rig.frozen());
        assert_eq!(main(&["/some/path".into()]), 2);
        let (none, power) = open_inputs(&rig.dir);
        assert!(none.is_empty() && !power);
    }

    #[test]
    fn a_helper_that_ends_early_leaves_ios_running() {
        let stop = AtomicBool::new(false);
        let (rig, input) = Rig::new(YES);
        let mut nap = rig.nap(input, 20, 5, &stop);
        nap.pause().unwrap();
        assert!(rig.frozen());
        drop(nap);
        assert!(!rig.frozen());
    }
}
