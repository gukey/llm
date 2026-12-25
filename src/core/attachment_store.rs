//! Lifecycle registry for Yak-managed pasted attachments under
//! `tmp/attachments/`.
//!
//! Files are kept by reference/state rather than by age alone:
//! - `sent` attachments referenced by any existing thread stay forever
//!   (including across context compaction, which never rewrites old thread
//!   lines); a missing reference after its recorded thread(s) disappear is
//!   cleaned after 7 days, and a sent file that never gained a thread
//!   reference (e.g. `--no-session`) is cleaned as an orphan after 30 days;
//! - `discarded` (removed from the draft before sending) is cleaned after 24
//!   hours;
//! - `draft`, `sending`, `failed` (waiting retry) and `legacy` entries are
//!   preserved;
//! - files from older versions with no registry entry are protected as
//!   `legacy` (or migrated to `sent` when an existing thread references
//!   them) and are never deleted blindly;
//! - only regular files under `tmp/attachments/` whose names start with
//!   `paste-` or `clipboard-` are ever deleted; symlinks/junctions/reparse
//!   points and anything outside the managed root are refused.
//!
//! The registry is a small JSON file updated only when an attachment is
//! created, removed, submitted/persisted or garbage-collected. GC runs once
//! at agent startup, never on input/repaint.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::core::sync::lock;

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
pub const DISCARDED_TTL_MS: u64 = DAY_MS;
pub const DELETED_SESSION_TTL_MS: u64 = 7 * DAY_MS;
pub const ORPHAN_TTL_MS: u64 = 30 * DAY_MS;
const REGISTRY_NAME: &str = "registry.json";
const LOCK_NAME: &str = "registry.lock";
const REGISTRY_VERSION: u32 = 1;
#[cfg(windows)]
const REPARSE_POINT: u32 = 0x0400;
/// Serialize registry updates between threads of this process in addition to
/// the OS file lock that serializes separate yak processes.
static PROCESS_LOCK: Mutex<()> = Mutex::new(());

static SESSION_DIR: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

#[cfg(test)]
thread_local! {
    static TEST_DIRS: std::cell::RefCell<Option<(PathBuf, PathBuf)>> =
        const { std::cell::RefCell::new(None) };
}

/// Isolate tests that exercise attachment adoption/GC from the real user dir.
#[cfg(test)]
pub fn with_test_dirs<T>(root: PathBuf, session: PathBuf, run: impl FnOnce() -> T) -> T {
    TEST_DIRS.with(|cell| *cell.borrow_mut() = Some((root, session)));
    let out = run();
    TEST_DIRS.with(|cell| *cell.borrow_mut() = None);
    out
}

fn session_cell() -> &'static Mutex<Option<PathBuf>> {
    SESSION_DIR.get_or_init(|| Mutex::new(None))
}

/// Point new pasted attachments at one per-REPL session directory.
pub fn configure_session(dir: PathBuf) {
    *lock(session_cell()) = Some(dir);
}

/// The current session attachment directory; when no REPL configured one
/// (one-shot commands, tests), lazily allocate a single process-scoped
/// session directory so all managed files still live under the same root.
pub fn session_dir() -> PathBuf {
    #[cfg(test)]
    if let Some((_, session)) = TEST_DIRS.with(|cell| cell.borrow().clone()) {
        return session;
    }
    let mut guard = lock(session_cell());
    if let Some(dir) = guard.as_ref() {
        return dir.clone();
    }
    let dir = attachments_root().join(format!("session-{}", crate::core::db::ulid()));
    *guard = Some(dir.clone());
    dir
}

