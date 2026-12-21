//! The statements this server's clients ran, kept across a restart: after a
//! start every process-wide statement cache is empty, and the first use of a
//! statement pays its whole parse, analysis and plan. A journal per
//! (database, role) in the data directory names the statements worth
//! preparing before the first connection asks for them.
//!
//! A record holds a statement's text, its declared parameter types, the
//! settings its session had that the server's configuration did not give, the
//! session's settings fingerprint and a use count. An argument value only
//! on request (`args_enabled`): then also the parameter section of the Bind
//! message of the statement's latest execution.
//! Nothing read back is trusted: the replay parses and analyzes every text
//! again under the current catalog, reads recorded arguments as a Bind reads
//! a client's, and whatever it publishes passes the checks of any published
//! statement. A damaged file loses its tail or is dropped, never reported.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub const DIR: &str = "pg_warm_statements";
const MAGIC: &[u8; 8] = b"PGWSTMT1";
pub const MAX_STATEMENTS: usize = 8192;
pub const MAX_BYTES: usize = 64 << 20;
const MAX_RECORD: usize = 4 << 20;
const MAX_SETTINGS: usize = 256;
pub const MAX_DECLARED: usize = 64;
/// One statement's recorded arguments; a longer set is not recorded.
pub const MAX_ARGS: usize = 16 << 10;
const QUEUE: usize = 1024;
const FLUSH_EVERY: Duration = Duration::from_secs(5);

pub type Settings = Arc<[(String, String)]>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Statement {
    pub fingerprint: u64,
    pub settings: Settings,
    pub declared: Vec<u32>,
    pub sql: String,
    pub uses: u32,
    /// The latest execution's arguments: its Bind message from the parameter
    /// format count to the last value. Not part of the statement's identity.
    pub args: Option<Arc<[u8]>>,
}

impl Statement {
    /// Everything but the use count.
    pub fn key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.fingerprint.hash(&mut h);
        self.settings.hash(&mut h);
        self.declared.hash(&mut h);
        self.sql.hash(&mut h);
        h.finish()
    }

    fn same(&self, other: &Statement) -> bool {
        self.fingerprint == other.fingerprint
            && self.declared == other.declared
            && self.sql == other.sql
            && self.settings == other.settings
    }
}

#[derive(Clone, Copy)]
#[repr(usize)]
pub enum Warm {
    /// A statement new to its journal was appended.
    Recorded,
    /// A journaled statement was used again.
    Used,
    /// The writer's queue was full.
    Dropped,
    Compacted,
    /// A file or its tail failed its checks.
    Corrupt,
    /// A statement the replay could not prepare left its journal.
    Forgotten,
    /// The replay published a statement's source.
    Replayed,
    /// The replay found the statement published.
    Present,
    /// The replay's statement is not of the shared kind now.
    Ineligible,
    Failed,
    /// The replay's session did not reach the recorded settings.
    Mismatch,
    /// The replay built a plan without arguments.
    Planned,
    /// The replay bound a statement to its recorded arguments.
    ArgsReplayed,
    /// The replay published a plan built for recorded arguments.
    PlanPublished,
    /// An admission of the replay filed an entry in the process-wide front tier.
    FrontFiled,
    /// The replay's bind to recorded arguments raised.
    ArgsFailed,
    /// The replay left recorded arguments unbound: binding or planning them could call user code.
    UserCode,
}

const EVENTS: usize = Warm::UserCode as usize + 1;
const NAMES: [&str; EVENTS] = [
    "recorded", "used", "dropped", "compacted", "corrupt", "forgotten", "replayed", "present", "ineligible",
    "failed", "mismatch", "planned", "args_replayed", "plans_published", "front_filed", "args_failed", "args_user_code",
];

#[allow(clippy::declare_interior_mutable_const)]
const ZERO: AtomicU64 = AtomicU64::new(0);
static COUNTS: [AtomicU64; EVENTS] = [ZERO; EVENTS];

pub fn note(event: Warm) {
    note_n(event, 1);
}

pub fn note_n(event: Warm, n: u64) {
    COUNTS[event as usize].fetch_add(n, Ordering::Relaxed);
}

/// Process-wide counts since the server started.
pub fn stats() -> [(&'static str, u64); EVENTS] {
    core::array::from_fn(|i| (NAMES[i], COUNTS[i].load(Ordering::Relaxed)))
}

fn env_off(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| {
        let v = v.trim();
        v.eq_ignore_ascii_case("off") || v == "0"
    })
}

fn env_on(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| {
        let v = v.trim();
        v.eq_ignore_ascii_case("on") || v == "1"
    })
}

/// Opt-in with PGRUST_WARM_STATEMENTS=on; never without shared statements (PGRUST_SHARED_STATEMENTS=off).
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_on("PGRUST_WARM_STATEMENTS") && !env_off("PGRUST_SHARED_STATEMENTS"))
}

/// Opt-in with PGRUST_WARM_STATEMENTS_ARGS=on, only with `enabled`: a record
/// also keeps the argument values of its statement's latest execution, and
/// the replay plans and admits the statement for them. The values are stored
/// in plaintext in the data directory as the client sent them, in files of
/// mode 0600, and may include values that never reach a heap file (a password
/// passed to `crypt($1, ...)`); base backups leave the directory out. A server
/// started without the switch rewrites every journal without values (`scrub`).
pub fn args_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| enabled() && (env_on("PGRUST_WARM_STATEMENTS_ARGS") || args_all()))
}

