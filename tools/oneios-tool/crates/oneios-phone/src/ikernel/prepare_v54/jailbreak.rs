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
    Package(&'a Path),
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

/// The runtime's own copy, for a phone that never had one.
const BUNDLED: &str = "runtime/jailbreak/jb.tar.gz";

/// Whether the setting asks for a jailbreak that is not there, and this runtime brings one.
pub(super) fn wanted(stage: &Path, root: &Path, config: &str) -> Result<bool> {
    let on = super::super::session_flag(config, KEY, false)?;
    Ok(on
        && is_file(&stage.join(BUNDLED))
        && !installed(root)?.is_some_and(|jb| is_file(&jb.join("usr/bin/dpkg")) && is_file(&jb.join(MARKER))))
}

/// Installs the runtime's copy: Sileo, OneInstaller and the package tools.
pub(super) fn place_bundled(stage: &Path, root: &Path) -> Result<()> {
    place(root, &stage.join(BUNDLED))
        .context("Sileo could not be installed. Turn off the Jailbreak switch to start iOS")
}

const NEW_PACKAGE: &str = "private/var/.jb-package-new";
const PACKAGE_MAX: u64 = 256 << 20;

/// The members of a `.deb` (an `ar` archive), by name.
fn deb_members(raw: &[u8]) -> Result<Vec<(String, &[u8])>> {
    let mut rest = raw.strip_prefix(b"!<arch>\n").context("not a .deb package")?;
    let mut members = Vec::new();
    while !rest.is_empty() {
        let (head, body) = rest.split_at_checked(60).context("the package is cut off")?;
        ensure!(head.ends_with(b"`\n"), "the package is damaged");
        let text = |range: std::ops::Range<usize>| std::str::from_utf8(&head[range]).map(str::trim_ascii);
        let size: usize = text(48..58)?.parse().context("the package is damaged")?;
        ensure!(size <= body.len(), "the package is cut off");
        members.push((text(0..16)?.trim_end_matches('/').to_owned(), &body[..size]));
        rest = body.get(size + size % 2..).unwrap_or_default();
    }
    Ok(members)
}

/// The value of a control field that has one line.
fn field<'a>(control: &'a str, name: &str) -> Option<&'a str> {
    control.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(':')).map(str::trim_ascii)
}

/// `(Package, Version, text)`. A package with maintainer scripts is refused: they can run only inside iOS.
fn control_of(tar_gz: &[u8]) -> Result<(String, String, String)> {
    let mut control = None;
    for entry in tar::Archive::new(flate2::read::GzDecoder::new(tar_gz)).entries()? {
        let mut entry = entry.context("the package is damaged")?;
        if entry.header().entry_type().is_dir() {
            continue;
        }
        let path = entry.path()?.into_owned();
        match path.file_name().and_then(|n| n.to_str()) {
            Some("control") => {
                ensure!(entry.size() < 1 << 20, "the package's description is too long");
                let mut text = String::new();
                entry.read_to_string(&mut text)?;
                control = Some(text.trim_ascii_end().to_owned());
            }
            Some("md5sums") => {}
            _ => bail!("the package has a script or setting ({}). Install it with Sileo", path.display()),
        }
    }
    let control = control.context("the package has no description")?;
    let get =
        |name| field(&control, name).filter(|v| !v.is_empty()).with_context(|| format!("the package has no {name}"));
    let (name, version) = (get("Package")?.to_owned(), get("Version")?.to_owned());
    ensure!(
        name.len() > 1 && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"+-.".contains(&b)),
        "unsafe package name"
    );
    ensure!(get("Architecture")? == "iphoneos-arm64", "the package is not for a rootless jailbreak");
    ensure!(!control.contains("\n\n") && field(&control, "Status").is_none(), "the package's description is damaged");
    Ok((name, version, control))
}

