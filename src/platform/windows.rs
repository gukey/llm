//! Windows console terminal, shell and desktop implementations.
//!
//! All Win32 calls are handwritten FFI into kernel32. No `windows` or
//! `windows-sys` crate is added.

use std::ffi::c_void;
use std::path::Path;
use std::process::Command;
use std::sync::Mutex;
use std::sync::OnceLock;

use super::{Clip, FileIdentity, LockAttempt, RawByte, TermSize};

const STD_INPUT_HANDLE: u32 = 0xFFFF_FFF6;
const STD_OUTPUT_HANDLE: u32 = 0xFFFF_FFF5;
const STD_ERROR_HANDLE: u32 = 0xFFFF_FFF4;

const ENABLE_PROCESSED_OUTPUT: u32 = 0x0001;
const ENABLE_WRAP_AT_EOL_OUTPUT: u32 = 0x0002;
const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;

const ENABLE_PROCESSED_INPUT: u32 = 0x0001;
const ENABLE_LINE_INPUT: u32 = 0x0002;
const ENABLE_ECHO_INPUT: u32 = 0x0004;
const ENABLE_EXTENDED_FLAGS: u32 = 0x0080;
const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x0200;

const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const WAIT_OBJECT_0: u32 = 0;
const KEY_EVENT: u16 = 0x0001;
/// IME composition key: it carries no character of its own, so it must never
/// be handed to ReadConsoleW (which filters it and then blocks waiting for a
/// real character, freezing the input reader and `KeyWatcher::stop`).
const VK_PROCESSKEY: u16 = 0x00E5;

/// A paste delivered as raw key events instead of bracketed-paste markers
/// fills the console input buffer with this many character records; normal
/// typing and scripted lines never queue that many at once.
const PASTE_BURST_RECORDS: usize = 256;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetStdHandle(n: u32) -> *mut c_void;
    fn GetConsoleMode(h: *mut c_void, mode: *mut u32) -> i32;
    fn SetConsoleMode(h: *mut c_void, mode: u32) -> i32;
    fn ReadConsoleW(h: *mut c_void, buf: *mut u16, len: u32, read: *mut u32, _: *mut c_void)
    -> i32;
    fn PeekConsoleInputW(
        h: *mut c_void,
        record: *mut ConsoleInputRecord,
        len: u32,
        read: *mut u32,
    ) -> i32;
    fn ReadConsoleInputW(
        h: *mut c_void,
        record: *mut ConsoleInputRecord,
        len: u32,
        read: *mut u32,
    ) -> i32;
    fn GetConsoleScreenBufferInfo(h: *mut c_void, info: *mut ConsoleScreenBufferInfo) -> i32;
    fn SetConsoleWindowInfo(h: *mut c_void, absolute: i32, window: *const SmallRect) -> i32;
    fn SetConsoleCtrlHandler(handler: Option<extern "system" fn(u32) -> i32>, add: i32) -> i32;
    fn WaitForSingleObject(h: *mut c_void, ms: u32) -> u32;
    fn GetFileInformationByHandle(h: *mut c_void, info: *mut ByHandleFileInformation) -> i32;
    fn GetCurrentProcess() -> *mut c_void;
    fn GetProcessTimes(
        process: *mut c_void,
        creation: *mut FileTime,
        exit: *mut FileTime,
        kernel: *mut FileTime,
        user: *mut FileTime,
    ) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const i8) -> *mut c_void;
    fn GlobalLock(handle: *mut c_void) -> *mut c_void;
    fn GlobalUnlock(handle: *mut c_void) -> i32;
    fn GlobalSize(handle: *mut c_void) -> usize;
    fn LockFileEx(
        file: *mut c_void,
        flags: u32,
        reserved: u32,
        bytes_low: u32,
        bytes_high: u32,
        overlapped: *mut Overlapped,
    ) -> i32;
    fn UnlockFileEx(
        file: *mut c_void,
        reserved: u32,
        bytes_low: u32,
        bytes_high: u32,
        overlapped: *mut Overlapped,
    ) -> i32;
}

#[repr(C)]
struct ConsoleCoord {
    x: i16,
    y: i16,
}

#[repr(C)]
struct SmallRect {
    left: i16,
    top: i16,
    right: i16,
    bottom: i16,
}

#[repr(C)]
struct ConsoleScreenBufferInfo {
    size: ConsoleCoord,
    cursor_position: ConsoleCoord,
    attributes: u16,
    window: SmallRect,
    maximum_window_size: ConsoleCoord,
}

/// INPUT_RECORD has a WORD event type, natural alignment, and a 16-byte
/// event union. For KEY_EVENT its first DWORD is the key-down BOOL.
#[repr(C)]
struct ConsoleInputRecord {
    event_type: u16,
    padding: u16,
    event: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FileTime {
    low: u32,
    high: u32,
}

#[repr(C)]
#[derive(Default)]
struct ByHandleFileInformation {
    file_attributes: u32,
    creation_time: FileTime,
    last_access_time: FileTime,
    last_write_time: FileTime,
    volume_serial_number: u32,
    file_size_high: u32,
    file_size_low: u32,
    number_of_links: u32,
    file_index_high: u32,
    file_index_low: u32,
}

/// `OVERLAPPED`'s first fields through `hEvent`. `usize` mirrors
/// `ULONG_PTR` on both 32- and 64-bit Windows; the union is represented by
/// its offset fields, which is all `LockFileEx` reads for a synchronous
/// (no-event) call.
#[repr(C)]
struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    h_event: *mut c_void,
}

