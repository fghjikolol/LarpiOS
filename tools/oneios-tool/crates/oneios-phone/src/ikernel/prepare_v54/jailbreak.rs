//! `/var/jb` of the staged root, installed or turned off on the phone while iOS is stopped (the OneOS app's option).
//! The archive is the one `build ikernel jailbreak` makes. It is unpacked beside `/var/jb`, checked and renamed.

use super::{available_bytes, configured_root, guest, local_for_build, optional, regular, repair, StageLock, GIB};
use anyhow::{bail, ensure, Context, Result};
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

const JB: &str = "private/var/jb";
const NEW: &str = "private/var/.jb-bootstrap-new";
const MARKER: &str = ".oneios_jb_enabled";
const CONF: &str = "config/xnuhost.conf";
const KEY: &str = "ikernel-jailbreak";
const MAX_ENTRIES: usize = 100_000;
/// What the bootstrap needs to be of use. OneInstaller is optional: the bootstrap is built without it.
const REQUIRED: [&str; 5] =
    ["usr/bin/dpkg", "usr/bin/apt-get", "usr/bin/uicache", "usr/bin/oneios-ipa", "Applications/Sileo.app/Sileo"];
/// OneiOS's own files. A later archive replaces them and leaves the installed packages alone.
const TOOLS: [&str; 2] = ["usr/bin/uicache", "usr/bin/oneios-ipa"];
const APPS: [&str; 2] = ["Sileo.app", "OneInstaller.app"];

pub enum Action<'a> {
    Install(&'a Path),
    Off,
    Status,
}

struct Partial(PathBuf);

impl Drop for Partial {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn is_file(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_file())
}

/// `/var/jb`, refusing a link and a folder that OneiOS did not make.
fn installed(root: &Path) -> Result<Option<PathBuf>> {
    let jb = root.join(JB);
    let Some(meta) = optional(&jb)? else { return Ok(None) };
    ensure!(meta.is_dir(), "/var/jb is not a folder. Not touching it");
    ensure!(is_file(&jb.join(MARKER)), "/var/jb exists and is not from OneiOS. Not touching it");
    Ok(Some(jb))
}

fn unpack(archive: impl Read, dest: &Path, room: u64) -> Result<()> {
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(archive));
    tar.set_preserve_permissions(true);
    tar.set_mask(0o6000); // no setuid or setgid
    let mut left = room;
    for (n, entry) in tar.entries().context("reading the archive")?.enumerate() {
        let mut entry = entry.context("the archive is damaged")?;
        let path = entry.path()?.into_owned();
        ensure!(n < MAX_ENTRIES, "the archive has too many files");
        ensure!(
            path.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir)),
            "unsafe path in the archive: {}",
            path.display()
        );
        use tar::EntryType as T;
        ensure!(
            matches!(
                entry.header().entry_type(),
                T::Regular | T::Continuous | T::GNUSparse | T::Directory | T::Symlink | T::Link
            ),
            "unexpected kind of file in the archive: {}",
            path.display()
        );
        left = left.checked_sub(entry.size()).context("not enough free space for the archive")?;
        // unpack_in refuses a parent folder that a link leads out of dest.
        ensure!(
            entry.unpack_in(dest).with_context(|| format!("unpacking {}", path.display()))?,
            "unsafe path in the archive: {}",
            path.display()
        );
    }
    Ok(())
}

fn replace(from: &Path, to: &Path) -> Result<()> {
    if optional(to)?.is_some_and(|m| m.is_dir()) {
        fs::remove_dir_all(to)?;
    }
    fs::create_dir_all(to.parent().context("no parent folder")?)?;
    fs::rename(from, to).with_context(|| to.display().to_string())
}

/// Puts the archive's files at `/var/jb`. An installed `dpkg` keeps its packages and their list.
fn place(root: &Path, archive: &Path) -> Result<()> {
    regular(archive)?;
    let old = installed(root)?;
    let new = root.join(NEW);
    if optional(&new)?.is_some() {
        fs::remove_dir_all(&new).context("an earlier unfinished installation")?;
    }
    fs::DirBuilder::new().mode(0o755).create(&new)?;
    let partial = Partial(new.clone());
    // The mode above still went through the umask of the root shell.
    fs::set_permissions(&new, fs::Permissions::from_mode(0o755))?;
    let room = available_bytes(&File::open(&new)?)?.saturating_sub(GIB);
    unpack(File::open(archive)?, &new, room)?;
    for rel in REQUIRED {
        let meta = new.join(rel).metadata().with_context(|| format!("the archive has no {rel}"))?;
        ensure!(meta.is_file() && meta.mode() & 0o111 != 0, "the archive has no program {rel}");
    }
    fs::write(new.join(MARKER), "1\n")?;
    fs::set_permissions(new.join(MARKER), fs::Permissions::from_mode(0o644))?;
    match old {
        Some(jb) if is_file(&jb.join("usr/bin/dpkg")) => {
            for app in APPS {
                let from = new.join("Applications").join(app);
                if from.is_dir() {
                    replace(&from, &jb.join("Applications").join(app))?;
                }
            }
            for tool in TOOLS {
                replace(&new.join(tool), &jb.join(tool))?;
            }
            // OneInstaller has TrollStore Lite's bundle id. Two apps with one id cannot both register.
            if jb.join("Applications/OneInstaller.app").is_dir() {
                let lite = jb.join("Applications/TrollStoreLite.app");
                if optional(&lite)?.is_some_and(|m| m.is_dir()) {
                    fs::remove_dir_all(lite)?;
                }
            }
        }
        old => {
            if let Some(jb) = old {
                fs::remove_dir_all(jb)?;
            }
            fs::rename(&new, root.join(JB))?;
        }
    }
    drop(partial);
    Ok(())
}