/// PGRUST_WARM_STATEMENTS_ARGS=all: `args_enabled`, and the replay also binds and plans statements that reference
/// user-made functions, operators and types. Their input functions, and whatever the planner folds or estimates with,
/// then run at server start under the recording role in a read-only transaction; nothing is executed past planning.
pub fn args_all() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| enabled() && std::env::var("PGRUST_WARM_STATEMENTS_ARGS").is_ok_and(|v| v.trim().eq_ignore_ascii_case("all")))
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.0.len() < n {
            return None;
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Some(head)
    }

    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32::from_le_bytes(b.try_into().expect("four bytes")))
    }

    fn u64(&mut self) -> Option<u64> {
        self.take(8).map(|b| u64::from_le_bytes(b.try_into().expect("eight bytes")))
    }

    fn text(&mut self) -> Option<String> {
        let n = self.u32()? as usize;
        String::from_utf8(self.take(n)?.to_vec()).ok()
    }
}

fn put_text(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u32).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

fn crc(payload: &[u8]) -> u32 {
    crc32c::fin_crc32c(crc32c::pg_comp_crc32c(0xFFFF_FFFF, payload))
}

/// One framed record: length, CRC32C, payload.
fn encode(db: u32, role: u32, st: &Statement) -> Vec<u8> {
    let mut out = vec![0u8; 8];
    out.extend_from_slice(&db.to_le_bytes());
    out.extend_from_slice(&role.to_le_bytes());
    out.extend_from_slice(&st.uses.to_le_bytes());
    out.extend_from_slice(&st.fingerprint.to_le_bytes());
    out.extend_from_slice(&(st.settings.len() as u32).to_le_bytes());
    for (name, value) in st.settings.iter() {
        put_text(&mut out, name);
        put_text(&mut out, value);
    }
    out.extend_from_slice(&(st.declared.len() as u32).to_le_bytes());
    for oid in &st.declared {
        out.extend_from_slice(&oid.to_le_bytes());
    }
    put_text(&mut out, &st.sql);
    // Last and optional: a record without arguments is what it always was.
    if let Some(args) = &st.args {
        out.extend_from_slice(&(args.len() as u32).to_le_bytes());
        out.extend_from_slice(args);
    }
    let len = (out.len() - 8) as u32;
    let sum = crc(&out[8..]);
    out[..4].copy_from_slice(&len.to_le_bytes());
    out[4..8].copy_from_slice(&sum.to_le_bytes());
    out
}

fn decode(payload: &[u8], db: u32, role: u32, last: Option<&Settings>) -> Option<Statement> {
    let mut r = Reader(payload);
    if r.u32()? != db || r.u32()? != role {
        return None;
    }
    let uses = r.u32()?;
    let fingerprint = r.u64()?;
    let n = r.u32()? as usize;
    if n > MAX_SETTINGS {
        return None;
    }
    let mut settings = Vec::with_capacity(n);
    for _ in 0..n {
        settings.push((r.text()?, r.text()?));
    }
    let n = r.u32()? as usize;
    if n > MAX_DECLARED {
        return None;
    }
    let mut declared = Vec::with_capacity(n);
    for _ in 0..n {
        declared.push(r.u32()?);
    }
    let sql = r.text()?;
    let args = match r.0.is_empty() {
        true => None,
        false => {
            let n = r.u32()? as usize;
            if n > MAX_ARGS {
                return None;
            }
            Some(Arc::from(r.take(n)?))
        }
    };
    if !r.0.is_empty() || sql.is_empty() {
        return None;
    }
    // Nearly every record of a file has its neighbour's settings.
    let settings = match last {
        Some(last) if last[..] == settings[..] => last.clone(),
        _ => settings.into(),
    };
    Some(Statement { fingerprint, settings, declared, sql, uses, args })
}

/// The records of a file's image up to the first one that fails a check, and
/// whether the whole image passed.
pub fn parse(bytes: &[u8], db: u32, role: u32) -> (Vec<Statement>, bool) {
    let mut found: Vec<Statement> = Vec::new();
    let Some(mut rest) = bytes.strip_prefix(&MAGIC[..]) else { return (found, bytes.is_empty()) };
    while !rest.is_empty() {
        let mut head = Reader(rest);
        let (Some(len), Some(sum)) = (head.u32(), head.u32()) else { return (found, false) };
        let len = len as usize;
        if len > MAX_RECORD || head.0.len() < len || crc(&head.0[..len]) != sum {
            return (found, false);
        }
        let Some(st) = decode(&head.0[..len], db, role, found.last().map(|s| &s.settings)) else {
            return (found, false);
        };
        found.push(st);
        rest = &head.0[len..];
    }
    (found, true)
}

/// One record per statement with its uses added up and the arguments of its
/// last record that has some, the most used first, within `max` statements
/// and the size cap.
pub fn compact(records: Vec<Statement>, max: usize) -> Vec<Statement> {
    let mut by_key: HashMap<u64, usize> = HashMap::with_capacity(records.len());
    let mut out: Vec<Statement> = Vec::with_capacity(records.len());
    for st in records {
        match by_key.get(&st.key()) {
            Some(&i) if out[i].same(&st) => {
                out[i].uses = out[i].uses.saturating_add(st.uses);
                if st.args.is_some() {
                    out[i].args = st.args;
                }
            }
            Some(_) => {}
            None => {
                by_key.insert(st.key(), out.len());
                out.push(st);
            }
        }
    }
    // Stable: equally used statements keep the order they were first seen in.
    out.sort_by(|a, b| b.uses.cmp(&a.uses));
    out.truncate(max);
    let mut bytes = MAGIC.len();
    let fit = out.iter().take_while(|st| {
        bytes += 64 + st.sql.len() + st.settings.iter().map(|(n, v)| n.len() + v.len() + 8).sum::<usize>();
        bytes += st.args.as_ref().map_or(0, |a| a.len() + 4);
        bytes <= MAX_BYTES
    });
    let n = fit.count();
    out.truncate(n);
    out
}

