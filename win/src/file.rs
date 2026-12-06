//! File operations: IFileDialog (open / save-as with encoding, EOL, BOM), core::save_file,
//! background loading via channel + process-lifetime message-only window (`HWND_MESSAGE`),
//! recent files, revert, duplicate, reopen with encoding, Explorer reveal, drag & drop,
//! unsaved-changes confirmation, and single-instance `WM_COPYDATA` forwarding.

use std::cell::RefCell;
use std::ffi::{c_void, OsStr, OsString};
use std::fs;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};

use lightwrite_core::load::{load_file_with_options, LineEnding, LoadOptions, TextEncoding};
use lightwrite_core::save::{save_file, SaveError, SaveOptions};
use lightwrite_core::syntax::LanguageRegistry;
use lightwrite_core::PieceTable;
use lightwrite_editor::document::{
    reopen_dirty_warning_message, unencodable_warning_message, DocumentState, ALL_ENCODINGS,
    ALL_LINE_ENDINGS,
};
use lightwrite_editor::recent::RecentFiles;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::dialog;
use crate::util::{env_flag, log, wide};
use crate::view::LoadMatch;
use crate::{app, frame, settings, view};

pub const WM_APP_LOAD_DONE: u32 = WM_APP + 1;
pub const WM_APP_OPEN_PATHS: u32 = WM_APP + 2;
pub const COPYDATA_OPEN_FILES: usize = 0x4C57_4F50; // "LWOP"
/// `--grep <folder>` handed to the running instance: the payload holds the one folder.
pub const COPYDATA_GREP_FOLDER: usize = 0x4C57_4752; // "LWGR"

/// What a second instance hands to the first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// Open these files (none: bring a window to the front, or open an empty one).
    Open(Vec<PathBuf>),
    /// Open the Grep window on this folder.
    Grep(PathBuf),
}

/// Upper bound on `WM_COPYDATA` payload bytes (4 MiB) to reject malformed or abusive payloads.
const MAX_COPYDATA_BYTES: usize = 4 * 1024 * 1024;
const MSG_WINDOW_CLASS: PCWSTR = w!("LightWriteMessageWindow");
const MSG_WINDOW_TITLE: PCWSTR = w!("LightWriteIPC");
const MSG_WINDOW_TITLE_AUTO: PCWSTR = w!("LightWriteIPCAuto");
const SINGLE_INSTANCE_MUTEX: PCWSTR = w!("Local\\LightWriteSingleInstanceMutex");
/// Prefix used in `recent.json` only when a Windows path contains unpaired UTF-16 surrogates
/// (NUL is never valid in a Windows path, so this cannot collide with any real path).
const RECENT_UTF16_PREFIX: &str = "\0utf16:";

// Control IDs inside the Save As IFileDialogCustomize.
const ID_GROUP_ENCODING: u32 = 1001;
const ID_COMBO_ENCODING: u32 = 1002;
const ID_GROUP_EOL: u32 = 1003;
const ID_COMBO_EOL: u32 = 1004;
const ID_CHECK_BOM: u32 = 1005;

/// Unpacked result of loading a file on a worker thread (`Send`).
pub struct LoadedDocument {
    pub table: PieceTable,
    pub encoding: TextEncoding,
    pub has_bom: bool,
    pub line_ending: LineEnding,
    pub mixed_line_endings: bool,
    pub invalid_sequences: usize,
    pub file_size: usize,
    pub language_name: Option<String>,
}

struct LoadResult {
    doc_id: u64,
    req_id: u64,
    base_state_id: u64,
    path: PathBuf,
    /// The file on disk before it was read ([`disk_stamp`]).
    stamp: Option<DiskStamp>,
    result: std::result::Result<LoadedDocument, String>,
}

/// What a file on disk looked like when the window last read or wrote it: its last write time and
/// size. Saving compares it with the file now, so a change made since (by another program, or
/// through another name for the same file, such as a link) is not overwritten without a word.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DiskStamp {
    modified: Option<std::time::SystemTime>,
    len: u64,
}

/// The file at `path` now (`None`: it is not there, or cannot be read).
fn disk_stamp(path: &Path) -> Option<DiskStamp> {
    let m = fs::metadata(path).ok()?;
    Some(DiskStamp { modified: m.modified().ok(), len: m.len() })
}

/// Whether the window's file changed on disk since the window read or wrote it. A file that is
/// gone is not "changed" (saving makes it again), and neither is one the window has no record of.
pub fn changed_on_disk(view_hwnd: HWND, path: &Path) -> bool {
    let Some(Some(was)) = view::with_view(view_hwnd, |v| v.disk_stamp) else { return false };
    disk_stamp(path).is_some_and(|now| now != was)
}

type LoadChannel = (Mutex<Sender<LoadResult>>, Mutex<Receiver<LoadResult>>);

static LOAD_CHANNEL: OnceLock<LoadChannel> = OnceLock::new();
static LANG_REGISTRY: OnceLock<LanguageRegistry> = OnceLock::new();
/// Process-lifetime message-only window (`HWND_MESSAGE`) for load completions and `WM_COPYDATA`.
static MSG_HWND: AtomicUsize = AtomicUsize::new(0);
static QUEUED_LOAD_RESULTS: AtomicUsize = AtomicUsize::new(0);
/// Background loads still running. While any are, a timer on the message window drains the
/// results too, in case a completion's `PostMessageW` failed (a full message queue).
static LOADS_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
const LOAD_POLL_TIMER: usize = 1;
const LOAD_POLL_MS: u32 = 250;

thread_local! {
    static RECENT: RefCell<RecentFiles> = RefCell::new(RecentFiles::new());
    /// Each entry is one `WM_COPYDATA` open request (empty `Vec` means activate / open a window).
    static QUEUED_OPEN_REQUESTS: RefCell<Vec<Request>> = const { RefCell::new(Vec::new()) };
}

fn load_channel() -> &'static LoadChannel {
    LOAD_CHANNEL.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        (Mutex::new(tx), Mutex::new(rx))
    })
}

pub fn language_registry() -> &'static LanguageRegistry {
    LANG_REGISTRY.get_or_init(LanguageRegistry::new)
}

fn is_automated_run() -> bool {
    env_flag("LIGHTWRITE_SELFTEST") || std::env::var_os("LIGHTWRITE_BENCH_FILE").is_some()
}

/// Benchmarks do not redirect `%APPDATA%`, so skip touching `recent.json` during benchmarks.
/// Self-tests redirect `%APPDATA%` to a temporary directory (`app.rs`), so they exercise recent files.
fn is_bench_run() -> bool {
    !env_flag("LIGHTWRITE_SELFTEST") && std::env::var_os("LIGHTWRITE_BENCH_FILE").is_some()
}

// MARK: Process-lifetime message-only window (`HWND_MESSAGE`)

pub fn register_message_window() -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(message_wndproc),
            hInstance: instance.into(),
            lpszClassName: MSG_WINDOW_CLASS,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(Error::from_thread());
        }
        Ok(())
    }
}

/// Creates the process's message-only window. Only the instance holding the single-instance
/// mutex (`primary`) takes the name others look for: a process that could not hand over its
/// files keeps to itself, so there are never two endpoints of the same name.
pub fn create_message_window(primary: bool) -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let title = if primary && !is_automated_run() { MSG_WINDOW_TITLE } else { MSG_WINDOW_TITLE_AUTO };
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            MSG_WINDOW_CLASS,
            title,
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance.into()),
            None,
        )?;
        MSG_HWND.store(hwnd.0 as usize, Ordering::Release);
        Ok(hwnd)
    }
}

