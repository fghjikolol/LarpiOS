//! host_processor_info. Reply storage survives until IPC has copied the descriptor.
use super::{ncpu, Reply, ReplySpec, KERN_INVALID_ARGUMENT};
use std::cell::RefCell;
thread_local! {
    static SAMPLE: RefCell<Sample>=RefCell::new(Sample::default());
}
#[derive(Default)]
struct Sample {
    pid: libc::pid_t,
    words: Vec<u32>,
    cores: Vec<Idle>,
    /// When `words` became the processors' ticks, 0 while they are something else.
    at: u64,
}
#[derive(Default, Clone)]
struct Idle {
    previous: Option<(u64, u64, u64)>,
    busy: u64,
    idle: u64,
    estimated: u64,
    carry: u64,
    credited: u64,
    /// The core counts as at its slowest clock up to here, in kHz. 0: not read yet.
    slow_khz: u64,
}
impl Idle {
    fn update(&mut self, now: u64, raw: u64, usage: u64, slow: impl FnOnce() -> bool) {
        let Some((at, last, entries)) = self.previous.replace((now, raw, usage)) else {
            self.idle = raw.min(now);
            self.busy = now - self.idle;
            return;
        };
        let dt = now.saturating_sub(at);
        if raw < last || usage < entries {
            self.estimated = 0;
            self.carry = 0;
            self.credited = 0;
            self.idle += dt;
            return;
        }
        // NO_HZ_IDLE publishes the current sleep only at wake. Count a frozen
        // low-frequency interval once and subtract that estimate when it lands.
        let available = raw - last + self.carry;
        self.carry = 0;
        let idle = if raw == last && usage == entries && slow() {
            self.estimated += dt.saturating_sub(available);
            self.carry = available.saturating_sub(dt);
            dt
        } else {
            let confirmed = available.saturating_sub(self.estimated);
            self.estimated = self.estimated.saturating_sub(available);
            self.carry = confirmed.saturating_sub(dt).min(self.credited).min(10_000_000);
            self.credited -= self.carry;
            confirmed.min(dt)
        };
        self.busy += dt - idle;
        self.credited += dt - idle;
        self.idle += idle;
    }
}
fn parse_stat(stat: &str, words: &mut [u32]) -> bool {
    let mut found = false;
    for line in stat.lines() {
        let mut fields = line.split_ascii_whitespace();
        let Some(i) = fields.next().and_then(|s| s.strip_prefix("cpu")).and_then(|s| s.parse::<usize>().ok()) else {
            continue;
        };
        if i >= words.len() / 4 {
            continue;
        }
        let mut ticks = [0u32; 7];
        if !ticks.iter_mut().all(|t| {
            fields.next().and_then(|s| s.parse::<u64>().ok()).is_some_and(|v| {
                *t = v as u32;
                true
            })
        }) {
            continue;
        }
        let [user, nice, system, idle, wait, irq, soft] = ticks;
        words[4 * i..4 * i + 4].copy_from_slice(&[
            user,
            system.wrapping_add(irq).wrapping_add(soft),
            idle.wrapping_add(wait),
            nice,
        ]);
        found = true;
    }
    found
}
fn now_us() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: ts is writable for the duration of the call.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1000
}
fn fallback(cores: &mut [Idle], words: &mut [u32], now: u64) {
    for (i, (cpu, row)) in cores.iter_mut().zip(words.chunks_exact_mut(4)).enumerate() {
        let read = |key: &str| {
            std::fs::read_to_string(format!("/sys/devices/system/cpu/cpu{i}/{key}")).ok()?.trim().parse::<u64>().ok()
        };
        let (mut time, mut usage) = (0, 0);
        for state in 0..32 {
            let Some(t) = read(&format!("cpuidle/state{state}/time")) else { break };
            time += t;
            usage += read(&format!("cpuidle/state{state}/usage")).unwrap_or(0);
        }
        if read("online") == Some(0) {
            if let Some((at, _, _)) = cpu.previous {
                cpu.idle += now.saturating_sub(at);
            } else {
                cpu.idle = now;
            }
            cpu.previous = Some((now, u64::MAX, u64::MAX));
        } else if time != 0 || usage != 0 {
            // The limits are read once. On a Snapdragon 8 Elite the kernel goes through the program's mappings when
            // somebody asks for cpuinfo_max_freq: up to a millisecond for one of iOS's (iDroid #6449).
            if cpu.slow_khz == 0 {
                if let (Some(min), Some(max)) = (read("cpufreq/cpuinfo_min_freq"), read("cpufreq/cpuinfo_max_freq")) {
                    cpu.slow_khz = if max > min { min + (max - min) / 10 } else { 0 };
                }
            }
            let slow_khz = cpu.slow_khz;
            cpu.update(now, time, usage, || {
                slow_khz != 0 && read("cpufreq/scaling_cur_freq").is_some_and(|cur| cur <= slow_khz)
            });
        }
        row[0] = (cpu.busy / 10_000) as u32;
        row[2] = (cpu.idle / 10_000) as u32;
    }
}
impl Sample {
    /// Every processor's user, system, idle and nice ticks since the phone's start, into `words`.
    fn load(&mut self, count: usize) {
        // SAFETY: getpid takes no pointers. A fork needs a fresh baseline.
        let pid = unsafe { libc::getpid() };
        if pid != self.pid {
            self.cores.clear();
            self.pid = pid;
            self.at = 0;
        }
        // iOS asks several times in a row. Less than a tick later the answer is the same, and a reading takes Linux up
        // to a millisecond.
        let now = now_us().max(1);
        if self.at != 0 && now - self.at < 10_000 && self.words.len() == count * 4 {
            return;
        }
        self.at = now;
        self.words.clear();
        self.words.resize(count * 4, 0);
        if !std::fs::read_to_string("/proc/stat").is_ok_and(|stat| parse_stat(&stat, &mut self.words)) {
            self.cores.resize(count, Idle::default());
            fallback(&mut self.cores, &mut self.words, now);
        }
    }
}
fn sums(words: &[u32]) -> [u32; 4] {
    words.chunks_exact(4).fold([0; 4], |sum, cpu| std::array::from_fn(|i| sum[i].wrapping_add(cpu[i])))
}
/// HOST_CPU_LOAD_INFO: the same four of all processors together.
pub(super) fn totals() -> [u32; 4] {
    SAMPLE.with_borrow_mut(|s| {
        s.load(ncpu().max(1) as usize);
        sums(&s.words)
    })
}
/// HOST_LOAD_INFO: the load averages of 1, 5 and 15 minutes and the Mach factors, in thousandths. A Mach factor is the
/// number of processors left idle, or each waiting thread's share of one once there are none.
pub(super) fn averages(loads: [u64; 3], cpus: u64) -> [i32; 6] {
    const SCALE: u64 = 1000;
    let load = loads.map(|l| (l * SCALE) >> 16); // (sysinfo's SI_LOAD_SHIFT)
    let factor = load.map(|l| if l <= cpus * SCALE { cpus * SCALE - l } else { cpus * SCALE * SCALE / (l + SCALE) });
    std::array::from_fn(|i| if i < 3 { load[i] } else { factor[i - 3] } as i32)
}
pub(super) fn reply(r: &mut Reply, flavor: i32) -> u32 {
    let count = ncpu();
    if count <= 0 || !matches!(flavor, 1 | 2) {
        return r.simple(KERN_INVALID_ARGUMENT, &[]);
    }
    SAMPLE.with_borrow_mut(|s| {
        if flavor == 1 {
            s.at = 0;
            s.words.clear();
            for i in 0..count {
                s.words.extend([0x0100000c, 2, 1, i as u32, u32::from(i == 0)]);
            }
        } else {
            s.load(count as usize);
        }
        let mut sp = ReplySpec {
            has_ool: true,
            ool: s.words.as_ptr().cast(),
            ool_len: (s.words.len() * 4) as u32,
            ..Default::default()
        };
        sp.u32(count as u32);
        sp.u32(s.words.len() as u32);
        r.spec(&sp)
    })
}
#[test]
fn all_processors_together() {
    let mut words = [0; 8];
    assert!(parse_stat("cpu0 1 2 3 4 5 6 7\ncpu1 10 20 30 40 50 60 70", &mut words));
    assert_eq!(sums(&words), [11, 176, 99, 22], "user, system, idle, nice");
    // 0.5, 3 and 20 threads on eight processors
    assert_eq!(averages([1 << 15, 3 << 16, 20 << 16], 8), [500, 3000, 20000, 7500, 5000, 380]);
    assert_eq!(averages([8 << 16, 0, 0], 8)[3..], [0, 8000, 8000]);
}
#[test]
fn a_question_within_a_tick_gets_the_same_answer() {
    let mut s = Sample::default();
    s.load(1);
    assert!(s.at != 0 && s.words.len() == 4);
    s.words[0] = 0xffff_fff0; // (never a real count)
    s.load(1);
    assert_eq!(s.words[0], 0xffff_fff0);
    s.load(2);
    assert_ne!(s.words[0], 0xffff_fff0, "other processors");
    s.words[0] = 0xffff_fff0;
    s.at -= 10_000;
    s.load(2);
    assert_ne!(s.words[0], 0xffff_fff0, "a tick later");
}
#[test]
fn cpu_rows_and_deferred_idle() {
    let mut w = [0; 4];
    assert!(parse_stat("cpu 12 3 4 5 6 7 8\ncpu0 1 2 3 4 5 6 7", &mut w));
    assert_eq!(w, [1, 16, 9, 2]);
    let mut c = Idle::default();
    c.update(100, 50, 1, || false);
    c.update(200, 50, 1, || true);
    c.update(300, 190, 2, || false);
    assert_eq!((c.busy, c.idle), (110, 190));
}