/// The settings (fingerprint and values) the replay's one session takes: those most of the journal's statements were
/// recorded under, ties to the most uses, then to the earlier group in `records`. Not the single most used
/// statement's: two statements of a stray session (another driver's SETs) used once more than the top statement of the
/// clients' thousand led the replay to warm two.
pub fn leading_settings(records: &[Statement]) -> Option<(u64, Settings)> {
    let mut groups: Vec<(u64, &Settings, usize, u64)> = Vec::new();
    for st in records {
        match groups.iter_mut().find(|g| g.0 == st.fingerprint && *g.1 == st.settings) {
            Some(g) => {
                g.2 += 1;
                g.3 += u64::from(st.uses);
            }
            None => groups.push((st.fingerprint, &st.settings, 1, u64::from(st.uses))),
        }
    }
    // max_by keeps the last of equals: reversed, the earlier group wins a tie
    groups.iter().rev().max_by_key(|g| (g.2, g.3)).map(|g| (g.0, g.1.clone()))
}

pub fn file_name(db: u32, role: u32) -> String {
    format!("{db}.{role}")
}

fn private(options: &mut std::fs::OpenOptions) -> &mut std::fs::OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    options
}

/// Written beside its name and renamed over it: a reader sees a whole file or the old one.
fn write_file(dir: &Path, db: u32, role: u32, records: &[Statement]) -> std::io::Result<u64> {
    let to = dir.join(file_name(db, role));
    let tmp = dir.join(format!("{}.tmp", file_name(db, role)));
    let mut image = MAGIC.to_vec();
    for st in records {
        image.extend_from_slice(&encode(db, role, st));
    }
    let written = (|| {
        // A stale file, or a link planted in its place, is removed, never written through.
        match std::fs::remove_file(&tmp) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut f = private(std::fs::OpenOptions::new().write(true).create_new(true)).open(&tmp)?;
        f.write_all(&image)?;
        f.sync_all()?;
        std::fs::rename(&tmp, &to)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.map(|()| image.len() as u64)
}

fn read_file(dir: &Path, db: u32, role: u32) -> (Vec<Statement>, bool) {
    match std::fs::read(dir.join(file_name(db, role))) {
        Ok(bytes) => {
            let (records, clean) = parse(&bytes, db, role);
            if !clean {
                note(Warm::Corrupt);
            }
            (records, clean)
        }
        Err(_) => (Vec::new(), true),
    }
}

/// A journal's statements, the most used first. Empty for a missing or unreadable file.
pub fn load(data_dir: &str, db: u32, role: u32) -> Vec<Statement> {
    compact(read_file(&Path::new(data_dir).join(DIR), db, role).0, MAX_STATEMENTS)
}

/// The file of (`db`, `role`)'s replay mark (`Replaying`); not a journal's name.
pub fn marker_name(db: u32, role: u32) -> String {
    format!("{db}.{role}.replaying")
}

/// At server start, before any client or replay: without `args_enabled`
/// (the journal itself on or off) every journal that holds an argument value
/// is written again without any, whether or not its (database, role) ever
/// connects again; a left temporary file and the replay's marks go.
pub fn scrub(data_dir: &str) {
    if !args_enabled() {
        scrub_values(data_dir);
    }
}

fn scrub_values(data_dir: &str) {
    let dir = Path::new(data_dir).join(DIR);
    let Ok(entries) = std::fs::read_dir(&dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.ends_with(".tmp") || name.ends_with(".replaying") {
            let _ = std::fs::remove_file(e.path());
        }
    }
    for (db, role) in journals(data_dir) {
        let (mut records, clean) = read_file(&dir, db, role);
        // A damaged tail may hold values the clean head does not show.
        if clean && records.iter().all(|st| st.args.is_none()) {
            continue;
        }
        for st in &mut records {
            st.args = None;
        }
        if write_file(&dir, db, role, &compact(records, MAX_STATEMENTS)).is_err() {
            let _ = std::fs::remove_file(dir.join(file_name(db, role)));
        }
    }
}

/// The replay's mark of the record whose recorded arguments it is binding
/// (`marker_name`): a server crash in that bind leaves it set, and the next
/// replay binds that record without them (`Replaying::open`, `strip_args`)
/// instead of crashing again. Written to the page cache only: what it guards
/// against is the server's own crash, not the machine's.
pub struct Replaying {
    file: std::fs::File,
    path: PathBuf,
}

impl Replaying {
    /// (`db`, `role`)'s mark, and the key of the record a previous replay
    /// left in progress. `None` for the mark: it cannot be kept.
    pub fn open(data_dir: &str, db: u32, role: u32) -> (Option<Replaying>, Option<u64>) {
        let path = Path::new(data_dir).join(DIR).join(marker_name(db, role));
        // Read only as a plain file, then made anew: a link in its place is never followed.
        let left = std::fs::symlink_metadata(&path)
            .is_ok_and(|m| m.file_type().is_file())
            .then(|| std::fs::read(&path).ok())
            .flatten()
            .and_then(|b| match b[..] {
                [k0, k1, k2, k3, k4, k5, k6, k7, 1] => Some(u64::from_le_bytes([k0, k1, k2, k3, k4, k5, k6, k7])),
                _ => None,
            });
        let file = match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => None,
            _ => private(std::fs::OpenOptions::new().write(true).create_new(true)).open(&path).ok(),
        };
        (file.map(|file| Replaying { file, path }), left)
    }

    /// `key`'s bind begins. False: not marked, so not to be bound.
    pub fn mark(&mut self, key: u64) -> bool {
        let mut frame = [1u8; 9];
        frame[..8].copy_from_slice(&key.to_le_bytes());
        self.put(&frame, 0)
    }

    /// The marked bind ended, either way.
    pub fn clear(&mut self) -> bool {
        self.put(&[0], 8)
    }

    /// The replay ended: no mark is left.
    pub fn finish(self) {
        let _ = std::fs::remove_file(&self.path);
    }

    fn put(&mut self, bytes: &[u8], at: u64) -> bool {
        #[cfg(unix)]
        {
            std::os::unix::fs::FileExt::write_all_at(&self.file, bytes, at).is_ok()
        }
        #[cfg(not(unix))]
        {
            use std::io::Seek;
            self.file.seek(std::io::SeekFrom::Start(at)).is_ok() && self.file.write_all(bytes).is_ok()
        }
    }
}

/// The (database, role) of every journal in the data directory, the largest file first.
pub fn journals(data_dir: &str) -> Vec<(u32, u32)> {
    let Ok(entries) = std::fs::read_dir(Path::new(data_dir).join(DIR)) else { return Vec::new() };
    let mut found: Vec<(u64, u32, u32)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            let (db, role) = name.to_str()?.split_once('.')?;
            Some((e.metadata().ok()?.len(), db.parse().ok()?, role.parse().ok()?))
        })
        .collect();
    found.sort_unstable_by(|a, b| b.cmp(a));
    found.into_iter().map(|(_, db, role)| (db, role)).collect()
}

