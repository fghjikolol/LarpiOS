// SPDX-License-Identifier: MIT
//! How far AirDrop gets, step by step, for the OneiOS app in iOS ("AirDrop Radio", `telemetry.json` `airdrop.check`).
//!
//! A device that wants to share calls over Bluetooth first (Apple's manufacturer data, type 5). iOS hears that, turns on
//! the radio of AWDL, and both ask and answer for `_airdrop._tcp` there with multicast DNS. Then the sender connects to
//! ask who it has found. When nobody can be seen, one of these steps did not happen, and nothing said which. So each is
//! counted where the host passes it on: Bluetooth's packets and the frames of awdl0. Nothing of their content is kept.
//! The log has a line for the first of each: `ikernel: airdrop: the first call of another device over Bluetooth`.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use xh_core::logi;

const H4_COMMAND: u8 = 1;
const H4_EVENT: u8 = 4;
/// Apple's company number, AirDrop's type and the length of its message.
const CALL: [u8; 4] = [0x4c, 0x00, 0x05, 0x12];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub(super) struct Steps {
    /// iOS has the Bluetooth chip listen for calls.
    pub listening: bool,
    /// Calls of other devices, and how often this phone set up its own.
    pub calls_heard: u32,
    pub calls_sent: u32,
    /// Others' questions for AirDrop's service and this phone's answers.
    pub asked: u32,
    pub offered: u32,
    /// This phone's questions and the others' answers.
    pub looked: u32,
    pub found: u32,
    /// Connections that others began with this phone, and this phone with others.
    pub visits: u32,
    pub visited: u32,
}

static LISTENING: AtomicBool = AtomicBool::new(false);
static CALLS_HEARD: AtomicU32 = AtomicU32::new(0);
static CALLS_SENT: AtomicU32 = AtomicU32::new(0);
static ASKED: AtomicU32 = AtomicU32::new(0);
static OFFERED: AtomicU32 = AtomicU32::new(0);
static LOOKED: AtomicU32 = AtomicU32::new(0);
static FOUND: AtomicU32 = AtomicU32::new(0);
static VISITS: AtomicU32 = AtomicU32::new(0);
static VISITED: AtomicU32 = AtomicU32::new(0);

fn add(count: &AtomicU32, by: u32, what: &str) {
    if by != 0 && count.fetch_add(by, Ordering::Relaxed) == 0 {
        logi!("ikernel: airdrop: the first {what}");
    }
}

pub(super) fn steps() -> Steps {
    let n = |count: &AtomicU32| count.load(Ordering::Relaxed);
    Steps {
        listening: LISTENING.load(Ordering::Relaxed),
        calls_heard: n(&CALLS_HEARD),
        calls_sent: n(&CALLS_SENT),
        asked: n(&ASKED),
        offered: n(&OFFERED),
        looked: n(&LOOKED),
        found: n(&FOUND),
        visits: n(&VISITS),
        visited: n(&VISITED),
    }
}

/// Whether advertising data (fields of a length, a type and the rest) holds an AirDrop call.
fn is_call(mut data: &[u8]) -> bool {
    while let [len, rest @ ..] = data {
        let Some((field, next)) = rest.split_at_checked(*len as usize) else { return false };
        // Manufacturer data: the company, then Apple's own list of a type, a length and a message.
        if let [0xff, 0x4c, 0x00, messages @ ..] = field {
            let mut messages = messages;
            while let [kind, len, rest @ ..] = messages {
                if [*kind, *len] == CALL[2..] && rest.len() >= *len as usize {
                    return true;
                }
                messages = rest.get(*len as usize..).unwrap_or_default();
            }
        }
        data = next;
    }
    false
}

/// The AirDrop calls in an LE advertising report or extended advertising report.
fn calls_in(event: &[u8]) -> u32 {
    let [0x3e, _, subevent @ (0x02 | 0x0d), reports, rest @ ..] = event else { return 0 };
    let mut rest = rest;
    // The data's length is the last byte of each report's head; the older report has the signal strength behind the data.
    let (head, tail) = if *subevent == 0x02 { (9, 1) } else { (24, 0) };
    let mut calls = 0;
    for _ in 0..*reports {
        let Some((data, next)) =
            rest.split_at_checked(head).and_then(|(head, next)| next.split_at_checked(head[head.len() - 1] as usize))
        else {
            break;
        };
        calls += u32::from(is_call(data));
        rest = next.get(tail..).unwrap_or_default();
    }
    calls
}

/// A packet of the Bluetooth chip for iOS.
pub(super) fn heard(kind: u8, packet: &[u8]) {
    if kind == H4_EVENT {
        add(&CALLS_HEARD, calls_in(packet), "call of another device over Bluetooth");
    }
}

/// A packet of iOS for the Bluetooth chip.
pub(super) fn told(kind: u8, packet: &[u8]) {
    let (H4_COMMAND, [lo, hi, _, params @ ..]) = (kind, packet) else { return };
    match (u16::from_le_bytes([*lo, *hi]), params) {
        // LE Set Scan Enable, its extended form, and a reset
        (0x200c | 0x2042, [on, ..]) => LISTENING.store(*on != 0, Ordering::Relaxed),
        (0x0c03, _) => LISTENING.store(false, Ordering::Relaxed),
        // LE Set Advertising Data, and its extended form
        (0x2008, [_, data @ ..]) | (0x2037, [_, _, _, _, data @ ..]) if is_call(data) => {
            add(&CALLS_SENT, 1, "call of this phone over Bluetooth");
        }
        _ => {}
    }
}

