// SPDX-License-Identifier: GPL-3.0-or-later
//! What packages under the opt-in rootless `/var/jb` need of a session: their launchd jobs, and the system services
//! their tweaks ask to be loaded into. After iDroid's `tools/fwprep/pkgjobs.go` (tiann/iDroid, GPL-3.0-or-later).
//!
//! On a jailbroken iPhone a `launchctl` loads the jobs. Here launchd reads its jobs from one cache only, which
//! `native.rs` makes anew for each session, so an installed or removed package counts from the next start of iOS.
use oneios_tweaks::plist::{self, P};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

/// launchd starts only jobs whose key is under this folder. No file of the firmware has the prefix.
const KEY: &str = "/System/Library/LaunchDaemons/org.oneios.package.";
const JOBS: &str = "private/var/jb/Library/LaunchDaemons";
const TWEAKS: [&str; 2] =
    ["private/var/jb/usr/lib/TweakInject", "private/var/jb/Library/MobileSubstrate/DynamicLibraries"];
const LIMIT: u64 = 1 << 20;
/// What `runtime/ikernel/src/jailbreak.rs` keeps.
const DAEMONS_MAX: usize = 64;
const DAEMON_NAME_MAX: usize = 47;
/// It asks Apple for a real device's signing tickets every week (part of Procursus).
const LEFT_OUT: &str = "us.diatr.shshd";

/// iauth (github.com/tiann/iauth): it brings its own Anisette service, on the port of OneiOS's.
const IAUTH_TWEAK: &str = "AuthCompat";
const IAUTH: [&str; 4] = [
    "private/var/jb/usr/libexec/idroid-anisetted",
    "private/var/jb/Library/LaunchDaemons/dev.idroid.ext.anisetted.plist",
    "private/var/jb/usr/lib/TweakInject.dylib",
    "private/var/jb/usr/lib/TweakInject/AuthCompat.dylib",
];

/// The session's gates, from xnuhost.
#[derive(Clone, Copy, Debug, Default)]
pub struct Gates {
    pub jailbreak: bool,
    pub tweaks: bool,
}

fn is_file(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_file())
}

/// Whether iauth is installed and will be loaded: its tweak is of no use without its service, nor the reverse.
pub fn iauth(root: &Path, gates: Gates) -> bool {
    gates.jailbreak && gates.tweaks && IAUTH.iter().all(|rel| is_file(&root.join(rel)))
}

fn read(path: &Path) -> Result<P, String> {
    let meta = path.symlink_metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > LIMIT {
        return Err("not a property list's file".into());
    }
    let doc = plist::loads(&fs::read(path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    doc.is_dict().then_some(doc).ok_or_else(|| "not a dictionary".into())
}

fn job(path: &Path) -> Result<P, String> {
    let job = read(path)?;
    let label = job.get("Label").and_then(P::as_str).filter(|l| !l.is_empty()).ok_or("no Label")?;
    if label == LEFT_OUT {
        return Err("of no use on this device".into());
    }
    let first = match job.get("ProgramArguments") {
        Some(P::Array(args)) => args.first().and_then(P::as_str),
        _ => None,
    };
    if !job.get("Program").and_then(P::as_str).or(first).is_some_and(|p| p.starts_with('/')) {
        return Err("no program with an absolute path".into());
    }
    if job.get("Disabled").is_some_and(P::truthy) {
        return Err("Disabled".into());
    }
    Ok(job)
}

fn services(job: &P) -> impl Iterator<Item = &str> {
    job.get("MachServices").map_or(&[][..], P::items).iter().map(|(name, _)| name.as_str())
}

fn listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.ends_with(".plist"))
        .collect();
    names.sort(); // of two packages after one name, the same one wins at every start
    names
}

