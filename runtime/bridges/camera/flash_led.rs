// SPDX-License-Identifier: MIT
//! The flash LED's own nodes, for when Android's camera driver does not switch it.
//!
//! Samsung's camera driver lights a Qualcomm flash LED through LED triggers only: a current for `torch0_trigger` and the
//! others, then `switch0_trigger`, at every ON (camera-kernel, `cam_flash_ops`). And writing 0 to the `brightness` of an
//! LED also takes it from its trigger (`brightness_store` in the kernel's led-class.c). The driver's ONs pass such an LED
//! by, from iOS as from One UI, until the phone restarts. So whoever writes that 0 gives the LED its trigger back.
//!
//! `rear_flash` is Samsung's own switch, and there are two kinds of it. With a flash chip of its own (S2MPB02), an ON
//! shuts the camera driver out until the next write; with the PMIC's flash the number is the current in mA, for three
//! LEDs together, and reading gives nothing.

use std::path::Path;

pub const REAR_FLASH: &str = "/sys/class/camera/flash/rear_flash";
const LEDS: &str = "/sys/class/leds";

fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn lit(led: &Path) -> bool {
    read(&led.join("brightness")).and_then(|v| v.trim().parse::<u32>().ok()).is_some_and(|v| v > 0)
}

/// The trigger that the LED has (the one in brackets), and all that it could have.
fn triggers(led: &Path) -> Option<(Option<String>, Vec<String>)> {
    let all = read(&led.join("trigger"))?;
    let bare = |t: &str| t.trim_matches(['[', ']']).to_owned();
    let current = all.split_ascii_whitespace().find(|t| t.starts_with('[')).map(bare).filter(|t| t != "none");
    Some((current, all.split_ascii_whitespace().map(bare).collect()))
}

/// Turns off an LED that was lit through its `brightness`, which stays with its trigger. `brightness` may also be a
/// node that is no LED, such as `rear_flash`.
pub fn off(brightness: &str) -> std::io::Result<()> {
    let led = Path::new(brightness).parent().unwrap_or(Path::new(""));
    let trigger = triggers(led).and_then(|(current, _)| current);
    std::fs::write(brightness, "0\n")?;
    if let Some(trigger) = trigger {
        let back = std::fs::write(led.join("trigger"), format!("{trigger}\n"));
        // A newer kernel gives the LED what the trigger last had. Then it waits for `attach`.
        if back.is_ok() && lit(led) {
            std::fs::write(brightness, "0\n")?;
        }
    }
    Ok(())
}

/// The trigger of the camera's flash driver for an LED (`led:torch_0`: `torch0_trigger`).
fn trigger_of(led: &str) -> Option<String> {
    let (kind, n) = led.strip_prefix("led:")?.split_once('_')?;
    let known = matches!(kind, "torch" | "switch" | "flash") && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
    known.then(|| format!("{kind}{n}_trigger"))
}

/// Gives the flash LEDs that lost their trigger it back. Their names, for the log.
pub fn attach(root: &str) -> Vec<String> {
    let Ok(leds) = std::fs::read_dir(format!("{root}{LEDS}")) else { return Vec::new() };
    let mut healed: Vec<String> = leds
        .flatten()
        .filter_map(|led| {
            let name = led.file_name().into_string().ok()?;
            let trigger = trigger_of(&name)?;
            let (current, known) = triggers(&led.path())?;
            (current.is_none() && known.contains(&trigger)).then_some(())?;
            std::fs::write(led.path().join("trigger"), format!("{trigger}\n")).ok()?;
            Some(name)
        })
        .collect();
    healed.sort();
    healed
}

/// Takes Samsung's own switch back, so that the camera's driver has the LED again. Reading it does not tell: after an OFF
/// that the chip's driver passed by, it says 0 with the LED lit.
pub fn release(root: &str) -> bool {
    let node = format!("{root}{REAR_FLASH}");
    Path::new(&node).is_file() && std::fs::write(node, "0\n").is_ok()
}