/// Every file and link of `dir`, relative to it, in a fixed order. Folders are left out.
fn files_of(dir: &Path) -> Result<Vec<PathBuf>> {
    let (mut found, mut open) = (Vec::new(), vec![PathBuf::new()]);
    while let Some(rel) = open.pop() {
        for entry in fs::read_dir(dir.join(&rel))? {
            let entry = entry?;
            let rel = rel.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                open.push(rel)
            } else {
                found.push(rel)
            }
        }
    }
    found.sort();
    Ok(found)
}

/// Puts a package's files into `/var/jb` and records it as `dpkg` does, so that Sileo can update or remove it.
fn place_package(root: &Path, deb: &Path) -> Result<String> {
    regular(deb)?;
    ensure!(deb.metadata()?.len() <= PACKAGE_MAX, "the package is too large");
    let jb = installed(root)?.filter(|jb| is_file(&jb.join("usr/bin/dpkg"))).context("install the jailbreak first")?;
    let db = ["Library/dpkg", "var/lib/dpkg"]
        .map(|rel| jb.join(rel))
        .into_iter()
        .find(|d| is_file(&d.join("status")))
        .context("/var/jb has no package list")?;
    let raw = fs::read(deb)?;
    let members = deb_members(&raw)?;
    let member = |name: &str| members.iter().find(|(n, _)| n == name).map(|(_, data)| *data);
    let packed = "only packages packed with gzip can be installed here. Use Sileo";
    let (name, version, control) = control_of(member("control.tar.gz").context(packed)?)?;

    let new = root.join(NEW_PACKAGE);
    if optional(&new)?.is_some() {
        fs::remove_dir_all(&new).context("an earlier unfinished installation")?;
    }
    fs::DirBuilder::new().mode(0o755).create(&new)?;
    let _partial = Partial(new.clone());
    let room = available_bytes(&File::open(&new)?)?.saturating_sub(GIB);
    unpack(member("data.tar.gz").context(packed)?, &new, room)?;
    let files = files_of(&new)?;
    ensure!(!files.is_empty(), "the package has no files");

    // Nothing outside /var/jb, and nothing that another package or a link has there.
    let info = db.join("info");
    let list = info.join(format!("{name}.list"));
    let before: Vec<PathBuf> = match optional(&list)? {
        Some(_) => fs::read_to_string(&list)?.lines().map(PathBuf::from).collect(),
        None => Vec::new(),
    };
    let mut others = std::collections::HashMap::new();
    for entry in fs::read_dir(&info).with_context(|| info.display().to_string())? {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "list") && path != list {
            for line in String::from_utf8_lossy(&fs::read(&path)?).lines() {
                others.insert(PathBuf::from(line), path.file_stem().unwrap_or_default().to_owned());
            }
        }
    }
    let target = |rel: &Path| -> Result<PathBuf> {
        let inside = rel.strip_prefix("var/jb").with_context(|| format!("{} is outside /var/jb", rel.display()))?;
        let mut dir = jb.clone();
        for part in inside.parent().into_iter().flat_map(Path::components) {
            dir.push(part);
            ensure!(optional(&dir)?.is_none_or(|m| m.is_dir()), "{} is not a folder", dir.display());
        }
        let to = jb.join(inside);
        ensure!(!optional(&to)?.is_some_and(|m| m.is_dir()), "{} is a folder", to.display());
        Ok(to)
    };
    for rel in &files {
        target(rel)?;
        if let Some(owner) = others.get(&Path::new("/").join(rel)) {
            bail!("/{} belongs to the package {}. Remove that one in Sileo first", rel.display(), owner.display());
        }
    }

    for rel in &files {
        let to = target(rel)?;
        let parent = to.parent().context("no parent folder")?;
        fs::DirBuilder::new().recursive(true).mode(0o755).create(parent)?;
        fs::rename(new.join(rel), &to).with_context(|| to.display().to_string())?;
    }
    for old in before.iter().filter_map(|p| p.strip_prefix("/").ok()) {
        if old.starts_with("var/jb") && !files.iter().any(|f| f == old) {
            let old = target(old).ok().filter(|p| p.symlink_metadata().is_ok_and(|m| !m.is_dir()));
            if let Some(old) = old {
                fs::remove_file(old)?;
            }
        }
    }
    let mut dirs = std::collections::BTreeSet::new();
    for rel in &files {
        dirs.extend(rel.ancestors().skip(1).filter(|d| !d.as_os_str().is_empty()).map(Path::to_owned));
    }
    let lines: String = std::iter::once("/.\n".to_owned())
        .chain(dirs.iter().chain(&files).map(|p| format!("/{}\n", p.display())))
        .collect();
    publish_conf(&list, lines.as_bytes())?;
    let status = db.join("status");
    regular(&status)?;
    let text = String::from_utf8(fs::read(&status)?).context("/var/jb's package list is damaged")?;
    let mut entries: Vec<String> = text
        .split("\n\n")
        .map(|e| e.trim_matches('\n').to_owned())
        .filter(|e| !e.is_empty() && field(e, "Package") != Some(&name))
        .collect();
    entries.push(control.replacen('\n', "\nStatus: install ok installed\n", 1));
    publish_conf(&status, (entries.join("\n\n") + "\n\n").as_bytes())?;
    // The folder that packages use for their logs. launchd does not start a job whose log it cannot open.
    let tmp = jb.join("tmp");
    if optional(&tmp)?.is_none() {
        fs::create_dir(&tmp)?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o1777))?;
    }
    Ok(format!("{name} {version}"))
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
    if let Action::Package(deb) = action {
        let fd = File::open(stage)?;
        fd.try_lock().context("another iKernel preparation is running")?;
        let _lock = StageLock(fd);
        println!("installed {}", place_package(&root, &deb.canonicalize().context("opening the package")?)?);
        return Ok(());
    }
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
        Action::Status | Action::Package(_) => bail!("handled above"),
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

    fn deb(path: &Path, version: &str, files: &[(&str, &str)], script: bool) {
        let pack = |files: &[(&str, &str)]| {
            let mut tar = tar::Builder::new(Vec::new());
            for (name, body) in files {
                let mut h = tar::Header::new_ustar();
                h.set_size(body.len() as u64);
                h.set_mode(0o755);
                tar.append_data(&mut h, name, body.as_bytes()).unwrap();
            }
            let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            std::io::Write::write_all(&mut gz, &tar.into_inner().unwrap()).unwrap();
            gz.finish().unwrap()
        };
        let text =
            format!("Package: org.test\nVersion: {version}\nArchitecture: iphoneos-arm64\nDescription: one\n two\n");
        let mut control = vec![("./control", text.as_str())];
        if script {
            control.push(("./postinst", "#!/bin/sh"));
        }
        let mut out = b"!<arch>\n".to_vec();
        for (name, data) in
            [("debian-binary", b"2.0\n".to_vec()), ("control.tar.gz", pack(&control)), ("data.tar.gz", pack(files))]
        {
            out.extend(format!("{name:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n", 0, 0, 0, 100644, data.len()).bytes());
            out.extend(&data);
            if data.len() % 2 == 1 {
                out.push(b'\n');
            }
        }
        fs::write(path, out).unwrap();
    }

    #[test]
    fn a_package_is_installed_updated_and_listed_and_a_bad_one_changes_nothing() {
        let (dir, _guard) = work("package");
        let (root, file) = (dir.join("ikernel-root"), dir.join("a.deb"));
        let tool = "./var/jb/usr/bin/tool";
        deb(&file, "1", &[(tool, "one"), ("./var/jb/usr/lib/old", "x")], false);
        assert!(format!("{:#}", place_package(&root, &file).unwrap_err()).contains("jailbreak first"));
        let jb = root.join(JB);
        for (rel, body) in [
            (MARKER, "1"),
            ("usr/bin/dpkg", "x"),
            ("Library/dpkg/status", "Package: bash\nStatus: install ok installed\nVersion: 5\n\n"),
            ("Library/dpkg/info/bash.list", "/.\n/var/jb/usr/bin/bash\n"),
        ] {
            fs::create_dir_all(jb.join(rel).parent().unwrap()).unwrap();
            fs::write(jb.join(rel), body).unwrap();
        }
        assert_eq!(place_package(&root, &file).unwrap(), "org.test 1");
        let read = |rel: &str| fs::read_to_string(jb.join(rel)).unwrap();
        assert_eq!(read("usr/bin/tool"), "one");
        assert_eq!(jb.join("usr/bin/tool").metadata().unwrap().mode() & 0o777, 0o755);
        assert_eq!(
            read("Library/dpkg/status"),
            "Package: bash\nStatus: install ok installed\nVersion: 5\n\nPackage: org.test\nStatus: install ok installed\n\
             Version: 1\nArchitecture: iphoneos-arm64\nDescription: one\n two\n\n"
        );
        assert_eq!(
            read("Library/dpkg/info/org.test.list"),
            "/.\n/var\n/var/jb\n/var/jb/usr\n/var/jb/usr/bin\n/var/jb/usr/lib\n/var/jb/usr/bin/tool\n/var/jb/usr/lib/old\n"
        );

        deb(&file, "2", &[(tool, "two")], false);
        assert_eq!(place_package(&root, &file).unwrap(), "org.test 2");
        assert_eq!(read("usr/bin/tool"), "two");
        assert!(!jb.join("usr/lib/old").exists());
        assert_eq!(read("Library/dpkg/status").matches("Package: org.test").count(), 1);

        let before = read("Library/dpkg/status");
        let refused = |files: &[(&str, &str)], script, why: &str| {
            deb(&file, "3", files, script);
            let e = format!("{:#}", place_package(&root, &file).unwrap_err());
            assert!(e.contains(why), "{e}");
        };
        refused(&[(tool, "3")], true, "script");
        refused(&[("./var/jb/usr/bin/bash", "3")], false, "belongs to the package bash");
        refused(&[("./etc/passwd", "3")], false, "outside /var/jb");
        refused(&[], false, "no files");
        std::os::unix::fs::symlink(&dir, jb.join("out")).unwrap();
        refused(&[("./var/jb/out/x", "3")], false, "not a folder");
        assert_eq!((read("usr/bin/tool"), read("Library/dpkg/status")), ("two".into(), before));
        assert!(!dir.join("x").exists() && !root.join(NEW_PACKAGE).exists());
        // The real thing, where it is at hand.
        if let Some(real) = std::env::var_os("ONEIOS_TEST_DEB") {
            println!("{}", place_package(&root, Path::new(&real)).unwrap());
            println!("{}", read("Library/dpkg/info/dev.idroid.ext.appleauth.list"));
        }
    }

    #[test]
    fn the_runtimes_sileo_is_installed_once_and_only_when_asked_for() {
        let (dir, _guard) = work("bundled");
        let root = dir.join("ikernel-root");
        let on = "ikernel-jailbreak=1\n";
        assert!(!wanted(&dir, &root, on).unwrap(), "a runtime without it");
        fs::create_dir_all(dir.join("runtime/jailbreak")).unwrap();
        archive(&dir.join(BUNDLED), "one", "", |_| {});
        assert!(!wanted(&dir, &root, "").unwrap() && !wanted(&dir, &root, "ikernel-jailbreak=0\n").unwrap());
        assert!(wanted(&dir, &root, on).unwrap());
        place_bundled(&dir, &root).unwrap();
        assert!(root.join(JB).join("Applications/Sileo.app/Sileo").is_file());
        assert!(!wanted(&dir, &root, on).unwrap(), "Sileo's own updates stay");
        fs::remove_file(root.join(JB).join("usr/bin/dpkg")).unwrap();
        assert!(wanted(&dir, &root, on).unwrap(), "half of one");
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