#[derive(Default)]
struct FileState {
    // Uses since the file was last written, by statement key.
    known: HashMap<u64, u32>,
    // The arguments seen since the file was last written, by statement key.
    args: HashMap<u64, Arc<[u8]>>,
    // The statements some record of the file holds arguments for.
    with_args: HashSet<u64>,
    bytes: u64,
    dirty: bool,
}

/// The files of one data directory as their single writer sees them.
pub struct Journal {
    dir: PathBuf,
    files: HashMap<(u32, u32), FileState>,
    keep_args: bool,
}

impl Journal {
    pub fn new(data_dir: &str) -> Journal {
        Journal::keeping(data_dir, args_enabled())
    }

    /// With `keep_args` false no record this writer writes holds an argument.
    pub fn keeping(data_dir: &str, keep_args: bool) -> Journal {
        Journal { dir: Path::new(data_dir).join(DIR), files: HashMap::new(), keep_args }
    }

    // What the file holds plus the uses seen since, written back whole; the
    // statements of `bare_keys` without arguments.
    fn rewrite(&mut self, db: u32, role: u32, drop_keys: &[u64], bare_keys: &[u64], max: usize) {
        let (mut records, _) = read_file(&self.dir, db, role);
        let state = self.files.entry((db, role)).or_default();
        records.retain(|st| !drop_keys.contains(&st.key()));
        let args = core::mem::take(&mut state.args);
        for st in &mut records {
            let key = st.key();
            st.uses = st.uses.saturating_add(state.known.get(&key).copied().unwrap_or(0));
            // Every record of the key: `compact` keeps the last one's, which may be an older append.
            if let Some(latest) = args.get(&key) {
                st.args = Some(latest.clone());
            }
            if !self.keep_args || bare_keys.contains(&key) {
                st.args = None;
            }
        }
        let records = compact(records, max);
        state.known = records.iter().map(|st| (st.key(), 0)).collect();
        state.with_args = records.iter().filter(|st| st.args.is_some()).map(Statement::key).collect();
        state.dirty = false;
        match write_file(&self.dir, db, role, &records) {
            Ok(bytes) => {
                state.bytes = bytes;
                note(Warm::Compacted);
            }
            // An unwritable directory: say nothing, try again with the next statement.
            Err(_) => {
                self.files.remove(&(db, role));
            }
        }
    }

    fn open(&mut self, db: u32, role: u32) {
        if self.files.contains_key(&(db, role)) {
            return;
        }
        #[cfg(unix)]
        let made = std::os::unix::fs::DirBuilderExt::mode(std::fs::DirBuilder::new().recursive(true), 0o700)
            .create(&self.dir);
        #[cfg(not(unix))]
        let made = std::fs::create_dir_all(&self.dir);
        if made.is_err() {
            return;
        }
        let (records, clean) = read_file(&self.dir, db, role);
        let unwanted = !self.keep_args && records.iter().any(|st| st.args.is_some());
        if !clean || records.len() > MAX_STATEMENTS || unwanted {
            self.rewrite(db, role, &[], &[], MAX_STATEMENTS);
            return;
        }
        let bytes = std::fs::metadata(self.dir.join(file_name(db, role))).map_or(0, |m| m.len());
        let known = records.iter().map(|st| (st.key(), 0)).collect();
        let with_args = records.iter().filter(|st| st.args.is_some()).map(Statement::key).collect();
        self.files.insert((db, role), FileState { known, args: HashMap::new(), with_args, bytes, dirty: false });
    }

    /// A client used `st` once.
    pub fn used(&mut self, db: u32, role: u32, st: &Statement) {
        self.seen(db, role, st, true);
    }

    /// A client ran `st` with other arguments than this writer last saw.
    pub fn rebound(&mut self, db: u32, role: u32, st: &Statement) {
        self.seen(db, role, st, false);
    }

    fn seen(&mut self, db: u32, role: u32, st: &Statement, count: bool) {
        self.open(db, role);
        let key = st.key();
        let args = st.args.clone().filter(|a| self.keep_args && a.len() <= MAX_ARGS);
        let Some(state) = self.files.get_mut(&(db, role)) else { return };
        if let Some(pending) = state.known.get_mut(&key) {
            if count {
                *pending = pending.saturating_add(1);
                note(Warm::Used);
                state.dirty = true;
            }
            let Some(args) = args else { return };
            // A record's first arguments reach the disk at once, as a new statement's do: a flush waits for a quiet
            // spell, and a server stopped before one loses what it held (a refill after a scrub knows every statement).
            if !state.with_args.contains(&key) {
                let frame = encode(db, role, &Statement { uses: 0, args: Some(args.clone()), ..st.clone() });
                if frame.len() <= MAX_RECORD && self.append(db, role, &frame) {
                    if let Some(state) = self.files.get_mut(&(db, role)) {
                        state.with_args.insert(key);
                        state.args.remove(&key);
                    }
                    return;
                }
            }
            if let Some(state) = self.files.get_mut(&(db, role)) {
                state.args.insert(key, args);
                state.dirty = true;
            }
            return;
        }
        let with_args = args.is_some();
        let frame = encode(db, role, &Statement { uses: 1, args, ..st.clone() });
        if frame.len() > MAX_RECORD {
            return;
        }
        if state.known.len() >= MAX_STATEMENTS || state.bytes as usize + frame.len() > MAX_BYTES {
            // Room for the statements that come next: the least used go.
            self.rewrite(db, role, &[], &[], MAX_STATEMENTS - MAX_STATEMENTS / 8);
        }
        if self.append(db, role, &frame) {
            if let Some(state) = self.files.get_mut(&(db, role)) {
                state.known.insert(key, 0);
                if with_args {
                    state.with_args.insert(key);
                }
            }
            note(Warm::Recorded);
        }
    }