impl Overlapped {
    fn at(offset: u32) -> Overlapped {
        Overlapped {
            internal: 0,
            internal_high: 0,
            offset,
            offset_high: 0,
            h_event: std::ptr::null_mut(),
        }
    }
}

const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x0000_1000;
const LOCKFILE_FAIL_IMMEDIATELY: u32 = 0x0000_0001;
const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x0000_0002;
const ERROR_LOCK_VIOLATION: i32 = 33;
/// The one byte new yak builds lock, far past any real sidecar content and
/// beyond EOF (Windows permits locking past EOF without growing the file).
/// Keeping the locked range off the JSON bytes lets any handle read the
/// holder record while the lock is busy. Older builds lock the whole file
/// from offset 0, which still overlaps this byte, so versions stay mutually
/// exclusive.
const THREAD_LOCK_BYTE_OFFSET: u32 = 0x4000_0000;

/// Win32 raw terminal state.
pub struct RawTerm {
    handle: *mut c_void,
    saved_mode: u32,
    active: bool,
    pending: Option<u16>,
    queue: std::collections::VecDeque<u8>,
}

// The console input handle is process-global and this RawTerm instance is
// moved into the KeyWatcher thread for exclusive single-threaded access.
unsafe impl Send for RawTerm {}

impl RawTerm {
    pub fn acquire(_vtime: u8, _vmin: u8) -> Option<RawTerm> {
        let handle = console_input_handle()?;
        let mut saved_mode = 0;
        if unsafe { GetConsoleMode(handle, &mut saved_mode) } == 0 {
            return None;
        }
        let raw_mode = (saved_mode
            & !(ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT | ENABLE_PROCESSED_INPUT))
            | ENABLE_EXTENDED_FLAGS
            | ENABLE_VIRTUAL_TERMINAL_INPUT;
        if unsafe { SetConsoleMode(handle, raw_mode) } == 0 {
            return None;
        }
        Some(RawTerm {
            handle,
            saved_mode,
            active: true,
            pending: None,
            queue: std::collections::VecDeque::new(),
        })
    }

    pub fn acquire_console(vtime: u8, vmin: u8) -> Option<RawTerm> {
        Self::acquire(vtime, vmin)
    }

    pub fn next_byte(&mut self) -> RawByte {
        if let Some(b) = self.queue.pop_front() {
            return RawByte::Key(b);
        }
        let Some(unit) = self.read_code_unit() else {
            return RawByte::Timeout;
        };
        self.push_unit(unit)
    }

    /// Whether another character-producing key event is already queued. This
    /// never blocks: it lets the key loop drain a paste or a fast key-repeat
    /// burst before repainting the composer, instead of doing one full VT
    /// erase and repaint per key while the rest of the burst is still queued.
    /// Key-up records alone do not count — otherwise the ordinary key-up of
    /// every physical keypress would delay its repaint behind the next poll.
    /// The local byte queue is only the remaining UTF-8 bytes of the character
    /// just returned, never a following key: counting it made every Chinese
    /// character look like a queued burst and deferred its repaint until the
    /// 100 ms poll timeout, which read as the cursor jumping on every input.
    pub fn has_pending_key(&mut self) -> bool {
        let mut records: [ConsoleInputRecord; 8] = std::array::from_fn(|_| ConsoleInputRecord {
            event_type: 0,
            padding: 0,
            event: [0; 4],
        });
        let mut read = 0u32;
        if unsafe {
            PeekConsoleInputW(
                self.handle,
                records.as_mut_ptr(),
                records.len() as u32,
                &mut read,
            )
        } == 0
        {
            return false;
        }
        records[..read as usize].iter().any(is_character_key)
    }

    /// Whether the console input buffer already holds a long run of queued
    /// character key events — a paste that arrived without bracketed-paste
    /// markers (legacy conhost right-click/Edit paste). Peek never consumes.
    pub fn queued_paste_burst(&mut self) -> bool {
        // Peek twice the threshold so down/up pairs (one character per two
        // records) still reach the character-record count.
        let mut records: [ConsoleInputRecord; PASTE_BURST_RECORDS * 2] =
            std::array::from_fn(|_| ConsoleInputRecord {
                event_type: 0,
                padding: 0,
                event: [0; 4],
            });
        let mut read = 0u32;
        if unsafe {
            PeekConsoleInputW(
                self.handle,
                records.as_mut_ptr(),
                records.len() as u32,
                &mut read,
            )
        } == 0
        {
            return false;
        }
        records[..read as usize]
            .iter()
            .filter(|record| is_character_key(record))
            .count()
            >= PASTE_BURST_RECORDS
    }

    /// Drain a queued raw-key paste into `bytes` without blocking. Only called
    /// after [`Self::queued_paste_burst`] confirmed a bulk paste is waiting.
    pub fn drain_paste(&mut self, bytes: &mut Vec<u8>) {
        bytes.extend(self.queue.drain(..));
        let mut guard = 0usize;
        while self.has_pending_key() && bytes.len() < 16 * 1024 * 1024 && guard < 4_000_000 {
            match self.next_byte() {
                RawByte::Key(b) => {
                    // A control key (ctrl+c, esc, ...) racing with the paste
                    // is a command for the reader, not pasted text: leave it
                    // queued so the normal key handling sees it next.
                    if b < 0x20 && b != b'\r' && b != b'\n' && b != b'\t' {
                        self.queue.push_front(b);
                        break;
                    }
                    bytes.push(b);
                    if b >= 0x20 {
                        bytes.extend(self.queue.drain(..));
                    }
                }
                RawByte::Timeout => break,
            }
            guard += 1;
        }
    }

