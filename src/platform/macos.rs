//! macOS-specific platform deltas: the new-process-group syscall and the
//! clipboard. Everything else POSIX lives in `unix.rs`.

use std::process::Command;

use super::Clip;

/// Start the shell in a new process group. Darwin's `setsid` symbol has
/// historical link availability risk, so `setpgid(0, 0)` is the conservative
/// POSIX choice here. The tree is still group-killable.
pub(super) fn configure_shell_command(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    unsafe extern "C" {
        fn setpgid(pid: i32, pgid: i32) -> i32;
    }
    unsafe {
        command.pre_exec(|| {
            if setpgid(0, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Image bytes from the clipboard, if any: AppleScript writes the PNGf
/// record to a temp file (osascript cannot emit binary to stdout).
fn paste_clipboard_image() -> Result<Clip, String> {
    let path = std::env::temp_dir().join(format!("yak-paste-{}.png", std::process::id()));
    let script = format!(
        "set theFile to (open for access (POSIX file \"{}\") with write permission)\n\
         write (the clipboard as \u{ab}class PNGf\u{bb}) to theFile\n\
         close access theFile",
        path.display()
    );
    let ok = Command::new("osascript")
        .args(["-e", &script])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !ok {
        let _ = std::fs::remove_file(&path);
        return Err("no image on the clipboard".into());
    }
    let bytes = std::fs::read(&path).unwrap_or_default();
    let _ = std::fs::remove_file(&path);
    if bytes.is_empty() {
        return Err("no image on the clipboard".into());
    }
    Ok(Clip::Bytes(bytes))
}

/// Clipboard content for Ctrl+V: image pixels when available, otherwise the
/// plain-text clipboard through pbpaste.
pub fn paste_clipboard() -> Result<Clip, String> {
    match paste_clipboard_image() {
        Ok(clip) => Ok(clip),
        Err(image_error) => match Command::new("pbpaste").output() {
            Ok(out) if out.status.success() && !out.stdout.is_empty() => Ok(Clip::Text(
                String::from_utf8_lossy(&out.stdout).into_owned(),
            )),
            _ => Err(image_error),
        },
    }
}

/// `struct proc_bsdinfo` from `<libproc.h>`; `pbi_start_tvsec`/`usec` are the
/// process's creation time. Only those two fields are read, but the full
/// layout is declared so `proc_pidinfo` fills the correct offsets.
#[repr(C)]
#[allow(dead_code)]
struct ProcBsdInfo {
    pbi_flags: u32,
    pbi_status: u32,
    pbi_xstatus: u32,
    pbi_pid: u32,
    pbi_ppid: u32,
    pbi_uid: u32,
    pbi_gid: u32,
    pbi_ruid: u32,
    pbi_rgid: u32,
    pbi_svuid: u32,
    pbi_svgid: u32,
    rfu_1: u32,
    pbi_comm: [u8; 16],
    pbi_name: [u8; 32],
    pbi_nfiles: u32,
    pbi_pgid: u32,
    pbi_pjobc: u32,
    e_tdev: u32,
    e_tpgid: u32,
    pbi_nice: i32,
    pbi_start_tvsec: u64,
    pbi_start_tvusec: u64,
}

#[link(name = "proc")]
unsafe extern "C" {
    fn proc_pidinfo(
        pid: i32,
        flavor: i32,
        arg: u64,
        buffer: *mut std::ffi::c_void,
        buffersize: i32,
    ) -> i32;
}

/// macOS has no `/proc`; ask libproc for the BSD info record and format its
/// start time. A failed or short read is `None` (unknown), never fatal.
pub(super) fn process_start_time(pid: u32) -> Option<String> {
    const PROC_PIDTBSDINFO: i32 = 3;
    let mut info = std::mem::MaybeUninit::<ProcBsdInfo>::zeroed();
    let size = std::mem::size_of::<ProcBsdInfo>() as i32;
    let written = unsafe {
        proc_pidinfo(
            pid as i32,
            PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr() as *mut std::ffi::c_void,
            size,
        )
    };
    if written != size {
        return None;
    }
    // SAFETY: proc_pidinfo reported filling the whole zero-initialized record.
    let info = unsafe { info.assume_init() };
    Some(format!(
        "macos:{}.{:06}",
        info.pbi_start_tvsec, info.pbi_start_tvusec
    ))
}
