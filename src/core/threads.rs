//! The conversation store: one JSONL file per thread under
//! `~/.yak/threads/<ulid>.jsonl`, one turn object per line. Resume is
//! a thread id reopens the file, nothing else.

use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::config;
use crate::providers::Msg;

/// Depth per turn: an implicit parent continues the previous line at its
/// depth; an explicit parent starts a branch one level under that parent.
/// Every turn of the file gets a depth, so the whole tree renders.
pub(crate) fn tree_depths(turns: &[StoredTurn]) -> Vec<usize> {
    let mut by_id = std::collections::HashMap::new();
    for (i, t) in turns.iter().enumerate() {
        by_id.insert(t.id.as_str(), i);
    }
    let mut depths = vec![0usize; turns.len()];
    for i in 0..turns.len() {
        depths[i] = match &turns[i].parent {
            None => i.checked_sub(1).map(|p| depths[p]).unwrap_or(0),
            Some(parent) => match by_id.get(parent.as_str()) {
                Some(&p) if p < i => depths[p] + 1,
                // an edge chain_indices would refuse; the tree view is not
                // the place to fail, so a bad edge sits at the top level
                _ => 0,
            },
        };
    }
    depths
}

/// The on-disk turn format this binary writes and reads. The stamp lives on
/// every stored line; a line without one (written before versioning
/// existed) reads as version 0. A higher number on read means a newer yak
/// wrote the thread — refused loudly, never guessed at. Version 2 added the
/// optional `parent` field that turns a thread into a tree (a `/tree` jump
/// appends a branched turn instead of rewriting the file).
pub const THREAD_FORMAT_VERSION: u32 = 2;

/// `skip_serializing_if` for the version stamp: version 0 stays absent so
/// pre-versioning lines keep their exact shape.
fn v_is_zero(v: &u32) -> bool {
    *v == 0
}

/// One round's token usage as the transcript keeps it, positional because a
/// thread file is one long line per turn: `[input, output]` on lines written
/// before the cache counts were kept, `[input, output, cached, cached_write]`
/// since. The short form still reads — a transcript must not fail loudly over
/// a field it predates — and the split is what a resumed session's cache
/// figure needs, `input` folding the cached reads in as the wire reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct TurnUsage {
    pub input: u64,
    pub output: u64,
    pub cached: u64,
    pub cached_write: u64,
}

impl From<crate::core::http::Usage> for TurnUsage {
    fn from(u: crate::core::http::Usage) -> TurnUsage {
        TurnUsage {
            input: u.input,
            output: u.output,
            cached: u.cached,
            cached_write: u.cached_write,
        }
    }
}

impl From<TurnUsage> for crate::core::http::Usage {
    fn from(u: TurnUsage) -> crate::core::http::Usage {
        crate::core::http::Usage {
            input: u.input,
            output: u.output,
            cached: u.cached,
            cached_write: u.cached_write,
            reasoning: None,
            cache_reported: u.cached > 0 || u.cached_write > 0,
        }
    }
}

impl Serialize for TurnUsage {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        [self.input, self.output, self.cached, self.cached_write].serialize(s)
    }
}

impl<'de> Deserialize<'de> for TurnUsage {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<TurnUsage, D::Error> {
        let fields = Vec::<u64>::deserialize(d)?;
        match fields[..] {
            [input, output] => Ok(TurnUsage {
                input,
                output,
                ..TurnUsage::default()
            }),
            [input, output, cached, cached_write] => Ok(TurnUsage {
                input,
                output,
                cached,
                cached_write,
            }),
            _ => Err(serde::de::Error::invalid_length(
                fields.len(),
                &"[input, output] or [input, output, cached, cached_write]",
            )),
        }
    }
}

/// One completed turn, appended as a single JSON line.
#[derive(Serialize, Deserialize, Debug)]
pub struct StoredTurn {
    /// storage-format stamp: [`THREAD_FORMAT_VERSION`] at write time, 0 on
    /// lines written before versioning existed
    #[serde(default, skip_serializing_if = "v_is_zero")]
    pub v: u32,
    /// turn id (ulid)
    pub id: String,
    /// the turn this one continues, when it does not simply follow the
    /// previous line: the tree edge a `/tree` jump creates. Absent on every
    /// turn of a linear thread (and on the first turn of any thread — its
    /// parent would be nothing). The active branch of a thread is the last
    /// line walked back along these edges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// `db::now_turn_datetime()`
    pub ts: String,
    /// "agent" or "prompt" — provenance for the logs list
    pub mode: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// system prompt, present on the first turn only
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    /// first user text of the round (for list previews and prompt resume)
    #[serde(default)]
    pub prompt: String,
    /// final assistant text (empty when the round ended mid-tools)
    #[serde(default)]
    pub response: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TurnUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    #[serde(default)]
    pub options: Vec<(String, String)>,
    /// the full wire messages of the round (agent replay fidelity)
    pub messages: Vec<Msg>,
}

impl StoredTurn {
    /// Signed final answers stay in messages as well as the response field.
    pub fn has_stored_response(&self) -> bool {
        matches!(self.messages.last(), Some(Msg::Assistant {text, tool_calls, ..}) if tool_calls.is_empty() && text == &self.response)
    }
}

/// One row of the browser list.
#[derive(Clone)]
pub struct ThreadSummary {
    pub id: String,
    /// turn lines seen by the summary scan. Exact when [`Self::turns_exact`];
    /// a lower bound otherwise, because the scan reads only a thread's tail.
    pub turns: usize,
    /// the count covers the whole file — it was small enough to read entire
    pub turns_exact: bool,
    pub last: String,
    /// what the list row quotes: the newest prompt in the scanned tail, else
    /// the newest answer's first line
    pub preview: String,
    /// working directory of the thread's last turn, when recorded
    pub cwd: Option<String>,
    /// model of the thread's last turn, when recorded
    pub model: Option<String>,
    /// the hand-set display name, when one was recorded (`agent::names`)
    pub name: Option<String>,
}

/// True when two recorded working directories name the same place.
fn same_dir(a: &str, b: &str) -> bool {
    Path::new(a) == Path::new(b)
}

/// The window one summary reads before growing. A thread's rows all come off
/// the end — the newest timestamp, the last turn's cwd, the preview — and a
/// short read covers a typical turn line several times over, while reading and
/// parsing a 256 KB window per thread is what a list of a few hundred threads
/// actually pays. This is only the first read: [`Store::summarize_window`]
/// grows it (as far as [`SUMMARY_TAIL`]) when the window stops mid-line,
/// because one turn carrying a big tool result can be tens of KB on its own.
/// It never grows for anything else — a task buried under megabytes of tool
/// rounds is beyond any bounded tail, and the last answer identifies the
/// conversation just as well.
const SUMMARY_TAIL_SHORT: u64 = 16 * 1024;

/// The furthest a summary window grows: past it the turn count is a lower
/// bound (the list shows `N+`) rather than a full read per row.
const SUMMARY_TAIL: u64 = 256 * 1024;

/// A window holding fewer turn lines than this buys one growth step: a thread
/// whose turns each carry a large tool result fits only a line or two in the
/// short window, and `1+ turns` on a long conversation reads as a broken row.
/// Growth stays bounded by [`SUMMARY_TAIL`].
const MIN_COUNTED_TURNS: usize = 8;

/// The only fields a list row reads off a turn line. Parsing the whole
/// [`StoredTurn`] would materialize every message of every turn in the window
/// — tens of megabytes of JSON for one preview line across a thread directory
/// — so the scan lets serde skip the rest (`messages` above all) without
/// allocating it.
#[derive(Deserialize)]
struct TailTurn {
    /// required, so something that is not a turn line (a hand-edited object with
    /// none of these fields) does not parse as a turn that is empty everywhere
    ts: String,
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    response: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    cwd: Option<String>,
}

/// Scan summary bytes: the turn lines they hold, the newest turn that
/// parses, and the newest prompt-bearing turn. Pieces are split on the
/// newline byte, which UTF-8 never carries inside a character, so every
/// complete piece is valid JSON-carrying text; the first piece of a window
/// that starts mid-line is a fragment — counted (it is the tail of a real
/// turn) but never parseable. A torn final line fails to parse and the
/// scan falls back to the line before it, as `read_thread` does.
fn summary_from_tail(bytes: &[u8]) -> (usize, Option<TailTurn>, Option<String>) {
    let mut turns = 0usize;
    let mut last: Option<TailTurn> = None;
    let mut prompt: Option<String> = None;
    for line in bytes.split(|&b| b == b'\n') {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        turns += 1;
        if let Ok(text) = std::str::from_utf8(line)
            && let Ok(turn) = serde_json::from_str::<TailTurn>(text)
        {
            // the newest prompt wins; a tool round's empty prompt keeps the
            // older task text standing
            if !turn.prompt.is_empty() {
                prompt = Some(turn.prompt.clone());
            }
            last = Some(turn);
        }
    }
    (turns, last, prompt)
}

/// The thread-file store. A thin handle over a directory; every method
/// opens what it needs and lets errors surface as `Result<_, String>`.
#[derive(Clone)]
pub struct Store {
    dir: PathBuf,
}

/// Version of the holder record stored inside `threads/<id>.lock`.
const THREAD_LOCK_VERSION: u32 = 1;
const THREAD_LOCK_KIND: &str = "yak-thread-lock";
const THREAD_LOCK_RECORD_MAX: usize = 4096;
const THREAD_LOCK_ATTEMPTS: usize = 64;