    fn read_code_unit(&mut self) -> Option<u16> {
        let start = std::time::Instant::now();
        loop {
            let remaining = 100u32.saturating_sub(start.elapsed().as_millis() as u32);
            if remaining == 0
                || unsafe { WaitForSingleObject(self.handle, remaining) } != WAIT_OBJECT_0
            {
                return None;
            }
            // The wait handle is signaled for every console input record,
            // including resize, focus and key-up events. ReadConsoleW filters
            // those records and can then block awaiting an actual character.
            // Remove non-character events without extending the poll deadline.
            let mut record = ConsoleInputRecord {
                event_type: 0,
                padding: 0,
                event: [0; 4],
            };
            let mut read = 0;
            if unsafe { PeekConsoleInputW(self.handle, &mut record, 1, &mut read) } == 0
                || read == 0
            {
                return None;
            }
            if !is_character_key(&record) {
                let _ = unsafe { ReadConsoleInputW(self.handle, &mut record, 1, &mut read) };
                continue;
            }
            let mut unit = 0u16;
            let ok =
                unsafe { ReadConsoleW(self.handle, &mut unit, 1, &mut read, std::ptr::null_mut()) };
            return (ok != 0 && read != 0).then_some(unit);
        }
    }

    fn push_unit(&mut self, unit: u16) -> RawByte {
        if unit < 0x80 {
            return RawByte::Key(unit as u8);
        }
        if let Some(high) = self.pending.take() {
            if (0xDC00..=0xDFFF).contains(&unit) {
                let scalar =
                    0x10000 + (((high as u32 - 0xD800) << 10) | (u32::from(unit) - 0xDC00));
                if let Some(ch) = char::from_u32(scalar) {
                    return self.push_char(ch);
                }
            }
            self.pending = None;
            self.enqueue_char('\u{FFFD}');
            self.enqueue_unit(unit);
            return self.pop_queued_byte();
        }
        if (0xD800..=0xDBFF).contains(&unit) {
            self.pending = Some(unit);
            return self.next_byte();
        }
        if (0xDC00..=0xDFFF).contains(&unit) {
            return self.push_char('\u{FFFD}');
        }
        if let Some(ch) = char::from_u32(u32::from(unit)) {
            self.push_char(ch)
        } else {
            self.push_char('\u{FFFD}')
        }
    }

    fn enqueue_unit(&mut self, unit: u16) {
        if let Some(ch) = char::from_u32(u32::from(unit)) {
            self.enqueue_char(ch);
        } else {
            self.enqueue_char('\u{FFFD}');
        }
    }

    fn enqueue_char(&mut self, ch: char) {
        let mut buf = [0u8; 4];
        let bytes = ch.encode_utf8(&mut buf).as_bytes();
        self.queue.extend(bytes.iter().copied());
    }

    fn push_char(&mut self, ch: char) -> RawByte {
        let mut buf = [0u8; 4];
        let bytes = ch.encode_utf8(&mut buf).as_bytes();
        self.queue.extend(bytes.iter().copied().skip(1));
        RawByte::Key(bytes[0])
    }

    fn pop_queued_byte(&mut self) -> RawByte {
        match self.queue.pop_front() {
            Some(b) => RawByte::Key(b),
            None => RawByte::Timeout,
        }
    }
}

/// The same key-event predicate `read_code_unit` consumes: a key-down that
/// produces a character (or starts a VT sequence), not a key-up or a bare
/// modifier. Keeping peek and read on one predicate avoids a burst detector
/// that counts records the reader is going to discard.
fn is_character_key(record: &ConsoleInputRecord) -> bool {
    const MODIFIER_KEYS: &[u16] = &[
        0x10, 0x11, 0x12, 0x5B, 0x5C, 0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5,
    ];
    if record.event_type != KEY_EVENT || record.event[0] == 0 {
        return false;
    }
    let virtual_key = (record.event[1] >> 16) as u16;
    let unicode_char = (record.event[2] >> 16) as u16;
    // Modifier-only presses and IME composition keys carry no character; a
    // key-up is filtered by bKeyDown above. ReadConsoleW would silently skip
    // them and block waiting for a real character, so they must be consumed
    // through ReadConsoleInputW as non-character records instead.
    !(unicode_char == 0 && (MODIFIER_KEYS.contains(&virtual_key) || virtual_key == VK_PROCESSKEY))
}

impl Drop for RawTerm {
    fn drop(&mut self) {
        if self.active {
            let _ = unsafe { SetConsoleMode(self.handle, self.saved_mode) };
        }
    }
}

fn console_input_handle() -> Option<*mut c_void> {
    let h = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    let invalid = h.is_null() || h as usize == usize::MAX;
    (!invalid).then_some(h)
}

/// Whether the user scrolled the console viewport away from the live cursor.
/// While true the TUI defers background writes so continuous output cannot
/// pull the viewport back to the bottom.
pub fn viewport_scrolled_away() -> bool {
    let handle = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    if handle.is_null() || handle as usize == usize::MAX {
        return false;
    }
    let mut info = unsafe { std::mem::zeroed::<ConsoleScreenBufferInfo>() };
    if unsafe { GetConsoleScreenBufferInfo(handle, &mut info) } == 0 {
        return false;
    }
    let cursor = i32::from(info.cursor_position.y);
    cursor < i32::from(info.window.top) || cursor > i32::from(info.window.bottom)
}

