//! Optional checks run off the editor thread. An approved update waits for a normal exit.
use crate::{dialog, settings, util::wide};
use lightwrite_core::update::{Prepared, Update};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONINFORMATION, MB_OK};

static BUSY: AtomicBool = AtomicBool::new(false);
static PENDING: Mutex<Option<Prepared>> = Mutex::new(None);

pub fn enabled() -> bool {
    settings::app_data_dir().is_some_and(|p| p.join("check-updates").is_file())
}

pub fn toggle() {
    let Some(dir) = settings::app_data_dir() else { return };
    let path = dir.join("check-updates");
    let r = if enabled() {
        std::fs::remove_file(path)
    } else {
        std::fs::create_dir_all(dir).and_then(|_| std::fs::write(path, []))
    };
    if let Err(e) = r {
        dialog::error(HWND::default(), "自動確認の設定を保存できません。", &e.to_string());
    }
}

pub fn start() {
    if enabled() && std::env::var_os("LIGHTWRITE_SELFTEST").is_none() {
        run(false);
    }
}
pub fn check(_owner: HWND) {
    run(true);
}

fn info(s: &str) {
    unsafe {
        let _ = MessageBoxW(
            None,
            PCWSTR(wide(s).as_ptr()),
            PCWSTR(wide("LightWrite").as_ptr()),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}

fn run(manual: bool) {
    if PENDING.lock().unwrap().is_some() {
        if manual {
            info("更新を準備しました。終了時に反映します。");
        }
        return;
    }
    if BUSY.swap(true, Ordering::AcqRel) {
        if manual {
            info("更新の確認またはダウンロード中です。");
        }
        return;
    }
    std::thread::spawn(move || {
        let owner = HWND::default();
        match Update::check() {
            Err(e) if manual => dialog::error(owner, "アップデートを確認できません。", &e),
            Ok(None) if manual => info(concat!("LightWrite ", env!("CARGO_PKG_VERSION"), " は最新です。")),
            Ok(Some(u)) => {
                if dialog::confirm(
                    owner,
                    &format!("LightWrite {} に更新しますか？", u.version()),
                    "GitHub Releases からダウンロードし、通常終了時に入れ替えます。",
                    "ダウンロードして更新(&U)",
                ) {
                    match u.prepare() {
                        Ok(p) => {
                            *PENDING.lock().unwrap() = Some(p);
                            info("更新を準備しました。次の起動から新しいバージョンになります。");
                        }
                        Err(e) => dialog::error(owner, "更新を準備できません。", &e),
                    }
                }
            }
            _ => {}
        }
        BUSY.store(false, Ordering::Release);
    });
}

pub fn finish() {
    if let Some(p) = PENDING.lock().unwrap().take() {
        if let Err(e) = p.install() {
            dialog::error(HWND::default(), "更新を適用できません。", &e.to_string());
        }
    }
}