    // False: not written. A failed write drops the file's state.
    fn append(&mut self, db: u32, role: u32, frame: &[u8]) -> bool {
        let Some(state) = self.files.get_mut(&(db, role)) else { return false };
        if state.bytes as usize + frame.len() > MAX_BYTES {
            return false;
        }
        let path = self.dir.join(file_name(db, role));
        let appended = (|| {
            let mut f = private(std::fs::OpenOptions::new().append(true).create(true)).open(&path)?;
            if state.bytes == 0 {
                f.write_all(MAGIC)?;
                state.bytes = MAGIC.len() as u64;
            }
            f.write_all(frame)
        })();
        if appended.is_ok() {
            state.bytes += frame.len() as u64;
            true
        } else {
            self.files.remove(&(db, role));
            false
        }
    }

    /// The statements of these keys leave the journal.
    pub fn forget(&mut self, db: u32, role: u32, keys: &[u64]) {
        self.open(db, role);
        if self.files.contains_key(&(db, role)) {
            self.rewrite(db, role, keys, &[], MAX_STATEMENTS);
            for _ in keys {
                note(Warm::Forgotten);
            }
        }
    }

    /// The statements of these keys keep no arguments. False: not written.
    pub fn strip(&mut self, db: u32, role: u32, keys: &[u64]) -> bool {
        self.open(db, role);
        if !self.files.contains_key(&(db, role)) {
            return false;
        }
        self.rewrite(db, role, &[], keys, MAX_STATEMENTS);
        self.files.contains_key(&(db, role))
    }

    /// Write the use counts gathered since the last write.
    pub fn flush(&mut self) {
        let dirty: Vec<(u32, u32)> = self.files.iter().filter(|(_, s)| s.dirty).map(|(&k, _)| k).collect();
        for (db, role) in dirty {
            self.rewrite(db, role, &[], &[], MAX_STATEMENTS);
        }
    }
}

enum Msg {
    Used(u32, u32, Statement),
    Rebound(u32, u32, Statement),
    Forget(u32, u32, Vec<u64>),
    Strip(u32, u32, Vec<u64>, SyncSender<bool>),
}

// One writer per process, started by the first statement: backends hand over
// what they ran and never wait for the disk.
fn writer(data_dir: &str) -> Option<&'static SyncSender<Msg>> {
    static WRITER: OnceLock<Option<SyncSender<Msg>>> = OnceLock::new();
    WRITER
        .get_or_init(|| {
            let (tx, rx) = sync_channel::<Msg>(QUEUE);
            let mut journal = Journal::new(data_dir);
            std::thread::Builder::new()
                .name("warm-statements".into())
                .spawn(move || loop {
                    match rx.recv_timeout(FLUSH_EVERY) {
                        Ok(Msg::Used(db, role, st)) => journal.used(db, role, &st),
                        Ok(Msg::Rebound(db, role, st)) => journal.rebound(db, role, &st),
                        Ok(Msg::Forget(db, role, keys)) => journal.forget(db, role, &keys),
                        Ok(Msg::Strip(db, role, keys, done)) => {
                            let _ = done.send(journal.strip(db, role, &keys));
                        }
                        Err(RecvTimeoutError::Timeout) => journal.flush(),
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                })
                .ok()
                .map(|_| tx)
        })
        .as_ref()
}

fn send(data_dir: &str, msg: Msg) {
    if !enabled() {
        return;
    }
    let Some(tx) = writer(data_dir) else { return };
    if let Err(TrySendError::Full(_)) = tx.try_send(msg) {
        note(Warm::Dropped);
    }
}

/// A client of (`db`, `role`) ran `st`. Returns at once.
pub fn used(data_dir: &str, db: u32, role: u32, st: Statement) {
    send(data_dir, Msg::Used(db, role, st));
}

/// A client of (`db`, `role`) ran `st` with the arguments it holds, a
/// statement `used` was told of. Returns at once.
pub fn rebound(data_dir: &str, db: u32, role: u32, st: Statement) {
    if args_enabled() && st.args.as_ref().is_some_and(|a| a.len() <= MAX_ARGS) {
        send(data_dir, Msg::Rebound(db, role, st));
    }
}

/// The statements of `keys` keep no arguments, written before this returns
/// (true) or not known to be (false).
pub fn strip_args(data_dir: &str, db: u32, role: u32, keys: Vec<u64>) -> bool {
    if !enabled() {
        return false;
    }
    let Some(tx) = writer(data_dir) else { return false };
    let (done, written) = sync_channel(1);
    tx.send(Msg::Strip(db, role, keys, done)).is_ok() && written.recv_timeout(Duration::from_secs(10)).unwrap_or(false)
}

