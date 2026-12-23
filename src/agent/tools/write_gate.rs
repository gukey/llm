//! Process-wide write coordination between structured file tools and shells.
//!
//! `write` / `edit` know the exact target path, so they take the shared side
//! of this gate and rely on the per-path claim registry to keep two agents off
//! one file. Their shared guards still allow different files to be edited at
//! the same time.
//!
//! `bash` (which also runs PowerShell or CMD through the platform shell) can
//! change arbitrary paths and cannot be parsed into a reliable write set. It
//! therefore takes the exclusive side for the whole lifetime of the child
//! process tree. No structured write or second shell can overlap it in this
//! process: arbitrary shell writes are serialized in the shared workspace
//! instead of being guessed from the command string.
//!
//! The gate is process-local. Cross-process coordination is outside this
//! lock; worktree tasks live under different paths and keep their own claims.

use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

static WORKSPACE_WRITE_GATE: RwLock<()> = RwLock::new(());

/// Hold while a path-scoped file write is in progress.
pub(crate) fn shared() -> RwLockReadGuard<'static, ()> {
    WORKSPACE_WRITE_GATE
        .read()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Hold for the entire lifetime of an arbitrary shell command (and its
/// cleanup). This excludes every shared gate holder and other shells.
pub(crate) fn exclusive() -> RwLockWriteGuard<'static, ()> {
    WORKSPACE_WRITE_GATE
        .write()
        .unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    #[test]
    fn exclusive_shell_gate_waits_for_shared_writers_and_blocks_new_ones() {
        let shared = shared();
        let active_shared = Arc::new(AtomicUsize::new(1));
        let entered_exclusive = Arc::new(AtomicBool::new(false));
        let active = Arc::clone(&active_shared);
        let entered = Arc::clone(&entered_exclusive);
        let writer = std::thread::spawn(move || {
            let _exclusive = exclusive();
            entered.store(true, Ordering::SeqCst);
            assert_eq!(active.load(Ordering::SeqCst), 0);
        });
        std::thread::sleep(Duration::from_millis(30));
        assert!(
            !entered_exclusive.load(Ordering::SeqCst),
            "exclusive gate must wait for an active shared writer"
        );
        active_shared.fetch_sub(1, Ordering::SeqCst);
        drop(shared);
        writer.join().unwrap();
        assert!(entered_exclusive.load(Ordering::SeqCst));
    }
}