/// Keep the given number of rows below the buffer cursor inside the visible
/// window. Called after a terminal resize shrunk the window: the native
/// console keeps its old viewport top when the height shrinks, which would
/// otherwise leave the inline footer below the visible area.
pub fn ensure_cursor_footer_visible(rows_below_cursor: usize) {
    let handle = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    if handle.is_null() || handle as usize == usize::MAX {
        return;
    }
    let mut info = unsafe { std::mem::zeroed::<ConsoleScreenBufferInfo>() };
    if unsafe { GetConsoleScreenBufferInfo(handle, &mut info) } == 0 {
        return;
    }
    let height = i32::from(info.window.bottom) - i32::from(info.window.top) + 1;
    let buffer_height = i32::from(info.size.y).max(height);
    let cursor = i32::from(info.cursor_position.y);
    let top = i32::from(info.window.top);
    let bottom = i32::from(info.window.bottom);
    // Include the cursor itself: when the user scrolled up to read a long
    // conversation the cursor sits below the viewport, and user input must
    // bring the live prompt/composer back into view instead of painting
    // invisibly off-screen.
    let desired_bottom = (cursor + rows_below_cursor as i32).min(buffer_height - 1);
    if cursor >= top && desired_bottom <= bottom {
        return;
    }
    let max_top = (buffer_height - height).max(0);
    let new_top = if cursor < top {
        cursor
    } else {
        top + (desired_bottom - bottom)
    };
    let new_top = new_top.clamp(0, max_top);
    let new_bottom = new_top + height - 1;
    let rect = SmallRect {
        left: info.window.left,
        top: new_top as i16,
        right: info.window.right,
        bottom: new_bottom as i16,
    };
    let _ = unsafe { SetConsoleWindowInfo(handle, 1, &rect) };
}

pub fn term_size() -> TermSize {
    let cols = std::env::var("COLUMNS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok());
    let rows = std::env::var("LINES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok());
    let ioctl_size = {
        let h = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
        let invalid = h.is_null() || h as usize == usize::MAX;
        if !invalid {
            let mut info = unsafe { std::mem::zeroed::<ConsoleScreenBufferInfo>() };
            if unsafe { GetConsoleScreenBufferInfo(h, &mut info) } != 0 {
                Some((
                    (i32::from(info.window.right) - i32::from(info.window.left) + 1).max(1)
                        as usize,
                    (i32::from(info.window.bottom) - i32::from(info.window.top) + 1).max(1)
                        as usize,
                ))
            } else {
                None
            }
        } else {
            None
        }
    };
    // the console buffer is the live size; env vars only fall back (see linux)
    let (c, r) = if let Some((ic, ir)) = ioctl_size {
        (ic, ir)
    } else {
        (cols.unwrap_or(80), rows.unwrap_or(24))
    };
    TermSize {
        cols: c.max(1),
        rows: r.max(1),
    }
}

static VT_STATE: OnceLock<Mutex<Option<(u32, u32)>>> = OnceLock::new();

pub fn init_console() {
    let state = VT_STATE.get_or_init(|| Mutex::new(None));
    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_some() {
        return;
    }
    let out = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    let err = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
    let mut out_valid = !out.is_null() && out as usize != usize::MAX;
    let mut err_valid = !err.is_null() && err as usize != usize::MAX;
    let mut out_mode = 0;
    let mut err_mode = 0;
    if out_valid && unsafe { GetConsoleMode(out, &mut out_mode) } != 0 {
        let enabled = out_mode
            | ENABLE_PROCESSED_OUTPUT
            | ENABLE_VIRTUAL_TERMINAL_PROCESSING
            | ENABLE_WRAP_AT_EOL_OUTPUT;
        let _ = unsafe { SetConsoleMode(out, enabled) };
    } else {
        out_valid = false;
    }
    if err_valid && unsafe { GetConsoleMode(err, &mut err_mode) } != 0 {
        let enabled = err_mode
            | ENABLE_PROCESSED_OUTPUT
            | ENABLE_VIRTUAL_TERMINAL_PROCESSING
            | ENABLE_WRAP_AT_EOL_OUTPUT;
        let _ = unsafe { SetConsoleMode(err, enabled) };
    } else {
        err_valid = false;
    }
    let saved = if out_valid || err_valid {
        Some((out_mode, err_mode))
    } else {
        None
    };
    *guard = saved;
}

pub fn restore_console() {
    let state = VT_STATE.get();
    if let Some(state) = state {
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((out_mode, err_mode)) = guard.take() {
            let out = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
            let err = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
            if (!out.is_null() && out as usize != usize::MAX) && out_mode != 0 {
                let _ = unsafe { SetConsoleMode(out, out_mode) };
            }
            if (!err.is_null() && err as usize != usize::MAX) && err_mode != 0 {
                let _ = unsafe { SetConsoleMode(err, err_mode) };
            }
        }
    }
}

extern "system" fn ctrl_event(_: u32) -> i32 {
    crate::platform::interrupt::request();
    1
}

pub fn install_sigint() {
    let _ = unsafe { SetConsoleCtrlHandler(Some(ctrl_event), 1) };
}

pub fn restore_sigint() {
    let _ = unsafe { SetConsoleCtrlHandler(None, 0) };
    crate::platform::interrupt::clear();
}

/// Create a fresh Windows process group so `taskkill /T` can clean up the
/// whole shell tree on timeout or interrupt.
pub(super) fn configure_shell_command(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    command.creation_flags(CREATE_NEW_PROCESS_GROUP);
}

pub fn kill_process_tree(pid: u32) {
    let _ = Command::new("taskkill")
        .arg("/PID")
        .arg(pid.to_string())
        .arg("/T")
        .arg("/F")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// Identity of an already-open handle. Rejects directories and reparse
/// points so a symlink/junction planted at a lock path can never be treated
/// as the lock file itself.
pub fn file_identity(file: &std::fs::File) -> Option<FileIdentity> {
    use std::os::windows::io::AsRawHandle;
    let mut info = ByHandleFileInformation::default();
    let ok = unsafe {
        GetFileInformationByHandle(
            file.as_raw_handle(),
            &mut info as *mut ByHandleFileInformation,
        )
    };
    if ok == 0
        || info.file_attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) != 0
    {
        return None;
    }
    Some(FileIdentity {
        volume: info.volume_serial_number as u64,
        file: ((info.file_index_high as u64) << 32) | info.file_index_low as u64,
    })
}

/// Identity of what `path` names right now (following no symlink/reparse
/// point), for comparing against a locked handle after it was acquired.
pub fn path_file_identity(path: &std::path::Path) -> Option<FileIdentity> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let file = std::fs::OpenOptions::new().read(true).open(path).ok()?;
    file_identity(&file)
}

/// Try to take the exclusive thread lock. Windows byte-range locks are
/// mandatory, so locking the whole file (as `File::try_lock` does) would make
/// the holder record unreadable to a contending process. New builds instead
/// lock one byte far beyond EOF; the JSON stays readable. Older yak builds
/// lock the whole file from offset 0, which overlaps this byte, so mixed
/// versions remain mutually exclusive.
pub fn try_lock_thread_file(file: &std::fs::File) -> std::io::Result<LockAttempt> {
    use std::os::windows::io::AsRawHandle;
    let mut overlapped = Overlapped::at(THREAD_LOCK_BYTE_OFFSET);
    let ok = unsafe {
        LockFileEx(
            file.as_raw_handle(),
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut overlapped,
        )
    };
    if ok != 0 {
        return Ok(LockAttempt::Acquired);
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_LOCK_VIOLATION) {
        Ok(LockAttempt::Busy)
    } else {
        Err(error)
    }
}

pub fn unlock_thread_file(file: &std::fs::File) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    let mut overlapped = Overlapped::at(THREAD_LOCK_BYTE_OFFSET);
    let ok = unsafe { UnlockFileEx(file.as_raw_handle(), 0, 1, 0, &mut overlapped) };
    if ok != 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn process_creation_time(handle: *mut c_void) -> Option<u64> {
    let mut creation = FileTime::default();
    let mut exit = FileTime::default();
    let mut kernel = FileTime::default();
    let mut user = FileTime::default();
    let ok = unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) };
    if ok == 0 {
        return None;
    }
    Some(((creation.high as u64) << 32) | creation.low as u64)
}