/// An Ethernet frame of awdl0; `out`: this phone sends it.
pub(super) fn frame(frame: &[u8], out: bool) {
    let Some((head, packet)) = frame.split_at_checked(54).filter(|(head, _)| head[12..14] == [0x86, 0xdd]) else {
        return;
    };
    match (head[20], packet) {
        // UDP from or to multicast DNS's port
        (17, [s0, s1, d0, d1, _, _, _, _, dns @ ..]) if [*s0, *s1] == [0x14, 0xe9] || [*d0, *d1] == [0x14, 0xe9] => {
            if dns.len() < 12 || !dns.windows(9).any(|w| w == b"\x08_airdrop") {
                return;
            }
            let answer = dns[2] & 0x80 != 0;
            let (count, what) = match (out, answer) {
                (false, false) => (&ASKED, "question of another device for AirDrop"),
                (true, true) => (&OFFERED, "answer of this phone, which offers AirDrop"),
                (true, false) => (&LOOKED, "question of this phone for AirDrop"),
                (false, true) => (&FOUND, "answer of another device, which offers AirDrop"),
            };
            add(count, 1, what);
        }
        // TCP's first packet: SYN without ACK
        (6, tcp) if tcp.get(13).is_some_and(|flags| flags & 0x12 == 0x02) => match out {
            true => add(&VISITED, 1, "connection to another device"),
            false => add(&VISITS, 1, "connection from another device"),
        },
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call() -> Vec<u8> {
        let mut data = vec![2, 0x01, 0x1a, 0x17, 0xff];
        data.extend(CALL);
        data.extend([0; 0x12]);
        data
    }

    /// iPhones put several messages into one advertisement.
    #[test]
    fn airdrop_calls_are_told_from_other_advertisements() {
        assert!(is_call(&call()));
        assert!(is_call(&[&[11, 0xff, 0x4c, 0x00, 0x10, 5, 1, 2, 3, 4, 5, 0][..], &call()].concat()));
        let mut both = vec![0x1e, 0xff, 0x4c, 0x00, 0x10, 5, 1, 2, 3, 4, 5, 5, 0x12];
        both.extend([7; 0x12]);
        assert!(is_call(&both));
        both.pop();
        assert!(!is_call(&both), "cut");
        for other in [
            &[][..],
            &[0],
            &[3, 0xff, 0x4c],
            &[10, 0xff, 0x4c, 0x00, 0x10, 5, 1, 2, 3, 4, 5],
            &[6, 0xff, 0x75, 0x00, 0x05, 0x12, 1],
        ] {
            assert!(!is_call(other), "{other:02x?}");
        }
    }

    #[test]
    fn both_kinds_of_reports_are_read() {
        let data = call();
        let mut old = vec![0x3e, 0, 0x02, 2];
        for data in [&[2, 0x01, 0x06][..], &data] {
            old.extend([0, 1, 1, 2, 3, 4, 5, 6, data.len() as u8]);
            old.extend(data);
            old.push(0xc0);
        }
        assert_eq!(calls_in(&old), 1);
        let mut new = vec![0x3e, 0, 0x0d, 2];
        for data in [&data[..], &data] {
            new.extend([0; 23]);
            new.push(data.len() as u8);
            new.extend(data);
        }
        assert_eq!(calls_in(&new), 2);
        new.truncate(new.len() - 4);
        assert_eq!(calls_in(&new), 1, "a cut report ends the list");
        assert_eq!(calls_in(&[0x0e, 4, 1, 3, 0x0c, 0]), 0);
    }

    fn packet(next: u8, body: &[u8]) -> Vec<u8> {
        let mut frame = vec![0u8; 54];
        frame[12..14].copy_from_slice(&[0x86, 0xdd]);
        frame[20] = next;
        frame.extend(body);
        frame
    }

    /// The one test that counts: the counters are the process's.
    #[test]
    fn each_step_is_counted_once() {
        let dns = |flags: u8, name: &[u8]| {
            let mut body = vec![0x14, 0xe9, 0x14, 0xe9, 0, 0, 0, 0, 0, 0, flags, 0, 0, 1, 0, 0, 0, 0, 0, 0];
            body.extend(name);
            packet(17, &body)
        };
        let tcp = |flags: u8| packet(6, &[[0; 13].as_slice(), &[flags, 0, 0, 0, 0, 0, 0]].concat());
        let before = steps();
        let name = b"\x08_airdrop\x04_tcp\x05local\0";
        for (bytes, out) in [
            (dns(0, name), false),
            (dns(0x84, name), true),
            (dns(0, name), true),
            (dns(0x84, name), false),
            (tcp(0x02), false),
            (tcp(0xc2), true),
            // none of these
            (dns(0, b"\x0f_companion-link\x04_tcp\x05local\0"), false),
            (tcp(0x12), false),
            (tcp(0x10), true),
            (vec![0; 20], true),
        ] {
            frame(&bytes, out);
        }
        let mut set = vec![0x08, 0x20, 32, 31];
        set.extend(call());
        told(H4_COMMAND, &set);
        told(H4_COMMAND, &[&[0x37, 0x20, 0, 1, 3, 1, 27][..], &call()].concat());
        told(H4_COMMAND, &[0x42, 0x20, 6, 1, 0, 0, 0, 0, 0]);
        let after = steps();
        assert!(after.listening);
        let count = |n: fn(&Steps) -> u32| n(&after) - n(&before);
        assert_eq!([count(|s| s.asked), count(|s| s.offered), count(|s| s.looked), count(|s| s.found)], [1; 4]);
        assert_eq!([count(|s| s.visits), count(|s| s.visited)], [1; 2]);
        assert!(count(|s| s.calls_sent) >= 2, "(the Bluetooth link's own test sends one as well)");
        told(H4_COMMAND, &[0x0c, 0x20, 2, 0, 0]);
        assert!(!steps().listening);
    }
}
