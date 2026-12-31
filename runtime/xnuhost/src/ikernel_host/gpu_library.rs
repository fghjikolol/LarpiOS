// SPDX-License-Identifier: MIT
//! Which `libreims_vgpu.so` the GPU host loads (`ikernel-gpu-library=stock|auto|tuned`, docs/gpu.md, "The tuned
//! library"). A runtime may carry a second one with patches that no phone ran yet. It is used by putting its folder first
//! in the GPU host's `LD_LIBRARY_PATH`, so the stock one stays where it is and is the way back: by the setting, and with
//! `auto` by itself, at the next start after the GPU host crashed with the tuned one.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use xh_core::{loge, logi};

use super::run::set_env_var;

/// In the runtime.
const DIR: &str = "lib/ikernel-gpu-tuned";
const FILE: &str = "libreims_vgpu.so";
/// In the data folder's cache, beside the shader cache: the library that failed, and how.
const FAILED: &str = ".cache/gpu-library.failed";

/// `ikernel-gpu-library`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GpuLibrary {
    /// The runtime's own, as on every phone.
    #[default]
    Stock,
    /// The tuned one, unless the GPU host crashed with it.
    Auto,
    /// The tuned one, whatever happened before.
    Tuned,
}

impl GpuLibrary {
    pub fn parse(value: &str) -> Option<GpuLibrary> {
        Some(match value {
            "stock" => GpuLibrary::Stock,
            "auto" => GpuLibrary::Auto,
            "tuned" => GpuLibrary::Tuned,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            GpuLibrary::Stock => "stock",
            GpuLibrary::Auto => "auto",
            GpuLibrary::Tuned => "tuned",
        }
    }
}

/// The tuned library of a session that uses it.
pub(super) struct Tuned {
    dir: String,
    /// Tells it from another build's: its length and time.
    identity: String,
    marker: Option<PathBuf>,
}

/// The tuned library, where the setting asks for it, the runtime has it and it did not fail before. Says which one it
/// is, but for a phone that asks for nothing.
pub(super) fn choose(setting: GpuLibrary, runtime: &str, data: &str) -> Option<Tuned> {
    if setting == GpuLibrary::Stock {
        return None;
    }
    let dir = format!("{}/{DIR}", runtime.trim_end_matches('/'));
    let Ok(meta) = fs::metadata(Path::new(&dir).join(FILE)) else {
        logi!("ikernel: gpu library: the stock one (this runtime has no tuned one)");
        return None;
    };
    let identity = format!("{} {}", meta.len(), meta.mtime());
    let marker = (!data.is_empty()).then(|| Path::new(data).join(FAILED));
    let failed = marker.as_deref().and_then(|m| failure(m, &identity));
    if let (GpuLibrary::Auto, Some(how)) = (setting, failed) {
        logi!(
            "ikernel: gpu library: the stock one (the tuned one failed before: {}); ikernel-gpu-library=tuned tries it \
             again",
            how
        );
        return None;
    }
    logi!("ikernel: gpu library: the tuned one ({} bytes)", meta.len());
    Some(Tuned { dir, identity, marker })
}

/// How the library of that identity failed, if it did.
fn failure(marker: &Path, identity: &str) -> Option<String> {
    let text = fs::read_to_string(marker).ok()?;
    let (which, how) = text.split_once('\n')?;
    (which == identity).then(|| how.trim().to_owned())
}

/// Whether a GPU host's end says that its library crashed: a fault, an abort or a failed exit. Not an end from outside,
/// as the low memory killer's or a stop's.
pub(super) fn crashed(status: libc::c_int) -> bool {
    if libc::WIFSIGNALED(status) {
        let sig = libc::WTERMSIG(status);
        return [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL, libc::SIGFPE, libc::SIGTRAP, libc::SIGABRT, libc::SIGSYS]
            .contains(&sig);
    }
    libc::WIFEXITED(status) && libc::WEXITSTATUS(status) != 0
}

impl Tuned {
    /// First in the GPU host's `LD_LIBRARY_PATH`.
    pub(super) fn put_first(&self, env: &mut Vec<String>) {
        let rest = env.iter().find_map(|e| e.strip_prefix("LD_LIBRARY_PATH=")).filter(|p| !p.is_empty());
        let path = rest.map_or_else(|| self.dir.clone(), |rest| format!("{}:{rest}", self.dir));
        set_env_var(env, "LD_LIBRARY_PATH", &path);
    }