/// The diagnostic record a live writer leaves in its lock sidecar. It names
/// the process (PID plus an OS-specific start token so a reused PID is never
/// mistaken for the same process), the conversation (`thread`) and this lock
/// acquisition (`session`/`token`). The OS lock on the sidecar is still the
/// only authority for liveness: none of these fields may be used alone to
/// steal or delete a lock. `proc_start` is `None` when the platform could
/// not provide it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadLockRecord {
    pub kind: String,
    pub v: u32,
    pub pid: u32,
    pub proc_start: Option<String>,
    pub thread: String,
    pub session: String,
    pub token: String,
    pub acquired_at: String,
}

/// Result of one startup orphan-lock sweep. `kept_active` locks belong to
/// live instances; `kept_unknown` are malformed/unknown-format/future files
/// the sweep refused to interpret; `skipped` could not be
/// opened/verified/locked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LockCleanupReport {
    pub removed_v1: usize,
    pub removed_legacy: usize,
    pub kept_active: usize,
    pub kept_unknown: usize,
    pub skipped: usize,
}

/// Exclusive writer ownership for one thread id, held in `threads/<id>.lock`.
/// The OS lock is taken first, then the open handle is checked to still be
/// the file at that path (unlink-while-locked is what makes cleanup safe).
/// Dropping removes this acquisition's sidecar while still holding the lock,
/// then unlocks; a process killed before that leaves an orphan sidecar that
/// [`Store::cleanup_stale_locks`] recognizes and removes on a later start.
/// Advisory: cooperation comes from every yak writer going through
/// [`Store::lock_thread`].
#[derive(Debug)]
pub struct ThreadLock {
    file: fs::File,
    path: PathBuf,
    id: String,
    #[allow(dead_code)]
    session: String,
    token: String,
}

#[allow(dead_code)]
impl ThreadLock {
    /// The thread id this lock owns.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The per-acquisition session identifier recorded in the sidecar.
    pub fn session_id(&self) -> &str {
        &self.session
    }

    /// The record currently stored in this lock's sidecar, if it is still
    /// this acquisition's own recognized v1 record.
    pub fn record(&self) -> Option<ThreadLockRecord> {
        let record = parse_lock_record(&read_lock_bytes(&self.file)?)?;
        (record.token == self.token && record.thread == self.id).then_some(record)
    }

    /// True while the path still names the file this handle locked and the
    /// sidecar still carries this acquisition's token. Only then may drop
    /// remove the path: a replaced/re-used path belongs to someone else.
    fn still_ours(&self) -> bool {
        let (Some(held), Some(on_disk)) = (
            crate::platform::file_identity(&self.file),
            crate::platform::path_file_identity(&self.path),
        ) else {
            return false;
        };
        if held != on_disk {
            return false;
        }
        matches!(
            read_lock_bytes(&self.file).and_then(|bytes| parse_lock_record(&bytes)),
            Some(record) if record.token == self.token && record.thread == self.id
        )
    }
}

impl Drop for ThreadLock {
    fn drop(&mut self) {
        // Best effort, in this order: unlink while the OS lock is still held,
        // then unlock/close. Unlocking first would let another instance take
        // the old inode while we delete the path out from under it.
        if self.still_ours() {
            let _ = fs::remove_file(&self.path);
        }
        let _ = crate::platform::unlock_thread_file(&self.file);
    }
}

/// Read the raw sidecar bytes from the open handle, capped one byte past the
/// largest valid record so an oversized file is detectable. A read error is
/// `None` (callers treat it conservatively, never as proof of an orphan).
fn read_lock_bytes(file: &fs::File) -> Option<Vec<u8>> {
    let mut reader = file;
    reader.seek(SeekFrom::Start(0)).ok()?;
    let mut bytes = Vec::new();
    if reader
        .take(THREAD_LOCK_RECORD_MAX as u64 + 1)
        .read_to_end(&mut bytes)
        .is_ok()
    {
        return Some(bytes);
    }
    None
}

/// Parse a recognized v1 holder record. Empty, oversized, malformed, unknown
/// kind or future versions all return `None` and are treated conservatively.
fn parse_lock_record(bytes: &[u8]) -> Option<ThreadLockRecord> {
    if bytes.is_empty() || bytes.len() > THREAD_LOCK_RECORD_MAX {
        return None;
    }
    let record: ThreadLockRecord = serde_json::from_slice(bytes).ok()?;
    if record.kind != THREAD_LOCK_KIND
        || record.v != THREAD_LOCK_VERSION
        || record.thread.is_empty()
        || record.session.is_empty()
        || record.token.is_empty()
    {
        return None;
    }
    Some(record)
}

/// The old sidecar format was exactly an empty 0-byte file (written by older
/// yak builds). Only whitespace counts: anything else is unknown, not legacy.
fn is_legacy_empty_lock(bytes: &[u8]) -> bool {
    bytes.len() <= THREAD_LOCK_RECORD_MAX && bytes.iter().all(u8::is_ascii_whitespace)
}

/// Write our record in place through the already-locked handle. Never
/// rename/replace: the lock belongs to this inode.
fn write_lock_record(file: &mut fs::File, record: &ThreadLockRecord) -> Result<(), String> {
    let mut bytes = serde_json::to_vec(record).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    if bytes.len() > THREAD_LOCK_RECORD_MAX {
        return Err("thread lock record is too large".to_string());
    }
    file.set_len(0).map_err(|e| e.to_string())?;
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    file.write_all(&bytes).map_err(|e| e.to_string())?;
    file.flush().map_err(|e| e.to_string())?;
    Ok(())
}

fn busy_lock_message(id: &str, holder: Option<&ThreadLockRecord>) -> String {
    match holder {
        Some(holder) => format!(
            "thread {id} is already in use by another yak process \
             (pid={}, session={}, acquired_at={})",
            holder.pid, holder.session, holder.acquired_at
        ),
        None => format!("thread {id} is already in use by another yak process"),
    }
}

fn open_lock_file(path: &Path) -> std::io::Result<fs::File> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

/// Windows reports a DELETE_PENDING sidecar as access denied or a sharing
/// violation while the previous holder's handle is still closing. That is
/// contention, not a dead or corrupt lock: retry briefly before failing.
fn lock_file_race(error: &std::io::Error) -> bool {
    cfg!(windows)
        && (error.kind() == std::io::ErrorKind::PermissionDenied
            || matches!(error.raw_os_error(), Some(5 | 32 | 33)))
}

/// The session-name table that lives beside the threads: one JSON object
/// mapping thread ids to display names (see `agent::names`).
pub fn names_path() -> std::path::PathBuf {
    config::threads_dir().join("thread-names.json")
}

/// Per-thread preferences (thinking effort and future conversation-scoped
/// settings) beside the threads store; see `agent::thread_prefs`.
pub fn prefs_path() -> std::path::PathBuf {
    config::threads_dir().join("thread-prefs.json")
}

impl Store {
    /// The default store under the user directory.
    pub fn open() -> Result<Store, String> {
        Store::open_path(&config::threads_dir())
    }

    pub fn open_path(path: &Path) -> Result<Store, String> {
        crate::core::fsx::create_private_dir_all(path)
            .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
        Ok(Store {
            dir: path.to_path_buf(),
        })
    }