pub fn message_window() -> HWND {
    HWND(MSG_HWND.load(Ordering::Acquire) as *mut c_void)
}

pub fn destroy_message_window() {
    let raw = MSG_HWND.swap(0, Ordering::AcqRel);
    if raw != 0 {
        unsafe {
            let _ = DestroyWindow(HWND(raw as *mut c_void));
        }
    }
    drop_queued_load_results();
}

fn drop_queued_load_results() {
    if let Ok(rx) = load_channel().1.lock() {
        while rx.try_recv().is_ok() {
            QUEUED_LOAD_RESULTS.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

pub fn queued_load_results() -> usize {
    QUEUED_LOAD_RESULTS.load(Ordering::Acquire)
}

pub fn has_pending_open_requests() -> bool {
    QUEUED_OPEN_REQUESTS.with(|q| !q.borrow().is_empty())
}

extern "system" fn message_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_COPYDATA => {
                if receive_copydata(hwnd, lparam) {
                    LRESULT(1)
                } else {
                    LRESULT(0)
                }
            }
            WM_APP_LOAD_DONE => {
                drain_load_results();
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == LOAD_POLL_TIMER => {
                if LOADS_IN_FLIGHT.load(Ordering::Acquire) == 0 {
                    let _ = KillTimer(Some(hwnd), LOAD_POLL_TIMER);
                }
                drain_load_results();
                LRESULT(0)
            }
            WM_APP_OPEN_PATHS => {
                process_queued_open_requests();
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

// MARK: Lossless path helpers & normalization

/// True if `path` starts with the Win32 verbatim prefix `\\?\`.
pub fn is_verbatim_path(path: &Path) -> bool {
    let mut it = path.as_os_str().encode_wide();
    matches!(
        (it.next(), it.next(), it.next(), it.next()),
        (Some(0x5C), Some(0x5C), Some(0x3F), Some(0x5C))
    )
}

/// Resolves `path` against the current working directory into an absolute path without
/// stripping verbatim (`\\?\`) prefixes or requiring the target to exist.
pub fn resolve_absolute_path(path: &Path) -> PathBuf {
    if is_verbatim_path(path) {
        return path.to_path_buf();
    }
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Resolves command-line path arguments against the launching process's working directory.
pub fn resolve_cli_paths<I, S>(args: I) -> Vec<PathBuf>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    args.into_iter()
        .filter(|a| !a.as_ref().is_empty())
        .map(|a| resolve_absolute_path(Path::new(a.as_ref())))
        .collect()
}

/// Formats `path` for human-facing UI (menu labels, dialogs, shell commands), stripping `\\?\`
/// only when followed by a drive letter or `UNC\` so `\\?\Volume{GUID}\...` stays intact.
pub fn display_path(path: &Path) -> String {
    strip_verbatim_for_display(&path.to_string_lossy())
}

pub fn strip_verbatim_for_display(s: &str) -> String {
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            rest.to_string()
        } else {
            s.to_string()
        }
    } else {
        s.to_string()
    }
}

/// Case-folded, slash-normalized UTF-16 comparison key that preserves unpaired surrogates and
/// keeps `\\?\Volume{GUID}\...` distinct from relative paths.
fn lexical_path_key(path: &Path) -> Vec<u16> {
    let abs = resolve_absolute_path(path);
    let raw: Vec<u16> = abs
        .as_os_str()
        .encode_wide()
        .map(|u| if u == b'/' as u16 { b'\\' as u16 } else { u })
        .collect();

    let stripped: Vec<u16> = if raw.len() >= 8
        && raw[0] == b'\\' as u16
        && raw[1] == b'\\' as u16
        && raw[2] == b'?' as u16
        && raw[3] == b'\\' as u16
        && (raw[4] == b'U' as u16 || raw[4] == b'u' as u16)
        && (raw[5] == b'N' as u16 || raw[5] == b'n' as u16)
        && (raw[6] == b'C' as u16 || raw[6] == b'c' as u16)
        && raw[7] == b'\\' as u16
    {
        let mut out = Vec::with_capacity(raw.len() - 6);
        out.push(b'\\' as u16);
        out.push(b'\\' as u16);
        out.extend_from_slice(&raw[8..]);
        out
    } else if raw.len() >= 6
        && raw[0] == b'\\' as u16
        && raw[1] == b'\\' as u16
        && raw[2] == b'?' as u16
        && raw[3] == b'\\' as u16
        && (raw[4] <= 0x7F && (raw[4] as u8).is_ascii_alphabetic())
        && raw[5] == b':' as u16
    {
        raw[4..].to_vec()
    } else {
        raw
    };

    fold_case(&stripped)
}

/// The case-folded file name `name`.
fn lexical_name_key(name: &OsStr) -> Vec<u16> {
    fold_case(&name.encode_wide().collect::<Vec<_>>())
}

/// Lowercases UTF-16, keeping unpaired surrogates.
fn fold_case(units: &[u16]) -> Vec<u16> {
    let mut folded = Vec::with_capacity(units.len());
    for item in char::decode_utf16(units.iter().copied()) {
        match item {
            Ok(ch) => {
                for lc in ch.to_lowercase() {
                    let mut buf = [0u16; 2];
                    folded.extend_from_slice(lc.encode_utf16(&mut buf));
                }
            }
            Err(unpaired) => folded.push(unpaired.unpaired_surrogate()),
        }
    }
    folded
}

/// Finds an already-open frame whose committed or pending-load path matches `target`.
pub fn find_open_frame_for_path(target: &Path) -> Option<HWND> {
    let target_lex = lexical_path_key(target);
    let target_canon = fs::canonicalize(target).ok();
    let target_names: Vec<Vec<u16>> =
        [Some(target), target_canon.as_deref()].into_iter().flatten().filter_map(name_key).collect();
    let target_canon = target_canon.map(|p| lexical_path_key(&p));
    let mut target_id = None;
    for frame_hwnd in app::open_frames() {
        let Some(view_hwnd) = frame::view_of(frame_hwnd) else { continue };
        for existing in view::open_paths(view_hwnd) {
            // Only a path with the same file name (case folded) is looked at on disk, so an
            // unreachable share of an unrelated window is never probed.
            if !name_key(&existing).is_some_and(|n| target_names.contains(&n)) {
                continue;
            }
            // A file that exists is the same file only by identity: in a case-sensitive folder
            // `Foo.txt` and `foo.txt` are different files, and one that exists is never the
            // same as one that does not.
            let target_id = *target_id.get_or_insert_with(|| file_id(target));
            match (target_id, file_id(&existing)) {
                (Some(a), Some(b)) => {
                    if a == b {
                        return Some(frame_hwnd);
                    }
                    continue;
                }
                (None, None) => {}
                _ => continue,
            }
            if lexical_path_key(&existing) == target_lex {
                return Some(frame_hwnd);
            }
            if let Some(ref tc) = target_canon {
                if let Ok(ec) = fs::canonicalize(&existing) {
                    if lexical_path_key(&ec) == *tc {
                        return Some(frame_hwnd);
                    }
                }
            }
        }
    }
    None
}

/// The case-folded file name of `path`.
fn name_key(path: &Path) -> Option<Vec<u16>> {
    path.file_name().map(lexical_name_key)
}

/// The volume and file ID of an existing file (the same for every path to it): the 128-bit ID
/// where the file system has one (ReFS's 64-bit index is not unique), else the 64-bit index.
fn file_id(path: &Path) -> Option<(u64, [u8; 16])> {
    use windows::Win32::Storage::FileSystem::*;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    unsafe {
        let h = CreateFileW(
            PCWSTR(wide.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
        .ok()?;
        let mut ex = FILE_ID_INFO::default();
        let id = if GetFileInformationByHandleEx(
            h,
            FileIdInfo,
            &mut ex as *mut _ as *mut c_void,
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
        .is_ok()
        {
            Some((ex.VolumeSerialNumber, ex.FileId.Identifier))
        } else {
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            GetFileInformationByHandle(h, &mut info).is_ok().then(|| {
                let index = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
                let mut id = [0u8; 16];
                id[..8].copy_from_slice(&index.to_le_bytes());
                (info.dwVolumeSerialNumber as u64, id)
            })
        };
        let _ = CloseHandle(h);
        id
    }
}

pub fn bring_frame_to_front(frame_hwnd: HWND) {
    unsafe {
        if IsIconic(frame_hwnd).as_bool() {
            let _ = ShowWindow(frame_hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(frame_hwnd);
        if let Some(view_hwnd) = frame::view_of(frame_hwnd) {
            let _ = SetFocus(Some(view_hwnd));
        }
    }
}

// MARK: Recent files

fn encode_recent_entry(path: &Path) -> String {
    let abs = resolve_absolute_path(path);
    if let Some(s) = abs.to_str() {
        if !s.contains('\0') {
            return s.to_string();
        }
    }
    let mut out = String::from(RECENT_UTF16_PREFIX);
    for (i, unit) in abs.as_os_str().encode_wide().enumerate() {
        if i > 0 {
            out.push(',');
        }
        use std::fmt::Write;
        let _ = write!(out, "{unit:04x}");
    }
    out
}

fn decode_recent_entry(entry: &str) -> Option<PathBuf> {
    if let Some(rest) = entry.strip_prefix(RECENT_UTF16_PREFIX) {
        if rest.is_empty() {
            return None;
        }
        let mut units = Vec::new();
        for part in rest.split(',') {
            let u = u16::from_str_radix(part, 16).ok()?;
            if u == 0 {
                return None;
            }
            units.push(u);
        }
        if units.is_empty() {
            return None;
        }
        return Some(PathBuf::from(OsString::from_wide(&units)));
    }
    if entry.is_empty() || entry.contains('\0') {
        return None;
    }
    Some(PathBuf::from(entry))
}

pub fn init_recent() {
    if is_bench_run() {
        return;
    }
    if let Some(p) = settings::recent_path() {
        let loaded = RecentFiles::load_from_file(&p, true);
        RECENT.with(|r| *r.borrow_mut() = loaded);
    }
}

/// Lossless stored recent paths (preserving `\\?\` prefixes and unpaired UTF-16 code units).
pub fn recent_paths() -> Vec<PathBuf> {
    RECENT.with(|r| {
        r.borrow()
            .entries()
            .iter()
            .filter_map(|e| decode_recent_entry(e))
            .collect()
    })
}

/// Display labels for the Recent Files submenu (`\\?\C:\` stripped for readability only).
pub fn recent_display_entries() -> Vec<String> {
    recent_paths().iter().map(|p| display_path(p)).collect()
}

pub fn record_recent(path: &Path) {
    if is_bench_run() {
        return;
    }
    let encoded = encode_recent_entry(path);
    RECENT.with(|r| {
        let mut list = r.borrow_mut();
        list.add(&encoded, true);
        if let Some(p) = settings::recent_path() {
            if let Err(e) = list.save_to_file(&p) {
                log(&format!("failed to save recent.json: {e}"));
            }
        }
    });
}

pub fn clear_recent() {
    RECENT.with(|r| {
        let mut list = r.borrow_mut();
        list.clear();
        if !is_bench_run() {
            if let Some(p) = settings::recent_path() {
                let _ = list.save_to_file(&p);
            }
        }
    });
}

pub fn open_recent(frame_hwnd: HWND, index: usize) {
    let Some(path) = recent_paths().into_iter().nth(index) else { return };
    if !path.is_file() {
        show_error(frame_hwnd, &format!("ファイルが見つかりません:\n{}", display_path(&path)));
        return;
    }
    let _ = open_path_in_app(Some(frame_hwnd), path);
}

// MARK: Loading (background worker + sync helper for selftest)

/// Loads a file synchronously (runs on worker threads or directly from selftest).
pub fn load_path_blocking(
    path: &Path,
    forced_encoding: Option<TextEncoding>,
) -> std::result::Result<LoadedDocument, String> {
    let opts = LoadOptions { forced_encoding, ..LoadOptions::default() };
    let loaded = load_file_with_options(path, opts)
        .map_err(|e| format!("「{}」を開けませんでした:\n{e}", display_path(path)))?;
    let file_size = fs::metadata(path).map(|m| m.len() as usize).unwrap_or(loaded.buffer.len());
    let table = if loaded.buffer.is_empty() {
        PieceTable::new()
    } else {
        PieceTable::from_buffer(Arc::new(loaded.buffer))
    };
    let filename = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let language_name = DocumentState::detect_language(&table, filename, language_registry());
    Ok(LoadedDocument {
        table,
        encoding: loaded.encoding,
        has_bom: loaded.has_bom,
        line_ending: loaded.line_ending,
        mixed_line_endings: loaded.mixed_line_endings,
        invalid_sequences: loaded.invalid_sequences,
        file_size,
        language_name,
    })
}

fn enqueue_load_result(item: LoadResult) -> bool {
    let msg_raw = MSG_HWND.load(Ordering::Acquire);
    if msg_raw == 0 {
        return false;
    }
    let sent = {
        let tx = load_channel().0.lock().unwrap();
        tx.send(item).is_ok()
    };
    if !sent {
        return false;
    }
    QUEUED_LOAD_RESULTS.fetch_add(1, Ordering::AcqRel);
    let posted = unsafe {
        PostMessageW(Some(HWND(msg_raw as *mut c_void)), WM_APP_LOAD_DONE, WPARAM(0), LPARAM(0))
    };
    if let Err(e) = posted {
        log(&format!("PostMessageW(WM_APP_LOAD_DONE) failed: {e}"));
        if MSG_HWND.load(Ordering::Acquire) == 0 {
            drop_queued_load_results();
        }
        return false;
    }
    true
}

/// Test helper: injects a completed load result into the global channel and wakes `HWND_MESSAGE`.
pub fn enqueue_load_result_for_test(
    doc_id: u64,
    req_id: u64,
    base_state_id: u64,
    path: PathBuf,
    result: std::result::Result<LoadedDocument, String>,
) -> bool {
    enqueue_load_result(LoadResult { doc_id, req_id, base_state_id, path, stamp: None, result })
}

/// Starts loading `path` on a background thread; when done, pushes the result to the channel
/// and wakes the UI thread via the process-lifetime `HWND_MESSAGE` window.
pub fn start_async_load(frame_hwnd: HWND, path: PathBuf, forced_encoding: Option<TextEncoding>) {
    let Some(view_hwnd) = frame::view_of(frame_hwnd) else { return };
    let path = resolve_absolute_path(&path);
    let Some((doc_id, req_id, base_state_id, alive)) = view::begin_load(view_hwnd, path.clone())
    else {
        return;
    };
    LOADS_IN_FLIGHT.fetch_add(1, Ordering::AcqRel);
    let msg_raw = MSG_HWND.load(Ordering::Acquire);
    if msg_raw != 0 {
        unsafe {
            SetTimer(Some(HWND(msg_raw as *mut c_void)), LOAD_POLL_TIMER, LOAD_POLL_MS, None);
        }
    }
    std::thread::spawn(move || {
        // Before reading: a change made while it reads counts as a change since.
        let stamp = disk_stamp(&path);
        let result = load_path_blocking(&path, forced_encoding);
        if alive.load(Ordering::Acquire) {
            let _ = enqueue_load_result(LoadResult { doc_id, req_id, base_state_id, path, stamp, result });
        }
        // After the result is queued, so the timer outlives it.
        LOADS_IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
    });
}

/// Drains completed background loads on the UI thread, discarding results for closed windows,
/// superseded requests, or documents that were edited while the load was running.
pub fn drain_load_results() {
    let mut ready = Vec::new();
    {
        let rx = load_channel().1.lock().unwrap();
        while let Ok(item) = rx.try_recv() {
            QUEUED_LOAD_RESULTS.fetch_sub(1, Ordering::AcqRel);
            ready.push(item);
        }
    }
    for item in ready {
        let Some(frame_hwnd) = app::frame_by_doc_id(item.doc_id) else {
            // Window was closed while loading: drop buffer immediately.
            continue;
        };
        let Some(view_hwnd) = frame::view_of(frame_hwnd) else {
            continue;
        };
        match view::check_load_result(view_hwnd, item.req_id, item.base_state_id) {
            LoadMatch::Stale => continue,
            LoadMatch::DocumentChanged => {
                crate::grep::clear_pending_jump(item.doc_id);
                view::cancel_load(view_hwnd);
                frame::flash_status(
                    frame_hwnd,
                    "読み込み中に文書が変更されたため、読み込み結果を破棄しました",
                );
                continue;
            }
            LoadMatch::Ready => {}
        }
        match item.result {
            Ok(loaded) => {
                let warning = view::apply_loaded_doc(view_hwnd, item.path.clone(), loaded);
                view::with_view(view_hwnd, |v| v.disk_stamp = item.stamp);
                record_recent(&item.path);
                if let Some(msg) = warning {
                    frame::flash_status(frame_hwnd, &msg);
                }
                crate::grep::on_document_loaded(item.doc_id, item.req_id, frame_hwnd, view_hwnd);
            }
            Err(err) => {
                crate::grep::clear_pending_jump(item.doc_id);
                view::cancel_load(view_hwnd);
                log(&format!("load failed: {err}"));
                if !is_automated_run() {
                    show_error(frame_hwnd, &err);
                }
            }
        }
    }
}

/// Synchronous load helper for selftest (no dialogs, no worker thread wait).
pub fn load_view_sync(
    view_hwnd: HWND,
    path: &Path,
    forced_encoding: Option<TextEncoding>,
) -> std::result::Result<Option<String>, String> {
    let abs = resolve_absolute_path(path);
    let stamp = disk_stamp(&abs);
    let loaded = load_path_blocking(&abs, forced_encoding)?;
    let warning = view::apply_loaded_doc(view_hwnd, abs, loaded);
    view::with_view(view_hwnd, |v| v.disk_stamp = stamp);
    Ok(warning)
}

/// Synchronous revert helper for selftest (no dialogs), using the last confirmed on-disk encoding.
pub fn revert_view_sync(view_hwnd: HWND) -> std::result::Result<Option<String>, String> {
    let Some((path, disk_enc)) = view::revert_target(view_hwnd) else {
        return Err("no file path".to_string());
    };
    load_view_sync(view_hwnd, &path, disk_enc)
}

// MARK: Open / Save / Save As dialogs

pub fn open_dialog(frame_hwnd: HWND) {
    let paths = match run_open_dialog(frame_hwnd) {
        Ok(p) => p,
        Err(e) => {
            log(&format!("open dialog failed: {e}"));
            return;
        }
    };
    for p in paths {
        let _ = open_path_in_app(Some(frame_hwnd), p);
    }
}

/// Opens `path`, bringing an existing window to front if the same file (committed or currently
/// loading) is already open, otherwise reusing a clean empty window or opening a new frame.
pub fn open_path_in_app(preferred_frame: Option<HWND>, path: PathBuf) -> Result<HWND> {
    let path = resolve_absolute_path(&path);
    if let Some(existing) = find_open_frame_for_path(&path) {
        bring_frame_to_front(existing);
        return Ok(existing);
    }
    let reuse = match preferred_frame {
        Some(fh) => {
            frame::view_of(fh).filter(|&v| view::is_reusable_empty(v)).map(|_| fh)
        }
        None => app::open_frames()
            .into_iter()
            .find(|&fh| frame::view_of(fh).is_some_and(view::is_reusable_empty)),
    };
    if let Some(fh) = reuse {
        start_async_load(fh, path, None);
        bring_frame_to_front(fh);
        return Ok(fh);
    }
    frame::open(Some(path))
}

fn run_open_dialog(owner: HWND) -> Result<Vec<PathBuf>> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        let opts = dialog.GetOptions()?;
        dialog.SetOptions(opts | FOS_ALLOWMULTISELECT | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST)?;
        let specs = [
            COMDLG_FILTERSPEC { pszName: w!("すべてのファイル (*.*)"), pszSpec: w!("*.*") },
            COMDLG_FILTERSPEC { pszName: w!("テキストファイル (*.txt)"), pszSpec: w!("*.txt") },
        ];
        dialog.SetFileTypes(&specs)?;
        match dialog.Show(Some(owner)) {
            Ok(()) => {}
            Err(e) if e.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => return Ok(Vec::new()),
            Err(e) => return Err(e),
        }
        let items = dialog.GetResults()?;
        let count = items.GetCount()?;
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            let item = items.GetItemAt(i)?;
            if let Some(path) = shell_item_path(&item) {
                out.push(path);
            }
        }
        Ok(out)
    }
}

struct SaveAsChoice {
    path: PathBuf,
    encoding: TextEncoding,
    line_ending: LineEnding,
    has_bom: bool,
    /// The file at `path` as the user agreed to overwrite it (noted before the dialog asked), or
    /// `None` if there was none.
    stamp: Option<DiskStamp>,
}

/// The file the save dialog last asked about overwriting, as it was before the question.
type Noted = std::rc::Rc<std::cell::RefCell<Option<(PathBuf, Option<DiskStamp>)>>>;

#[implement(IFileDialogEvents, IFileDialogControlEvents)]
struct SaveDialogEvents {
    /// The window being saved (another window having the file open refuses it).
    frame: HWND,
    noted: Noted,
}

impl IFileDialogEvents_Impl for SaveDialogEvents_Impl {
    fn OnFileOk(&self, pfd: Ref<IFileDialog>) -> Result<()> {
        // The name is final: what was noted about another name, or about this one before the
        // user said no and it went away, is not what the user agreed to overwrite.
        let chosen = pfd.ok().ok().and_then(|d| unsafe { d.GetResult() }.ok()).and_then(|i| unsafe { shell_item_path(&i) });
        let mut noted = self.noted.borrow_mut();
        let keep = matches!((&*noted, &chosen), (Some((asked, _)), Some(path)) if asked == path && disk_stamp(path).is_some());
        if !keep {
            *noted = None;
        }
        Ok(())
    }
    fn OnFolderChanging(&self, _pfd: Ref<IFileDialog>, _psifolder: Ref<IShellItem>) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn OnFolderChange(&self, _pfd: Ref<IFileDialog>) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn OnSelectionChange(&self, _pfd: Ref<IFileDialog>) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn OnShareViolation(
        &self,
        _pfd: Ref<IFileDialog>,
        _psi: Ref<IShellItem>,
    ) -> Result<FDE_SHAREVIOLATION_RESPONSE> {
        Err(E_NOTIMPL.into())
    }
    fn OnTypeChange(&self, _pfd: Ref<IFileDialog>) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn OnOverwrite(
        &self,
        pfd: Ref<IFileDialog>,
        psi: Ref<IShellItem>,
    ) -> Result<FDE_OVERWRITE_RESPONSE> {
        let Some(path) = (unsafe { shell_item_path(psi.ok()?) }) else { return Ok(FDEOR_DEFAULT) };
        // Open in another window: refused before asking about overwriting (the dialog stays open
        // for another name).
        if open_elsewhere(self.frame, &path) {
            let owner = pfd
                .ok()
                .and_then(|d| d.cast::<windows::Win32::System::Ole::IOleWindow>())
                .and_then(|w| unsafe { w.GetWindow() })
                .unwrap_or(self.frame);
            show_error(owner, &open_elsewhere_message(&path));
            return Ok(FDEOR_REFUSE);
        }
        // Before the dialog asks: a change made while the question is up is then noticed when
        // saving (`save_interactive`).
        let stamp = disk_stamp(&path);
        *self.noted.borrow_mut() = Some((path, stamp));
        Ok(FDEOR_DEFAULT)
    }
}

impl IFileDialogControlEvents_Impl for SaveDialogEvents_Impl {
    fn OnItemSelected(
        &self,
        pfdc: Ref<IFileDialogCustomize>,
        dwidctl: u32,
        dwiditem: u32,
    ) -> Result<()> {
        if dwidctl == ID_COMBO_ENCODING {
            if let (Some(cust), Some(&enc)) = (pfdc.as_ref(), ALL_ENCODINGS.get(dwiditem as usize)) {
                unsafe {
                    if enc.supports_bom() {
                        let _ = cust.SetControlState(ID_CHECK_BOM, CDCS_ENABLEDVISIBLE);
                    } else {
                        let _ = cust.SetCheckButtonState(ID_CHECK_BOM, false);
                        let _ = cust.SetControlState(ID_CHECK_BOM, CDCS_VISIBLE);
                    }
                }
            }
        }
        Ok(())
    }
    fn OnButtonClicked(&self, _pfdc: Ref<IFileDialogCustomize>, _dwidctl: u32) -> Result<()> {
        Ok(())
    }
    fn OnCheckButtonToggled(
        &self,
        _pfdc: Ref<IFileDialogCustomize>,
        _dwidctl: u32,
        _bchecked: BOOL,
    ) -> Result<()> {
        Ok(())
    }
    fn OnControlActivating(&self, _pfdc: Ref<IFileDialogCustomize>, _dwidctl: u32) -> Result<()> {
        Ok(())
    }
}

fn run_save_as_dialog(
    owner: HWND,
    current_path: Option<&Path>,
    current_enc: TextEncoding,
    current_eol: LineEnding,
    current_bom: bool,
) -> Result<Option<SaveAsChoice>> {
    unsafe {
        let dialog: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
        let opts = dialog.GetOptions()?;
        dialog.SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_OVERWRITEPROMPT | FOS_PATHMUSTEXIST)?;
        let specs = [
            COMDLG_FILTERSPEC { pszName: w!("テキストファイル (*.txt)"), pszSpec: w!("*.txt") },
            COMDLG_FILTERSPEC { pszName: w!("すべてのファイル (*.*)"), pszSpec: w!("*.*") },
        ];
        dialog.SetFileTypes(&specs)?;
        if let Some(p) = current_path {
            if let Some(parent) = p.parent().filter(|d| d.is_dir()) {
                let dir_w = wide(&display_path(parent));
                if let Ok(folder) =
                    SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(dir_w.as_ptr()), None)
                {
                    let _ = dialog.SetFolder(&folder);
                }
            }
            if let Some(name) = p.file_name().map(|n| n.to_string_lossy()) {
                let name_w = wide(&name);
                let _ = dialog.SetFileName(PCWSTR(name_w.as_ptr()));
            }
            // Existing files keep their own extension rather than forcing .txt.
            let _ = dialog.SetFileTypeIndex(2);
        } else {
            let _ = dialog.SetDefaultExtension(w!("txt"));
            let _ = dialog.SetFileTypeIndex(1);
        }

        let cust: IFileDialogCustomize = dialog.cast()?;
        cust.StartVisualGroup(ID_GROUP_ENCODING, w!("文字コード:"))?;
        cust.AddComboBox(ID_COMBO_ENCODING)?;
        for (i, enc) in ALL_ENCODINGS.iter().enumerate() {
            let label = wide(enc.display_name());
            cust.AddControlItem(ID_COMBO_ENCODING, i as u32, PCWSTR(label.as_ptr()))?;
        }
        let enc_idx = ALL_ENCODINGS.iter().position(|&e| e == current_enc).unwrap_or(0);
        cust.SetSelectedControlItem(ID_COMBO_ENCODING, enc_idx as u32)?;
        cust.EndVisualGroup()?;

        cust.StartVisualGroup(ID_GROUP_EOL, w!("改行:"))?;
        cust.AddComboBox(ID_COMBO_EOL)?;
        for (i, le) in ALL_LINE_ENDINGS.iter().enumerate() {
            let label = wide(le.display_name());
            cust.AddControlItem(ID_COMBO_EOL, i as u32, PCWSTR(label.as_ptr()))?;
        }
        let eol_idx = ALL_LINE_ENDINGS.iter().position(|&l| l == current_eol).unwrap_or(1);
        cust.SetSelectedControlItem(ID_COMBO_EOL, eol_idx as u32)?;
        cust.EndVisualGroup()?;

        let bom_on = current_bom && current_enc.supports_bom();
        cust.AddCheckButton(ID_CHECK_BOM, w!("BOM を付ける"), bom_on)?;
        cust.SetControlState(
            ID_CHECK_BOM,
            if current_enc.supports_bom() { CDCS_ENABLEDVISIBLE } else { CDCS_VISIBLE },
        )?;

        let noted: Noted = Default::default();
        let events: IFileDialogEvents = SaveDialogEvents { frame: owner, noted: noted.clone() }.into();
        let cookie = dialog.Advise(&events)?;
        let show_res = dialog.Show(Some(owner));
        let _ = dialog.Unadvise(cookie);

        match show_res {
            Ok(()) => {}
            Err(e) if e.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => return Ok(None),
            Err(e) => return Err(e),
        }

        let item = dialog.GetResult()?;
        let Some(path) = shell_item_path(&item) else { return Ok(None) };
        let chosen_enc = cust
            .GetSelectedControlItem(ID_COMBO_ENCODING)
            .ok()
            .and_then(|i| ALL_ENCODINGS.get(i as usize).copied())
            .unwrap_or(current_enc);
        let chosen_eol = cust
            .GetSelectedControlItem(ID_COMBO_EOL)
            .ok()
            .and_then(|i| ALL_LINE_ENDINGS.get(i as usize).copied())
            .unwrap_or(current_eol);
        let chosen_bom = chosen_enc.supports_bom()
            && cust.GetCheckButtonState(ID_CHECK_BOM).map(|b| b.as_bool()).unwrap_or(false);

        // The file as the dialog asked about it; one it did not ask about was not there when the
        // name was chosen (so one that is there by the time it is saved was made since, and is
        // asked about).
        let stamp = match noted.borrow_mut().take() {
            Some((asked, stamp)) if asked == path => stamp,
            _ => None,
        };
        Ok(Some(SaveAsChoice {
            path,
            encoding: chosen_enc,
            line_ending: chosen_eol,
            has_bom: chosen_bom,
            stamp,
        }))
    }
}

unsafe fn shell_item_path(item: &IShellItem) -> Option<PathBuf> {
    let pwstr = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH).ok()? };
    let path = if pwstr.is_null() {
        None
    } else {
        let slice = unsafe { pwstr.as_wide() };
        Some(PathBuf::from(OsString::from_wide(slice)))
    };
    unsafe { CoTaskMemFree(Some(pwstr.0 as *const c_void)) };
    path
}

// MARK: Save

/// Saves the frame's document (prompting with Save As if untitled). Returns `true` on success.
/// Refuses to save while a background load is in progress.
pub fn save(frame_hwnd: HWND) -> bool {
    let Some(view_hwnd) = frame::view_of(frame_hwnd) else { return false };
    commit_composition(view_hwnd);
    if view::is_loading(view_hwnd) {
        frame::flash_status(frame_hwnd, "読み込み中は保存できません");
        return false;
    }
    let Some((path, opts)) = view::save_target(view_hwnd) else { return false };
    match path {
        Some(p) => save_interactive(frame_hwnd, view_hwnd, load_generation(view_hwnd), &p, opts, None),
        None => save_as(frame_hwnd),
    }
}

/// Prompts for destination, encoding, line ending and BOM, then saves. Returns `true` on success.
/// Refuses to save while a background load is in progress.
pub fn save_as(frame_hwnd: HWND) -> bool {
    let Some(view_hwnd) = frame::view_of(frame_hwnd) else { return false };
    commit_composition(view_hwnd);
    if view::is_loading(view_hwnd) {
        frame::flash_status(frame_hwnd, "読み込み中は保存できません");
        return false;
    }
    let Some((path, opts)) = view::save_target(view_hwnd) else { return false };
    // While the dialog is open, a file handed over by another instance may be loaded into this
    // (empty) window: then the document is not the one Save As was chosen for.
    let before = load_generation(view_hwnd);
    let choice = match run_save_as_dialog(
        frame_hwnd,
        path.as_deref(),
        opts.encoding,
        opts.line_ending,
        opts.bom,
    ) {
        Ok(Some(c)) => c,
        Ok(None) => return false,
        Err(e) => {
            log(&format!("save dialog failed: {e}"));
            show_error(frame_hwnd, &format!("保存ダイアログを開けませんでした:\n{e}"));
            return false;
        }
    };
    let save_opts = SaveOptions::new(choice.encoding, choice.has_bom, choice.line_ending);
    save_interactive(frame_hwnd, view_hwnd, before, &choice.path, save_opts, Some(choice.stamp))
}

/// Save As onto a file open in another window would leave that window's document to save over
/// this one later, without a word: refused (with a message).
fn refuse_open_elsewhere(frame_hwnd: HWND, path: &Path) -> bool {
    if !open_elsewhere(frame_hwnd, path) {
        return false;
    }
    show_error(frame_hwnd, &open_elsewhere_message(path));
    true
}

fn open_elsewhere_message(path: &Path) -> String {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    format!("「{name}」はほかのウィンドウで開いているため、この名前では保存できません。")
}

/// Whether `path` is open (or loading) in a window other than `frame_hwnd`.
pub fn open_elsewhere(frame_hwnd: HWND, path: &Path) -> bool {
    find_open_frame_for_path(path).is_some_and(|other| other != frame_hwnd)
}

/// Text still being composed (IME) becomes part of the document before it is saved or its
/// changes are asked about: a close from the title bar or the menus leaves the editor's focus, so
/// the IME has not committed it.
fn commit_composition(view_hwnd: HWND) {
    if crate::ime::has_comp(view_hwnd) {
        crate::ime::complete_composition(view_hwnd);
    }
}

/// Which load the window's document came from (`None`: no window): changes when another file is
/// loaded into the window.
fn load_generation(view_hwnd: HWND) -> Option<u64> {
    view::with_view(view_hwnd, |v| v.load_req_id)
}

fn save_interactive(
    frame_hwnd: HWND,
    view_hwnd: HWND,
    before: Option<u64>,
    path: &Path,
    mut options: SaveOptions,
    // Save As: the file at `path` as the user agreed to overwrite it (`None` inside: there was
    // none). `None`: saving the window's own file.
    chosen: Option<Option<DiskStamp>>,
) -> bool {
    let new_name = chosen.is_some();
    let unchanged = || {
        let same = !view::is_loading(view_hwnd) && load_generation(view_hwnd) == before;
        if !same {
            frame::flash_status(frame_hwnd, "ほかのファイルが読み込まれたため、保存を取りやめました");
        }
        same
    };
    if !unchanged() || (new_name && refuse_open_elsewhere(frame_hwnd, path)) {
        return false;
    }
    // Not over a change made on disk without asking. `expected` is the file as the user last agreed
    // to overwrite it: for Save As, as it was when the dialog asked (`None` inside: there was
    // none); otherwise, as the window read or wrote it (`None`: no record, nothing to compare).
    // It is looked at again right before writing, since a question may be up for a while.
    let mut expected = chosen.or_else(|| view::with_view(view_hwnd, |v| v.disk_stamp).flatten().map(Some));
    // Every time, before the change is looked at: Save As onto a file that got opened in another
    // window meanwhile is refused.
    let mut disk_agreed = || loop {
        if new_name && refuse_open_elsewhere(frame_hwnd, path) {
            return false;
        }
        let Some(was) = expected else { return true };
        // A file that is gone is made again.
        let Some(now) = disk_stamp(path) else { return true };
        if was == Some(now) {
            return true;
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let question = format!("「{name}」はほかで変更されています。上書きしますか？");
        let detail = "上書きすると、ほかで加えられた変更は失われます。";
        if !dialog::confirm(frame_hwnd, &question, detail, "上書きして保存(&O)") || !unchanged() {
            return false;
        }
        expected = Some(Some(now));
    };
    if !disk_agreed() {
        return false;
    }
    let Some((table, _state_id)) = view::snapshot_for_save(view_hwnd) else { return false };
    let bad = DocumentState::unencodable_count(&table, options.encoding);
    if bad > 0 {
        let warn = unencodable_warning_message(options.encoding, bad);
        let question = "変換できない文字を '?' に置き換えて保存しますか？";
        if !dialog::confirm(frame_hwnd, question, &warn, "置き換えて保存(&S)") || !unchanged() {
            return false;
        }
        options.allow_lossy = true;
    }
    // Right before writing: the file may have been opened elsewhere, or changed, while a question
    // was up (and again after each question `disk_agreed` asks).
    if !disk_agreed() {
        return false;
    }
    match save_view_to_path(view_hwnd, path, options) {
        Ok(()) => {
            record_recent(path);
            true
        }
        Err(e) => {
            show_error(frame_hwnd, &format!("保存できませんでした:\n{e}"));
            false
        }
    }
}

/// Direct save without UI dialogs (used by interactive save and by selftest).
pub fn save_view_to_path(
    view_hwnd: HWND,
    path: &Path,
    options: SaveOptions,
) -> std::result::Result<(), SaveError> {
    if view::is_loading(view_hwnd) {
        return Err(std::io::Error::other("cannot save while loading").into());
    }
    let Some((table, state_id)) = view::snapshot_for_save(view_hwnd) else {
        return Err(std::io::Error::other("view unavailable").into());
    };
    let abs = resolve_absolute_path(path);
    save_file(&table, &abs, &options)?;
    let stamp = disk_stamp(&abs);
    let filename = abs.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let detected_lang = DocumentState::detect_language(&table, filename, language_registry());
    view::mark_saved(
        view_hwnd,
        abs,
        options.encoding,
        options.bom,
        options.line_ending,
        state_id,
        detected_lang,
    );
    view::with_view(view_hwnd, |v| v.disk_stamp = stamp);
    Ok(())
}

// MARK: Revert, Duplicate, Reopen with Encoding, Reveal in Explorer

pub fn revert(frame_hwnd: HWND) {
    let Some(view_hwnd) = frame::view_of(frame_hwnd) else { return };
    let Some((path, disk_enc)) = view::revert_target(view_hwnd) else { return };
    let (name, dirty) = view::title_info(view_hwnd).unwrap_or_else(|| ("名称未設定".into(), false));
    if dirty {
        let question = format!("「{name}」を最後に保存した状態に戻しますか？");
        if !dialog::confirm(frame_hwnd, &question, "保存されていない変更は失われます。", "元に戻す(&R)") {
            return;
        }
    }
    start_async_load(frame_hwnd, path, disk_enc);
}

pub fn duplicate(frame_hwnd: HWND) {
    let Some(view_hwnd) = frame::view_of(frame_hwnd) else { return };
    let Some((table, doc)) = view::snapshot_for_duplicate(view_hwnd) else { return };
    let _ = frame::open_duplicated(table, doc);
}

pub fn reopen_with_encoding(frame_hwnd: HWND, encoding: TextEncoding) {
    let Some(view_hwnd) = frame::view_of(frame_hwnd) else { return };
    let Some(path) = view::path_of(view_hwnd) else { return };
    if view::is_dirty(view_hwnd) {
        let question = reopen_dirty_warning_message(encoding);
        if !dialog::confirm(frame_hwnd, &question, "保存されていない変更は失われます。", "開き直す(&R)") {
            return;
        }
    }
    start_async_load(frame_hwnd, path, Some(encoding));
}

pub fn reveal_in_explorer(frame_hwnd: HWND) {
    let Some(view_hwnd) = frame::view_of(frame_hwnd) else { return };
    let Some(path) = view::path_of(view_hwnd) else { return };
    let clean = display_path(&path);
    let args = wide(&format!("/select,\"{clean}\""));
    unsafe {
        ShellExecuteW(
            Some(frame_hwnd),
            w!("open"),
            w!("explorer.exe"),
            PCWSTR(args.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

// MARK: Drag & Drop

pub fn handle_drop_files(frame_hwnd: HWND, hdrop: HDROP) {
    let mut paths = Vec::new();
    unsafe {
        let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, None);
        for i in 0..count {
            let len = DragQueryFileW(hdrop, i, None);
            if len == 0 {
                continue;
            }
            let mut buf = vec![0u16; len as usize + 1];
            let got = DragQueryFileW(hdrop, i, Some(&mut buf));
            if got > 0 {
                let p = PathBuf::from(OsString::from_wide(&buf[..got as usize]));
                if p.is_file() {
                    paths.push(p);
                }
            }
        }
        DragFinish(hdrop);
    }
    for p in paths {
        let _ = open_path_in_app(Some(frame_hwnd), p);
    }
}

// MARK: Unsaved changes confirmation

/// Confirms closing a window that may have unsaved changes.
/// Returns `true` if the window may be closed, `false` if closing was cancelled or saving failed.
pub fn confirm_close(frame_hwnd: HWND) -> bool {
    let Some(view_hwnd) = frame::view_of(frame_hwnd) else { return true };
    commit_composition(view_hwnd);
    let Some((name, dirty)) = view::title_info(view_hwnd) else { return true };
    if !dirty {
        return true;
    }
    const SAVE: i32 = 100;
    const DISCARD: i32 = 101;
    let res = dialog::ask(
        frame_hwnd,
        &format!("「{name}」への変更を保存しますか？"),
        "",
        &[(SAVE, "保存(&S)"), (DISCARD, "保存しない(&N)")],
        SAVE,
        dialog::Icon::None,
    );
    match res {
        SAVE => save(frame_hwnd),
        DISCARD => true,
        _ => false,
    }
}

// MARK: Single-instance mutex & WM_COPYDATA forwarding

/// RAII holder for the single-instance mutex handle, releasing ownership cleanly on drop.
pub struct SingleInstanceGuard {
    mutex: HANDLE,
    owned: bool,
}

impl SingleInstanceGuard {
    pub fn unowned() -> Self {
        Self { mutex: HANDLE::default(), owned: false }
    }

    pub fn is_owned(&self) -> bool {
        self.owned
    }

    pub fn release(&mut self) {
        if !self.mutex.is_invalid() {
            unsafe {
                if self.owned {
                    let _ = ReleaseMutex(self.mutex);
                }
                let _ = CloseHandle(self.mutex);
            }
            self.mutex = HANDLE::default();
            self.owned = false;
        }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        self.release();
    }
}

/// Outcome of attempting to acquire ownership of a named Win32 mutex without blocking.
pub enum MutexAcquire {
    Acquired(SingleInstanceGuard),
    HeldByOther(HANDLE),
    Failed(Error),
}

/// Attempts to create or acquire ownership of the named mutex `name` without blocking.
pub fn try_acquire_named_mutex(name: PCWSTR) -> MutexAcquire {
    unsafe {
        let mutex = match CreateMutexW(None, true, name) {
            Ok(h) => h,
            Err(e) => return MutexAcquire::Failed(e),
        };
        if GetLastError() != ERROR_ALREADY_EXISTS {
            // We created the mutex with `bInitialOwner = true`, so we own it now.
            return MutexAcquire::Acquired(SingleInstanceGuard { mutex, owned: true });
        }
        // The mutex already existed (`bInitialOwner` was ignored): try a non-blocking wait to
        // take ownership if the previous owner released it or exited abnormally (`WAIT_ABANDONED`).
        let wait = WaitForSingleObject(mutex, 0);
        if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
            MutexAcquire::Acquired(SingleInstanceGuard { mutex, owned: true })
        } else {
            MutexAcquire::HeldByOther(mutex)
        }
    }
}

fn find_primary_message_window() -> Option<HWND> {
    unsafe {
        let hwnd = FindWindowExW(Some(HWND_MESSAGE), None, MSG_WINDOW_CLASS, MSG_WINDOW_TITLE).ok()?;
        if hwnd.is_invalid() {
            None
        } else {
            Some(hwnd)
        }
    }
}

fn forward_paths_to_window(target: HWND, request: &Request) -> bool {
    let (kind, payload) = match request {
        Request::Open(paths) => (COPYDATA_OPEN_FILES, encode_paths_payload(paths)),
        Request::Grep(folder) => (COPYDATA_GREP_FOLDER, encode_paths_payload(std::slice::from_ref(folder))),
    };
    let Some(payload) = payload else {
        log("WM_COPYDATA handoff skipped: paths payload could not be encoded");
        return false;
    };
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(target, Some(&mut pid));
        if pid != 0 {
            let _ = AllowSetForegroundWindow(pid);
        }
        let cds = COPYDATASTRUCT {
            dwData: kind,
            cbData: payload.len() as u32,
            lpData: if payload.is_empty() {
                std::ptr::null_mut()
            } else {
                payload.as_ptr() as *mut c_void
            },
        };
        let mut sent = 0usize;
        let ok = SendMessageTimeoutW(
            target,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&cds as *const _ as isize),
            SMTO_ABORTIFHUNG,
            5000,
            Some(&mut sent),
        );
        if ok.0 == 0 {
            log(&format!("WM_COPYDATA handoff failed: {:?}", GetLastError()));
            return false;
        }
        sent != 0
    }
}

/// Checks if another LightWrite instance owns the single-instance mutex. If so, forwards `paths`
/// via `WM_COPYDATA` to its `HWND_MESSAGE` window and returns `None` (caller should exit 0).
/// If handoff fails (timeout or access denied), opens in this process as a fallback.
pub fn acquire_single_instance_or_forward(request: &Request) -> Option<SingleInstanceGuard> {
    if is_automated_run() {
        return Some(SingleInstanceGuard::unowned());
    }
    match try_acquire_named_mutex(SINGLE_INSTANCE_MUTEX) {
        MutexAcquire::Acquired(guard) => Some(guard),
        MutexAcquire::HeldByOther(mutex) => {
            // Wait briefly for the primary instance's message-only window to come up, while
            // also taking over ownership if the primary exits before creating it.
            // A cold start of the first one can take a few seconds.
            let mut target = None;
            for _ in 0..200 {
                if let Some(hwnd) = find_primary_message_window() {
                    target = Some(hwnd);
                    break;
                }
                let wait = unsafe { WaitForSingleObject(mutex, 0) };
                if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
                    return Some(SingleInstanceGuard { mutex, owned: true });
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            if let Some(hwnd) = target {
                if forward_paths_to_window(hwnd, request) {
                    unsafe {
                        let _ = CloseHandle(mutex);
                    }
                    return None;
                }
            } else {
                log("single-instance handoff timed out waiting for message window");
            }
            // Check once more if the primary released the mutex while we were trying to hand off.
            let wait = unsafe { WaitForSingleObject(mutex, 0) };
            if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
                Some(SingleInstanceGuard { mutex, owned: true })
            } else {
                unsafe {
                    let _ = CloseHandle(mutex);
                }
                Some(SingleInstanceGuard::unowned())
            }
        }
        MutexAcquire::Failed(err) => {
            log(&format!("single-instance mutex failed: {err}"));
            if let Some(hwnd) = find_primary_message_window() {
                if forward_paths_to_window(hwnd, request) {
                    return None;
                }
            }
            Some(SingleInstanceGuard::unowned())
        }
    }
}

/// Encodes absolute paths into a bounded, length-prefixed UTF-16LE payload, preserving verbatim
/// (`\\?\`) prefixes and unpaired UTF-16 surrogates losslessly.
pub fn encode_paths_payload(paths: &[PathBuf]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    for p in paths {
        let abs = resolve_absolute_path(p);
        if !abs.is_absolute() {
            return None;
        }
        let units: Vec<u16> = abs.as_os_str().encode_wide().collect();
        if units.is_empty() || units.contains(&0) {
            return None;
        }
        let byte_len = units.len().checked_mul(2)?;
        let record_len = byte_len.checked_add(4)?;
        if out.len().checked_add(record_len)? > MAX_COPYDATA_BYTES {
            return None;
        }
        out.extend_from_slice(&(byte_len as u32).to_le_bytes());
        for u in units {
            out.extend_from_slice(&u.to_le_bytes());
        }
    }
    Some(out)
}

/// Validates and decodes a `WM_COPYDATA` UTF-16LE path payload. Rejects null buffers with
/// nonzero length, odd byte counts, oversize or truncated buffers, interior NULs, and relative paths.
pub fn decode_paths_payload(cb_data: u32, lp_data: *const c_void) -> Option<Vec<PathBuf>> {
    if cb_data == 0 {
        return Some(Vec::new());
    }
    if lp_data.is_null() {
        return None;
    }
    let total = cb_data as usize;
    if total > MAX_COPYDATA_BYTES || !total.is_multiple_of(2) {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(lp_data as *const u8, total) };
    let mut pos = 0usize;
    let mut out = Vec::new();
    while pos < bytes.len() {
        if bytes.len() - pos < 4 {
            return None;
        }
        let byte_len =
            u32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
                as usize;
        pos += 4;
        if byte_len == 0 || !byte_len.is_multiple_of(2) || byte_len > bytes.len() - pos {
            return None;
        }
        let slice = &bytes[pos..pos + byte_len];
        pos += byte_len;
        let mut units = Vec::with_capacity(byte_len / 2);
        for chunk in slice.chunks_exact(2) {
            let u = u16::from_le_bytes([chunk[0], chunk[1]]);
            if u == 0 {
                return None;
            }
            units.push(u);
        }
        let path = PathBuf::from(OsString::from_wide(&units));
        if !path.is_absolute() {
            return None;
        }
        out.push(path);
    }
    Some(out)
}

/// Handles `WM_COPYDATA` on the process-lifetime `HWND_MESSAGE` window: validates and copies
/// paths immediately, then posts `WM_APP_OPEN_PATHS` and checks its return value before acknowledging.
pub fn receive_copydata(msg_hwnd: HWND, lparam: LPARAM) -> bool {
    if app::is_shutting_down() {
        return false;
    }
    let ptr = lparam.0 as *const COPYDATASTRUCT;
    if ptr.is_null() {
        return false;
    }
    let cds = unsafe { &*ptr };
    let Some(paths) = decode_paths_payload(cds.cbData, cds.lpData) else {
        log("WM_COPYDATA rejected: malformed payload");
        return false;
    };
    let request = match cds.dwData {
        COPYDATA_OPEN_FILES => Request::Open(paths),
        COPYDATA_GREP_FOLDER if paths.len() == 1 => Request::Grep(paths.into_iter().next().unwrap()),
        _ => return false,
    };
    QUEUED_OPEN_REQUESTS.with(|q| q.borrow_mut().push(request));
    let posted = unsafe { PostMessageW(Some(msg_hwnd), WM_APP_OPEN_PATHS, WPARAM(0), LPARAM(0)) };
    if let Err(e) = posted {
        QUEUED_OPEN_REQUESTS.with(|q| {
            let _ = q.borrow_mut().pop();
        });
        log(&format!("PostMessageW(WM_APP_OPEN_PATHS) failed: {e}"));
        return false;
    }
    true
}

pub fn process_queued_open_requests() {
    let requests = QUEUED_OPEN_REQUESTS.with(|q| std::mem::take(&mut *q.borrow_mut()));
    for request in requests {
        let paths = match request {
            Request::Open(paths) => paths,
            Request::Grep(folder) => {
                let _ = crate::grep::open_window(Some(folder), None);
                continue;
            }
        };
        if paths.is_empty() {
            if let Some(target) = app::open_frames().last().copied() {
                bring_frame_to_front(target);
            } else {
                let _ = frame::open(None);
            }
        } else {
            for p in paths {
                let _ = open_path_in_app(None, p);
            }
        }
    }
    app::quit_if_no_windows();
}

// MARK: Helpers

/// Shows an error: its first line as the heading, the rest (the system's reason) under it.
fn show_error(owner: HWND, message: &str) {
    let (heading, details) = match message.split_once('\n') {
        Some((h, d)) => (h.trim_end_matches([':', '：']), d),
        None => (message, ""),
    };
    dialog::error(owner, heading, details);
}