/// The replay could not prepare the statements of `keys`.
pub fn forget(data_dir: &str, db: u32, role: u32, keys: Vec<u64>) {
    if !keys.is_empty() {
        send(data_dir, Msg::Forget(db, role, keys));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> String {
        let dir = std::env::temp_dir().join(format!("warm-statements-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.to_str().unwrap().to_owned()
    }

    fn statement(sql: &str, uses: u32) -> Statement {
        Statement {
            fingerprint: 0x1234_5678_9abc_def0,
            settings: vec![("application_name".to_owned(), "app".to_owned())].into(),
            declared: vec![23, 25],
            sql: sql.to_owned(),
            uses,
            args: None,
        }
    }

    fn bound(sql: &str, uses: u32, args: &[u8]) -> Statement {
        Statement { args: Some(args.into()), ..statement(sql, uses) }
    }

    fn image(records: &[Statement]) -> Vec<u8> {
        let mut image = MAGIC.to_vec();
        for st in records {
            image.extend_from_slice(&encode(5, 10, st));
        }
        image
    }

    #[test]
    fn a_record_round_trips_and_belongs_to_its_file() {
        let records = [statement("select $1", 3), statement("select $1, $2", 1)];
        let bytes = image(&records);
        assert_eq!(parse(&bytes, 5, 10), (records.to_vec(), true));
        // Another database's or role's file under this name is not read.
        assert_eq!(parse(&bytes, 6, 10), (Vec::new(), false));
        assert_eq!(parse(&bytes, 5, 11), (Vec::new(), false));
        assert_eq!(parse(&[], 5, 10), (Vec::new(), true));
        assert_eq!(parse(b"not a journal", 5, 10), (Vec::new(), false));
    }

    #[test]
    fn a_truncated_file_keeps_its_whole_records() {
        let records = [statement("select 1", 1), statement("select 2", 1), statement("select 3", 1)];
        let bytes = image(&records);
        let two = image(&records[..2]).len();
        for cut in [two + 1, two + 7, two + 8, bytes.len() - 1] {
            assert_eq!(parse(&bytes[..cut], 5, 10), (records[..2].to_vec(), false), "cut at {cut}");
        }
        assert_eq!(parse(&bytes[..two], 5, 10), (records[..2].to_vec(), true));
        assert_eq!(parse(&bytes[..4], 5, 10), (Vec::new(), false));
    }

    #[test]
    fn a_failed_checksum_drops_the_record_and_what_follows() {
        let records = [statement("select 1", 1), statement("select 2", 1), statement("select 3", 1)];
        let mut bytes = image(&records);
        let one = image(&records[..1]).len();
        // Inside the second record's text.
        let at = one + encode(5, 10, &records[1]).len() - 2;
        bytes[at] ^= 0x40;
        assert_eq!(parse(&bytes, 5, 10), (records[..1].to_vec(), false));
        // A length that reaches past the file.
        let mut bytes = image(&records);
        bytes[one..one + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(parse(&bytes, 5, 10), (records[..1].to_vec(), false));
    }

    #[test]
    fn the_replay_takes_the_settings_most_statements_have() {
        assert_eq!(leading_settings(&[]), None);
        let stray = |sql: &str, uses| Statement {
            fingerprint: 7,
            settings: vec![("TimeZone".to_owned(), "UTC".to_owned())].into(),
            ..statement(sql, uses)
        };
        // the stray session's statement is the most used one, the clients' settings cover more statements
        let records = compact(vec![stray("select 1", 36), stray("select 2", 2), statement("a", 35), statement("b", 30), statement("c", 1)], MAX_STATEMENTS);
        assert_eq!(records[0].fingerprint, 7);
        let (fp, settings) = leading_settings(&records).unwrap();
        assert_eq!((fp, settings), (records[1].fingerprint, records[1].settings.clone()));
        // as many statements: the more used group, then the earlier one
        let records = compact(vec![stray("select 1", 36), stray("select 2", 2), statement("a", 35), statement("b", 30)], MAX_STATEMENTS);
        assert_eq!(leading_settings(&records).unwrap().0, records[1].fingerprint);
        let records = vec![stray("select 1", 3), statement("a", 3)];
        assert_eq!(leading_settings(&records).unwrap().0, 7);
    }

    #[test]
    fn compaction_adds_uses_orders_and_caps() {
        let mut other = statement("select 1", 4);
        other.declared = vec![23];
        let records = vec![statement("select 1", 1), statement("select 2", 5), statement("select 1", 2), other.clone()];
        let out = compact(records.clone(), MAX_STATEMENTS);
        assert_eq!(out, vec![statement("select 2", 5), other.clone(), statement("select 1", 3)]);
        assert_eq!(compact(records, 2), vec![statement("select 2", 5), other]);
        let wide = "x".repeat(1 << 20);
        let many: Vec<Statement> = (0..80).map(|i| statement(&format!("select {i} -- {wide}"), 80 - i)).collect();
        let kept = compact(many, MAX_STATEMENTS);
        assert!(kept.len() < 64 && kept.len() > 56, "{} statements of 1 MiB under the size cap", kept.len());
        assert_eq!(kept[0].uses, 80);
    }

    #[test]
    fn the_writer_appends_counts_and_forgets() {
        let data = scratch("writer");
        let mut journal = Journal::new(&data);
        let (a, b) = (statement("select a", 0), statement("select b", 0));
        journal.used(5, 10, &a);
        journal.used(5, 10, &b);
        journal.used(5, 10, &b);
        journal.used(7, 10, &a);
        // New statements are on disk at once, repeated uses after a flush.
        assert_eq!(load(&data, 5, 10), vec![statement("select a", 1), statement("select b", 1)]);
        journal.flush();
        assert_eq!(load(&data, 5, 10), vec![statement("select b", 2), statement("select a", 1)]);
        assert_eq!(load(&data, 7, 10), vec![statement("select a", 1)]);
        let mut found = journals(&data);
        found.sort_unstable();
        assert_eq!(found, vec![(5, 10), (7, 10)]);

        // Another process start: the file's statements are known again.
        let mut journal = Journal::new(&data);
        journal.used(5, 10, &a);
        journal.forget(5, 10, &[b.key()]);
        assert_eq!(load(&data, 5, 10), vec![statement("select a", 2)]);
        journal.used(5, 10, &b);
        assert_eq!(load(&data, 5, 10), vec![statement("select a", 2), statement("select b", 1)]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(Path::new(&data).join(DIR).join("5.10")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn the_writer_repairs_a_damaged_file_and_survives_garbage() {
        let data = scratch("damage");
        let mut journal = Journal::new(&data);
        let (a, b, c) = (statement("select a", 0), statement("select b", 0), statement("select c", 0));
        journal.used(5, 10, &a);
        journal.used(5, 10, &b);
        let path = Path::new(&data).join(DIR).join("5.10");
        let mut bytes = std::fs::read(&path).unwrap();
        let n = bytes.len();
        bytes[n - 1] ^= 1;
        bytes.extend_from_slice(b"tail");
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(load(&data, 5, 10), vec![statement("select a", 1)]);

        let mut journal = Journal::new(&data);
        journal.used(5, 10, &c);
        // The damaged tail went before the append, so the new record is readable.
        assert_eq!(load(&data, 5, 10), vec![statement("select a", 1), statement("select c", 1)]);
        journal.used(5, 10, &b);
        assert_eq!(load(&data, 5, 10).len(), 3);

        std::fs::write(&path, b"garbage of no known kind").unwrap();
        assert!(load(&data, 5, 10).is_empty());
        let mut journal = Journal::new(&data);
        journal.used(5, 10, &a);
        assert_eq!(load(&data, 5, 10), vec![statement("select a", 1)]);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_full_journal_makes_room_for_new_statements() {
        let data = scratch("full");
        let mut journal = Journal::new(&data);
        for i in 0..MAX_STATEMENTS {
            journal.used(5, 10, &statement(&format!("select {i}"), 0));
        }
        journal.used(5, 10, &statement("select 0", 0));
        journal.used(5, 10, &statement("select new", 0));
        let kept = load(&data, 5, 10);
        assert_eq!(kept.len(), MAX_STATEMENTS - MAX_STATEMENTS / 8 + 1);
        assert_eq!(kept[0], statement("select 0", 2), "the used statement stayed");
        assert!(kept.iter().any(|st| st.sql == "select new"));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn arguments_round_trip_and_the_latest_stay() {
        let records = [bound("select $1", 3, b"\0\0\0\x01\0\0\0\x011"), statement("select 2", 1)];
        assert_eq!(parse(&image(&records), 5, 10), (records.to_vec(), true));
        // A record of a file written without the switch reads as before.
        assert_eq!(encode(5, 10, &statement("select 2", 1)).len() + 4 + 9, encode(5, 10, &bound("select 2", 1, b"123456789")).len());
        let merged = compact(vec![bound("select $1", 1, b"old"), statement("select $1", 1), bound("select $1", 1, b"new"), statement("select $1", 1)], 8);
        assert_eq!(merged, vec![bound("select $1", 4, b"new")]);
        // Arguments past the cap fail the record's check.
        let mut long = encode(5, 10, &bound("select $1", 1, &vec![7u8; MAX_ARGS + 1]));
        long.splice(0..0, MAGIC.iter().copied());
        assert_eq!(parse(&long, 5, 10), (Vec::new(), false));
    }

    #[test]
    fn the_writer_keeps_the_latest_arguments_only_on_request() {
        let data = scratch("args");
        let mut journal = Journal::keeping(&data, true);
        journal.used(5, 10, &bound("select a", 0, b"first"));
        journal.used(5, 10, &statement("select b", 0));
        assert_eq!(load(&data, 5, 10), vec![bound("select a", 1, b"first"), statement("select b", 1)]);
        // Other arguments are not another use; a use without arguments keeps the recorded ones.
        journal.rebound(5, 10, &bound("select a", 0, b"second"));
        journal.rebound(5, 10, &bound("select b", 0, b"b's"));
        journal.used(5, 10, &statement("select a", 0));
        journal.rebound(5, 10, &bound("select a", 0, &vec![1u8; MAX_ARGS + 1]));
        journal.flush();
        assert_eq!(load(&data, 5, 10), vec![bound("select a", 2, b"second"), bound("select b", 1, b"b's")]);
        // A statement first seen with too long arguments is recorded without them.
        journal.rebound(5, 10, &bound("select c", 0, &vec![1u8; MAX_ARGS + 1]));
        assert_eq!(load(&data, 5, 10)[2], statement("select c", 1));

        // A writer without the switch drops what the file held and records none.
        let mut journal = Journal::keeping(&data, false);
        journal.used(5, 10, &bound("select d", 0, b"never"));
        journal.rebound(5, 10, &bound("select a", 0, b"never"));
        journal.flush();
        let kept = load(&data, 5, 10);
        assert_eq!(kept.len(), 4);
        assert!(kept.iter().all(|st| st.args.is_none()), "{kept:?}");
        let _ = std::fs::remove_dir_all(&data);
    }

    // After a scrub every statement is known: the refill's arguments must reach the disk without a flush, which a
    // server stopped right after the refill never got.
    #[test]
    fn a_refill_after_a_scrub_records_arguments_without_a_flush() {
        let data = scratch("refill");
        let mut journal = Journal::keeping(&data, true);
        journal.used(5, 10, &bound("select a", 0, b"old-a"));
        journal.used(5, 10, &statement("select b", 0));
        journal.used(5, 10, &bound("select c", 0, b"old-c"));
        scrub_values(&data);
        assert!(load(&data, 5, 10).iter().all(|st| st.args.is_none()));

        // The next start, with arguments: the first use at Parse, the arguments at Execute.
        let mut journal = Journal::keeping(&data, true);
        journal.used(5, 10, &statement("select a", 0));
        journal.rebound(5, 10, &bound("select a", 0, b"new-a"));
        journal.used(5, 10, &bound("select b", 0, b"new-b"));
        // No flush: the process ends here.
        assert_eq!(
            load(&data, 5, 10),
            vec![bound("select a", 1, b"new-a"), bound("select b", 1, b"new-b"), statement("select c", 1)]
        );
        drop(journal);

        // Later arguments wait for a flush and win over the appended ones.
        let mut journal = Journal::keeping(&data, true);
        journal.rebound(5, 10, &bound("select a", 0, b"newer-a"));
        assert_eq!(load(&data, 5, 10)[0], bound("select a", 1, b"new-a"));
        journal.flush();
        assert_eq!(load(&data, 5, 10)[0], bound("select a", 1, b"newer-a"));
        journal.rebound(5, 10, &bound("select a", 0, b"newest-a"));
        journal.flush();
        assert_eq!(load(&data, 5, 10)[0], bound("select a", 1, b"newest-a"));

        // Without the switch nothing is appended.
        let mut journal = Journal::keeping(&data, false);
        journal.rebound(5, 10, &bound("select c", 0, b"never"));
        journal.used(5, 10, &bound("select c", 0, b"never"));
        let bytes = std::fs::read(Path::new(&data).join(DIR).join(file_name(5, 10))).unwrap();
        assert!(!holds(&bytes, b"never") && !holds(&bytes, b"new"));
        let _ = std::fs::remove_dir_all(&data);
    }

    fn holds(bytes: &[u8], value: &[u8]) -> bool {
        bytes.windows(value.len()).any(|w| w == value)
    }

    #[test]
    fn a_start_without_the_switch_leaves_no_value_on_disk() {
        let data = scratch("scrub");
        let dir = Path::new(&data).join(DIR);
        let mut journal = Journal::keeping(&data, true);
        journal.used(5, 10, &bound("select a", 0, b"secret-a"));
        journal.used(6, 10, &statement("select b", 0));
        // A journal whose (database, role) never connects again is scrubbed too.
        journal.used(7, 11, &bound("select c", 0, b"secret-c"));
        std::fs::write(dir.join("5.10.tmp"), b"secret-t").unwrap();
        std::fs::write(dir.join(marker_name(5, 10)), [0u8; 9]).unwrap();
        let untouched = std::fs::read(dir.join(file_name(6, 10))).unwrap();
        scrub_values(&data);
        assert_eq!(load(&data, 5, 10), vec![statement("select a", 1)]);
        assert_eq!(load(&data, 7, 11), vec![statement("select c", 1)]);
        assert_eq!(std::fs::read(dir.join(file_name(6, 10))).unwrap(), untouched, "a journal without values stays");
        assert!(!dir.join("5.10.tmp").exists());
        assert!(!dir.join(marker_name(5, 10)).exists());
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            assert!(!holds(&std::fs::read(e.path()).unwrap(), b"secret-"), "{:?}", e.path());
        }
        // A damaged journal is written again whole up to its damage, without values.
        let mut image = std::fs::read(dir.join(file_name(5, 10))).unwrap();
        image.extend_from_slice(&encode(5, 10, &bound("select d", 1, b"secret-d"))[..20]);
        std::fs::write(dir.join(file_name(5, 10)), &image).unwrap();
        scrub_values(&data);
        assert_eq!(parse(&std::fs::read(dir.join(file_name(5, 10))).unwrap(), 5, 10), (vec![statement("select a", 1)], true));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_bind_left_marked_by_a_crash_loses_its_arguments() {
        let data = scratch("mark");
        let path = Path::new(&data).join(DIR).join(marker_name(5, 10));
        let mut journal = Journal::keeping(&data, true);
        journal.used(5, 10, &bound("select a", 0, b"crashes"));
        journal.used(5, 10, &bound("select b", 0, b"fine"));
        let key = statement("select a", 0).key();

        let (mark, left) = Replaying::open(&data, 5, 10);
        assert_eq!(left, None);
        let mut mark = mark.expect("a mark");
        assert!(mark.mark(key));
        // The server crashed binding it: the mark stays.
        drop(mark);
        let (mark, left) = Replaying::open(&data, 5, 10);
        assert_eq!(left, Some(key));
        assert!(journal.strip(5, 10, &[key]));
        assert_eq!(load(&data, 5, 10), vec![statement("select a", 1), bound("select b", 1, b"fine")]);
        // A bind that ended, either way, leaves nothing to drop; a finished replay no mark.
        let mut mark = mark.expect("a mark");
        assert!(mark.mark(key) && mark.clear());
        drop(mark);
        let (mark, left) = Replaying::open(&data, 5, 10);
        assert_eq!(left, None);
        mark.expect("a mark").finish();
        assert!(!path.exists());

        // A link in the mark's place is neither read nor written through.
        #[cfg(unix)]
        {
            let target = Path::new(&data).join("elsewhere");
            let mut frame = key.to_le_bytes().to_vec();
            frame.push(1);
            std::fs::write(&target, &frame).unwrap();
            std::os::unix::fs::symlink(&target, &path).unwrap();
            let (mark, left) = Replaying::open(&data, 5, 10);
            assert_eq!(left, None);
            assert!(mark.expect("a mark").mark(7));
            assert_eq!(std::fs::read(&target).unwrap(), frame);
            assert!(std::fs::symlink_metadata(&path).unwrap().file_type().is_file());
        }
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_rewrite_never_writes_through_a_left_temporary_file() {
        let data = scratch("tmp");
        let dir = Path::new(&data).join(DIR);
        std::fs::create_dir_all(&dir).unwrap();
        let tmp = dir.join(format!("{}.tmp", file_name(5, 10)));
        std::fs::write(&tmp, b"stale").unwrap();
        write_file(&dir, 5, 10, &[statement("select a", 1)]).unwrap();
        assert!(!tmp.exists());
        assert_eq!(load(&data, 5, 10), vec![statement("select a", 1)]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let target = Path::new(&data).join("target");
            std::fs::write(&target, b"untouched").unwrap();
            std::os::unix::fs::symlink(&target, &tmp).unwrap();
            write_file(&dir, 5, 10, &[statement("select b", 1)]).unwrap();
            assert_eq!(std::fs::read(&target).unwrap(), b"untouched");
            assert!(std::fs::symlink_metadata(&tmp).is_err());
            assert_eq!(load(&data, 5, 10), vec![statement("select b", 1)]);
            let mode = std::fs::metadata(dir.join(file_name(5, 10))).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&data);
    }
}