    /// The directory holding this store's thread files. The `usage` sidecars
    /// are derived from it so a store rooted in a scratch/custom directory
    /// keeps its accounting beside its own data rather than in the shared
    /// user directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Claim exclusive writer ownership of `id`. Returns a loud error when
    /// another live yak process already holds the thread, so two processes
    /// never append rounds to the same conversation concurrently. The sidecar
    /// records this process and session for diagnostics; liveness itself is
    /// always the OS lock, never the recorded PID or timestamps.
    pub fn lock_thread(&self, id: &str) -> Result<ThreadLock, String> {
        if id.is_empty() || id.contains(['/', '\\']) || id.contains("..") {
            return Err(format!("invalid thread id for locking: {id:?}"));
        }
        let path = self.dir.join(format!("{id}.lock"));
        for attempt in 0..THREAD_LOCK_ATTEMPTS {
            let file = match open_lock_file(&path) {
                Ok(file) => file,
                Err(error) if lock_file_race(&error) && attempt + 1 < THREAD_LOCK_ATTEMPTS => {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                    continue;
                }
                Err(error) => {
                    return Err(format!(
                        "cannot open thread lock {}: {error}",
                        path.display()
                    ));
                }
            };
            match crate::platform::try_lock_thread_file(&file) {
                Ok(crate::platform::LockAttempt::Acquired) => {
                    // We hold the lock on `file`; only proceed if the path
                    // still names that same inode/file index. A waiter that
                    // woke up on an already-unlinked inode must retry.
                    let same_file = matches!(
                        (
                            crate::platform::file_identity(&file),
                            crate::platform::path_file_identity(&path),
                        ),
                        (Some(held), Some(on_disk)) if held == on_disk
                    );
                    if !same_file {
                        let _ = crate::platform::unlock_thread_file(&file);
                        continue;
                    }
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        // Tighten an inherited old sidecar without following
                        // a symlink: the path has been verified as this file.
                        let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
                    }
                    let session = crate::core::db::ulid();
                    let token = crate::core::db::ulid();
                    let record = ThreadLockRecord {
                        kind: THREAD_LOCK_KIND.to_string(),
                        v: THREAD_LOCK_VERSION,
                        pid: std::process::id(),
                        proc_start: crate::platform::current_process_start_time(),
                        thread: id.to_string(),
                        session: session.clone(),
                        token: token.clone(),
                        acquired_at: crate::core::db::now_turn_datetime(),
                    };
                    let mut file = file;
                    if let Err(error) = write_lock_record(&mut file, &record) {
                        let _ = crate::platform::unlock_thread_file(&file);
                        return Err(format!(
                            "cannot record thread lock {}: {error}",
                            path.display()
                        ));
                    }
                    return Ok(ThreadLock {
                        file,
                        path,
                        id: id.to_string(),
                        session,
                        token,
                    });
                }
                Ok(crate::platform::LockAttempt::Busy) => {
                    // best effort: a contending process may be unable to
                    // read the record (e.g. a non-cooperating whole-file
                    // lock); fall back to the generic busy message.
                    let holder = read_lock_bytes(&file).and_then(|b| parse_lock_record(&b));
                    return Err(busy_lock_message(id, holder.as_ref()));
                }
                Err(error) => {
                    return Err(format!("cannot lock thread {id}: {error}"));
                }
            }
        }
        Err(format!(
            "cannot lock thread {id}: lock file kept changing while acquiring"
        ))
    }

    /// Startup sweep for sidecars whose writer is gone. The OS lock decides
    /// liveness: a lock we cannot acquire is active and is never touched; a
    /// lock we do acquire is first checked against its path identity, then
    /// removed only when it holds a recognized v1 record or is the legacy
    /// empty format. Unknown, damaged and future-version files are left
    /// untouched and reported. Only top-level regular `*.lock` files are
    /// considered; thread JSONL files are never opened or removed here.
    pub fn cleanup_stale_locks(&self) -> LockCleanupReport {
        let mut report = LockCleanupReport::default();
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return report;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("lock") {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                report.skipped += 1;
                continue;
            };
            if !meta.file_type().is_file() {
                // directories, symlinks and other non-regular entries: leave.
                report.skipped += 1;
                continue;
            }
            let file = match fs::OpenOptions::new().read(true).write(true).open(&path) {
                Ok(file) => file,
                Err(_) => {
                    report.skipped += 1;
                    continue;
                }
            };
            match crate::platform::try_lock_thread_file(&file) {
                Ok(crate::platform::LockAttempt::Busy) => {
                    report.kept_active += 1;
                    continue;
                }
                Ok(crate::platform::LockAttempt::Acquired) => {}
                Err(_) => {
                    report.skipped += 1;
                    continue;
                }
            }
            let same_file = matches!(
                (
                    crate::platform::file_identity(&file),
                    crate::platform::path_file_identity(&path),
                ),
                (Some(held), Some(on_disk)) if held == on_disk
            );
            if !same_file {
                let _ = crate::platform::unlock_thread_file(&file);
                report.skipped += 1;
                continue;
            }
            enum Removal {
                V1,
                Legacy,
            }
            let removal = match read_lock_bytes(&file) {
                None => None,
                Some(bytes) if is_legacy_empty_lock(&bytes) => Some(Removal::Legacy),
                Some(bytes) => parse_lock_record(&bytes).map(|_| Removal::V1),
            };
            match removal {
                Some(kind) => {
                    if fs::remove_file(&path).is_ok() {
                        match kind {
                            Removal::V1 => report.removed_v1 += 1,
                            Removal::Legacy => report.removed_legacy += 1,
                        }
                    } else {
                        report.skipped += 1;
                    }
                }
                None => report.kept_unknown += 1,
            }
            let _ = crate::platform::unlock_thread_file(&file);
        }
        report
    }

    fn thread_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.jsonl"))
    }

    /// Append a turn; a None/empty thread id starts a fresh thread. Returns
    /// the thread id the turn landed in.
    pub fn append_turn(
        &self,
        thread_id: Option<&str>,
        turn: &StoredTurn,
    ) -> Result<String, String> {
        let id = match thread_id {
            Some(id) if !id.is_empty() => id.to_string(),
            _ => crate::core::db::ulid(),
        };
        let path = self.thread_path(&id);
        let mut opts = fs::OpenOptions::new();
        opts.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // 0600 on creation: a conversation transcript is as private as
            // the config (keys) and the input history, and only exists once
            // created here
            opts.mode(0o600);
        }
        let mut f = opts
            .open(&path)
            .map_err(|e| format!("cannot write thread {id}: {e}"))?;
        let mut line = serde_json::to_string(turn).map_err(|e| e.to_string())?;
        line.push('\n');
        // one write() under O_APPEND is atomic: concurrent processes can
        // append to the same thread without interleaving a line
        let bytes = line.as_bytes();
        let written = f
            .write(bytes)
            .map_err(|e| format!("cannot write thread {id}: {e}"))?;
        if written != bytes.len() {
            return Err(format!("short write on thread {id}"));
        }
        Ok(id)
    }

    /// Read every turn of a thread, oldest first. Two strict
    /// disciplines: a corrupt line mid-file fails loudly (silently dropping
    /// a turn would break tool-call pairing on resume), while a torn final
    /// line — an append interrupted by a crash — is the one bounded repair:
    /// dropped, with a warning. A format version newer than this binary
    /// writes is refused with the upgrade path named.
    pub fn read_thread(&self, id: &str) -> Result<Vec<StoredTurn>, String> {
        let path = self.thread_path(id);
        let file = fs::File::open(&path).map_err(|e| format!("cannot read thread {id}: {e}"))?;
        // stream one line at a time: resume should not need two copies of a
        // long transcript (the whole file plus a vector of its line slices)
        let mut reader = BufReader::new(file);
        let mut turns = Vec::new();
        let mut raw = Vec::new();
        let mut numbered = 0usize;
        loop {
            raw.clear();
            let read = reader
                .read_until(b'\n', &mut raw)
                .map_err(|e| format!("cannot read thread {id}: {e}"))?;
            if read == 0 {
                break;
            }
            numbered += 1;
            let Ok(line) = std::str::from_utf8(&raw) else {
                return Err(format!(
                    "cannot read thread {id}: line {numbered} is not valid UTF-8"
                ));
            };
            if line.trim().is_empty() {
                continue;
            }
            let turn: StoredTurn = match serde_json::from_str(line) {
                Ok(t) => t,
                Err(e) => {
                    // a torn final line is the one bounded repair; the
                    // previous chain survives whole
                    if reader.fill_buf().map(|b| b.is_empty()).unwrap_or(true) {
                        eprintln!(
                            "Warning: thread {id}: repaired unsealed tail — dropped the incomplete \
                             last line ({e})"
                        );
                        break;
                    }
                    return Err(format!(
                        "thread {id}: corrupt turn on line {numbered} ({e}) — refusing a damaged thread"
                    ));
                }
            };
            if turn.v > THREAD_FORMAT_VERSION {
                return Err(format!(
                    "thread {id}: format v{} is newer than this yak (writes \
                     v{THREAD_FORMAT_VERSION}); upgrade yak to resume it",
                    turn.v
                ));
            }
            turns.push(turn);
        }
        Ok(turns)
    }

    /// The newest thread id by file mtime, restricted to `cwd` when given.
    /// The scoped walk reads each thread file once (for its directory) and
    /// then only stats them.
    pub fn latest_thread(&self, cwd: Option<&str>) -> Result<Option<String>, String> {
        let local: Option<HashSet<String>> = cwd.map(|cwd| {
            self.summaries()
                .into_iter()
                .filter(|t| t.cwd.as_deref().is_some_and(|c| same_dir(c, cwd)))
                .map(|t| t.id)
                .collect()
        });
        let mut best: Option<(std::time::SystemTime, String)> = None;
        for entry in self.entries()? {
            let Ok(meta) = entry.metadata() else { continue };
            let Ok(m) = meta.modified() else { continue };
            if best.as_ref().is_some_and(|(t, _)| m <= *t) {
                continue;
            }
            let Ok(id) = entry_id(&entry) else { continue };
            if local.as_ref().is_some_and(|local| !local.contains(&id)) {
                continue;
            }
            best = Some((m, id));
        }
        Ok(best.map(|(_, id)| id))
    }

    /// Resolve a full id or an unambiguous prefix. When a prefix matches
    /// several threads, one that ran in `cwd` wins; None = no match or
    /// ambiguous (the caller prints the combined message).
    pub fn resolve_thread(
        &self,
        prefix: &str,
        cwd: Option<&str>,
    ) -> Result<Option<String>, String> {
        let mut hits: Vec<String> = Vec::new();
        for entry in self.entries()? {
            let Ok(id) = entry_id(&entry) else { continue };
            if id == prefix {
                return Ok(Some(id));
            }
            if id.starts_with(prefix) {
                hits.push(id);
            }
        }
        if hits.len() <= 1 {
            return Ok(hits.into_iter().next());
        }
        if let Some(cwd) = cwd {
            let local: Vec<String> = hits
                .iter()
                .filter(|id| self.ran_in_dir(id, cwd))
                .cloned()
                .collect();
            if local.len() == 1 {
                return Ok(local.into_iter().next());
            }
        }
        Ok(None)
    }

    /// True when the thread's last turn ran in `cwd`.
    fn ran_in_dir(&self, id: &str, cwd: &str) -> bool {
        self.summarize(id)
            .and_then(|t| t.cwd)
            .is_some_and(|c| same_dir(&c, cwd))
    }

    /// Every thread whose id equals or starts with `prefix`, newest first —
    /// the candidate list behind an ambiguous `/resume <prefix>`, and what
    /// `yak threads <prefix>` would show.
    pub fn threads_matching(&self, prefix: &str) -> Vec<ThreadSummary> {
        let mut out: Vec<ThreadSummary> = self
            .summaries()
            .into_iter()
            .filter(|t| t.id.starts_with(prefix))
            .collect();
        out.sort_by(|a, b| b.last.cmp(&a.last));
        out
    }

    /// Recent threads, newest first (by last-turn timestamp), capped at
    /// `limit`. A `limit` of `usize::MAX` lists everything; `cwd` restricts
    /// the list to conversations that ran in that directory.
    pub fn recent_threads(&self, limit: usize, cwd: Option<&str>) -> Vec<ThreadSummary> {
        let mut all = self.summaries();
        all.retain(|t| match cwd {
            Some(cwd) => t.cwd.as_deref().is_some_and(|c| same_dir(c, cwd)),
            None => true,
        });
        all.sort_by(|a, b| b.last.cmp(&a.last));
        all.truncate(limit);
        all
    }

    /// Every thread, unsorted. Reads each file's tail only — the newest
    /// turn, its cwd and the preview prompt all sit at the end — so the
    /// lists stay cheap however long the conversations grow.
    pub fn summaries(&self) -> Vec<ThreadSummary> {
        let Ok(entries) = self.entries() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries {
            let Ok(id) = entry_id(&entry) else { continue };
            if let Some(summary) = self.summarize(&id) {
                out.push(summary);
            }
        }
        out
    }

    fn summarize(&self, id: &str) -> Option<ThreadSummary> {
        self.summarize_window(id, None)
    }

    /// The fixed-window form the tests drive; production always grows.
    #[cfg(test)]
    fn summarize_tail(&self, id: &str, cap: u64) -> Option<ThreadSummary> {
        self.summarize_window(id, Some(cap))
    }

    /// Summarize from the file's tail: a short window read forward from
    /// `window` bytes before the end. `cap` fixes the window (the tests drive
    /// it); the list path passes `None` and starts at [`SUMMARY_TAIL_SHORT`],
    /// growing up to [`SUMMARY_TAIL`] while the window ends mid-line, holds no
    /// turn at all, or counts fewer than [`MIN_COUNTED_TURNS`] — one turn
    /// carrying a big tool result can be tens of KB on its own, so a fixed
    /// small window would leave whole threads with nothing to quote. A file
    /// smaller than the window is read entire and its turn count is exact; a
    /// larger one gives a bound.
    fn summarize_window(&self, id: &str, cap: Option<u64>) -> Option<ThreadSummary> {
        let path = self.thread_path(id);
        let mut file = fs::File::open(&path).ok()?;
        let total = file.metadata().ok()?.len();
        let max = cap.unwrap_or(SUMMARY_TAIL).min(total);
        let mut window = cap.unwrap_or(SUMMARY_TAIL_SHORT).min(max);
        let (start, turns, last, prompt) = loop {
            let start = total - window;
            file.seek(SeekFrom::Start(start)).ok()?;
            let mut bytes = Vec::with_capacity(window as usize);
            file.read_to_end(&mut bytes).ok()?;
            // a window that stops mid-line hides the newest turn behind a
            // fragment of itself: grow until one whole turn line fits
            let whole = bytes.last().is_none_or(|&b| b == b'\n');
            let (turns, last, prompt) = summary_from_tail(&bytes);
            if (!whole || last.is_none() || turns < MIN_COUNTED_TURNS) && window < max {
                window = (window * 4).min(max);
                continue;
            }
            break (start, turns, last, prompt);
        };
        let last = last?;
        // the preview the lists show: the newest prompt in the window, else
        // the newest answer's first line
        let preview = prompt.or_else(|| {
            last.response
                .trim()
                .lines()
                .next()
                .map(|line| line.trim().to_string())
        });
        Some(ThreadSummary {
            id: id.to_string(),
            turns,
            turns_exact: start == 0,
            last: last.ts,
            preview: preview.unwrap_or_default(),
            cwd: last.cwd,
            model: (!last.model.is_empty()).then_some(last.model),
            name: crate::agent::names::thread_name(Some(id)),
        })
    }

    /// Branch a thread onto a fresh id sharing its turns so far.
    pub fn fork_thread(&self, source: &str) -> Result<Option<String>, String> {
        let src = self.thread_path(source);
        if !src.exists() {
            return Ok(None);
        }
        let new_id = crate::core::db::ulid();
        let dst = self.thread_path(&new_id);
        fs::copy(&src, &dst).map_err(|e| format!("cannot fork thread {source}: {e}"))?;
        Ok(Some(new_id))
    }

    fn entries(&self) -> Result<Vec<fs::DirEntry>, String> {
        let rd = fs::read_dir(&self.dir)
            .map_err(|e| format!("cannot list {}: {e}", self.dir.display()))?;
        let mut out = Vec::new();
        for entry in rd {
            match entry {
                Ok(e) => out.push(e),
                Err(_) => continue,
            }
        }
        Ok(out)
    }
}

