// SPDX-License-Identifier: MIT
//! The microphone's first start, before iOS needs it (`ONEIOS_AUDIO_MIC_REHEARSE=1`, the base S25's row).
//!
//! With One UI stopped a Samsung phone takes 5.0 to 5.2 s to start an AudioRecord, each time (#467, #483, #484). Siri has
//! given up by then, and a short memo is silent. Five seconds are what libbinder's `getService` waits for a service that
//! is not there: a look a second, five times. AOSP's own way to a root program's microphone asks for none, so it is
//! something of Samsung's in Android's audio service, and its name is not known here. Android's log names it, though.
//!
//! So the microphone is started once while iOS boots, and what comes in is dropped. If that took long, the log says
//! which services Android's audio waited for, and a stand-in takes the place of each. It knows no question: to the caller
//! that is as if the service were missing, only at once. If the microphone then hears less than it did without the
//! stand-in, the stand-in says yes, then no, and then it goes. So it never allows what Android did not allow on its own.
//! The stand-ins end with this helper, and One UI's return starts its audio service anew.
//!
//! Where nothing helps, the started microphone is kept running, for ten minutes after its last use.

use super::aaudio_helper::{AAudio, AStream, AAUDIO_OK};
use std::time::SystemTime;
use xh_core::time;

const SLOW_MS: u64 = 1000;
/// How long a started microphone may take to give a sound that is not digital silence.
const LISTEN_MS: f64 = 400.0;
/// What an unknown service's stand-in says, in the order to try.
const ROUNDS: [Answer; 3] = [Answer::Unknown, Answer::Number(1), Answer::Number(0)];
/// The starts of one rehearsal at most.
const STARTS: u32 = 8;

/// What a stand-in says to every question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// STATUS_UNKNOWN_TRANSACTION.
    Unknown,
    /// No exception, and this number.
    Number(i32),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Rehearsed {
    /// Stopped, and its next start is quick.
    Ready,
    /// Still running: iOS waits for it by now, or the next start would take as long (`slow`).
    Running { slow: bool },
    /// It did not start, or not stop: a new one is needed.
    Broken,
}

/// AOSP's own three are known: 0 is granted, allowed and not blocked.
fn answer(service: &str, round: usize) -> Answer {
    match service {
        "permission_checker" | "appops" | "sensor_privacy" if round == 0 => Answer::Number(0),
        _ => ROUNDS[round],
    }
}

/// The services that Android's audio waited for, by `logcat -v threadtime`, each once. `audio`: whether a process of
/// this number has to do with sound.
pub fn services_waited_for(log: &str, audio: impl Fn(u32) -> bool) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for line in log.lines() {
        let Some(name) = waited_for(line) else { continue };
        let pid = line.split_ascii_whitespace().nth(2).and_then(|pid| pid.parse().ok());
        if pid.is_some_and(&audio) && !names.iter().any(|n| n == name) {
            names.push(name.to_owned());
        }
    }
    names
}

/// libbinder's ways to say it (`getService`, `waitForService`), and the three that libbinder's own clients have.
fn waited_for(line: &str) -> Option<&str> {
    let between = |before: &str, after: &str| {
        let rest = &line[line.find(before)? + before.len()..];
        Some(&rest[..rest.find(after)?])
    };
    let name = between("Waiting for service '", "'")
        .or_else(|| between(" Service ", " didn't start. Returning NULL"))
        .or_else(|| between("Waited one second for ", " (is service started"))
        .or_else(|| line.contains("Waiting for permission checker service").then_some("permission_checker"))
        .or_else(|| line.contains("Waiting for app ops service").then_some("appops"))
        .or_else(|| line.contains("Waiting for sensor privacy service").then_some("sensor_privacy"))?;
    let plain = |c: char| c.is_ascii_alphanumeric() || "._-/".contains(c);
    (!name.is_empty() && name.len() <= 127 && name.chars().all(plain)).then_some(name)
}