/// Adds the jobs of the installed packages to launchd's `jobs`. A package cannot take a label or a Mach service that
/// another job has. Returns how many were added.
pub fn add_jobs(root: &Path, gates: Gates, jobs: &mut P, disabled: Option<&P>) -> usize {
    if !gates.jailbreak {
        return 0;
    }
    let mut labels = BTreeSet::new();
    let mut taken = BTreeSet::new();
    for (_, job) in jobs.items() {
        labels.extend(job.get("Label").and_then(P::as_str).map(str::to_owned));
        taken.extend(services(job).map(str::to_owned));
    }
    let mut added = 0;
    for name in listing(&root.join(JOBS)) {
        let why = match job(&root.join(JOBS).join(&name)) {
            Err(why) => why,
            Ok(job) => {
                let label = job.get("Label").and_then(P::as_str).unwrap_or_default().to_owned();
                let taken_service = services(&job).find(|s| taken.contains(*s)).map(str::to_owned);
                if labels.contains(&label) {
                    format!("the label {label} is another job's")
                } else if let Some(service) = taken_service {
                    format!("the Mach service {service} is another job's")
                } else if disabled.is_some_and(|d| d.get(&label).is_some_and(P::truthy)) {
                    "disabled in iOS".into()
                } else {
                    taken.extend(services(&job).map(str::to_owned));
                    labels.insert(label);
                    jobs.set(&format!("{KEY}{name}"), job);
                    added += 1;
                    continue;
                }
            }
        };
        eprintln!("sapd-native: package job {name} left out: {why}");
    }
    added
}