/// Opaque start token for a process: its creation FILETIME. `None`
/// means "could not confirm" (missing process, access denied), never "dead".
pub fn process_start_time(pid: u32) -> Option<String> {
    let (handle, close) = if pid == std::process::id() {
        // The pseudo-handle needs no OpenProcess/CloseHandle and cannot fail
        // with access denied for our own process.
        (unsafe { GetCurrentProcess() }, false)
    } else {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return None;
        }
        (handle, true)
    };
    let start = process_creation_time(handle);
    if close {
        unsafe {
            CloseHandle(handle);
        }
    }
    start.map(|value| format!("win:{value}"))
}

/// This process's creation time as an opaque token for lock metadata.
pub fn current_process_start_time() -> Option<String> {
    process_start_time(std::process::id())
}

pub fn default_editor() -> &'static str {
    "notepad"
}

const CF_BITMAP: u32 = 2;
const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;
const CF_DIBV5: u32 = 17;

// user32/shell32 are loaded lazily through GetProcAddress: linking them into
// the import table made every process startup load both DLLs (measured
// ~10-13 ms on this host) even for non-interactive runs that never touch the
// clipboard.
type OpenClipboardFn = unsafe extern "system" fn(*mut c_void) -> i32;
type CloseClipboardFn = unsafe extern "system" fn() -> i32;
type IsClipboardFormatAvailableFn = unsafe extern "system" fn(u32) -> i32;
type GetClipboardDataFn = unsafe extern "system" fn(u32) -> *mut c_void;
type RegisterClipboardFormatWFn = unsafe extern "system" fn(*const u16) -> u32;
type DragQueryFileWFn = unsafe extern "system" fn(*mut c_void, u32, *mut u16, u32) -> u32;

struct ClipboardApi {
    open: OpenClipboardFn,
    close: CloseClipboardFn,
    available: IsClipboardFormatAvailableFn,
    get: GetClipboardDataFn,
    register: RegisterClipboardFormatWFn,
}

fn load_dll(name: &str) -> *mut c_void {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { LoadLibraryW(wide.as_ptr()) }
}

fn proc_address(module: *mut c_void, name: &[u8]) -> Option<*mut c_void> {
    if module.is_null() {
        return None;
    }
    let p = unsafe { GetProcAddress(module, name.as_ptr() as *const i8) };
    (!p.is_null()).then_some(p)
}