/// The file with `ikernel-jailbreak=VALUE` as its last such line. Every other line stays.
fn with_setting(text: &str, on: bool) -> String {
    let mut out: String = text
        .lines()
        .filter(|l| !l.trim_ascii().strip_prefix(KEY).is_some_and(|rest| rest.starts_with('=')))
        .map(|l| format!("{l}\n"))
        .collect();
    out += &format!("{KEY}={}\n", u8::from(on));
    out
}

fn publish_conf(path: &Path, text: &[u8]) -> Result<()> {
    let part = path.with_extension("conf.jb-part");
    fs::write(&part, text)?;
    fs::set_permissions(&part, fs::Permissions::from_mode(0o644))?;
    fs::rename(&part, path).context("writing xnuhost.conf")
}

/// Changes the setting, then lets `apply` update launchd's jobs. A failure puts the setting back.
fn switch(stage: &Path, on: bool, apply: impl FnOnce() -> Result<()>) -> Result<()> {
    let path = stage.join(CONF);
    let before = match optional(&path)? {
        Some(_) => {
            regular(&path)?;
            Some(fs::read_to_string(&path)?)
        }
        None => None,
    };
    fs::create_dir_all(path.parent().context("no config folder")?)?;
    let text = before.as_deref().unwrap_or("");
    publish_conf(&path, with_setting(text, on).as_bytes())?;
    apply().inspect_err(|_| {
        // A new /var/jb carries the marker, which counts as on when the file has no line.
        let had = text.lines().any(|l| l.trim_ascii().starts_with("ikernel-jailbreak="));
        let back = if had { text.to_owned() } else { with_setting(text, false) };
        if let Err(e) = publish_conf(&path, back.as_bytes()) {
            eprintln!("xnuhost.conf could not be put back: {e:#}");
        }
    })
}