/// What lights the LED when written to `rear_flash`: 75 mA, the driver's own default, or the chip's 1.
pub fn rear_flash_on(root: &str) -> &'static str {
    let silent = read(Path::new(&format!("{root}{REAR_FLASH}"))).is_some_and(|v| v.trim().is_empty());
    let pmic = Path::new(&format!("{root}{LEDS}/led:switch_0/brightness")).is_file();
    if silent && pmic {
        "75\n"
    } else {
        "1\n"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Sysfs(std::path::PathBuf);

    impl Sysfs {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("oneios-flash-led-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn root(&self) -> &str {
            self.0.to_str().unwrap()
        }
        fn path(&self, node: &str) -> String {
            format!("{}{node}", self.root())
        }
        fn put(&self, node: &str, value: &str) {
            let path = self.path(node);
            std::fs::create_dir_all(Path::new(&path).parent().unwrap()).unwrap();
            std::fs::write(path, value).unwrap();
        }
        fn get(&self, node: &str) -> String {
            std::fs::read_to_string(self.path(node)).unwrap().trim().to_owned()
        }
    }

    impl Drop for Sysfs {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn an_led_keeps_its_trigger_when_it_is_turned_off() {
        let fs = Sysfs::new("off");
        fs.put("/sys/class/leds/led:switch_0/brightness", "1\n");
        fs.put("/sys/class/leds/led:switch_0/trigger", "none rfkill-any torch0_trigger [switch0_trigger]\n");
        off(&fs.path("/sys/class/leds/led:switch_0/brightness")).unwrap();
        assert_eq!(fs.get("/sys/class/leds/led:switch_0/brightness"), "0");
        assert_eq!(fs.get("/sys/class/leds/led:switch_0/trigger"), "switch0_trigger", "written back");
        // One without a trigger, one without the file, and a node that is none.
        fs.put("/sys/class/leds/led:switch_1/brightness", "1\n");
        fs.put("/sys/class/leds/led:switch_1/trigger", "[none] switch1_trigger\n");
        fs.put("/sys/class/leds/x/brightness", "3\n");
        for led in ["led:switch_1", "x"] {
            off(&fs.path(&format!("/sys/class/leds/{led}/brightness"))).unwrap();
            assert_eq!(fs.get(&format!("/sys/class/leds/{led}/brightness")), "0");
        }
        assert_eq!(fs.get("/sys/class/leds/led:switch_1/trigger"), "[none] switch1_trigger");
        assert!(off(&fs.path("/sys/class/leds/gone/brightness")).is_err());
    }

    #[test]
    fn an_led_that_lost_its_trigger_gets_it_back() {
        let fs = Sysfs::new("attach");
        fs.put("/sys/class/leds/led:torch_0/trigger", "[none] rfkill-any torch0_trigger switch0_trigger\n");
        fs.put("/sys/class/leds/led:switch_0/trigger", "none torch0_trigger [switch0_trigger]\n");
        fs.put("/sys/class/leds/led:flash_0/trigger", "[none] torch0_trigger\n"); // the driver has none for it
        fs.put("/sys/class/leds/led:torch_x/trigger", "[none] torchx_trigger\n");
        fs.put("/sys/class/leds/red/trigger", "[none] timer\n");
        assert_eq!(attach(fs.root()), ["led:torch_0"]);
        assert_eq!(fs.get("/sys/class/leds/led:torch_0/trigger"), "torch0_trigger");
        assert_eq!(fs.get("/sys/class/leds/led:switch_0/trigger"), "none torch0_trigger [switch0_trigger]");
        assert_eq!(fs.get("/sys/class/leds/led:torch_x/trigger"), "[none] torchx_trigger");
        assert!(attach("/nonexistent").is_empty());
    }

    #[test]
    fn samsungs_own_switch_is_taken_back_and_lit_with_a_current_it_understands() {
        let fs = Sysfs::new("rear");
        assert!(!release(fs.root()), "no such node");
        fs.put(REAR_FLASH, "0\n");
        assert_eq!(rear_flash_on(fs.root()), "1\n", "a chip of its own says a number");
        fs.put(REAR_FLASH, "");
        assert_eq!(rear_flash_on(fs.root()), "1\n");
        fs.put("/sys/class/leds/led:switch_0/brightness", "0\n");
        assert_eq!(rear_flash_on(fs.root()), "75\n", "the PMIC's: in mA");
        assert!(release(fs.root()));
        assert_eq!(fs.get(REAR_FLASH), "0");
    }
}