fn clipboard_api() -> Option<&'static ClipboardApi> {
    static API: OnceLock<Option<ClipboardApi>> = OnceLock::new();
    API.get_or_init(|| {
        let module = load_dll("user32.dll");
        unsafe {
            Some(ClipboardApi {
                open: std::mem::transmute::<*mut c_void, OpenClipboardFn>(proc_address(
                    module,
                    b"OpenClipboard\0",
                )?),
                close: std::mem::transmute::<*mut c_void, CloseClipboardFn>(proc_address(
                    module,
                    b"CloseClipboard\0",
                )?),
                available: std::mem::transmute::<*mut c_void, IsClipboardFormatAvailableFn>(
                    proc_address(module, b"IsClipboardFormatAvailable\0")?,
                ),
                get: std::mem::transmute::<*mut c_void, GetClipboardDataFn>(proc_address(
                    module,
                    b"GetClipboardData\0",
                )?),
                register: std::mem::transmute::<*mut c_void, RegisterClipboardFormatWFn>(
                    proc_address(module, b"RegisterClipboardFormatW\0")?,
                ),
            })
        }
    })
    .as_ref()
}

fn drag_query_file() -> Option<DragQueryFileWFn> {
    static API: OnceLock<Option<DragQueryFileWFn>> = OnceLock::new();
    API.get_or_init(|| {
        let module = load_dll("shell32.dll");
        let ptr = proc_address(module, b"DragQueryFileW\0")?;
        unsafe { Some(std::mem::transmute::<*mut c_void, DragQueryFileWFn>(ptr)) }
    })
    .as_ref()
    .copied()
}

/// What the Windows clipboard currently offers, read in one open session.
struct ClipboardContents {
    text: Option<String>,
    has_image: bool,
    files: Vec<std::path::PathBuf>,
}