    /// The GPU host failed with it: `auto` takes the stock one from the next start on, until another build is there.
    pub(super) fn failed(&self, how: &str) {
        let Some(marker) = &self.marker else { return };
        let kept = marker.parent().map_or(Ok(()), fs::create_dir_all);
        match kept.and_then(|()| fs::write(marker, format!("{}\n{how}\n", self.identity))) {
            Ok(()) => logi!("ikernel: gpu library: the tuned one failed ({}): the next start takes the stock one", how),
            Err(e) => loge!("ikernel: gpu library: cannot note that the tuned one failed ({}): {}", how, e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tuned_library_is_first_until_the_gpu_host_crashes_with_it() {
        let base = std::env::temp_dir().join(format!("gpu-library-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (runtime, data) = (base.join("runtime"), base.join("data"));
        fs::create_dir_all(&data).unwrap();
        let (rt, dt) = (format!("{}/", runtime.display()), data.display().to_string());
        assert!(choose(GpuLibrary::Auto, &rt, &dt).is_none(), "a runtime without one");
        assert!(choose(GpuLibrary::Tuned, &rt, &dt).is_none());

        let dir = runtime.join(DIR);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(FILE), b"one").unwrap();
        assert!(choose(GpuLibrary::Stock, &rt, &dt).is_none(), "every other phone");
        let tuned = choose(GpuLibrary::Auto, &rt, &dt).expect("the tuned one");
        let lib = format!("{}/lib", runtime.display());
        let mut env = vec!["A=1".to_owned(), format!("LD_LIBRARY_PATH={lib}:/system/lib64")];
        tuned.put_first(&mut env);
        assert_eq!(env[0], "A=1");
        assert_eq!(env[1], format!("LD_LIBRARY_PATH={}:{lib}:/system/lib64", dir.display()));
        let mut env = Vec::new();
        tuned.put_first(&mut env);
        assert_eq!(env, [format!("LD_LIBRARY_PATH={}", dir.display())]);

        tuned.failed("killed by signal 11");
        assert!(choose(GpuLibrary::Auto, &rt, &dt).is_none(), "the stock one after a crash");
        assert!(choose(GpuLibrary::Tuned, &rt, &dt).is_some(), "asked for by name");
        // Another build of it gets its own chance.
        fs::write(dir.join(FILE), b"another").unwrap();
        assert!(choose(GpuLibrary::Auto, &rt, &dt).is_some());
        // Nothing to write in: it is used, and a crash is not noted.
        choose(GpuLibrary::Auto, &rt, "").expect("no data folder").failed("killed by signal 6");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn only_a_crash_of_its_own_counts() {
        // wait status words: the signal in the low bits, or the exit code above them.
        for sig in [libc::SIGSEGV, libc::SIGABRT, libc::SIGBUS, libc::SIGTRAP, libc::SIGSEGV | 0x80] {
            assert!(crashed(sig), "{sig}");
        }
        for sig in [libc::SIGKILL, libc::SIGTERM, libc::SIGHUP] {
            assert!(!crashed(sig), "{sig}");
        }
        assert!(crashed(1 << 8) && crashed(134 << 8));
        assert!(!crashed(0));
    }

    #[test]
    fn the_setting_has_three_words() {
        assert_eq!(GpuLibrary::parse("stock"), Some(GpuLibrary::default()));
        for word in ["stock", "auto", "tuned"] {
            assert_eq!(GpuLibrary::parse(word).map(GpuLibrary::as_str), Some(word));
        }
        assert_eq!(GpuLibrary::parse("1"), None);
    }
}
