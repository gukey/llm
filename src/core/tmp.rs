//! Housekeeping for `~/.yak/tmp`: the scratch dir the editor drops pasted
//! clipboard images and ctrl+g buffers into. Thread files keep an attachment's
//! path as provenance, never its bytes, so nothing else ever revisits these
//! files — without a prune the directory grows for the life of the install.
//! Each agent start sweeps what has aged past the retention window.

use std::path::Path;
use std::time::{Duration, SystemTime};

/// A week: long enough that resuming a thread from earlier in the week still
/// finds the images it references, short enough that the dir stays bounded.
pub const RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Pasted text/image attachments live in `tmp/attachments/<session>/` and are
/// referenced by path from stored conversation messages; keep them longer than
/// the ordinary scratch dir so a resumed thread can still read them, then
/// garbage-collect only our own `paste-*` / `clipboard-*` files.
pub const ATTACHMENT_RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// Delete regular files in `dir` last modified more than `retention` before
/// `now`; returns how many went. A missing dir is simply nothing to do, and
/// an entry that cannot be stat'ed or removed is left alone rather than
/// failing the session that is only doing housekeeping.
pub fn prune_before(dir: &Path, now: SystemTime, retention: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let Ok(modified) = meta.modified() else {
            continue;
        };
        let age = now.duration_since(modified).unwrap_or_default();
        if age > retention && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Recursively prune our generated attachment files (names starting with
/// `paste-` or `clipboard-`) under the attachments tree, then drop empty
/// session directories. Anything else in the tree is left untouched.
fn prune_attachments_before(dir: &Path, now: SystemTime, retention: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        let path = entry.path();
        if meta.is_dir() {
            removed += prune_attachments_before(&path, now, retention);
            let _ = std::fs::remove_dir(&path);
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        let owned_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("paste-") || n.starts_with("clipboard-"));
        if !owned_name {
            continue;
        }
        let Ok(modified) = meta.modified() else {
            continue;
        };
        let age = now.duration_since(modified).unwrap_or_default();
        if age > retention && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Prune the user's tmp dir against the wall clock, and make what survives
/// owner-only (older builds left spilled command output world-readable).
pub fn prune_user_tmp() -> usize {
    let dir = crate::core::config::user_dir().join("tmp");
    let _ = crate::core::fsx::create_private_dir_all(&dir);
    crate::core::fsx::tighten_files(&dir);
    let removed = prune_before(&dir, SystemTime::now(), RETENTION);
    let attachments = dir.join("attachments");
    removed + prune_attachments_before(&attachments, SystemTime::now(), ATTACHMENT_RETENTION)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_drops_aged_files_and_keeps_fresh_ones() {
        let dir = crate::core::testutil::scratch_dir("tmp-prune");
        std::fs::write(dir.join("paste-fresh.png"), b"x").unwrap();
        std::fs::write(dir.join("paste-old.png"), b"x").unwrap();
        std::fs::create_dir(dir.join("inner")).unwrap();
        // the fresh file is created now, so a clock one retention past it is
        // exactly what "aged" means — no sleeping, no mtime surgery
        let now = SystemTime::now() + RETENTION + Duration::from_secs(60);
        assert_eq!(prune_before(&dir, now, RETENTION), 2);
        assert!(!dir.join("paste-fresh.png").exists());
        assert!(!dir.join("paste-old.png").exists());
        assert!(
            dir.join("inner").is_dir(),
            "directories are not ours to cut"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn attachment_prune_keeps_recent_and_foreign_files_and_drops_old_owned_ones() {
        let dir = crate::core::testutil::scratch_dir("tmp-attachments-prune");
        let session = dir.join("session-a");
        std::fs::create_dir_all(&session).unwrap();
        std::fs::write(session.join("paste-old.txt"), b"old").unwrap();
        std::fs::write(session.join("clipboard-old.png"), b"old").unwrap();
        std::fs::write(session.join("user-notes.txt"), b"keep").unwrap();
        let now = SystemTime::now() + ATTACHMENT_RETENTION + Duration::from_secs(60);
        assert_eq!(prune_attachments_before(&dir, now, ATTACHMENT_RETENTION), 2);
        assert!(!session.join("paste-old.txt").exists());
        assert!(!session.join("clipboard-old.png").exists());
        assert!(session.join("user-notes.txt").exists());
        // fresh files survive the normal retention window
        let fresh = crate::core::testutil::scratch_dir("tmp-attachments-fresh");
        std::fs::create_dir_all(fresh.join("session-b")).unwrap();
        std::fs::write(fresh.join("session-b").join("paste-now.txt"), b"now").unwrap();
        assert_eq!(
            prune_attachments_before(&fresh, SystemTime::now(), ATTACHMENT_RETENTION),
            0
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&fresh);
    }

    #[test]
    fn nothing_to_prune_is_not_an_error() {
        let dir = crate::core::testutil::scratch_path("tmp-absent");
        assert_eq!(prune_before(&dir, SystemTime::now(), RETENTION), 0);
    }

    #[test]
    fn a_file_inside_the_window_survives() {
        let dir = crate::core::testutil::scratch_dir("tmp-keep");
        std::fs::write(dir.join("paste-now.png"), b"x").unwrap();
        assert_eq!(prune_before(&dir, SystemTime::now(), RETENTION), 0);
        assert!(dir.join("paste-now.png").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