fn open_clipboard(api: &ClipboardApi) -> bool {
    for _ in 0..6 {
        if unsafe { (api.open)(std::ptr::null_mut()) } != 0 {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    false
}

fn read_clipboard() -> Result<ClipboardContents, String> {
    let api = clipboard_api().ok_or_else(|| "clipboard API unavailable".to_string())?;
    let png_name: Vec<u16> = "PNG".encode_utf16().chain(std::iter::once(0)).collect();
    let png = unsafe { (api.register)(png_name.as_ptr()) };
    if !open_clipboard(api) {
        return Err("clipboard is busy — try Ctrl+V again".into());
    }
    let mut out = ClipboardContents {
        text: None,
        has_image: false,
        files: Vec::new(),
    };
    unsafe {
        out.has_image = (api.available)(CF_DIB) != 0
            || (api.available)(CF_BITMAP) != 0
            || (api.available)(CF_DIBV5) != 0
            || (png != 0 && (api.available)(png) != 0);
        if (api.available)(CF_UNICODETEXT) != 0 {
            let handle = (api.get)(CF_UNICODETEXT);
            if !handle.is_null() {
                let ptr = GlobalLock(handle) as *const u16;
                if !ptr.is_null() {
                    let units = GlobalSize(handle) / 2;
                    let mut buf = Vec::with_capacity(units.min(1 << 20));
                    for i in 0..units {
                        let unit = *ptr.add(i);
                        if unit == 0 {
                            break;
                        }
                        buf.push(unit);
                    }
                    GlobalUnlock(handle);
                    let text = String::from_utf16_lossy(&buf);
                    if !text.is_empty() {
                        out.text = Some(text);
                    }
                }
            }
        }
        if (api.available)(CF_HDROP) != 0
            && let Some(drag) = drag_query_file()
        {
            let handle = (api.get)(CF_HDROP);
            if !handle.is_null() {
                let count = drag(handle, u32::MAX, std::ptr::null_mut(), 0);
                for i in 0..count {
                    let len = drag(handle, i, std::ptr::null_mut(), 0) as usize;
                    let mut buf = vec![0u16; len + 1];
                    let got = drag(handle, i, buf.as_mut_ptr(), buf.len() as u32) as usize;
                    buf.truncate(got.min(len));
                    use std::os::windows::ffi::OsStringExt;
                    let path = std::path::PathBuf::from(std::ffi::OsString::from_wide(&buf));
                    out.files.push(path);
                }
            }
        }
        (api.close)();
    }
    Ok(out)
}

/// Save the clipboard image as PNG bytes. PowerShell's GetImage covers DIB and
/// bitmap formats; the raw `PNG` clipboard stream is the fallback for sources
/// that publish only that registered format. -STA keeps clipboard access in a
/// single-threaded apartment, and one retry absorbs a transiently busy
/// clipboard when another app is closing it.
fn clipboard_image_png() -> Result<Vec<u8>, String> {
    let path = std::env::temp_dir().join(format!("yak-paste-{}.png", std::process::id()));
    let dest = path.display().to_string().replace('\'', "''");
    let script = format!(
        "Add-Type -AssemblyName System.Windows.Forms; \
         Add-Type -AssemblyName System.Drawing; \
         $i = $null; try {{ $i = [System.Windows.Forms.Clipboard]::GetImage() }} catch {{ }}; \
         if ($i) {{ $i.Save('{dest}', [System.Drawing.Imaging.ImageFormat]::Png) }} \
         else {{ $d = [System.Windows.Forms.Clipboard]::GetDataObject(); \
           if ($d) {{ $s = $d.GetData('PNG'); \
             if ($s -is [System.IO.MemoryStream]) {{ [System.IO.File]::WriteAllBytes('{dest}', $s.ToArray()) }} }} }}"
    );
    for attempt in 0..2 {
        let _ = std::fs::remove_file(&path);
        let ok = Command::new("powershell")
            .args(["-NoProfile", "-STA", "-Command", &script])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        let bytes = std::fs::read(&path).unwrap_or_default();
        let _ = std::fs::remove_file(&path);
        if ok && !bytes.is_empty() {
            return Ok(bytes);
        }
        if attempt == 0 {
            std::thread::sleep(std::time::Duration::from_millis(80));
        }
    }
    Err("no image on the clipboard".into())
}

fn image_file_path(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref(),
        Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp")
    )
}

/// Clipboard content for Ctrl+V: an image (pixels or a copied image file) when
/// one is present, otherwise text. Text is read directly through the Win32
/// clipboard API so pasting does not pay for a PowerShell start-up; only an
/// offered image needs the PowerShell encoder.
pub fn paste_clipboard() -> Result<Clip, String> {
    let snapshot = read_clipboard()?;
    let mut image_error = None;
    if snapshot.has_image {
        match clipboard_image_png() {
            Ok(bytes) => return Ok(Clip::Bytes(bytes)),
            Err(why) => image_error = Some(why),
        }
    }
    if let Some(path) = snapshot.files.iter().find(|p| image_file_path(p)).cloned() {
        return Ok(Clip::File(path));
    }
    if let Some(text) = snapshot.text.filter(|t| !t.is_empty()) {
        return Ok(Clip::Text(text));
    }
    Err(image_error.unwrap_or_else(|| "no image or text on the clipboard".into()))
}

const SE_FILE_OBJECT: u32 = 1;
const LABEL_SECURITY_INFORMATION: u32 = 0x0010;
const TOKEN_QUERY: u32 = 0x0008;
const TOKEN_INTEGRITY_LEVEL: u32 = 25;

#[link(name = "advapi32")]
unsafe extern "system" {
    fn GetNamedSecurityInfoW(
        object_name: *const u16,
        object_type: u32,
        security_info: u32,
        owner: *mut *mut c_void,
        group: *mut *mut c_void,
        dacl: *mut *mut c_void,
        sacl: *mut *mut c_void,
        security_descriptor: *mut *mut c_void,
    ) -> u32;
    fn SetNamedSecurityInfoW(
        object_name: *const u16,
        object_type: u32,
        security_info: u32,
        owner: *mut c_void,
        group: *mut c_void,
        dacl: *mut c_void,
        sacl: *mut c_void,
    ) -> u32;
    fn OpenProcessToken(process: *mut c_void, desired_access: u32, token: *mut *mut c_void) -> i32;
    fn GetTokenInformation(
        token: *mut c_void,
        class: u32,
        info: *mut c_void,
        length: u32,
        return_length: *mut u32,
    ) -> i32;
    fn GetSidSubAuthority(sid: *mut c_void, index: u32) -> *mut u32;
    fn GetSidSubAuthorityCount(sid: *mut c_void) -> *mut u8;
    fn CloseHandle(handle: *mut c_void) -> i32;
    fn LocalFree(mem: *mut c_void) -> *mut c_void;
}

fn wide_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// The last sub-authority of a SID is the integrity RID (0x1000 low,
/// 0x2000 medium, 0x3000 high).
unsafe fn sid_integrity_rid(sid: *mut c_void) -> Option<u32> {
    unsafe {
        if sid.is_null() {
            return None;
        }
        let count = *GetSidSubAuthorityCount(sid) as u32;
        if count == 0 {
            return None;
        }
        Some(*GetSidSubAuthority(sid, count - 1))
    }
}

fn process_integrity_rid() -> Option<u32> {
    unsafe {
        // GetCurrentProcess() always returns this documented pseudo handle.
        let process = -2isize as *mut c_void;
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let mut needed = 0u32;
        // The sizing call fails on purpose and fills `needed`.
        let _ = GetTokenInformation(
            token,
            TOKEN_INTEGRITY_LEVEL,
            std::ptr::null_mut(),
            0,
            &mut needed,
        );
        let mut rid = None;
        if needed > 0 {
            let mut buffer = vec![0u8; needed as usize];
            if GetTokenInformation(
                token,
                TOKEN_INTEGRITY_LEVEL,
                buffer.as_mut_ptr() as *mut c_void,
                needed,
                &mut needed,
            ) != 0
            {
                // TOKEN_MANDATORY_LABEL opens with the label SID pointer.
                let sid = std::ptr::read(buffer.as_ptr() as *const *mut c_void);
                rid = sid_integrity_rid(sid);
            }
        }
        let _ = CloseHandle(token);
        rid
    }
}

fn object_integrity_rid(path: &Path) -> Option<u32> {
    let wide = wide_path(path);
    unsafe {
        let mut sacl = std::ptr::null_mut();
        let mut security_descriptor = std::ptr::null_mut();
        let status = GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            LABEL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut sacl,
            &mut security_descriptor,
        );
        if status != 0 || sacl.is_null() {
            if !security_descriptor.is_null() {
                let _ = LocalFree(security_descriptor);
            }
            return None;
        }
        // ACL: revision and size bytes, WORD ACE count at offset 2, ACEs at
        // offset 8. A label SACL's first ACE is SYSTEM_MANDATORY_LABEL_ACE:
        // a 4-byte header and a 4-byte mask before the SID.
        let ace_count = std::ptr::read((sacl as *const u16).add(1));
        let mut rid = None;
        if ace_count > 0 {
            let sid = (sacl as *const u8).add(8).add(8) as *mut c_void;
            rid = sid_integrity_rid(sid);
        }
        let _ = LocalFree(security_descriptor);
        rid
    }
}