pub fn attachments_root() -> PathBuf {
    #[cfg(test)]
    if let Some((root, _)) = TEST_DIRS.with(|cell| cell.borrow().clone()) {
        return root;
    }
    crate::core::config::user_dir()
        .join("tmp")
        .join("attachments")
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Entry {
    state: String,
    #[serde(default)]
    created_ms: u64,
    #[serde(default)]
    updated_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    discarded_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    orphan_since_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    threads: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    original_name: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Registry {
    #[serde(default)]
    v: u32,
    #[serde(default)]
    entries: BTreeMap<String, Entry>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct GcReport {
    pub removed_files: usize,
    pub removed_dirs: usize,
    pub migrated_legacy: usize,
    pub kept_legacy: usize,
    pub updated_references: usize,
    pub skipped: bool,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn sha256_hex(bytes: &[u8]) -> String {
    crate::core::sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

struct RegistryLock {
    file: std::fs::File,
}

impl Drop for RegistryLock {
    fn drop(&mut self) {
        let _ = crate::platform::unlock_thread_file(&self.file);
    }
}

fn lock_registry(root: &Path) -> Result<RegistryLock, String> {
    crate::core::fsx::create_private_dir_all(root)
        .map_err(|e| format!("cannot create {}: {e}", root.display()))?;
    let path = root.join(LOCK_NAME);
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts
        .open(&path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    for _ in 0..400 {
        match crate::platform::try_lock_thread_file(&file)
            .map_err(|e| format!("cannot lock attachment registry: {e}"))?
        {
            crate::platform::LockAttempt::Acquired => return Ok(RegistryLock { file }),
            crate::platform::LockAttempt::Busy => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }
    Err("attachment registry is busy".into())
}

fn load_registry(root: &Path) -> Result<Registry, String> {
    let path = root.join(REGISTRY_NAME);
    match std::fs::read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Registry {
            v: REGISTRY_VERSION,
            entries: BTreeMap::new(),
        }),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
        Ok(bytes) => {
            let reg: Registry = serde_json::from_slice(&bytes)
                .map_err(|e| format!("corrupt attachment registry {}: {e}", path.display()))?;
            if reg.v > REGISTRY_VERSION {
                return Err(format!(
                    "attachment registry {} has future version {}",
                    path.display(),
                    reg.v
                ));
            }
            Ok(reg)
        }
    }
}

fn save_registry(root: &Path, reg: &Registry) -> Result<(), String> {
    let path = root.join(REGISTRY_NAME);
    let body = serde_json::to_vec_pretty(reg).map_err(|e| e.to_string())?;
    crate::core::fsx::write_atomic(&path, &body, Some(0o600))
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

fn update_registry<F: FnOnce(&mut Registry, u64)>(root: &Path, change: F) -> Result<(), String> {
    let _process_guard = lock(&PROCESS_LOCK);
    let _guard = lock_registry(root)?;
    let mut reg = load_registry(root)?;
    change(&mut reg, now_ms());
    reg.v = REGISTRY_VERSION;
    save_registry(root, &reg)
}

fn rel_key(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let mut parts = Vec::new();
    for component in rel.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            _ => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

fn key_path(root: &Path, key: &str) -> Option<PathBuf> {
    if key.is_empty() {
        return None;
    }
    let mut path = root.to_path_buf();
    for part in key.split('/') {
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.contains('\\')
            || part.contains(':')
        {
            return None;
        }
        path.push(part);
    }
    Some(path)
}

fn is_managed_name(name: &str) -> bool {
    name.starts_with("paste-") || name.starts_with("clipboard-")
}

fn is_link_like(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// Validate that `path` is a regular managed file strictly inside `root`
/// with no symlink/junction/reparse component between root and the file.
fn safe_managed_target(root: &Path, key: &str) -> Option<PathBuf> {
    let path = key_path(root, key)?;
    let rel = path.strip_prefix(root).ok()?;
    let mut current = root.to_path_buf();
    let components: Vec<_> = rel.components().collect();
    if components.is_empty() {
        return None;
    }
    for (i, component) in components.iter().enumerate() {
        let Component::Normal(part) = component else {
            return None;
        };
        current.push(part);
        let meta = std::fs::symlink_metadata(&current).ok()?;
        if is_link_like(&meta) {
            return None;
        }
        if i + 1 == components.len() {
            if !meta.is_file() {
                return None;
            }
            let name = current.file_name()?.to_str()?;
            if !is_managed_name(name) {
                return None;
            }
        } else if !meta.is_dir() {
            return None;
        }
    }
    Some(path)
}

fn new_entry(state: &str, now: u64) -> Entry {
    Entry {
        state: state.to_string(),
        created_ms: now,
        updated_ms: now,
        discarded_ms: None,
        orphan_since_ms: None,
        threads: Vec::new(),
        sha256: None,
        original_name: None,
    }
}

fn ensure_entry<'a>(reg: &'a mut Registry, key: &str, now: u64) -> &'a mut Entry {
    reg.entries
        .entry(key.to_string())
        .or_insert_with(|| new_entry("draft", now))
}

fn log_update_error(result: Result<(), String>) {
    if let Err(e) = result {
        eprintln!("Warning: attachment registry update skipped: {e}");
    }
}

/// Register a newly created attachment file as an unsent draft with its
/// content SHA-256. Existing registry failures never break paste itself; an
/// unregistered file is protected as legacy at the next sweep.
pub fn register_draft_bytes(path: &Path, bytes: &[u8]) {
    register_draft_sha(path, Some(sha256_hex(bytes)));
}

fn register_draft_sha(path: &Path, sha: Option<String>) {
    let root = attachments_root();
    let Some(key) = rel_key(&root, path) else {
        return;
    };
    let original_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_string);
    log_update_error(update_registry(&root, |reg, now| {
        let entry = ensure_entry(reg, &key, now);
        if entry.state != "sent" {
            entry.state = "draft".into();
        }
        if entry.created_ms == 0 {
            entry.created_ms = now;
        }
        entry.updated_ms = now;
        if sha.is_some() {
            entry.sha256 = sha;
        }
        if entry.original_name.is_none() {
            entry.original_name = original_name;
        }
        entry.discarded_ms = None;
    }));
}

fn set_path_states(paths: &[PathBuf], state: &str, thread: Option<&str>) {
    if paths.is_empty() {
        return;
    }
    let root = attachments_root();
    let keys: Vec<String> = paths
        .iter()
        .filter_map(|p| rel_key(&root, p))
        .filter(|key| key_path(&root, key).is_some_and(|path| path.is_file()))
        .collect();
    if keys.is_empty() {
        return;
    }
    log_update_error(update_registry(&root, |reg, now| {
        for key in keys {
            let entry = ensure_entry(reg, &key, now);
            match state {
                "discarded" => {
                    entry.state = "discarded".into();
                    entry.discarded_ms = Some(now);
                    entry.updated_ms = now;
                }
                "sending" => {
                    if entry.state != "sent" {
                        entry.state = "sending".into();
                    }
                    entry.updated_ms = now;
                }
                "failed" => {
                    // Keep the file for retry even if a partial round was
                    // persisted before the failure; recorded thread refs stay
                    // so a later sweep can promote it back to sent.
                    entry.state = "failed".into();
                    entry.updated_ms = now;
                }
                "sent" => {
                    entry.state = "sent".into();
                    if let Some(thread) = thread
                        && !entry.threads.iter().any(|t| t == thread)
                    {
                        entry.threads.push(thread.to_string());
                        entry.threads.sort();
                    }
                    entry.orphan_since_ms = None;
                    entry.discarded_ms = None;
                    entry.updated_ms = now;
                }
                "ok" => {
                    if matches!(entry.state.as_str(), "sending" | "draft") {
                        entry.state = "sent".into();
                    }
                    entry.updated_ms = now;
                }
                _ => {}
            }
        }
    }));
}

pub fn mark_discarded(paths: &[PathBuf]) {
    set_path_states(paths, "discarded", None);
}

pub fn mark_submitted(paths: &[PathBuf]) {
    set_path_states(paths, "sending", None);
}

/// Mark task outcome: success promotes still-pending entries to sent (thread
/// references were already added by persist_round); failure keeps the files
/// as `failed` for retry instead of deleting them.
pub fn mark_task_result(paths: &[PathBuf], ok: bool) {
    set_path_states(paths, if ok { "ok" } else { "failed" }, None);
}

/// Resolve managed attachments mentioned by filename in prompt text.
pub fn paths_in_text(text: &str) -> Vec<PathBuf> {
    if text.is_empty() || (!text.contains("paste-") && !text.contains("clipboard-")) {
        return Vec::new();
    }
    let root = attachments_root();
    let Ok(reg) = load_registry(&root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for key in reg.entries.keys() {
        let Some(name) = key.rsplit('/').next() else {
            continue;
        };
        if text.contains(name)
            && let Some(path) = key_path(&root, key)
        {
            out.push(path);
        }
    }
    out.sort();
    out.dedup();
    out
}

pub fn paths_in_messages(messages: &[crate::providers::Msg], prompt: &str) -> Vec<PathBuf> {
    use crate::providers::Msg;
    let root = attachments_root();
    let mut out = paths_in_text(prompt);
    for message in messages {
        match message {
            Msg::User { text, attachments } => {
                out.extend(paths_in_text(text));
                for attachment in attachments {
                    if let Some(path) = attachment.path.as_deref()
                        && let Some(key) = rel_key(&root, Path::new(path))
                        && let Some(resolved) = key_path(&root, &key)
                    {
                        out.push(resolved);
                    }
                }
            }
            Msg::ToolResult { attachments, .. } => {
                for attachment in attachments {
                    if let Some(path) = attachment.path.as_deref()
                        && let Some(key) = rel_key(&root, Path::new(path))
                        && let Some(resolved) = key_path(&root, &key)
                    {
                        out.push(resolved);
                    }
                }
            }
            _ => {}
        }
    }
    out.sort();
    out.dedup();
    out
}

pub fn managed_attachment_paths(attachments: &[crate::providers::Attachment]) -> Vec<PathBuf> {
    let root = attachments_root();
    let mut out: Vec<PathBuf> = attachments
        .iter()
        .filter_map(|a| a.path.as_deref())
        .filter_map(|p| rel_key(&root, Path::new(p)))
        .filter_map(|key| key_path(&root, &key))
        .collect();
    out.sort();
    out.dedup();
    out
}

pub fn mark_messages_sent(thread_id: &str, prompt: &str, messages: &[crate::providers::Msg]) {
    if thread_id.is_empty() {
        return;
    }
    let paths = paths_in_messages(messages, prompt);
    set_path_states(&paths, "sent", Some(thread_id));
}

/// Copy a user-referenced local image into the managed session attachment
/// directory and register it as a draft. The original user file is only read,
/// never modified or deleted. Files already under the managed root are
/// reused as-is.
pub fn adopt_image(source: &Path, mime_hint: &str) -> Result<PathBuf, String> {
    let root = attachments_root();
    if rel_key(&root, source).is_some() {
        return Ok(source.to_path_buf());
    }
    let meta = std::fs::metadata(source)
        .map_err(|e| format!("attachment does not exist: {} ({e})", source.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "attachment {} is not a regular file",
            source.display()
        ));
    }
    if meta.len() > crate::core::http::MAX_ATTACHMENT_BYTES as u64 {
        return Err(format!(
            "attachment {} is {} (over the {} limit)",
            source.display(),
            crate::core::text::human_bytes(meta.len()),
            crate::core::text::human_bytes(crate::core::http::MAX_ATTACHMENT_BYTES as u64)
        ));
    }
    let bytes = std::fs::read(source)
        .map_err(|e| format!("cannot read attachment {}: {e}", source.display()))?;
    let mime = crate::core::attachments::sniff_mime(&bytes).unwrap_or(mime_hint);
    let ext = match mime {
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "png",
    };
    let dir = session_dir();
    crate::core::fsx::create_private_dir_all(&dir)
        .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let target = dir.join(format!("clipboard-{}.{}", crate::core::db::ulid(), ext));
    crate::core::fsx::write_private(&target, &bytes)
        .map_err(|e| format!("cannot write {}: {e}", target.display()))?;
    register_draft_bytes(&target, &bytes);
    Ok(target)
}

fn collect_managed_files(root: &Path, dir: &Path, out: &mut BTreeMap<String, (PathBuf, u64)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if is_link_like(&meta) {
            continue;
        }
        if meta.is_dir() {
            collect_managed_files(root, &path, out);
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !is_managed_name(name) {
            continue;
        }
        let Some(key) = rel_key(root, &path) else {
            continue;
        };
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        out.insert(key, (path, mtime));
    }
}

fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')
}

/// Scan all thread JSONL files once for managed attachment filenames. Returns
/// `(thread_id -> referenced keys map, complete)`; any unreadable thread file
/// marks the scan incomplete so GC refuses deletions.
fn scan_thread_references(
    threads_dir: &Path,
    names: &BTreeMap<String, Vec<String>>,
) -> (BTreeMap<String, BTreeSet<String>>, bool) {
    let mut refs: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(threads_dir) else {
        return (refs, true);
    };
    let mut complete = true;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            complete = false;
            continue;
        };
        if is_link_like(&meta) || !meta.is_file() {
            continue;
        }
        let Some(thread_id) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(file) = std::fs::File::open(&path) else {
            complete = false;
            continue;
        };
        let mut reader = std::io::BufReader::new(file);
        let mut carry: Vec<u8> = Vec::new();
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            let Ok(read) = reader.read(&mut chunk) else {
                complete = false;
                break;
            };
            if read == 0 {
                break;
            }
            let mut buf = std::mem::take(&mut carry);
            buf.extend_from_slice(&chunk[..read]);
            let keep_from = buf.len().saturating_sub(96);
            let scan_end = keep_from;
            let mut i = 0usize;
            while i < scan_end {
                let marker_len = if buf[i..].starts_with(b"paste-") {
                    Some(6)
                } else if buf[i..].starts_with(b"clipboard-") {
                    Some(10)
                } else {
                    None
                };
                let Some(marker_len) = marker_len else {
                    i += 1;
                    continue;
                };
                let mut end = i + marker_len;
                while end < buf.len() && is_name_byte(buf[end]) {
                    end += 1;
                }
                if let Ok(name) = std::str::from_utf8(&buf[i..end])
                    && let Some(keys) = names.get(name)
                {
                    for key in keys {
                        refs.entry(key.clone())
                            .or_default()
                            .insert(thread_id.to_string());
                    }
                }
                i = end.max(i + 1);
            }
            carry = buf[keep_from..].to_vec();
        }
        // flush possible marker at end of smaller file (carry contains final bytes)
        let mut i = 0usize;
        while i < carry.len() {
            let marker_len = if carry[i..].starts_with(b"paste-") {
                Some(6)
            } else if carry[i..].starts_with(b"clipboard-") {
                Some(10)
            } else {
                None
            };
            let Some(marker_len) = marker_len else {
                i += 1;
                continue;
            };
            let mut end = i + marker_len;
            while end < carry.len() && is_name_byte(carry[end]) {
                end += 1;
            }
            if let Ok(name) = std::str::from_utf8(&carry[i..end])
                && let Some(keys) = names.get(name)
            {
                for key in keys {
                    refs.entry(key.clone())
                        .or_default()
                        .insert(thread_id.to_string());
                }
            }
            i = end.max(i + 1);
        }
    }
    (refs, complete)
}

/// Run lifecycle GC against explicit root/threads paths and clock (tests use
/// this to simulate 31/90/365-day ages without touching real user state).
pub fn gc_at(root: &Path, threads_dir: &Path, now: u64) -> GcReport {
    let mut report = GcReport::default();
    let Ok(root_meta) = std::fs::symlink_metadata(root) else {
        return report;
    };
    if !root_meta.is_dir() || is_link_like(&root_meta) {
        report.skipped = true;
        return report;
    }
    let _process_guard = lock(&PROCESS_LOCK);
    let Ok(_guard) = lock_registry(root) else {
        report.skipped = true;
        return report;
    };
    let mut reg = match load_registry(root) {
        Ok(reg) => reg,
        Err(e) => {
            eprintln!("Warning: attachment sweep skipped: {e}");
            report.skipped = true;
            return report;
        }
    };
    let mut files = BTreeMap::new();
    collect_managed_files(root, root, &mut files);
    let mut names: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for key in files.keys() {
        if let Some(name) = key.rsplit('/').next() {
            names.entry(name.to_string()).or_default().push(key.clone());
        }
    }
    let needs_references = !names.is_empty()
        && files.keys().any(|key| {
            reg.entries
                .get(key)
                .is_none_or(|entry| matches!(entry.state.as_str(), "sent" | "legacy" | "sending"))
        });
    let (refs, complete) = if needs_references {
        scan_thread_references(threads_dir, &names)
    } else {
        (BTreeMap::new(), true)
    };
    if !complete {
        eprintln!(
            "Warning: attachment sweep skipped deletions because a thread file could not be read"
        );
        report.skipped = true;
        return report;
    }
    let mut changed = false;
    // Strip entries whose file vanished or whose key escapes the root.
    let vanished: Vec<String> = reg
        .entries
        .keys()
        .filter(|key| !files.contains_key(*key))
        .cloned()
        .collect();
    for key in vanished {
        reg.entries.remove(&key);
        changed = true;
    }
    // Migrate/adopt files without a registry entry from older versions.
    for (key, (path, mtime)) in &files {
        if reg.entries.contains_key(key) {
            continue;
        }
        let thread_refs = refs.get(key);
        if let Some(threads) = thread_refs {
            let mut entry = new_entry("sent", *mtime);
            entry.threads = threads.iter().cloned().collect();
            entry.updated_ms = now;
            entry.sha256 = std::fs::read(path).ok().map(|b| sha256_hex(&b));
            reg.entries.insert(key.clone(), entry);
            report.migrated_legacy += 1;
        } else {
            let mut entry = new_entry("legacy", *mtime);
            entry.updated_ms = now;
            entry.original_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_string);
            reg.entries.insert(key.clone(), entry);
            report.kept_legacy += 1;
        }
        changed = true;
    }
    let keys: Vec<String> = reg.entries.keys().cloned().collect();
    for key in keys {
        let Some((_, _mtime)) = files.get(&key) else {
            continue;
        };
        let Some(safe_path) = safe_managed_target(root, &key) else {
            // A symlink/junction/foreign path is never touched or followed.
            continue;
        };
        let ref_set = refs.get(&key);
        let mut remove = false;
        {
            let Some(entry) = reg.entries.get_mut(&key) else {
                continue;
            };
            if let Some(threads) = ref_set {
                let new_threads: Vec<String> = threads.iter().cloned().collect();
                if entry.state != "sent"
                    || entry.threads != new_threads
                    || entry.orphan_since_ms.is_some()
                {
                    entry.state = "sent".into();
                    entry.threads = new_threads;
                    entry.orphan_since_ms = None;
                    entry.discarded_ms = None;
                    changed = true;
                    report.updated_references += 1;
                }
                continue;
            }
            match entry.state.as_str() {
                "draft" | "sending" | "failed" | "legacy" => {}
                "discarded" => {
                    let since = entry.discarded_ms.unwrap_or(entry.updated_ms);
                    if now.saturating_sub(since) > DISCARDED_TTL_MS {
                        remove = true;
                    }
                }
                "sent" => {
                    if entry.orphan_since_ms.is_none() {
                        entry.orphan_since_ms = Some(now);
                        changed = true;
                    }
                    let ttl = if entry.threads.is_empty() {
                        ORPHAN_TTL_MS
                    } else {
                        DELETED_SESSION_TTL_MS
                    };
                    if now.saturating_sub(entry.orphan_since_ms.unwrap()) > ttl {
                        remove = true;
                    }
                }
                _ => {}
            }
        }
        if remove && std::fs::remove_file(&safe_path).is_ok() {
            report.removed_files += 1;
            reg.entries.remove(&key);
            changed = true;
        }
    }
    // Drop empty session directories; never remove the root itself.
    fn prune_empty_dirs(root: &Path, dir: &Path, report: &mut GcReport) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if is_link_like(&meta) || !meta.is_dir() || path == root {
                continue;
            }
            prune_empty_dirs(root, &path, report);
            if std::fs::read_dir(&path)
                .map(|mut it| it.next().is_none())
                .unwrap_or(false)
                && std::fs::remove_dir(&path).is_ok()
            {
                report.removed_dirs += 1;
            }
        }
    }
    prune_empty_dirs(root, root, &mut report);
    if changed {
        reg.v = REGISTRY_VERSION;
        if let Err(e) = save_registry(root, &reg) {
            eprintln!("Warning: attachment registry save failed: {e}");
        }
    }
    report
}