/// The loudest sample of the started stream's first moments; None when no frame came.
fn listen(stream: &dyn AStream) -> Option<i32> {
    let mut pcm = [0i16; 480];
    let mut peak = None;
    let t0 = time::monotonic_s();
    while peak <= Some(0) && (time::monotonic_s() - t0) * 1000.0 < LISTEN_MS {
        let got = stream.read(&mut pcm, 480, 100_000_000);
        if got < 0 {
            break;
        }
        peak = peak.max(pcm[..(got as usize).min(480)].iter().map(|&s| i32::from(s).abs()).max());
    }
    peak
}

/// Starts `stream` until that is quick and it hears, with stand-ins for what Android's audio waits for. `wanted`: iOS
/// waits for the microphone by now.
pub fn rehearse(aaudio: &dyn AAudio, stream: &dyn AStream, wanted: &dyn Fn() -> bool) -> Rehearsed {
    let say = |what: String| eprintln!("oneios-audio: microphone: rehearsal: {what}");
    let (mut standing, mut tried, mut round) = (Vec::<String>::new(), Vec::<String>::new(), 0);
    let mut natural = None; // what it hears with no stand-in
    let away = |standing: &mut Vec<String>| {
        for name in standing.drain(..) {
            let _ = aaudio.stand_in(&name, None);
            say(format!("the stand-in for '{name}' did not help: gone"));
        }
    };
    for _ in 0..STARTS {
        let since = SystemTime::now();
        let t0 = time::monotonic_s();
        let rc = stream.request_start();
        let ms = ((time::monotonic_s() - t0) * 1000.0) as u64;
        let heard = if rc == AAUDIO_OK { listen(stream) } else { None };
        say(match heard {
            _ if rc != AAUDIO_OK => format!("start: {}", aaudio.result_text(rc)),
            None => format!("started in {ms} ms, no sound came"),
            Some(0) => format!("started in {ms} ms, digital silence"),
            Some(p) => format!("started in {ms} ms, it hears (peak {p}/32768)"),
        });
        if standing.is_empty() {
            natural = heard;
            if rc != AAUDIO_OK {
                return Rehearsed::Broken;
            }
        }
        let (slow, worse) = (ms >= SLOW_MS, heard < Some(1) && natural >= Some(1) || rc != AAUDIO_OK);
        if wanted() {
            if worse {
                away(&mut standing);
            }
            return if rc == AAUDIO_OK { Rehearsed::Running { slow } } else { Rehearsed::Broken };
        }
        let mut new = if slow { aaudio.services_waited_for(since) } else { Vec::new() };
        new.retain(|name| !tried.contains(name));
        if !worse && new.is_empty() {
            return match slow {
                true => Rehearsed::Running { slow },
                false if stopped(stream) => Rehearsed::Ready,
                false => Rehearsed::Broken,
            };
        }
        if rc == AAUDIO_OK && !stopped(stream) {
            away(&mut standing);
            return Rehearsed::Broken;
        }
        round += usize::from(worse);
        if round == ROUNDS.len() {
            away(&mut standing);
            round = 0;
        }
        for name in &new {
            say(format!("Android's audio waited for '{name}', which went with One UI"));
        }
        tried.extend(new.iter().cloned());
        standing.append(&mut new);
        standing.retain(|name| {
            let answer = answer(name, round);
            let put = aaudio.stand_in(name, Some(answer));
            say(match &put {
                Ok(()) => format!("a stand-in for '{name}' answers now ({answer:?})"),
                Err(e) => format!("no stand-in for '{name}': {e}"),
            });
            put.is_ok()
        });
    }
    away(&mut standing);
    Rehearsed::Broken
}

fn stopped(stream: &dyn AStream) -> bool {
    stream.request_stop() == AAUDIO_OK && stream.input_stopped()
}

