//! The persistent code cache: every module the process compiles is also written to the data directory as the mapper's
//! relocatable image (`gravity_tpde::Compiled::blob`), and a code-cache miss maps that file instead of compiling when a
//! process of the same binary wrote one for the same content key. A restarted server then pays a module's compile once per
//! binary, not once per process: the first execution of a statement it has seen before runs native code at once.
//!
//! The files of one binary live in their own directory (`stamp`: the executable's size and modification time, the key
//! and blob versions, the target), so another build never reads them; an image is checked on the way in (its own
//! checksum and bounds, the program's function count) and any doubt is a miss, never an error. Nothing here is the
//! statement's failure: an unreadable or unwritable directory only leaves the cache off.
//!
//! Beside the images, the lowerer's verify verdicts (`file_verdict`): an empty file per verified IR, so a restarted
//! server verifies an IR once per binary too, whether or not it was ever compiled.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::cache::CodeKey;

/// `PGRUST_GRAVITY_CODE_DISK` (read once): `off` = no persistent cache; a number = its budget in MiB (default
/// `DEFAULT_MB`). Past the budget nothing more is written (the files stay readable).
pub const DISK_ENV: &str = "PGRUST_GRAVITY_CODE_DISK";
const DEFAULT_MB: u64 = 2048;
const DIR: &str = "pg_gravity_code";
/// Bumped when the file's meaning changes without the key's or the blob's own version changing.
const FORMAT: u64 = 1;

pub static LOADED: AtomicU64 = AtomicU64::new(0);
pub static STORED: AtomicU64 = AtomicU64::new(0);
pub static REJECTED: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);

struct Home {
    dir: PathBuf,
    budget: u64,
}

fn home() -> Option<&'static Home> {
    static HOME: pgsync::OnceLock<Option<Home>> = pgsync::OnceLock::new();
    HOME.get_or_init(open).as_ref()
}

fn open() -> Option<Home> {
    let knob = gravity_driver::env::text(DISK_ENV);
    let budget = match knob.as_deref().map(str::trim) {
        Some("off") | Some("0") => return None,
        Some(v) => v.parse::<u64>().unwrap_or(DEFAULT_MB),
        None => DEFAULT_MB,
    } << 20;
    if !gravity_driver::env::guc_installed() || crate::cache::budget_bytes() == 0 {
        return None;
    }
    let data = gravity_driver::env::guc_text("data_directory")?;
    let root = PathBuf::from(data.trim()).join(DIR);
    let dir = root.join(stamp()?);
    std::fs::create_dir_all(&dir).ok()?;
    // another build's images are no use to this one: its directory goes, off the statement's path
    let (keep, sweep) = (dir.clone(), root);
    let _ = pgsync::thread::Builder::new().name("gravity-code-disk".into()).spawn(move || { // alloc: Cold
        if let Ok(rd) = std::fs::read_dir(&sweep) {
            for e in rd.flatten() {
                if e.path() != keep {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
        }
        let held: u64 = std::fs::read_dir(&keep).map_or(0, |rd| rd.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum());
        BYTES.fetch_add(held, Ordering::Relaxed);
    });
    Some(Home { dir, budget })
}

/// This binary's directory name: what tells its images from another build's.
fn stamp() -> Option<String> {
    use std::time::UNIX_EPOCH;
    let meta = std::fs::metadata(std::env::current_exe().ok()?).ok()?;
    let mtime = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos();
    #[cfg(target_arch = "x86_64")]
    let cpu = u64::from(std::is_x86_feature_detected!("avx2")) | u64::from(std::is_x86_feature_detected!("bmi2")) << 1 | u64::from(std::is_x86_feature_detected!("lzcnt")) << 2 | u64::from(std::is_x86_feature_detected!("popcnt")) << 3 | u64::from(std::is_x86_feature_detected!("sse4.2")) << 4;
    #[cfg(not(target_arch = "x86_64"))]
    let cpu = 0u64;
    Some(format!("{}-{:x}-{:x}-{}-{}-{:x}", std::env::consts::ARCH, meta.len(), mtime, FORMAT, crate::cache::KEY_VERSION, cpu)) // alloc: Cold
}

fn path(h: &Home, key: CodeKey) -> PathBuf {
    h.dir.join(format!("{:032x}", key.0)) // alloc: Cold
}

/// On for this process (a server with a data directory, the code cache and the knob on; no dump or perf map: a loaded
/// module carries no tagged ranges for them).
pub(crate) fn on() -> bool {
    home().is_some() && crate::perfmap::mode() == 0 && crate::dump::dir().is_none()
}

/// An image is filed for `key` (one stat): the caller compiles through the cache at once instead of interpreting.
pub fn has(key: CodeKey) -> bool {
    on() && home().is_some_and(|h| path(h, key).is_file())
}

/// `PGRUST_GRAVITY_VERDICT_DISK` (read once): `off` = no verdict is filed or read (every process verifies its IR again).
fn verdicts() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !gravity_driver::env::text("PGRUST_GRAVITY_VERDICT_DISK").is_some_and(|t| t.trim().eq_ignore_ascii_case("off")))
}