/// Startup sweep using the process user dir and thread store.
pub fn gc_now() -> GcReport {
    gc_at(
        &attachments_root(),
        &crate::core::config::threads_dir(),
        now_ms(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000_000;

    fn setup(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
        let dir = crate::core::testutil::scratch_dir(tag);
        let root = dir.join("attachments");
        let threads = dir.join("threads");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&threads).unwrap();
        (dir, root, threads)
    }

    fn add_file(root: &Path, rel: &str, content: &[u8]) -> PathBuf {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, content).unwrap();
        path
    }

    fn add_thread(threads: &Path, id: &str, body: &str) {
        std::fs::write(threads.join(format!("{id}.jsonl")), body).unwrap();
    }

    fn entry_for(state: &str) -> Entry {
        let mut entry = new_entry(state, NOW - 400 * DAY_MS);
        entry.updated_ms = NOW - 400 * DAY_MS;
        entry
    }

    fn write_registry<I, K>(root: &Path, entries: I)
    where
        I: IntoIterator<Item = (K, Entry)>,
        K: Into<String>,
    {
        let mut reg = Registry {
            v: REGISTRY_VERSION,
            entries: BTreeMap::new(),
        };
        for (key, entry) in entries {
            reg.entries.insert(key.into(), entry);
        }
        std::fs::create_dir_all(root).unwrap();
        save_registry(root, &reg).unwrap();
    }

    fn read_registry(root: &Path) -> Registry {
        load_registry(root).unwrap()
    }

    #[test]
    fn valid_session_attachments_survive_31_90_365_days() {
        let (_dir, root, threads) = setup("lifecycle-valid");
        let mut entries = Vec::new();
        let mut rels = Vec::new();
        let mut bodies = String::new();
        for (i, days) in [31u64, 90, 365].into_iter().enumerate() {
            let name = format!("paste-0000000000000000000000000{i}.txt");
            let rel = format!("session-a/{name}");
            add_file(&root, &rel, name.as_bytes());
            bodies.push_str(&format!("prompt mentions {name}\n"));
            let mut entry = entry_for("sent");
            entry.created_ms = NOW - days * DAY_MS;
            entry.updated_ms = entry.created_ms;
            entry.threads = vec!["thread-a".into()];
            entries.push((rel.clone(), entry));
            rels.push(rel);
        }
        add_thread(&threads, "thread-a", &bodies);
        write_registry(&root, entries);
        let report = gc_at(&root, &threads, NOW + 365 * DAY_MS);
        assert_eq!(report.removed_files, 0, "{report:?}");
        for rel in &rels {
            assert!(
                root.join(rel).exists(),
                "valid session attachment removed: {rel}"
            );
        }
        let reg = read_registry(&root);
        assert_eq!(reg.entries.len(), 3);
        for entry in reg.entries.values() {
            assert_eq!(entry.state, "sent");
            assert_eq!(entry.threads, vec!["thread-a".to_string()]);
        }
    }

    #[test]
    fn deleted_session_attachment_is_cleaned_after_seven_days_not_before() {
        let (_dir, root, threads) = setup("lifecycle-deleted");
        let rel = "session-a/paste-00000000000000000000000001.txt";
        add_file(&root, rel, b"data");
        let mut entry = entry_for("sent");
        entry.threads = vec!["gone-thread".into()];
        write_registry(&root, vec![(rel, entry)]);
        let first = gc_at(&root, &threads, NOW);
        assert_eq!(first.removed_files, 0);
        assert!(root.join(rel).exists());
        assert_eq!(read_registry(&root).entries[rel].orphan_since_ms, Some(NOW));
        assert_eq!(gc_at(&root, &threads, NOW + 6 * DAY_MS).removed_files, 0);
        assert!(root.join(rel).exists());
        let report = gc_at(&root, &threads, NOW + 8 * DAY_MS);
        assert_eq!(report.removed_files, 1, "{report:?}");
        assert!(!root.join(rel).exists());
        assert!(!read_registry(&root).entries.contains_key(rel));
    }

    #[test]
    fn shared_attachment_survives_until_every_referencing_thread_is_gone() {
        let (_dir, root, threads) = setup("lifecycle-shared");
        let rel = "session-a/clipboard-00000000000000000000000001.png";
        add_file(&root, rel, b"png");
        add_thread(&threads, "thread-a", &format!("see {rel} tail"));
        add_thread(&threads, "thread-b", &format!("fork copy {rel} tail"));
        let mut entry = entry_for("sent");
        entry.threads = vec!["thread-a".into()];
        write_registry(&root, vec![(rel, entry)]);
        std::fs::remove_file(threads.join("thread-a.jsonl")).unwrap();
        let report = gc_at(&root, &threads, NOW + 365 * DAY_MS);
        assert_eq!(report.removed_files, 0);
        assert!(root.join(rel).exists());
        let reg = read_registry(&root);
        assert_eq!(reg.entries[rel].threads, vec!["thread-b".to_string()]);
        std::fs::remove_file(threads.join("thread-b.jsonl")).unwrap();
        assert_eq!(gc_at(&root, &threads, NOW + 366 * DAY_MS).removed_files, 0);
        assert!(root.join(rel).exists());
        assert_eq!(gc_at(&root, &threads, NOW + 374 * DAY_MS).removed_files, 1);
        assert!(!root.join(rel).exists());
    }

    #[test]
    fn unsent_orphan_is_cleaned_after_thirty_days_while_drafts_and_failures_stay() {
        let (_dir, root, threads) = setup("lifecycle-states");
        let rel_orphan = "session-a/paste-00000000000000000000000010.txt";
        let rel_draft = "session-a/paste-00000000000000000000000011.txt";
        let rel_failed = "session-a/paste-00000000000000000000000012.txt";
        let rel_discarded = "session-a/paste-00000000000000000000000013.txt";
        let rel_discarded_fresh = "session-a/paste-00000000000000000000000014.txt";
        for rel in [
            rel_orphan,
            rel_draft,
            rel_failed,
            rel_discarded,
            rel_discarded_fresh,
        ] {
            add_file(&root, rel, b"payload");
        }
        let mut orphan = entry_for("sent");
        orphan.orphan_since_ms = Some(NOW - 31 * DAY_MS);
        let draft = entry_for("draft");
        let failed = entry_for("failed");
        let mut discarded = entry_for("discarded");
        discarded.discarded_ms = Some(NOW - 25 * 60 * 60 * 1000);
        let mut discarded_fresh = entry_for("discarded");
        discarded_fresh.discarded_ms = Some(NOW - 23 * 60 * 60 * 1000);
        write_registry(
            &root,
            vec![
                (rel_orphan, orphan),
                (rel_draft, draft),
                (rel_failed, failed),
                (rel_discarded, discarded),
                (rel_discarded_fresh, discarded_fresh),
            ],
        );
        let report = gc_at(&root, &threads, NOW);
        assert_eq!(report.removed_files, 2, "{report:?}");
        assert!(!root.join(rel_orphan).exists(), "30d orphan removed");
        assert!(!root.join(rel_discarded).exists(), "24h discarded removed");
        assert!(root.join(rel_draft).exists(), "valid unsent draft kept");
        assert!(root.join(rel_failed).exists(), "failed/waiting retry kept");
        assert!(
            root.join(rel_discarded_fresh).exists(),
            "recent discarded kept"
        );
    }

    #[test]
    fn compaction_keeps_attachment_references_and_restart_persists_layout() {
        let (_dir, root, threads) = setup("lifecycle-compaction");
        let name = "clipboard-00000000000000000000000020.png";
        let rel = format!("session-a/{name}");
        add_file(&root, &rel, b"pixels");
        let thread_body = format!(
            "{{\"v\":2,\"prompt\":\"old turn {name}\"}}\n{{\"v\":2,\"prompt\":\"summary after compaction\"}}\n"
        );
        add_thread(&threads, "thread-compact", &thread_body);
        let mut entry = entry_for("sent");
        entry.threads = vec!["thread-compact".into()];
        write_registry(&root, vec![(&rel, entry)]);
        let report = gc_at(&root, &threads, NOW + 365 * DAY_MS);
        assert_eq!(report.removed_files, 0);
        assert!(root.join(&rel).exists());
        let reg = read_registry(&root);
        assert_eq!(reg.entries[&rel].state, "sent");
        assert_eq!(
            reg.entries[&rel].threads,
            vec!["thread-compact".to_string()]
        );
    }

    #[test]
    fn legacy_attachments_are_migrated_or_protected_never_blindly_deleted() {
        let (_dir, root, threads) = setup("lifecycle-legacy");
        let referenced = "session-old/paste-00000000000000000000000030.txt";
        let orphan = "session-old/paste-00000000000000000000000031.txt";
        add_file(&root, referenced, b"old referenced");
        add_file(&root, orphan, b"old orphan");
        add_thread(
            &threads,
            "old-thread",
            "legacy turn mentions paste-00000000000000000000000030.txt\n",
        );
        let report = gc_at(&root, &threads, NOW + 1000 * DAY_MS);
        assert_eq!(report.removed_files, 0);
        assert_eq!(report.migrated_legacy, 1);
        assert_eq!(report.kept_legacy, 1);
        assert!(root.join(referenced).exists());
        assert!(root.join(orphan).exists());
        let reg = read_registry(&root);
        assert_eq!(reg.entries[referenced].state, "sent");
        assert_eq!(
            reg.entries[referenced].threads,
            vec!["old-thread".to_string()]
        );
        assert_eq!(reg.entries[orphan].state, "legacy");
    }

    #[test]
    fn registry_keys_and_symlinks_cannot_escape_or_delete_external_files() {
        let (dir, root, threads) = setup("lifecycle-boundary");
        let outside = dir.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let victim = outside.join("paste-00000000000000000000000040.txt");
        std::fs::write(&victim, b"do not delete").unwrap();
        let rel = "session-a/paste-00000000000000000000000041.txt";
        add_file(&root, rel, b"managed");
        let mut entry = entry_for("discarded");
        entry.discarded_ms = Some(NOW - 48 * 60 * 60 * 1000);
        write_registry(
            &root,
            vec![
                (
                    "../outside/paste-00000000000000000000000040.txt",
                    entry.clone(),
                ),
                (rel, entry),
            ],
        );
        let link = root.join("session-link");
        #[cfg(windows)]
        let _linked = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&outside)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        #[cfg(not(windows))]
        let _linked = std::os::unix::fs::symlink(&outside, &link).is_ok();
        let report = gc_at(&root, &threads, NOW);
        assert_eq!(
            report.removed_files, 1,
            "only the real managed file goes: {report:?}"
        );
        assert!(!root.join(rel).exists());
        assert!(victim.exists(), "external file must never be deleted");
        if link.exists() || std::fs::symlink_metadata(&link).is_ok() {
            #[cfg(windows)]
            {
                let _ = std::process::Command::new("cmd")
                    .args(["/C", "rmdir"])
                    .arg(&link)
                    .status();
            }
            #[cfg(not(windows))]
            {
                let _ = std::fs::remove_file(&link);
            }
        }
        assert!(key_path(&root, "../outside/x.txt").is_none());
        assert!(key_path(&root, "/abs/paste-x.txt").is_none());
        assert!(key_path(&root, "a//b.txt").is_none());
    }

    #[test]
    fn registry_records_draft_sha256_and_adopt_image_copies_without_touching_source() {
        let dir = crate::core::testutil::scratch_dir("lifecycle-register");
        let root = dir.join("attachments");
        let session = root.join("session-test");
        let source = dir.join("original.png");
        let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00";
        std::fs::write(&source, png).unwrap();
        with_test_dirs(root.clone(), session.clone(), || {
            let owned = adopt_image(&source, "image/png").unwrap();
            assert!(owned.starts_with(&session));
            assert_eq!(std::fs::read(&owned).unwrap(), png);
            assert_eq!(std::fs::read(&source).unwrap(), png, "source untouched");
            let reg = read_registry(&root);
            let key = rel_key(&root, &owned).unwrap();
            let entry = &reg.entries[&key];
            assert_eq!(entry.state, "draft");
            assert_eq!(entry.sha256.as_deref(), Some(sha256_hex(png).as_str()));
        });
        assert!(source.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_registry_is_preserved_and_never_causes_blind_deletion() {
        let (_dir, root, threads) = setup("lifecycle-corrupt");
        let rel = "session-a/paste-00000000000000000000000060.txt";
        add_file(&root, rel, b"data");
        let broken = b"{ this is not valid json";
        std::fs::write(root.join(REGISTRY_NAME), broken).unwrap();
        let report = gc_at(&root, &threads, NOW + 1000 * DAY_MS);
        assert!(report.skipped);
        assert_eq!(report.removed_files, 0);
        assert!(
            root.join(rel).exists(),
            "file must survive corrupt registry"
        );
        assert_eq!(
            std::fs::read(root.join(REGISTRY_NAME)).unwrap(),
            broken,
            "corrupt registry must not be overwritten blindly"
        );
    }

    #[test]
    fn concurrent_registry_updates_are_serialized_and_lossless() {
        let dir = crate::core::testutil::scratch_dir("lifecycle-concurrent");
        let root = dir.join("attachments");
        std::fs::create_dir_all(&root).unwrap();
        let root = std::sync::Arc::new(root);
        let mut handles = Vec::new();
        for t in 0..8usize {
            let root = root.clone();
            handles.push(std::thread::spawn(move || {
                for i in 0..25usize {
                    let key = format!("session-{t}/paste-{i:026}.txt");
                    update_registry(&root, |reg, now| {
                        let mut entry = new_entry("draft", now);
                        entry.updated_ms = now;
                        reg.entries.insert(key.clone(), entry);
                    })
                    .unwrap();
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        let reg = load_registry(&root).unwrap();
        assert_eq!(reg.entries.len(), 8 * 25);
        let parsed: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root.join(REGISTRY_NAME)).unwrap()).unwrap();
        assert_eq!(parsed["entries"].as_object().unwrap().len(), 8 * 25);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_handles_large_thread_lines_across_chunk_boundaries() {
        let dir = crate::core::testutil::scratch_dir("lifecycle-scan-chunk");
        let root = dir.join("attachments");
        let threads = dir.join("threads");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&threads).unwrap();
        let name = "paste-00000000000000000000000050.txt";
        let rel = format!("session-a/{name}");
        add_file(&root, &rel, b"x");
        let mut body = "A".repeat(64 * 1024 - 10);
        body.push_str(name);
        body.push_str(&"B".repeat(100));
        add_thread(&threads, "big-thread", &body);
        let mut entry = entry_for("sent");
        entry.threads = vec!["big-thread".into()];
        write_registry(&root, vec![(rel.clone(), entry)]);
        let report = gc_at(&root, &threads, NOW + 365 * DAY_MS);
        assert_eq!(report.removed_files, 0);
        assert!(root.join(&rel).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
