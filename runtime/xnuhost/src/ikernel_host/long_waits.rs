// SPDX-License-Identifier: MIT
//! The last long waits of iOS's programs, for the OneiOS app in iOS ("Long Waits", `telemetry.json` `long_waits`).
//!
//! ikernel writes them (`runtime/ikernel/src/waits.rs`): a thread that has waited too long for one answer names the
//! program it asked, and says when it went on:
//!
//! ```text
//! ikernel: long wait: Camera (pid 220, main thread 5120) has waited 3 s for an answer of sharingd (pid 88), which has read message 0x10000000
//! ikernel: long wait: Camera (pid 220, main thread 5120) has waited 3 s for a lock or a queue of its own
//! ikernel: long wait: Camera (pid 220, thread 5120) went on after 12.4 s
//! ```

use std::collections::VecDeque;
use std::sync::Mutex;

use serde::Serialize;

const KEPT: usize = 12;
const HEAD: &str = "ikernel: long wait: ";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LongWait {
    pub program: String,
    /// Who was asked. None: the program waited for something of its own.
    #[serde(rename = "for", skip_serializing_if = "Option::is_none")]
    pub asked: Option<String>,
    /// How long it took, or how long it had taken when it was told and `over` is false.
    pub seconds: u32,
    pub over: bool,
    /// The main thread: what the program shows stood still.
    pub main: bool,
    #[serde(skip)]
    thread: u32,
}

static KNOWN: Mutex<VecDeque<LongWait>> = Mutex::new(VecDeque::new());

#[derive(Debug, PartialEq, Eq)]
enum Said {
    Began(LongWait),
    Over { thread: u32, seconds: u32 },
}

fn parse(line: &str) -> Option<Said> {
    let (who, rest) = line.strip_prefix(HEAD)?.split_once(" (pid ")?;
    let (ids, rest) = rest.split_once(") ")?;
    let (_, thread) = ids.split_once(", ")?;
    let main = thread.starts_with("main ");
    let thread: u32 = thread.rsplit(' ').next()?.parse().ok()?;
    if let Some(time) = rest.strip_prefix("went on after ") {
        let seconds: f64 = time.split(' ').next()?.parse().ok()?;
        return Some(Said::Over { thread, seconds: seconds.round() as u32 });
    }
    let (seconds, what) = rest.strip_prefix("has waited ")?.split_once(" s for ")?;
    let asked = what.strip_prefix("an answer of ").and_then(|who| who.rsplit_once(" (pid ")).map(|(who, _)| who.into());
    let seconds = seconds.parse().ok()?;
    Some(Said::Began(LongWait { program: who.into(), asked, seconds, over: false, main, thread }))
}

fn add(known: &mut VecDeque<LongWait>, said: Said) {
    match said {
        Said::Began(wait) => {
            if known.len() == KEPT {
                known.pop_back();
            }
            known.push_front(wait);
        }
        Said::Over { thread, seconds } => {
            if let Some(wait) = known.iter_mut().find(|w| w.thread == thread && !w.over) {
                (wait.seconds, wait.over) = (seconds, true);
            }
        }
    }
}

/// A line of a child's output.
pub fn hear(line: &str) {
    if let Some(said) = parse(line) {
        add(&mut KNOWN.lock().unwrap_or_else(|e| e.into_inner()), said);
    }
}

/// The newest first.
pub fn known() -> Vec<LongWait> {
    KNOWN.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(program: &str, asked: Option<&str>, seconds: u32, over: bool, main: bool, thread: u32) -> LongWait {
        LongWait { program: program.into(), asked: asked.map(str::to_owned), seconds, over, main, thread }
    }

    #[test]
    fn the_lines_of_ikernel_are_understood() {
        let camera = "ikernel: long wait: Camera (pid 220, main thread 5120) ";
        assert_eq!(
            parse(&format!("{camera}has waited 3 s for an answer of sharingd (pid 88), which has read message 0x190")),
            Some(Said::Began(wait("Camera", Some("sharingd"), 3, false, true, 5120)))
        );
        assert_eq!(
            parse(&format!("{camera}has waited 3 s for a lock or a queue of its own")),
            Some(Said::Began(wait("Camera", None, 3, false, true, 5120)))
        );
        assert_eq!(
            parse("ikernel: long wait: a (b) c (pid 9, thread 77) went on after 12.4 s"),
            Some(Said::Over { thread: 77, seconds: 12 })
        );
        for other in [
            "ikernel: long wait: Camera",
            "ikernel: pid 220 (/Applications/Camera.app/Camera) hangs, iOS's watchdog ends it: scene-update",
            "Camera: ikernel: long wait: Camera (pid 1, thread 2) went on after 1.0 s",
        ] {
            assert_eq!(parse(other), None, "{other}");
        }
    }

    #[test]
    fn the_end_finds_its_beginning_and_the_oldest_goes() {
        let mut known = VecDeque::new();
        for thread in 0..KEPT as u32 + 2 {
            add(&mut known, Said::Began(wait("sharingd", Some("wifip2pd"), 8, false, false, thread)));
        }
        assert_eq!((known.len(), known[0].thread, known[KEPT - 1].thread), (KEPT, KEPT as u32 + 1, 2));
        add(&mut known, Said::Over { thread: 5, seconds: 31 });
        add(&mut known, Said::Over { thread: 0, seconds: 31 });
        assert_eq!(known.iter().filter(|w| w.over).map(|w| (w.thread, w.seconds)).collect::<Vec<_>>(), [(5, 31)]);
    }
}