/// A verdict's file: empty, its name is all it says (so there is nothing to damage), apart from an image's by its `v`.
fn verdict_path(dir: &std::path::Path, key: u128) -> PathBuf {
    dir.join(format!("v{key:032x}")) // alloc: Cold
}

/// A process of this binary filed its verifier's verdict under `key` (`file_verdict`).
pub fn verdict_filed(key: u128) -> bool {
    on() && verdicts() && home().is_some_and(|h| verdict_path(&h.dir, key).is_file())
}

/// Files the lowerer's verdict on an IR it verified, under the key it holds verdicts by (the IR's code key with the
/// functions and bounded loops the verify read): a program the first execution interprets has no image here, and was
/// verified again by every process.
pub fn file_verdict(key: u128) {
    if let Some(h) = home().filter(|_| on() && verdicts()) {
        let _ = std::fs::File::create(verdict_path(&h.dir, key));
    }
}

/// The image filed for `key`, if any.
pub(crate) fn load(key: CodeKey) -> Option<Vec<u8>> {
    if !on() {
        return None;
    }
    std::fs::read(path(home()?, key)).ok() // alloc: Cold
}

/// `key`'s file refused by the mapper (damaged, or not this program's): it goes, and the module compiles.
pub(crate) fn reject(key: CodeKey) {
    REJECTED.fetch_add(1, Ordering::Relaxed);
    if let Some(h) = home() {
        let _ = std::fs::remove_file(path(h, key));
    }
}

/// Files `blob` under `key`: written beside its name and renamed over it, so a reader sees a whole image or none.
pub(crate) fn store(key: CodeKey, blob: &[u8]) {
    let Some(h) = home().filter(|_| on()) else { return };
    if BYTES.load(Ordering::Relaxed).saturating_add(blob.len() as u64) > h.budget {
        return;
    }
    let to = path(h, key);
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let tmp = to.with_extension(format!("{:x}-{:x}.tmp", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed))); // alloc: Cold
    if std::fs::write(&tmp, blob).is_ok() && std::fs::rename(&tmp, &to).is_ok() {
        BYTES.fetch_add(blob.len() as u64, Ordering::Relaxed);
        STORED.fetch_add(1, Ordering::Relaxed);
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A verdict's file is told from an image's by its name, and from another key's.
    #[test]
    fn a_verdict_is_filed_apart_from_an_image() {
        let dir = std::env::temp_dir().join(format!("gravity-verdict-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (verdict_path(&dir, 7), verdict_path(&dir, 8));
        assert!(a != b && a != dir.join(format!("{:032x}", 7u128)));
        assert!(!a.is_file());
        std::fs::File::create(&a).unwrap();
        assert!(a.is_file() && !b.is_file() && std::fs::metadata(&a).unwrap().len() == 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