pub fn local(stage: &Path, action: &Action) -> Result<()> {
    let stage = &stage.canonicalize().context("opening OneiOS stage")?;
    let (root, config) = configured_root(stage)?;
    ensure!(root == stage.join("ikernel-root"), "the jailbreak needs the default iKernel root");
    if let Action::Status = action {
        let jb = root.join(JB);
        let marker = is_file(&jb.join(MARKER));
        println!("installed={}", u8::from(marker && is_file(&jb.join("usr/bin/dpkg"))));
        println!("enabled={}", u8::from(super::super::session_flag(&config, KEY, marker)?));
        return Ok(());
    }
    repair::refuse_live_repair(stage)?;
    ensure!(root.is_dir() && guest::v54(stage, &root)?, "prepare iOS 27.2.1 or 27.3 on iKernel first");
    let on = match action {
        Action::Install(archive) => {
            let fd = File::open(stage)?;
            fd.try_lock().context("another iKernel preparation is running")?;
            let _lock = StageLock(fd);
            println!("Unpacking the jailbreak");
            place(&root, &archive.canonicalize().context("opening the archive")?)?;
            true
        }
        Action::Off => false,
        Action::Status => bail!("status changes nothing"),
    };
    println!("Updating iKernel's jobs");
    switch(stage, on, || local_for_build(stage, None, None, false, true))?;
    println!("jailbreak {}", if on { "ready" } else { "off" });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn work(name: &str) -> (PathBuf, Partial) {
        let dir =
            std::env::temp_dir().canonicalize().unwrap().join(format!("oneios-jb-local-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("ikernel-root/private/var")).unwrap();
        (dir.clone(), Partial(dir))
    }

    fn archive(path: &Path, version: &str, leave_out: &str, extra: impl FnOnce(&mut tar::Builder<Vec<u8>>)) {
        let mut tar = tar::Builder::new(Vec::new());
        for rel in REQUIRED.into_iter().chain(["Applications/OneInstaller.app/TrollStoreLite"]) {
            if rel == leave_out {
                continue;
            }
            let mut h = tar::Header::new_gnu();
            h.set_size(version.len() as u64);
            h.set_mode(0o4755);
            tar.append_data(&mut h, format!("./{rel}"), version.as_bytes()).unwrap();
        }
        extra(&mut tar);
        let mut gz = flate2::write::GzEncoder::new(File::create(path).unwrap(), flate2::Compression::fast());
        std::io::Write::write_all(&mut gz, &tar.into_inner().unwrap()).unwrap();
        gz.finish().unwrap();
    }

    fn link(tar: &mut tar::Builder<Vec<u8>>, name: &str, target: &str) {
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Symlink);
        h.set_size(0);
        tar.append_link(&mut h, name, target).unwrap();
    }

    #[test]
    fn a_first_install_brings_everything_and_a_later_one_keeps_the_packages() {
        let (dir, _guard) = work("install");
        let (root, file) = (dir.join("ikernel-root"), dir.join("a.tar.gz"));
        archive(&file, "one", "", |t| link(t, "bin", "/var/jb/usr/bin"));
        place(&root, &file).unwrap();
        let jb = root.join(JB);
        assert_eq!(fs::read_link(jb.join("bin")).unwrap(), Path::new("/var/jb/usr/bin"));
        assert_eq!(jb.join("usr/bin/dpkg").metadata().unwrap().mode() & 0o7777, 0o755, "no setuid");
        assert_eq!(jb.metadata().unwrap().mode() & 0o777, 0o755);
        assert!(jb.join(MARKER).is_file() && !root.join(NEW).exists());

        fs::create_dir_all(jb.join("Library/dpkg")).unwrap();
        fs::write(jb.join("Library/dpkg/status"), "mine").unwrap();
        fs::create_dir_all(jb.join("Applications/TrollStoreLite.app")).unwrap();
        archive(&file, "two", "", |_| {});
        place(&root, &file).unwrap();
        let read = |rel: &str| fs::read_to_string(jb.join(rel)).unwrap();
        assert_eq!(read("Library/dpkg/status"), "mine");
        assert_eq!((read("usr/bin/dpkg").as_str(), read("usr/bin/uicache").as_str()), ("one", "two"));
        assert_eq!(read("Applications/OneInstaller.app/TrollStoreLite"), "two");
        assert!(!jb.join("Applications/TrollStoreLite.app").exists() && !root.join(NEW).exists());
    }

    #[test]
    fn a_bad_archive_or_a_foreign_folder_changes_nothing() {
        let (dir, _guard) = work("refuse");
        let (root, file) = (dir.join("ikernel-root"), dir.join("a.tar.gz"));
        archive(&file, "one", "usr/bin/dpkg", |_| {});
        assert!(format!("{:#}", place(&root, &file).unwrap_err()).contains("usr/bin/dpkg"));
        // A folder that a link leads out of the new tree.
        let outside = dir.join("outside");
        fs::create_dir(&outside).unwrap();
        archive(&file, "one", "", |t| {
            link(t, "escape", outside.to_str().unwrap());
            let mut h = tar::Header::new_gnu();
            h.set_size(1);
            h.set_mode(0o644);
            t.append_data(&mut h, "escape/file", &b"x"[..]).unwrap();
        });
        assert!(place(&root, &file).is_err());
        assert!(!outside.join("file").exists());
        fs::write(&file, "not an archive").unwrap();
        assert!(place(&root, &file).is_err());
        assert!(!root.join(JB).exists() && !root.join(NEW).exists());

        fs::create_dir(root.join(JB)).unwrap();
        fs::write(root.join(JB).join("theirs"), "x").unwrap();
        archive(&file, "one", "", |_| {});
        assert!(format!("{:#}", place(&root, &file).unwrap_err()).contains("not from OneiOS"));
        assert!(root.join(JB).join("theirs").is_file());
    }

    #[test]
    fn a_failed_update_puts_the_setting_back() {
        let (dir, _guard) = work("conf");
        let conf = dir.join(CONF);
        let read = || fs::read_to_string(&conf).unwrap();
        switch(&dir, true, || Ok(())).unwrap();
        assert_eq!(read(), "ikernel-jailbreak=1\n");
        fs::write(&conf, "engine=ikernel\n ikernel-jailbreak=0\nikernel-jailbreaks=x").unwrap();
        switch(&dir, true, || {
            assert_eq!(
                fs::read_to_string(dir.join(CONF)).unwrap(),
                "engine=ikernel\nikernel-jailbreaks=x\nikernel-jailbreak=1\n"
            );
            Ok(())
        })
        .unwrap();
        switch(&dir, false, || bail!("no")).unwrap_err();
        assert_eq!(read(), "engine=ikernel\nikernel-jailbreaks=x\nikernel-jailbreak=1\n");
        // Without a line before, the marker of the new folder must not turn it on.
        fs::write(&conf, "engine=ikernel\n").unwrap();
        switch(&dir, true, || bail!("no")).unwrap_err();
        assert_eq!(read(), "engine=ikernel\nikernel-jailbreak=0\n");
    }
}