#[cfg(test)]
mod tests {
    use super::super::aaudio_helper::{StreamRequest, VolumeCalls};
    use super::*;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    const LOG: &str = "\
--------- beginning of main
01-02 00:10:01.100  1201  1240 I ServiceManagerCppClient: Waiting for service 'sec.policy_x' on '/dev/binder'...
01-02 00:10:02.200   911   911 I ServiceManagerCppClient: Waiting for service 'activity' on '/dev/binder'...
01-02 00:10:06.100  1201  1240 W ServiceManagerCppClient: Service sec.policy_x didn't start. Returning NULL
01-02 00:10:06.300   870   870 W ServiceManagerCppClient: Waited one second for vendor.a.IB/default (is service started? 0)
01-02 00:10:07.300   870   870 I PermissionChecker: Waiting for permission checker service
01-02 00:10:07.400   870   870 I ServiceManagerCppClient: Waiting for service 'no; rm' on '/dev/binder'...
";

    #[test]
    fn the_log_names_what_the_sound_programs_waited_for() {
        let sound = |pid| matches!(pid, 1201 | 870);
        assert_eq!(services_waited_for(LOG, sound), ["sec.policy_x", "vendor.a.IB/default", "permission_checker"]);
        assert!(services_waited_for(LOG, |_| false).is_empty() && services_waited_for("", sound).is_empty());
    }

    /// An Android whose microphone waits for `missing`, and with a stand-in hears only if that one says `needs`.
    #[derive(Default)]
    struct Phone {
        missing: Option<&'static str>,
        unnamed: bool,
        muted: bool,
        needs: Option<Answer>,
        stuck: bool,
        stand_in: Mutex<Option<Answer>>,
        log: Mutex<Vec<String>>,
    }

    impl Phone {
        fn note(&self, what: String) -> i32 {
            self.log.lock().unwrap().push(what);
            AAUDIO_OK
        }
        fn rehearsed(self, wanted: bool) -> (Rehearsed, String) {
            let phone = Arc::new(self);
            let result = rehearse(&*phone, &*phone, &|| wanted);
            let log = phone.log.lock().unwrap().join(", ");
            (result, log)
        }
    }

    impl AAudio for Phone {
        fn open(&self, _: &StreamRequest) -> Result<Arc<dyn AStream>, i32> {
            unreachable!()
        }
        fn result_text(&self, rc: i32) -> String {
            rc.to_string()
        }
        fn set_mmap_policy(&self, _: i32) -> Option<i32> {
            None
        }
        fn volume_calls(&self) -> VolumeCalls {
            unreachable!()
        }
        fn volume_index(&self) -> (i32, i32) {
            (0, 0)
        }
        fn volume_max(&self) -> (i32, i32) {
            (0, 0)
        }
        fn set_volume_index(&self, _: i32) -> i32 {
            0
        }
        fn init_volume(&self) -> (i32, i32) {
            (0, 0)
        }
        fn services_waited_for(&self, _: SystemTime) -> Vec<String> {
            self.missing.filter(|_| !self.unnamed).map(str::to_owned).into_iter().collect()
        }
        fn stand_in(&self, service: &str, answer: Option<Answer>) -> Result<(), String> {
            self.note(match answer {
                None => format!("{service} gone"),
                Some(Answer::Unknown) => format!("{service} ?"),
                Some(Answer::Number(n)) => format!("{service} {n}"),
            });
            *self.stand_in.lock().unwrap() = answer;
            Ok(())
        }
    }