fn set_integrity_label(path: &Path, rid: u32) -> bool {
    let wide = wide_path(path);
    // A one-sub-authority SID with identifier authority 16: S-1-16-<rid>.
    let mut sid = [0u8; 12];
    sid[0] = 1; // SID_REVISION
    sid[1] = 1; // sub-authority count
    sid[7] = 16; // identifier authority (the last of its six bytes)
    sid[8..12].copy_from_slice(&rid.to_le_bytes());
    unsafe {
        SetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            LABEL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            sid.as_ptr() as *mut c_void,
        ) == 0
    }
}

/// Lower the mandatory integrity label that blocks a write into `path`.
///
/// A directory labeled above this process's own integrity level denies every
/// write with access denied even when the ACL grants full control — the case
/// when the user directory was created by a more trusted process (an
/// installer, an elevated shell) and yak runs from a restricted terminal.
/// The owner of an object may always rewrite its label, so the repair sets
/// the deepest existing ancestor inside `boundary` (the user profile) to
/// this process's own level and lets creation retry. Everything else — a
/// foreign owner, a directory outside the profile, a matching or missing
/// label — returns `false` and the original error surfaces.
pub fn repair_write_integrity(path: &Path, boundary: &Path) -> bool {
    let Some(target) = path.ancestors().skip(1).find(|p| p.is_dir()) else {
        return false;
    };
    if !target.starts_with(boundary) {
        return false;
    }
    let Some(process_rid) = process_integrity_rid() else {
        return false;
    };
    let Some(object_rid) = object_integrity_rid(target) else {
        return false;
    };
    if object_rid <= process_rid {
        return false;
    }
    set_integrity_label(target, process_rid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::atomic::AtomicBool;

    fn key_record(down: u32, virtual_key: u16, unit: u16) -> ConsoleInputRecord {
        ConsoleInputRecord {
            event_type: KEY_EVENT,
            padding: 0,
            event: [down, (virtual_key as u32) << 16, (unit as u32) << 16, 0],
        }
    }

    #[test]
    fn ime_process_keys_and_key_ups_are_not_character_keys() {
        assert!(is_character_key(&key_record(1, 0x41, u16::from(b'a'))));
        assert!(is_character_key(&key_record(1, 0, 0x4E2D)));
        // Key-up carries no input.
        assert!(!is_character_key(&key_record(0, 0x41, u16::from(b'a'))));
        // IME composition and modifier-only key-downs would make ReadConsoleW
        // block if treated as character keys.
        assert!(!is_character_key(&key_record(1, VK_PROCESSKEY, 0)));
        assert!(!is_character_key(&key_record(1, 0x10, 0)));
    }

    #[test]
    fn run_shell_uses_platform_spec() {
        let outcome = super::super::run_shell_stream(
            "Write-Output hi",
            Path::new("."),
            30,
            &AtomicBool::new(false),
            &mut |_| {},
        );
        assert_eq!(outcome.code, 0);
        assert!(String::from_utf8_lossy(&outcome.stdout).contains("hi"));
        assert!(!outcome.interrupted);
        assert!(!outcome.timed_out);
    }

    #[test]
    fn term_size_is_positive() {
        let size = term_size();
        assert!(size.cols > 0);
        assert!(size.rows > 0);
    }

    #[test]
    fn process_start_token_is_present_stable_and_opaque() {
        let current = current_process_start_time().expect("current process start token");
        assert!(current.starts_with("win:"), "{current}");
        assert_eq!(
            current_process_start_time().as_deref(),
            Some(current.as_str())
        );
        assert_eq!(
            process_start_time(std::process::id()).as_deref(),
            Some(current.as_str())
        );
        assert!(
            process_start_time(0).is_none(),
            "PID 0 must be unknown, not dead"
        );
    }

    #[test]
    fn integrity_repair_round_trips_the_label_and_respects_the_guard() {
        // Windows forbids assigning a label above the caller's own level, so
        // a test process cannot create the blocked state it repairs; what is
        // verifiable here is the FFI read/write pair and the refusal to touch
        // a label at or below the process level. The real blocked-then-healed
        // path was exercised against a trusted installer's directory.
        let Some(process_rid) = process_integrity_rid() else {
            return;
        };
        let dir = crate::core::testutil::scratch_dir("integrity-repair");
        let boundary = match crate::core::paths::home_dir() {
            Some(home) if dir.starts_with(&home) => home,
            // the scratch temp dir must live inside the profile for the
            // boundary check; elsewhere the repair rightly refuses
            _ => return,
        };
        assert!(set_integrity_label(&dir, process_rid));
        assert_eq!(object_integrity_rid(&dir), Some(process_rid));
        let nested = dir.join("blocked");
        // at the process level the label is not the blocker: the repair must
        // leave it alone and report nothing done
        assert!(!repair_write_integrity(&nested, &boundary));
        assert_eq!(object_integrity_rid(&dir), Some(process_rid));
        assert!(std::fs::create_dir_all(&nested).is_ok());
        assert!(std::fs::remove_dir_all(&dir).is_ok());
    }
}
