//! File operations: IFileDialog (open / save-as with encoding, EOL, BOM), core::save_file,
//! background loading via channel + PostMessage, recent files, revert, duplicate, reopen with
//! encoding, Explorer reveal, drag & drop, unsaved-changes confirmation, and WM_COPYDATA
//! forwarding to an existing instance.

use std::cell::RefCell;
use std::ffi::{c_void, OsString};
use std::fs;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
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
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::util::{env_flag, log, wide};
use crate::{app, frame, settings, view};

pub const WM_APP_LOAD_DONE: u32 = WM_APP + 1;
pub const WM_APP_OPEN_PATHS: u32 = WM_APP + 2;
pub const COPYDATA_OPEN_FILES: usize = 0x4C57_4F50; // "LWOP"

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
    path: PathBuf,
    result: std::result::Result<LoadedDocument, String>,
}

type LoadChannel = (Mutex<Sender<LoadResult>>, Mutex<Receiver<LoadResult>>);

static LOAD_CHANNEL: OnceLock<LoadChannel> = OnceLock::new();
static LANG_REGISTRY: OnceLock<LanguageRegistry> = OnceLock::new();

thread_local! {
    static RECENT: RefCell<RecentFiles> = RefCell::new(RecentFiles::new());
    static QUEUED_OPEN_PATHS: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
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

// MARK: Recent files

pub fn init_recent() {
    if is_automated_run() {
        return;
    }
    if let Some(p) = settings::recent_path() {
        let loaded = RecentFiles::load_from_file(&p, true);
        RECENT.with(|r| *r.borrow_mut() = loaded);
    }
}

pub fn recent_entries() -> Vec<String> {
    RECENT.with(|r| r.borrow().entries().to_vec())
}

pub fn record_recent(path: &Path) {
    if is_automated_run() {
        return;
    }
    let normalized = strip_verbatim_prefix(path);
    RECENT.with(|r| {
        let mut list = r.borrow_mut();
        list.add(&normalized, true);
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
        if !is_automated_run() {
            if let Some(p) = settings::recent_path() {
                let _ = list.save_to_file(&p);
            }
        }
    });
}

pub fn open_recent(frame_hwnd: HWND, index: usize) {
    let entry = RECENT.with(|r| r.borrow().entries().get(index).cloned());
    let Some(path_str) = entry else { return };
    let path = PathBuf::from(&path_str);
    if !path.is_file() {
        show_error(frame_hwnd, &format!("ファイルが見つかりません:\n{path_str}"));
        return;
    }
    open_path_in_app(frame_hwnd, path);
}

// MARK: Loading (background worker + sync helper for selftest)

/// Loads a file synchronously (runs on worker threads or directly from selftest).
pub fn load_path_blocking(
    path: &Path,
    forced_encoding: Option<TextEncoding>,
) -> std::result::Result<LoadedDocument, String> {
    let opts = LoadOptions { forced_encoding, ..LoadOptions::default() };
    let loaded = load_file_with_options(path, opts)
        .map_err(|e| format!("「{}」を開けませんでした:\n{e}", path.display()))?;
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

/// Starts loading `path` on a background thread; when done, pushes the result to the channel
/// and wakes the UI thread via `PostMessageW(WM_APP_LOAD_DONE)`.
pub fn start_async_load(frame_hwnd: HWND, path: PathBuf, forced_encoding: Option<TextEncoding>) {
    let Some(view_hwnd) = frame::view_of(frame_hwnd) else { return };
    let Some((doc_id, req_id, alive)) = view::begin_load(view_hwnd, path.clone()) else { return };
    let tx = {
        let lock = load_channel().0.lock().unwrap();
        lock.clone()
    };
    let hwnd_raw = frame_hwnd.0 as usize;
    std::thread::spawn(move || {
        let result = load_path_blocking(&path, forced_encoding);
        if !alive.load(Ordering::Acquire) {
            return;
        }
        let _ = tx.send(LoadResult { doc_id, req_id, path, result });
        unsafe {
            let _ = PostMessageW(Some(HWND(hwnd_raw as *mut c_void)), WM_APP_LOAD_DONE, WPARAM(0), LPARAM(0));
        }
    });
}

/// Drains completed background loads on the UI thread, discarding results for closed windows
/// or superseded requests.
pub fn drain_load_results() {
    let mut ready = Vec::new();
    {
        let rx = load_channel().1.lock().unwrap();
        while let Ok(item) = rx.try_recv() {
            ready.push(item);
        }
    }
    for item in ready {
        let Some(frame_hwnd) = app::frame_by_doc_id(item.doc_id) else {
            // Window was closed while loading: discard.
            continue;
        };
        let Some(view_hwnd) = frame::view_of(frame_hwnd) else {
            continue;
        };
        if !view::matches_load_req(view_hwnd, item.req_id) {
            // Superseded by a newer load request: discard.
            continue;
        }
        match item.result {
            Ok(loaded) => {
                let warning = view::apply_loaded_doc(view_hwnd, item.path.clone(), loaded);
                record_recent(&item.path);
                if let Some(msg) = warning {
                    frame::flash_status(frame_hwnd, &msg);
                }
                crate::grep::on_document_loaded(item.doc_id, frame_hwnd, view_hwnd);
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
    let loaded = load_path_blocking(path, forced_encoding)?;
    Ok(view::apply_loaded_doc(view_hwnd, path.to_path_buf(), loaded))
}

/// Synchronous revert helper for selftest (no dialogs).
pub fn revert_view_sync(view_hwnd: HWND) -> std::result::Result<Option<String>, String> {
    let Some(path) = view::path_of(view_hwnd) else {
        return Err("no file path".to_string());
    };
    load_view_sync(view_hwnd, &path, None)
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
        open_path_in_app(frame_hwnd, p);
    }
}

pub fn open_path_in_app(frame_hwnd: HWND, path: PathBuf) {
    if let Some(view_hwnd) = frame::view_of(frame_hwnd) {
        if view::is_reusable_empty(view_hwnd) {
            start_async_load(frame_hwnd, path, None);
            return;
        }
    }
    let _ = frame::open(Some(path));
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
}

#[implement(IFileDialogEvents, IFileDialogControlEvents)]
struct SaveDialogEvents;

impl IFileDialogEvents_Impl for SaveDialogEvents_Impl {
    fn OnFileOk(&self, _pfd: Ref<IFileDialog>) -> Result<()> {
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
        _pfd: Ref<IFileDialog>,
        _psi: Ref<IShellItem>,
    ) -> Result<FDE_OVERWRITE_RESPONSE> {
        Err(E_NOTIMPL.into())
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
                let dir_w = wide(&strip_verbatim_prefix(parent));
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

        let events: IFileDialogEvents = SaveDialogEvents.into();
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

        Ok(Some(SaveAsChoice {
            path,
            encoding: chosen_enc,
            line_ending: chosen_eol,
            has_bom: chosen_bom,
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
pub fn save(frame_hwnd: HWND) -> bool {
    let Some(view_hwnd) = frame::view_of(frame_hwnd) else { return false };
    let Some((path, opts)) = view::save_target(view_hwnd) else { return false };
    match path {
        Some(p) => save_interactive(frame_hwnd, view_hwnd, &p, opts),
        None => save_as(frame_hwnd),
    }
}

/// Prompts for destination, encoding, line ending and BOM, then saves. Returns `true` on success.
pub fn save_as(frame_hwnd: HWND) -> bool {
    let Some(view_hwnd) = frame::view_of(frame_hwnd) else { return false };
    let Some((path, opts)) = view::save_target(view_hwnd) else { return false };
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
    save_interactive(frame_hwnd, view_hwnd, &choice.path, save_opts)
}

fn save_interactive(
    frame_hwnd: HWND,
    view_hwnd: HWND,
    path: &Path,
    mut options: SaveOptions,
) -> bool {
    let Some((table, _state_id)) = view::snapshot_for_save(view_hwnd) else { return false };
    let bad = DocumentState::unencodable_count(&table, options.encoding);
    if bad > 0 {
        let warn = unencodable_warning_message(options.encoding, bad);
        let msg = format!("{warn}\n変換できない文字を '?' に置き換えて保存しますか？");
        if !confirm_yes_no(frame_hwnd, &msg) {
            return false;
        }
        options.allow_lossy = true;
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
    let Some((table, state_id)) = view::snapshot_for_save(view_hwnd) else {
        return Err(std::io::Error::other("view unavailable").into());
    };
    save_file(&table, path, &options)?;
    let filename = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let detected_lang = DocumentState::detect_language(&table, filename, language_registry());
    view::mark_saved(
        view_hwnd,
        path.to_path_buf(),
        options.encoding,
        options.bom,
        options.line_ending,
        state_id,
        detected_lang,
    );
    Ok(())
}

// MARK: Revert, Duplicate, Reopen with Encoding, Reveal in Explorer

pub fn revert(frame_hwnd: HWND) {
    let Some(view_hwnd) = frame::view_of(frame_hwnd) else { return };
    let Some(path) = view::path_of(view_hwnd) else { return };
    let (name, dirty) = view::title_info(view_hwnd).unwrap_or_else(|| ("名称未設定".into(), false));
    if dirty {
        let msg = format!("「{name}」への変更を破棄して、最後に保存した状態に戻しますか？");
        if !confirm_yes_no(frame_hwnd, &msg) {
            return;
        }
    }
    start_async_load(frame_hwnd, path, None);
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
        let msg = format!(
            "{}\n保存されていない変更は失われます。",
            reopen_dirty_warning_message(encoding)
        );
        if !confirm_yes_no(frame_hwnd, &msg) {
            return;
        }
    }
    start_async_load(frame_hwnd, path, Some(encoding));
}

pub fn reveal_in_explorer(frame_hwnd: HWND) {
    let Some(view_hwnd) = frame::view_of(frame_hwnd) else { return };
    let Some(path) = view::path_of(view_hwnd) else { return };
    let clean = strip_verbatim_prefix(&path);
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
        open_path_in_app(frame_hwnd, p);
    }
}

// MARK: Unsaved changes confirmation

/// Confirms closing a window that may have unsaved changes.
/// Returns `true` if the window may be closed, `false` if closing was cancelled or saving failed.
pub fn confirm_close(frame_hwnd: HWND) -> bool {
    let Some(view_hwnd) = frame::view_of(frame_hwnd) else { return true };
    let Some((name, dirty)) = view::title_info(view_hwnd) else { return true };
    if !dirty {
        return true;
    }
    let text = wide(&format!("「{name}」への変更を保存しますか？"));
    let caption = wide("LightWrite");
    let res = unsafe {
        MessageBoxW(
            Some(frame_hwnd),
            PCWSTR(text.as_ptr()),
            PCWSTR(caption.as_ptr()),
            MB_YESNOCANCEL | MB_ICONWARNING,
        )
    };
    match res {
        IDYES => save(frame_hwnd),
        IDNO => true,
        _ => false,
    }
}

// MARK: Single-instance WM_COPYDATA forwarding

/// Checks if another LightWrite instance is running. If so, forwards `paths` via `WM_COPYDATA`
/// and returns `None` (caller should exit 0). Otherwise returns the held mutex handle.
pub fn acquire_single_instance_or_forward(paths: &[PathBuf]) -> Option<HANDLE> {
    if is_automated_run() {
        return Some(HANDLE::default());
    }
    unsafe {
        let Ok(mutex) = CreateMutexW(None, false, w!("Local\\LightWriteSingleInstanceMutex"))
        else {
            return Some(HANDLE::default());
        };
        if GetLastError() != ERROR_ALREADY_EXISTS {
            return Some(mutex);
        }
        // Another instance owns the mutex; locate its top-level frame window.
        let mut target = HWND::default();
        for _ in 0..10 {
            if let Ok(hwnd) = FindWindowW(w!("LightWriteFrame"), PCWSTR::null()) {
                if !hwnd.is_invalid() {
                    target = hwnd;
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        if target.is_invalid() {
            // Existing instance has no frame yet or exited; continue starting up.
            return Some(mutex);
        }

        let mut pid = 0u32;
        GetWindowThreadProcessId(target, Some(&mut pid));
        if pid != 0 {
            let _ = AllowSetForegroundWindow(pid);
        }

        let payload = encode_paths_payload(paths);
        let cds = COPYDATASTRUCT {
            dwData: COPYDATA_OPEN_FILES,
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
        if ok.0 != 0 && sent != 0 {
            let _ = CloseHandle(mutex);
            return None;
        }
        Some(mutex)
    }
}

fn encode_paths_payload(paths: &[PathBuf]) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, p) in paths.iter().enumerate() {
        let abs = std::path::absolute(p).unwrap_or_else(|_| p.clone());
        let s = strip_verbatim_prefix(&abs);
        if i > 0 {
            out.push(0);
        }
        out.extend_from_slice(s.as_bytes());
    }
    out
}

/// Handles `WM_COPYDATA` in `frame::wndproc`: copies paths out immediately and posts
/// `WM_APP_OPEN_PATHS` so the sender never blocks on file loading or dialogs.
pub fn receive_copydata(frame_hwnd: HWND, lparam: LPARAM) -> bool {
    let ptr = lparam.0 as *const COPYDATASTRUCT;
    if ptr.is_null() {
        return false;
    }
    let cds = unsafe { &*ptr };
    if cds.dwData != COPYDATA_OPEN_FILES {
        return false;
    }
    let paths: Vec<PathBuf> = if cds.cbData > 0 && !cds.lpData.is_null() {
        let bytes = unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) };
        bytes
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| PathBuf::from(String::from_utf8_lossy(s).into_owned()))
            .collect()
    } else {
        Vec::new()
    };
    QUEUED_OPEN_PATHS.with(|q| q.borrow_mut().extend(paths));
    unsafe {
        if IsIconic(frame_hwnd).as_bool() {
            let _ = ShowWindow(frame_hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(frame_hwnd);
        let _ = PostMessageW(Some(frame_hwnd), WM_APP_OPEN_PATHS, WPARAM(0), LPARAM(0));
    }
    true
}

pub fn process_queued_open_paths(frame_hwnd: HWND) {
    let paths = QUEUED_OPEN_PATHS.with(|q| std::mem::take(&mut *q.borrow_mut()));
    for p in paths {
        open_path_in_app(frame_hwnd, p);
    }
    unsafe {
        if IsIconic(frame_hwnd).as_bool() {
            let _ = ShowWindow(frame_hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(frame_hwnd);
    }
}

// MARK: Helpers

fn show_error(owner: HWND, message: &str) {
    let text = wide(message);
    let caption = wide("LightWrite");
    unsafe {
        MessageBoxW(Some(owner), PCWSTR(text.as_ptr()), PCWSTR(caption.as_ptr()), MB_OK | MB_ICONERROR);
    }
}

fn confirm_yes_no(owner: HWND, message: &str) -> bool {
    let text = wide(message);
    let caption = wide("LightWrite");
    unsafe {
        MessageBoxW(
            Some(owner),
            PCWSTR(text.as_ptr()),
            PCWSTR(caption.as_ptr()),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        ) == IDYES
    }
}

fn strip_verbatim_prefix(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s.into_owned()
    }
}