/// The services that installed tweaks name, for `ikernel` (`jailbreak.rs`, `TWEAK_DAEMONS`): one a line, with `auth`
/// after those that iauth takes over.
pub fn tweak_daemons(root: &Path, gates: Gates) -> Option<String> {
    if !gates.jailbreak || !gates.tweaks {
        return None;
    }
    let iauth = iauth(root, gates);
    let mut names: BTreeMap<String, bool> = BTreeMap::new();
    for dir in TWEAKS.map(|d| root.join(d)) {
        for file in listing(&dir) {
            let tweak = file.trim_end_matches(".plist");
            if !dir.join(format!("{tweak}.dylib")).is_file() {
                continue;
            }
            let doc = match read(&dir.join(&file)) {
                Ok(doc) => doc,
                Err(why) => {
                    eprintln!("sapd-native: tweak {tweak}: its filter was not read: {why}");
                    continue;
                }
            };
            let Some(P::Array(list)) = doc.get("Filter").and_then(|f| f.get("Executables")) else { continue };
            for exe in list.iter().filter_map(P::as_str) {
                let plain = !exe.is_empty()
                    && exe.len() <= DAEMON_NAME_MAX
                    && exe.bytes().all(|b| b.is_ascii_graphic() && b != b'/')
                    && exe != "launchd"
                    && !exe.starts_with("idroid-");
                if plain {
                    *names.entry(exe.to_owned()).or_default() |= iauth && tweak == IAUTH_TWEAK;
                }
            }
        }
    }
    let list: String = names
        .iter()
        .take(DAEMONS_MAX)
        .map(|(name, auth)| format!("{name}{}\n", if *auth { " auth" } else { "" }))
        .collect();
    (!list.is_empty()).then_some(list)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const ON: Gates = Gates { jailbreak: true, tweaks: true };

    struct Root(PathBuf);
    impl Drop for Root {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn root(name: &str) -> Root {
        let dir = std::env::temp_dir().join(format!("oneios-packages-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Root(dir)
    }
    impl Root {
        fn put(&self, rel: &str, body: &str) {
            let path = self.0.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body).unwrap();
        }
        fn job(&self, name: &str, body: &str) {
            self.put(&format!("{JOBS}/{name}.plist"), &format!("<plist><dict>{body}</dict></plist>"));
        }
    }

    fn system() -> P {
        plist::loads(
            b"<plist><dict><key>/System/Library/LaunchDaemons/com.apple.lsd.plist</key><dict><key>Label</key>\
            <string>com.apple.lsd</string><key>MachServices</key><dict><key>com.apple.lsd.open</key><true/></dict>\
            </dict></dict></plist>",
        )
        .unwrap()
    }

    #[test]
    fn a_packages_job_is_added_beside_the_systems_and_takes_nothing_of_theirs() {
        let r = root("jobs");
        let program = "<key>Program</key><string>/var/jb/x</string>";
        let label = |l: &str| format!("<key>Label</key><string>{l}</string>");
        r.job(
            "org.good",
            &format!("{}<key>ProgramArguments</key><array><string>/var/jb/d</string></array>", label("org.good")),
        );
        r.job("again", &format!("{}{program}", label("org.good")));
        r.job("label", &format!("{}{program}", label("com.apple.lsd")));
        r.job(
            "service",
            &format!(
                "{}{program}<key>MachServices</key><dict><key>com.apple.lsd.open</key><true/></dict>",
                label("org.thief")
            ),
        );
        r.job("shshd", &format!("{}{program}", label(LEFT_OUT)));
        r.job("nolabel", program);
        r.job("relative", &format!("{}<key>Program</key><string>x</string>", label("org.relative")));
        r.job("off", &format!("{}{program}<key>Disabled</key><true/>", label("org.off")));
        r.job("user-off", &format!("{}{program}", label("org.user.off")));
        r.put(&format!("{JOBS}/broken.plist"), "no list");
        r.put(&format!("{JOBS}/README"), "no job");
        std::os::unix::fs::symlink("/etc/passwd", r.0.join(JOBS).join("link.plist")).unwrap();

        let off = plist::loads(b"<plist><dict><key>org.user.off</key><true/></dict></plist>").unwrap();
        let mut jobs = system();
        assert_eq!(add_jobs(&r.0, ON, &mut jobs, Some(&off)), 1);
        assert_eq!(jobs.items().len(), 2);
        // "again" sorts before "org.good": the first of two with one label, whichever it is, is the only one.
        assert_eq!(jobs.items()[1].0, format!("{KEY}again.plist"));

        let mut jobs = system();
        assert_eq!(add_jobs(&r.0, Gates::default(), &mut jobs, None), 0);
        assert_eq!(jobs.items().len(), 1);
    }

    #[test]
    fn iauth_takes_over_the_services_that_it_names_and_no_others() {
        let r = root("iauth");
        let filter = |names: &[&str]| {
            let list: String = names.iter().map(|n| format!("<string>{n}</string>")).collect();
            format!(
                "<plist><dict><key>Filter</key><dict><key>Executables</key><array>{list}</array></dict></dict></plist>"
            )
        };
        assert_eq!(tweak_daemons(&r.0, ON), None);
        r.put(&format!("{}/AuthCompat.plist", TWEAKS[0]), &filter(&["akd", "accountsd", "launchd", "a/b", "idroid-x"]));
        assert_eq!(tweak_daemons(&r.0, ON), None, "a filter without its library");
        r.put(&format!("{}/Other.plist", TWEAKS[0]), &filter(&["locationd", "akd"]));
        r.put(&format!("{}/Other.dylib", TWEAKS[0]), "x");
        r.put(&format!("{}/AuthCompat.dylib", TWEAKS[0]), "x");
        assert!(!iauth(&r.0, ON), "without its service");
        assert_eq!(tweak_daemons(&r.0, ON).unwrap(), "accountsd\nakd\nlocationd\n");
        for rel in IAUTH {
            r.put(rel, "x");
        }
        assert!(iauth(&r.0, ON));
        assert_eq!(tweak_daemons(&r.0, ON).unwrap(), "accountsd auth\nakd auth\nlocationd\n");
        let no_tweaks = Gates { jailbreak: true, tweaks: false };
        assert!(!iauth(&r.0, no_tweaks) && tweak_daemons(&r.0, no_tweaks).is_none());
    }
}