    impl AStream for Phone {
        fn request_start(&self) -> i32 {
            if self.missing.is_some() && self.stand_in.lock().unwrap().is_none() {
                std::thread::sleep(Duration::from_millis(SLOW_MS + 50));
            }
            self.note("start".into())
        }
        fn request_stop(&self) -> i32 {
            self.note("stop".into())
        }
        fn input_stopped(&self) -> bool {
            !self.stuck
        }
        fn close(&self) {}
        fn write(&self, _: &[i16], _: i32, _: i64) -> i32 {
            0
        }
        fn read(&self, pcm: &mut [i16], frames: i32, _: i64) -> i32 {
            let stand_in = *self.stand_in.lock().unwrap();
            let deaf = stand_in.is_some() && self.needs.is_some() && stand_in != self.needs;
            pcm.fill(if self.muted || deaf { 0 } else { -7 });
            std::thread::sleep(Duration::from_millis(5));
            frames
        }
        fn set_buffer_size(&self, frames: i32) -> i32 {
            frames
        }
        fn timestamp(&self) -> Option<(i64, i64)> {
            None
        }
        fn frames_per_burst(&self) -> i32 {
            0
        }
        fn buffer_size(&self) -> i32 {
            0
        }
        fn buffer_capacity(&self) -> i32 {
            0
        }
        fn sample_rate(&self) -> i32 {
            0
        }
        fn channel_count(&self) -> i32 {
            1
        }
        fn device_id(&self) -> i32 {
            0
        }
        fn session_id(&self) -> i32 {
            0
        }
        fn xrun_count(&self) -> i32 {
            0
        }
        fn sharing_mode(&self) -> i32 {
            0
        }
        fn performance_mode(&self) -> i32 {
            0
        }
        fn frames_written(&self) -> i64 {
            0
        }
        fn frames_read(&self) -> i64 {
            0
        }
        fn mmap_used(&self) -> i32 {
            0
        }
    }

    #[test]
    fn a_quick_microphone_is_started_once_and_left_alone() {
        for muted in [false, true] {
            let (result, log) = Phone { muted, ..Phone::default() }.rehearsed(false);
            assert_eq!((result, &*log), (Rehearsed::Ready, "start, stop"));
        }
        let (result, log) = Phone { stuck: true, ..Phone::default() }.rehearsed(false);
        assert_eq!((result, &*log), (Rehearsed::Broken, "start, stop"));
    }

    #[test]
    fn a_stand_in_ends_the_wait() {
        let (result, log) = Phone { missing: Some("sec.x"), ..Phone::default() }.rehearsed(false);
        assert_eq!((result, &*log), (Rehearsed::Ready, "start, stop, sec.x ?, start, stop"));
        let (result, log) = Phone { missing: Some("appops"), ..Phone::default() }.rehearsed(false);
        assert_eq!((result, &*log), (Rehearsed::Ready, "start, stop, appops 0, start, stop"));
        // Somebody muted the microphone: that is not the stand-in's doing.
        let (result, log) = Phone { missing: Some("sec.x"), muted: true, ..Phone::default() }.rehearsed(false);
        assert_eq!((result, &*log), (Rehearsed::Ready, "start, stop, sec.x ?, start, stop"));
    }

    #[test]
    fn a_stand_in_that_silences_the_microphone_says_something_else_or_goes() {
        let needs = |n| Phone { missing: Some("sec.x"), needs: Some(Answer::Number(n)), ..Phone::default() };
        let (result, log) = needs(1).rehearsed(false);
        assert_eq!((result, &*log), (Rehearsed::Ready, "start, stop, sec.x ?, start, stop, sec.x 1, start, stop"));
        let (result, log) = needs(7).rehearsed(false);
        assert_eq!(result, Rehearsed::Running { slow: true });
        assert!(log.ends_with("sec.x 0, start, stop, sec.x gone, start"), "{log}");
    }

    #[test]
    fn a_wait_without_a_name_keeps_the_microphone_running_and_so_does_ios() {
        let (result, log) = Phone { missing: Some("x"), unnamed: true, ..Phone::default() }.rehearsed(false);
        assert_eq!((result, &*log), (Rehearsed::Running { slow: true }, "start"));
        let (result, log) = Phone { missing: Some("x"), ..Phone::default() }.rehearsed(true);
        assert_eq!((result, &*log), (Rehearsed::Running { slow: true }, "start"));
        let (result, log) = Phone::default().rehearsed(true);
        assert_eq!((result, &*log), (Rehearsed::Running { slow: false }, "start"));
    }
}