fn entry_id(entry: &fs::DirEntry) -> Result<String, String> {
    let path = entry.path();
    if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
        return Err("not a thread file".to_string());
    }
    path.file_stem()
        .and_then(|s| s.to_str())
        .map(str::to_string)
        .ok_or_else(|| "thread file without a stem".to_string())
}

/// Walk a thread's turns back from line `leaf` to the root along `parent`
/// edges, returning the chain's indices root-first. The thread's *active
/// branch* is this walk from its last line: the newest turn written is
/// where the conversation stands, and no separate leaf marker exists to
/// keep consistent (a crash mid-append leaves the previous chain fully
/// intact, the same torn-tail discipline `read_thread` keeps). A turn
/// without a `parent` continues the line before it (the linear-thread
/// rule, and the tree's way of saying "the previous line"), so a chain
/// through a turn whose parent is the line right before it reads exactly
/// as a linear prefix. A `parent` naming a missing id — a corrupted or
/// hand-edited edge — fails loudly: guessing at a chain would silently
/// resume the wrong branch, the same refusal `read_thread` gives a
/// corrupt line.
pub fn chain_indices(turns: &[StoredTurn], leaf: usize) -> Result<Vec<usize>, String> {
    if turns.is_empty() {
        return Ok(Vec::new());
    }
    if leaf >= turns.len() {
        return Err(format!(
            "chain leaf {leaf} is past the thread's {} turns",
            turns.len()
        ));
    }
    // line index by turn id; duplicate ids (a hand-edited file) make the
    // edge ambiguous, which is also refused
    let mut by_id: std::collections::HashMap<&str, usize> =
        std::collections::HashMap::with_capacity(turns.len());
    for (i, t) in turns.iter().enumerate() {
        if by_id.insert(t.id.as_str(), i).is_some() {
            return Err(format!("duplicate turn id {} in thread", t.id));
        }
    }
    let mut chain = vec![leaf];
    let mut cursor = leaf;
    loop {
        let next = match &turns[cursor].parent {
            // the linear rule: no parent, continue the previous line
            None => cursor.checked_sub(1),
            // the first line names a parent only to point before the file's
            // start, which is nothing
            Some(_) if cursor == 0 => None,
            Some(parent) => match by_id.get(parent.as_str()) {
                Some(&i) if i < cursor => Some(i),
                Some(&i) => {
                    return Err(format!(
                        "turn {} branches off turn {} below it — the edge must point at an \
                         earlier line",
                        turns[cursor].id, turns[i].id
                    ));
                }
                None => {
                    return Err(format!(
                        "turn {} names parent {parent}, which no line of this thread carries",
                        turns[cursor].id
                    ));
                }
            },
        };
        match next {
            Some(i) => {
                chain.push(i);
                cursor = i;
            }
            None => break,
        }
    }
    chain.reverse();
    Ok(chain)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(id: &str, prompt: &str, response: &str, mode: &str) -> StoredTurn {
        StoredTurn {
            v: THREAD_FORMAT_VERSION,
            id: id.to_string(),
            parent: None,
            ts: format!("2026-08-23T0{}:00:00+00:00", id),
            mode: mode.to_string(),
            model: "prov/m".to_string(),
            cwd: None,
            system: None,
            prompt: prompt.to_string(),
            response: response.to_string(),
            reasoning: None,
            usage: None,
            duration_ms: None,
            options: Vec::new(),
            messages: vec![Msg::user(prompt.to_string())],
        }
    }

    /// The same turn, stamped with the directory it ran in.
    fn turn_in(id: &str, cwd: &str, prompt: &str) -> StoredTurn {
        let mut t = turn(id, prompt, "ans", "agent");
        t.cwd = Some(cwd.to_string());
        t
    }

    /// A turn branching off the named parent (the edge a `/tree` jump's
    /// next round writes).
    fn branch(id: &str, parent: &str, prompt: &str) -> StoredTurn {
        let mut t = turn(id, prompt, "ans", "agent");
        t.parent = Some(parent.to_string());
        t
    }

    /// The active chain of a linear thread is every line, in order: a
    /// thread that never jumped reads exactly as before the tree existed.
    #[test]
    fn a_linear_thread_is_its_own_chain() {
        let turns = vec![
            turn("1", "a", "b", "agent"),
            turn("2", "c", "d", "agent"),
            turn("3", "e", "f", "agent"),
        ];
        assert_eq!(chain_indices(&turns, 2).unwrap(), vec![0, 1, 2]);
    }

    /// A branched turn ends the active chain: the jump's rounds read back
    /// through it, and the abandoned sibling stays in the file, off the
    /// chain.
    #[test]
    fn a_branched_turn_ends_the_active_chain() {
        // 0 ← 1 ← 2, then a jump to 1 writes 3 with parent 1
        let turns = vec![
            turn("1", "a", "b", "agent"),
            turn("2", "c", "d", "agent"),
            turn("3", "e", "f", "agent"),
            branch("4", "2", "g"),
        ];
        assert_eq!(chain_indices(&turns, 3).unwrap(), vec![0, 1, 3]);
        // and the abandoned tip is still a walkable chain of its own
        assert_eq!(chain_indices(&turns, 2).unwrap(), vec![0, 1, 2]);
    }

    /// A parent naming a missing turn is a broken edge: the thread fails
    /// loudly instead of resuming some guessed branch.
    #[test]
    fn a_dangling_parent_fails_loudly() {
        let turns = vec![turn("1", "a", "b", "agent"), branch("2", "nope", "c")];
        let err = chain_indices(&turns, 1).unwrap_err();
        assert!(err.contains("nope") && err.contains("parent"), "{err}");
    }

    /// An edge pointing at a later line walks the chain forward, which is
    /// not a conversation — refused, the same way a dangling one is. The
    /// first line naming any parent at all stops at the root: nothing
    /// before it could be the parent, so it is one.
    #[test]
    fn a_forward_edge_is_refused() {
        let turns = vec![
            turn("1", "a", "b", "agent"),
            branch("2", "3", "c"),
            turn("3", "e", "f", "agent"),
        ];
        let err = chain_indices(&turns, 2).unwrap_err();
        assert!(err.contains("below it"), "{err}");
        // the first line with a parent stops at the root rather than error
        let solo = vec![branch("1", "ghost", "a")];
        assert_eq!(chain_indices(&solo, 0).unwrap(), vec![0]);
    }

    /// A duplicate id makes every edge to it ambiguous — also refused,
    /// the same way a corrupt line is.
    #[test]
    fn duplicate_ids_fail_loudly() {
        let turns = vec![turn("1", "a", "b", "agent"), turn("1", "c", "d", "agent")];
        let err = chain_indices(&turns, 1).unwrap_err();
        assert!(err.contains("duplicate"), "{err}");
    }

    /// The parent field rides through a store round-trip: what a jump's
    /// next round wrote reads back with its edge intact.
    #[test]
    fn the_parent_edge_survives_the_round_trip() {
        let dir = scratch("parent-edge");
        let store = Store::open_path(&dir).unwrap();
        let id = store
            .append_turn(None, &turn("1", "a", "b", "agent"))
            .unwrap();
        store
            .append_turn(Some(&id), &branch("2", "1", "c"))
            .unwrap();
        let turns = store.read_thread(&id).unwrap();
        assert_eq!(turns[0].parent, None, "the first line is the root");
        assert_eq!(
            turns[1].parent.as_deref(),
            Some("1"),
            "the branch edge round-trips"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// Lines written before the `parent` field existed deserialize with it
    /// absent — the tree degrades to a linear chain on old threads.
    #[test]
    fn pre_parent_lines_read_as_linear() {
        let dir = scratch("pre-parent");
        let store = Store::open_path(&dir).unwrap();
        let id = store
            .append_turn(None, &turn("1", "a", "b", "agent"))
            .unwrap();
        let path = store.thread_path(&id);
        let text = fs::read_to_string(&path).unwrap();
        // hand-strip a parent-shaped line: an old writer would not have one
        let old = text.replace(",\"parent\":\"1\"", "");
        fs::write(&path, &old).unwrap();
        let turns = store.read_thread(&id).unwrap();
        assert_eq!(turns[0].parent, None);
        assert_eq!(chain_indices(&turns, 0).unwrap(), vec![0]);
        let _ = fs::remove_dir_all(&dir);
    }

    /// What this binary writes round-trips whole, and the pair older files
    /// carry still reads — a transcript must not fail loudly over a field it
    /// predates. A length nothing wrote is refused rather than guessed at.
    #[test]
    fn a_usage_line_survives_both_its_shapes() {
        let mut t = turn("1", "p", "r", "agent");
        t.usage = Some(TurnUsage {
            input: 10,
            output: 2,
            cached: 8,
            cached_write: 3,
        });
        let line = serde_json::to_string(&t).unwrap();
        assert!(line.contains(r#""usage":[10,2,8,3]"#), "{line}");
        assert_eq!(
            serde_json::from_str::<StoredTurn>(&line).unwrap().usage,
            t.usage
        );

        // what a file written before the cache split holds
        let legacy = line.replace(r#""usage":[10,2,8,3]"#, r#""usage":[10,2]"#);
        assert_eq!(
            serde_json::from_str::<StoredTurn>(&legacy).unwrap().usage,
            Some(TurnUsage {
                input: 10,
                output: 2,
                cached: 0,
                cached_write: 0,
            })
        );

        // and a shape no version of this wrote is an error, not zeros
        let broken = line.replace(r#""usage":[10,2,8,3]"#, r#""usage":[10,2,3]"#);
        assert!(serde_json::from_str::<StoredTurn>(&broken).is_err());
    }

    /// Append `turns` and pin the thread file's mtime `age_secs` into the
    /// past, so mtime ordering is explicit instead of filesystem-grained.
    fn seed(store: &Store, turns: &[StoredTurn], age_secs: u64) -> String {
        let id = store.append_turn(None, &turns[0]).unwrap();
        for t in &turns[1..] {
            store.append_turn(Some(&id), t).unwrap();
        }
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(age_secs);
        let file = fs::File::options()
            .write(true)
            .open(store.thread_path(&id))
            .unwrap();
        file.set_modified(old).unwrap();
        id
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = crate::core::testutil::scratch_dir(&format!("threads-{name}"));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    /// A stray non-thread file in the store (a `.DS_Store` the desktop
    /// drops in, a `desktop.ini`) must not take the resume and export
    /// surfaces down with it — the listing walks skip it, same as
    /// `summaries` always has.
    #[test]
    fn a_stray_file_in_the_store_does_not_break_resume() {
        let dir = scratch("stray");
        let store = Store::open_path(&dir).unwrap();
        let id = seed(&store, &[turn("1", "task", "ans", "agent")], 0);
        fs::write(dir.join(".DS_Store"), b"junk").unwrap();
        assert_eq!(
            store.latest_thread(None).unwrap().as_deref(),
            Some(id.as_str())
        );
        assert_eq!(
            store.resolve_thread(&id[..8], None).unwrap().as_deref(),
            Some(id.as_str())
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_thread_lock_is_exclusive_and_releases_on_drop() {
        let dir = crate::core::testutil::scratch_path("thread-lock");
        let store = Store::open_path(&dir).unwrap();
        let held = store.lock_thread("th1").unwrap();
        let err = store.lock_thread("th1").expect_err("second lock must fail");
        assert!(err.contains("already in use"), "{err}");
        // a different thread id has its own lock and stays available
        let other = store.lock_thread("th2").unwrap();
        drop(other);
        drop(held);
        assert!(store.lock_thread("th1").is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn lock_record_bytes(id: &str, token: &str) -> Vec<u8> {
        let record = ThreadLockRecord {
            kind: THREAD_LOCK_KIND.to_string(),
            v: THREAD_LOCK_VERSION,
            pid: std::process::id(),
            proc_start: crate::platform::current_process_start_time(),
            thread: id.to_string(),
            session: "test-session".to_string(),
            token: token.to_string(),
            acquired_at: "2026-01-01T00:00:00Z".to_string(),
        };
        let mut bytes = serde_json::to_vec(&record).unwrap();
        bytes.push(b'\n');
        bytes
    }

    #[test]
    fn thread_lock_records_pid_process_start_thread_and_session() {
        let dir = scratch("lock-record");
        let store = Store::open_path(&dir).unwrap();
        let held = store.lock_thread("th1").unwrap();
        let path = dir.join("th1.lock");
        let bytes = fs::read(&path).unwrap();
        let record: ThreadLockRecord = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(held.id(), "th1");
        assert_eq!(record.kind, THREAD_LOCK_KIND);
        assert_eq!(record.v, THREAD_LOCK_VERSION);
        assert_eq!(record.pid, std::process::id());
        assert_eq!(record.thread, "th1");
        assert_eq!(record.session, held.session_id());
        assert_eq!(record.token, held.token);
        assert!(!record.acquired_at.is_empty());
        #[cfg(target_os = "windows")]
        assert!(
            record
                .proc_start
                .as_deref()
                .is_some_and(|s| s.starts_with("win:")),
            "Windows start token missing: {:?}",
            record.proc_start
        );
        #[cfg(target_os = "linux")]
        assert!(
            record
                .proc_start
                .as_deref()
                .is_some_and(|s| s.starts_with("linux:")),
            "Linux start token missing: {:?}",
            record.proc_start
        );
        #[cfg(target_os = "macos")]
        assert!(
            record
                .proc_start
                .as_deref()
                .is_some_and(|s| s.starts_with("macos:")),
            "macOS start token missing: {:?}",
            record.proc_start
        );
        assert_eq!(held.record(), Some(record));
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        for field in [
            "kind",
            "v",
            "pid",
            "proc_start",
            "thread",
            "session",
            "token",
            "acquired_at",
        ] {
            assert!(value.get(field).is_some(), "missing {field}: {value}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "lock sidecar must stay private");
        }
        drop(held);
        assert!(!path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dropping_thread_lock_removes_sidecar_and_preserves_transcript() {
        let dir = scratch("lock-drop");
        let store = Store::open_path(&dir).unwrap();
        let id = seed(&store, &[turn("1", "task", "ans", "agent")], 0);
        let jsonl = store.thread_path(&id);
        let before = fs::read(&jsonl).unwrap();
        let held = store.lock_thread(&id).unwrap();
        let lock_path = dir.join(format!("{id}.lock"));
        assert!(lock_path.exists());
        drop(held);
        assert!(
            !lock_path.exists(),
            "normal release must remove the sidecar"
        );
        assert_eq!(fs::read(&jsonl).unwrap(), before, "JSONL must be untouched");
        assert_eq!(store.read_thread(&id).unwrap().len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dropping_thread_lock_does_not_delete_a_replaced_or_foreign_lock_file() {
        let dir = scratch("lock-replaced");
        let store = Store::open_path(&dir).unwrap();
        #[allow(unused_mut)]
        let mut held = store.lock_thread("th1").unwrap();
        let path = dir.join("th1.lock");
        let foreign = lock_record_bytes("th1", "some-other-token");
        #[cfg(unix)]
        {
            // Replace the path with a different inode holding another
            // acquisition's record: the old handle must leave it alone.
            fs::remove_file(&path).unwrap();
            fs::write(&path, &foreign).unwrap();
            drop(held);
            assert_eq!(fs::read(&path).unwrap(), foreign);
        }
        #[cfg(windows)]
        {
            // Windows keeps a deleted-but-open name delete-pending, so
            // exercise the token guard by replacing the record through the
            // owning handle; drop must not delete a record that is not ours.
            let record: ThreadLockRecord = serde_json::from_slice(&foreign).unwrap();
            write_lock_record(&mut held.file, &record).unwrap();
            drop(held);
            let after: ThreadLockRecord =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(after.token, "some-other-token");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn busy_lock_error_names_the_recorded_holder() {
        let dir = scratch("lock-busy");
        let store = Store::open_path(&dir).unwrap();
        let held = store.lock_thread("th1").unwrap();
        let record = held.record().unwrap();
        let error = store.lock_thread("th1").unwrap_err();
        assert!(error.contains("already in use"), "{error}");
        assert!(
            error.contains(&format!("pid={}", std::process::id())),
            "holder pid missing: {error}"
        );
        assert!(
            error.contains(&record.session),
            "holder session missing: {error}"
        );
        drop(held);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_lock_and_legacy_whole_file_lock_exclude_each_other() {
        let dir = scratch("lock-legacy");
        let store = Store::open_path(&dir).unwrap();
        let path = dir.join("th1.lock");
        // A legacy build holds the whole-file std lock on an empty sidecar.
        let legacy = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        legacy.try_lock().unwrap();
        let error = store.lock_thread("th1").unwrap_err();
        assert!(error.contains("already in use"), "{error}");
        drop(legacy);
        // The new byte-range lock must also exclude a legacy whole-file
        // locker, so mixed versions remain mutually exclusive.
        let held = store.lock_thread("th1").unwrap();
        let legacy = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        assert!(
            legacy.try_lock().is_err(),
            "legacy whole-file lock must conflict with the new lock"
        );
        drop(legacy);
        drop(held);
        assert!(!path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn startup_sweep_removes_v1_and_legacy_orphans_but_keeps_other_files() {
        let dir = scratch("lock-sweep-clean");
        let store = Store::open_path(&dir).unwrap();
        let id = seed(&store, &[turn("1", "task", "ans", "agent")], 0);
        let jsonl = store.thread_path(&id);
        let before = fs::read(&jsonl).unwrap();
        fs::write(dir.join("v1.lock"), lock_record_bytes("v1", "tok-v1")).unwrap();
        fs::write(dir.join("legacy.lock"), b"").unwrap();
        fs::write(dir.join("notes.txt"), b"keep").unwrap();
        fs::write(dir.join("thread.lock.bak"), b"keep bak").unwrap();
        let report = store.cleanup_stale_locks();
        assert_eq!(report.removed_v1, 1, "{report:?}");
        assert_eq!(report.removed_legacy, 1, "{report:?}");
        assert_eq!(report.kept_active, 0, "{report:?}");
        assert_eq!(report.kept_unknown, 0, "{report:?}");
        assert_eq!(report.skipped, 0, "{report:?}");
        assert!(!dir.join("v1.lock").exists());
        assert!(!dir.join("legacy.lock").exists());
        assert_eq!(fs::read(&jsonl).unwrap(), before, "JSONL must be untouched");
        assert_eq!(fs::read(dir.join("notes.txt")).unwrap(), b"keep");
        assert_eq!(fs::read(dir.join("thread.lock.bak")).unwrap(), b"keep bak");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn startup_sweep_keeps_unknown_damaged_and_future_lock_files() {
        let dir = scratch("lock-sweep-unknown");
        let store = Store::open_path(&dir).unwrap();
        let names = [
            "garbage.lock",
            "future.lock",
            "unknown-kind.lock",
            "empty-object.lock",
        ];
        fs::write(dir.join(names[0]), b"not json at all").unwrap();
        fs::write(
            dir.join(names[1]),
            br#"{"kind":"yak-thread-lock","v":2,"pid":1,"proc_start":null,"thread":"future","session":"s","token":"t","acquired_at":"x"}"#,
        )
        .unwrap();
        fs::write(
            dir.join(names[2]),
            br#"{"kind":"something-else","v":1,"pid":1,"proc_start":null,"thread":"u","session":"s","token":"t","acquired_at":"x"}"#,
        )
        .unwrap();
        fs::write(dir.join(names[3]), b"{}").unwrap();
        let before: Vec<Vec<u8>> = names
            .iter()
            .map(|name| fs::read(dir.join(name)).unwrap())
            .collect();
        let report = store.cleanup_stale_locks();
        assert_eq!(report.removed_v1, 0, "{report:?}");
        assert_eq!(report.removed_legacy, 0, "{report:?}");
        assert_eq!(report.kept_active, 0, "{report:?}");
        assert_eq!(report.kept_unknown, names.len(), "{report:?}");
        assert!(report.kept_unknown > 0 || report.skipped > 0);
        for (name, bytes) in names.iter().zip(before) {
            assert_eq!(fs::read(dir.join(name)).unwrap(), bytes, "{name} changed");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn startup_sweep_keeps_a_lock_held_by_a_live_instance() {
        let dir = scratch("lock-sweep-active");
        let store = Store::open_path(&dir).unwrap();
        let held = store.lock_thread("busy").unwrap();
        let record = held.record().unwrap();
        fs::write(dir.join("orphan.lock"), lock_record_bytes("orphan", "tok")).unwrap();
        let report = store.cleanup_stale_locks();
        assert_eq!(report.kept_active, 1, "{report:?}");
        assert_eq!(report.removed_v1, 1, "{report:?}");
        assert!(dir.join("busy.lock").exists(), "active lock was deleted");
        assert_eq!(held.record(), Some(record));
        let error = store.lock_thread("busy").unwrap_err();
        assert!(error.contains("already in use"), "{error}");
        drop(held);
        assert!(!dir.join("busy.lock").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pid_and_mtime_do_not_decide_whether_a_lock_is_alive() {
        let dir = scratch("lock-pid-mtime");
        let store = Store::open_path(&dir).unwrap();
        // Looks alive (current PID/start token, fresh file) but no OS lock
        // is held: it is an orphan and must be recovered by the sweep.
        fs::write(
            dir.join("looks-live.lock"),
            lock_record_bytes("looks-live", "t"),
        )
        .unwrap();
        // Genuinely held, but the sidecar's mtime is old: still active.
        let held = store.lock_thread("busy").unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        held.file.set_modified(old).unwrap();
        let report = store.cleanup_stale_locks();
        assert_eq!(report.removed_v1, 1, "{report:?}");
        assert_eq!(report.kept_active, 1, "{report:?}");
        assert!(!dir.join("looks-live.lock").exists());
        assert!(dir.join("busy.lock").exists());
        drop(held);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_acquire_and_release_never_yields_two_holders() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = scratch("lock-race");
        let store = Store::open_path(&dir).unwrap();
        let active = Arc::new(AtomicUsize::new(0));
        let max_seen = Arc::new(AtomicUsize::new(0));
        let acquired = Arc::new(AtomicUsize::new(0));
        let mut threads = Vec::new();
        for _ in 0..4 {
            let store = store.clone();
            let active = active.clone();
            let max_seen = max_seen.clone();
            let acquired = acquired.clone();
            threads.push(std::thread::spawn(move || {
                for _ in 0..60 {
                    match store.lock_thread("contended") {
                        Ok(lock) => {
                            acquired.fetch_add(1, Ordering::SeqCst);
                            let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                            max_seen.fetch_max(now, Ordering::SeqCst);
                            assert_eq!(now, 1, "two threads held the same thread lock");
                            std::thread::yield_now();
                            active.fetch_sub(1, Ordering::SeqCst);
                            drop(lock);
                        }
                        Err(error) => assert!(error.contains("already in use"), "{error}"),
                    }
                }
            }));
        }
        for thread in threads {
            thread.join().unwrap();
        }
        assert!(acquired.load(Ordering::SeqCst) > 0);
        assert_eq!(max_seen.load(Ordering::SeqCst), 1);
        assert!(
            !dir.join("contended.lock").exists(),
            "the last Drop must remove the sidecar"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn thread_lock_is_exclusive_across_processes_and_recovers_after_forced_exit() {
        if let Some(dir) = std::env::var_os("YAK_THREAD_LOCK_TEST_CHILD_DIR") {
            // Child helper: acquire, announce readiness, then wait to be
            // killed by the parent (no Drop runs on that path).
            let dir = std::path::PathBuf::from(dir);
            let id = std::env::var("YAK_THREAD_LOCK_TEST_CHILD_ID").unwrap();
            let ready = std::path::PathBuf::from(
                std::env::var_os("YAK_THREAD_LOCK_TEST_CHILD_READY").unwrap(),
            );
            let store = Store::open_path(&dir).unwrap();
            let _held = store.lock_thread(&id).unwrap();
            fs::write(&ready, b"ready").unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            // Fallback if the parent never kills us: exit without Drop so
            // the orphan recovery path is exercised, not normal cleanup.
            std::process::exit(0);
        }
        let dir = scratch("lock-cross-process");
        let store = Store::open_path(&dir).unwrap();
        let id = "cross-process";
        let ready = dir.join("child-ready");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("thread_lock_is_exclusive_across_processes_and_recovers_after_forced_exit")
            .arg("--nocapture")
            .arg("--test-threads=1")
            .env("YAK_THREAD_LOCK_TEST_CHILD_DIR", &dir)
            .env("YAK_THREAD_LOCK_TEST_CHILD_ID", id)
            .env("YAK_THREAD_LOCK_TEST_CHILD_READY", &ready)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn lock-holder child");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !ready.exists() {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("lock-holder child exited before acquiring the lock: {status}");
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("lock-holder child did not acquire the lock in time");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let path = dir.join(format!("{id}.lock"));
        assert!(
            path.exists(),
            "child's sidecar should exist while it is alive"
        );
        // A sweep in another instance must see the lock as active.
        let report = store.cleanup_stale_locks();
        assert_eq!(report.kept_active, 1, "{report:?}");
        assert_eq!(report.removed_v1 + report.removed_legacy, 0, "{report:?}");
        assert!(path.exists(), "sweep must not delete an active lock");
        // Busy diagnostics come from the child's record.
        let error = store.lock_thread(id).unwrap_err();
        assert!(error.contains("already in use"), "{error}");
        assert!(
            error.contains(&format!("pid={}", child.id())),
            "holder pid missing: {error}"
        );
        // Forced exit: no Drop runs, OS releases the lock, sidecar remains.
        child.kill().expect("kill lock-holder child");
        let _ = child.wait();
        assert!(
            path.exists(),
            "killed holder's sidecar remains for the sweep"
        );
        let report = store.cleanup_stale_locks();
        assert_eq!(report.removed_v1, 1, "{report:?}");
        assert_eq!(report.kept_active, 0, "{report:?}");
        assert!(
            !path.exists(),
            "orphan sidecar should be removed by the sweep"
        );
        let held = store
            .lock_thread(id)
            .expect("lock is acquirable after recovery");
        drop(held);
        assert!(!path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn appends_and_reads_back_in_order() {
        let dir = scratch("order");
        let store = Store::open_path(&dir).unwrap();
        let id = store
            .append_turn(None, &turn("1", "one", "ans1", "prompt"))
            .unwrap();
        store
            .append_turn(Some(&id), &turn("2", "two", "ans2", "prompt"))
            .unwrap();
        let turns = store.read_thread(&id).unwrap();
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].prompt, "one");
        assert_eq!(turns[1].prompt, "two");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolves_exact_and_unique_prefix() {
        let dir = scratch("r");
        let store = Store::open_path(&dir).unwrap();
        let id = store
            .append_turn(None, &turn("1", "a", "b", "agent"))
            .unwrap();
        assert_eq!(
            store.resolve_thread(&id, None).unwrap().as_deref(),
            Some(id.as_str())
        );
        assert_eq!(
            store.resolve_thread(&id[..6], None).unwrap().as_deref(),
            Some(id.as_str())
        );
        assert_eq!(store.resolve_thread("zzz", None).unwrap(), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_prefix_matching_two_threads_prefers_this_directory() {
        let dir = scratch("prefix");
        let store = Store::open_path(&dir).unwrap();
        let mine = seed(&store, &[turn_in("1", "/p/mine", "a")], 0);
        let theirs = seed(&store, &[turn_in("2", "/p/theirs", "b")], 0);
        let shared = mine
            .chars()
            .zip(theirs.chars())
            .take_while(|(a, b)| a == b)
            .count();
        assert!(shared >= 4, "ids share no usable prefix: {mine} {theirs}");
        let prefix = &mine[..shared];
        assert_eq!(store.resolve_thread(prefix, None).unwrap(), None);
        assert_eq!(
            store
                .resolve_thread(prefix, Some("/p/mine"))
                .unwrap()
                .as_deref(),
            Some(mine.as_str())
        );
        assert_eq!(
            store
                .resolve_thread(prefix, Some("/p/theirs"))
                .unwrap()
                .as_deref(),
            Some(theirs.as_str())
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recent_threads_are_scoped_to_one_directory() {
        let dir = scratch("scope");
        let store = Store::open_path(&dir).unwrap();
        let old = seed(&store, &[turn_in("1", "/p/a", "old")], 120);
        let here = seed(&store, &[turn_in("2", "/p/b", "here")], 60);
        let untagged = seed(&store, &[turn("3", "legacy", "", "agent")], 0);
        let ids =
            |ts: Vec<ThreadSummary>| -> Vec<String> { ts.into_iter().map(|t| t.id).collect() };
        assert_eq!(
            ids(store.recent_threads(30, None)),
            vec![untagged, here, old.clone()]
        );
        assert_eq!(
            ids(store.recent_threads(30, Some("/p/a"))),
            vec![old.clone()]
        );
        // a trailing slash or `.` component is the same directory
        assert_eq!(
            ids(store.recent_threads(30, Some("/p/a/"))),
            vec![old.clone()]
        );
        assert_eq!(
            ids(store.recent_threads(30, Some("/p/./a"))),
            vec![old.clone()]
        );
        // a different directory is filtered out
        assert!(store.recent_threads(30, Some("/p/c")).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn threads_matching_returns_every_prefix_candidate_newest_first() {
        let dir = scratch("prefix-candidates");
        let store = Store::open_path(&dir).unwrap();
        let a = seed(&store, &[turn_in("1", "/p/a", "first")], 120);
        let b = seed(&store, &[turn_in("2", "/p/b", "second")], 60);
        // rename onto prefix-sharing ids: how much of a ULID's timestamp two
        // fast writes happen to share is not something a test should assume
        fs::rename(store.thread_path(&a), dir.join("01abcA.jsonl")).unwrap();
        fs::rename(store.thread_path(&b), dir.join("01abcB.jsonl")).unwrap();
        let ids =
            |ts: Vec<ThreadSummary>| -> Vec<String> { ts.into_iter().map(|t| t.id).collect() };
        // newest first, like the list it feeds
        assert_eq!(
            ids(store.threads_matching("01abc")),
            vec!["01abcB".to_string(), "01abcA".to_string()]
        );
        assert_eq!(ids(store.threads_matching("01abcA")), vec!["01abcA"]);
        assert!(store.threads_matching("zzz").is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn latest_thread_can_be_scoped_to_one_directory() {
        let dir = scratch("latest");
        let store = Store::open_path(&dir).unwrap();
        let old = seed(&store, &[turn_in("1", "/p/a", "old")], 120);
        let here = seed(&store, &[turn_in("2", "/p/b", "here")], 60);
        assert_eq!(
            store.latest_thread(Some("/p/b")).unwrap().as_deref(),
            Some(here.as_str())
        );
        assert_eq!(
            store.latest_thread(Some("/p/a")).unwrap().as_deref(),
            Some(old.as_str())
        );
        assert_eq!(store.latest_thread(Some("/p/nowhere")).unwrap(), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn summaries_carry_the_last_turns_directory() {
        let dir = scratch("cwd");
        let store = Store::open_path(&dir).unwrap();
        let id = seed(
            &store,
            &[turn_in("1", "/p/a", "first"), turn_in("2", "/p/b", "moved")],
            0,
        );
        let summaries = store.summaries();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].id, id);
        assert_eq!(summaries[0].turns, 2);
        // a fixture this small is read entire, so the count is the file's
        assert!(summaries[0].turns_exact);
        assert_eq!(summaries[0].preview, "moved");
        assert_eq!(summaries[0].cwd.as_deref(), Some("/p/b"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fork_copies_the_thread() {
        let dir = scratch("f");
        let store = Store::open_path(&dir).unwrap();
        let id = store
            .append_turn(None, &turn("1", "a", "b", "agent"))
            .unwrap();
        let forked = store.fork_thread(&id).unwrap().unwrap();
        assert_ne!(forked, id);
        assert_eq!(store.read_thread(&forked).unwrap().len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A line written before the message types were merged (attachment
    /// payloads as `base64`, a nullable `mime_type`) still resumes: the read
    /// side accepts both spellings, so the merge costs no old thread.
    #[test]
    fn a_thread_written_before_the_merge_still_reads() {
        let dir = scratch("legacy");
        let store = Store::open_path(&dir).unwrap();
        let id = store
            .append_turn(None, &turn("1", "a", "b", "agent"))
            .unwrap();
        let path = store.thread_path(&id);
        let legacy = serde_json::json!({
            "v": 1,
            "id": "t1",
            "ts": "2026-08-23T01:00:00+00:00",
            "mode": "agent",
            "model": "prov/m",
            "prompt": "look",
            "response": "ok",
            "options": [],
            "messages": [{
                "role": "user",
                "text": "look",
                "attachments": [{
                    "path": "/tmp/shot.png",
                    "mime_type": serde_json::Value::Null,
                    "base64": "aGk="
                }]
            }]
        });
        fs::write(&path, format!("{legacy}\n")).unwrap();
        let turns = store.read_thread(&id).unwrap();
        let Msg::User { attachments, .. } = &turns[0].messages[0] else {
            panic!("expected a user message");
        };
        assert_eq!(attachments[0].base64_data, "aGk=");
        assert_eq!(attachments[0].mime_type, "");
        assert_eq!(attachments[0].path.as_deref(), Some("/tmp/shot.png"));
        let _ = fs::remove_dir_all(&dir);
    }

    /// A turn stamped by a future format is refused with the upgrade path,
    /// never parsed best-effort into something wrong.
    #[test]
    fn a_future_format_version_is_refused_loudly() {
        let dir = scratch("future");
        let store = Store::open_path(&dir).unwrap();
        let id = store
            .append_turn(None, &turn("1", "a", "b", "agent"))
            .unwrap();
        let path = store.thread_path(&id);
        let text = fs::read_to_string(&path).unwrap();
        let bumped = text.replace("\"v\":2", "\"v\":99");
        assert_ne!(text, bumped, "the stamp must be present to bump");
        fs::write(&path, bumped).unwrap();
        let err = store.read_thread(&id).unwrap_err();
        assert!(err.contains("newer") && err.contains("upgrade"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// A crash mid-append tears the final line: the bounded repair drops it
    /// with a warning instead of poisoning the whole read.
    #[test]
    fn a_torn_tail_is_repaired_not_fatal() {
        let dir = scratch("torn");
        let store = Store::open_path(&dir).unwrap();
        let id = store
            .append_turn(None, &turn("1", "a", "b", "agent"))
            .unwrap();
        let path = store.thread_path(&id);
        let mut text = fs::read_to_string(&path).unwrap();
        text.push_str("{\"v\":1,\"id\":\"torn");
        fs::write(&path, text).unwrap();
        let turns = store.read_thread(&id).unwrap();
        assert_eq!(
            turns.len(),
            1,
            "the torn line is dropped, the rest survives"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// Corruption mid-file is real damage: fail loudly instead of silently
    /// resuming a conversation with a turn missing.
    #[test]
    fn a_corrupt_middle_line_fails_loud() {
        let dir = scratch("middle");
        let store = Store::open_path(&dir).unwrap();
        let id = store
            .append_turn(None, &turn("1", "a", "b", "agent"))
            .unwrap();
        let path = store.thread_path(&id);
        let mut text = fs::read_to_string(&path).unwrap();
        text.push_str("not json at all\n");
        text.push_str(&serde_json::to_string(&turn("2", "c", "d", "agent")).unwrap());
        text.push('\n');
        fs::write(&path, text).unwrap();
        let err = store.read_thread(&id).unwrap_err();
        assert!(err.contains("corrupt turn on line 2"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// Lines written before versioning existed (no `v` field) still read;
    /// they carry version 0.
    #[test]
    fn pre_version_lines_still_read() {
        let dir = scratch("preversion");
        let store = Store::open_path(&dir).unwrap();
        let path = store.thread_path("oldthread");
        let text = serde_json::to_string(&turn("1", "a", "b", "agent")).unwrap();
        let old = text.replace("\"v\":2,", "");
        assert_ne!(text, old, "the stamp must be present to strip");
        fs::write(&path, old).unwrap();
        let turns = store.read_thread("oldthread").unwrap();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].v, 0);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A torn tail must not make the thread vanish from the lists: the
    /// summary falls back to the last line that parses.
    #[test]
    fn a_torn_tail_still_lists_the_thread() {
        let dir = scratch("tornlist");
        let store = Store::open_path(&dir).unwrap();
        let id = store
            .append_turn(None, &turn("1", "a", "b", "agent"))
            .unwrap();
        let path = store.thread_path(&id);
        let mut text = fs::read_to_string(&path).unwrap();
        text.push_str("{\"v\":1,\"id\":\"torn");
        fs::write(&path, text).unwrap();
        let summaries = store.summaries();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].preview, "a");
        let _ = fs::remove_dir_all(&dir);
    }

    /// The summary reads only a thread's tail: the newest turn, its cwd and
    /// preview prompt still come off the end, while the turn count — which
    /// only a whole-file read can know exactly — degrades to a marked bound.
    #[test]
    fn a_tail_window_reports_a_bound_count_with_exact_fields() {
        let dir = scratch("tailbound");
        let store = Store::open_path(&dir).unwrap();
        let id = "tailbound";
        let mut text = String::new();
        for n in 1..=4 {
            text.push_str(
                &serde_json::to_string(&turn_in(
                    &n.to_string(),
                    &format!("/p/{n}"),
                    &format!("task {n}"),
                ))
                .unwrap(),
            );
            text.push('\n');
        }
        fs::write(store.thread_path(id), &text).unwrap();
        // a window that starts exactly at line 3: two whole lines in, two
        // turns of the file never read
        let lines: Vec<&str> = text.lines().collect();
        let cap = (lines[2].len() + lines[3].len() + 2) as u64;
        let s = store.summarize_tail(id, cap).unwrap();
        assert_eq!(s.turns, 2, "only the windowed turns are counted");
        assert!(!s.turns_exact, "the window never reached the file start");
        assert_eq!(s.preview, "task 4");
        assert_eq!(s.cwd.as_deref(), Some("/p/4"));
        let _ = fs::remove_dir_all(&dir);
    }

    /// A list row needs the turn's head only, and a newest turn bigger than
    /// the short window still fits: the scan grows its read instead of
    /// quoting the turn before it. The message payload is skipped, so a line
    /// whose `messages` no longer parse still lists — opening that thread is
    /// where the corruption surfaces, loudly.
    #[test]
    fn a_list_row_reads_only_the_turn_head() {
        let dir = scratch("tailhead");
        let store = Store::open_path(&dir).unwrap();
        let id = "tailhead";
        let mut line = serde_json::to_value(turn_in("1", "/p/head", "the real task")).unwrap();
        line["system"] = serde_json::json!("x".repeat(40 * 1024));
        line["messages"] = serde_json::json!("not a message list");
        let text = format!("{}\n", serde_json::to_string(&line).unwrap());
        assert!(text.len() as u64 > 16 * 1024);
        fs::write(store.thread_path(id), &text).unwrap();
        let s = store.summarize(id).unwrap();
        assert_eq!(s.turns, 1);
        assert!(s.turns_exact, "the grown window reached the file start");
        assert_eq!(s.preview, "the real task");
        assert_eq!(s.cwd.as_deref(), Some("/p/head"));
        let _ = fs::remove_dir_all(&dir);
    }

    /// A prompt buried under big prompt-less tool rounds is beyond any
    /// bounded tail: the preview falls back to the newest answer's first
    /// line instead of growing the read without bound.
    #[test]
    fn a_prompt_beyond_the_tail_falls_back_to_the_last_answer() {
        let dir = scratch("tailgrow");
        let store = Store::open_path(&dir).unwrap();
        let id = "tailgrow";
        let big = "x".repeat(200);
        let mut text = serde_json::to_string(&turn_in("1", "/p/one", "the real task")).unwrap();
        text.push('\n');
        for n in 2..=4 {
            let mut t = turn(&n.to_string(), "", "the counted answer", "agent");
            t.cwd = Some("/p/four".to_string());
            t.messages = vec![Msg::user(big.clone())];
            text.push_str(&serde_json::to_string(&t).unwrap());
            text.push('\n');
        }
        fs::write(store.thread_path(id), &text).unwrap();
        let total = text.len() as u64;
        // a window over the last third cannot reach turn 1's prompt
        let s = store.summarize_tail(id, total - total / 3).unwrap();
        assert_eq!(s.preview, "the counted answer");
        assert!(!s.turns_exact, "the window never reached the file start");
        assert_eq!(s.cwd.as_deref(), Some("/p/four"));
        let _ = fs::remove_dir_all(&dir);
    }

    /// `read_to_string` refused a file whose torn tail cut a character in
    /// half; the byte tail scan only needs the newline positions, so the
    /// thread stays listed.
    #[test]
    fn a_torn_multibyte_tail_still_lists_the_thread() {
        let dir = scratch("tailutf");
        let store = Store::open_path(&dir).unwrap();
        let id = "tailutf";
        let mut bytes = serde_json::to_string(&turn("1", "中文任务", "", "agent"))
            .unwrap()
            .into_bytes();
        bytes.push(b'\n');
        // the torn second line ends mid-character (the first two bytes of a 3-byte char)
        bytes.extend_from_slice(b"{\"v\":1,\"prompt\":\"\xe4\xb8");
        fs::write(store.thread_path(id), &bytes).unwrap();
        let summaries = store.summaries();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].preview, "中文任务");
        let _ = fs::remove_dir_all(&dir);
    }
}
