//! Markdown integration checks and per-process preview measurements.
use super::*;

fn markdown_memory() -> f64 {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut info = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    unsafe {
        if GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut info as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
            info.cb,
        )
        .is_err()
        {
            return -1.0;
        }
    }
    info.PrivateUsage as f64 / 1_048_576.0
}

fn markdown_wait(ms: u64, done: impl Fn() -> bool) -> bool {
    let until = Instant::now() + Duration::from_millis(ms);
    loop {
        pump_messages_once();
        if done() {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn markdown_text(owner: HWND) -> String {
    let Some(h) = crate::markdown::reader(owner) else {
        return String::new();
    };
    let mut buf = vec![0; 150_000];
    let n = unsafe { GetWindowTextW(h, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n])
}

fn position(h: HWND, body: &str, word: &str) -> POINT {
    // Rich Edit indexes CRLF as one character.
    let body = body.replace("\r\n", "\n");
    let Some(start) = body.find(word) else {
        return POINT { x: -1, y: -1 };
    };
    let offset = body[..start].encode_utf16().count();
    let mut pt = POINT::default();
    unsafe {
        SendMessageW(
            h,
            WM_USER + 38,
            Some(WPARAM(&mut pt as *mut _ as usize)),
            Some(LPARAM(offset as isize)),
        );
    }
    pt
}

pub(super) fn run(owner: HWND, editor: HWND, c: &mut Checks) {
    use crate::markdown as md;
    use Command::*;
    let cmd = |command| frame_command(owner, command);
    log(&format!("md startup {:.2} MiB", markdown_memory()));
    c.check("ordinary text has no Markdown controls", md::mode(owner).is_none());
    view::with_view(editor, |v| v.set_language(Some("Markdown".into())));
    c.check(
        "edit only",
        md::mode(owner) == Some(MdEdit) && md::reader(owner).is_none(),
    );
    if let Some(file) = std::env::var_os("LIGHTWRITE_MD_BENCH") {
        let Ok(sample) = fs::read_to_string(&file) else {
            c.check("read Markdown input", false);
            return;
        };
        view::with_view(editor, |v| {
            set_text(v, &sample);
            v.path = Some(file.into());
            v.set_caret(0, false);
        });
        let _ = markdown_wait(300, || false);
        log(&format!("md edit {} bytes {:.2} MiB", sample.len(), markdown_memory()));
        for i in 1..=5 {
            let start = Instant::now();
            cmd(MdSplit);
            if sample.len() > lightwrite_core::markdown::AUTO_LIMIT {
                cmd(MdRefresh);
            }
            let ready = markdown_wait(15000, || md::ready(owner));
            c.check("open Markdown", ready);
            if !ready {
                return;
            }
            if let Some(h) = md::reader(owner) {
                unsafe {
                    let _ = UpdateWindow(h);
                }
                if let Ok(n) = std::env::var("LIGHTWRITE_EXPECT_IMAGES") {
                    let count = n.parse::<usize>().unwrap();
                    c.eq("loaded images", md::image_count(owner), count);
                    // Each inserted image must occupy one U+FFFC slot in the native text.
                    use windows::Win32::UI::Controls::RichEdit::{EM_GETTEXTEX, GETTEXTEX, GT_RAWTEXT};
                    let mut raw = vec![0u16; 150_000];
                    let request = GETTEXTEX {
                        cb: (raw.len() * 2) as u32,
                        flags: GT_RAWTEXT,
                        codepage: 1200,
                        ..Default::default()
                    };
                    unsafe {
                        SendMessageW(
                            h,
                            EM_GETTEXTEX,
                            Some(WPARAM((&request as *const _) as usize)),
                            Some(LPARAM(raw.as_mut_ptr() as isize)),
                        );
                        c.eq("embedded images", raw.iter().filter(|&&u| u == 0xfffc).count(), count);
                        c.check(
                            "preview stays read-only",
                            GetWindowLongW(h, GWL_STYLE) & ES_READONLY != 0,
                        );
                    }
                    let body = String::from_utf16_lossy(&raw[..raw.iter().position(|&c| c == 0).unwrap_or(raw.len())]);
                    let point = position(h, &body, "画像の後の本文");
                    log(&format!(
                        "images {} first text after image y={}",
                        md::image_count(owner),
                        point.y
                    ));
                    c.check("image occupies display space", point.y > 100);
                    c.check("external image waits for click", body.contains("画像を読み込む"));
                    c.check("missing image fallback", body.contains("見つからない画像"));
                    if i == 1 {
                        let hit = md::check_find(owner, "画像の後の本文");
                        // GetWindowText may omit embedded objects. Inspect Rich Edit's actual selection.
                        let mut selected = vec![0u16; 150_000];
                        let n = unsafe {
                            SendMessageW(
                                h,
                                windows::Win32::UI::Controls::RichEdit::EM_GETSELTEXT,
                                None,
                                Some(LPARAM(selected.as_mut_ptr() as isize)),
                            )
                            .0 as usize
                        };
                        let found = String::from_utf16_lossy(&selected[..n]);
                        log(&format!("image search {hit:?} selected {found:?}"));
                        c.check("match after image", found == "画像の後の本文");
                    }
                }
            }
            log(&format!(
                "md open {i} {:.2} ms {:.2} MiB",
                start.elapsed().as_secs_f64() * 1000.,
                markdown_memory()
            ));
            let label = format!("改訂{i}");
            let start = Instant::now();
            view::with_view(editor, |v| {
                v.set_selections(vec![Selection::caret(2)]);
                v.type_text(&label);
            });
            unsafe {
                let _ = UpdateWindow(editor);
            }
            let input = start.elapsed().as_secs_f64() * 1000.;
            if sample.len() > lightwrite_core::markdown::AUTO_LIMIT {
                cmd(MdRefresh);
            }
            let ready = markdown_wait(15000, || md::ready(owner));
            if let Some(h) = md::reader(owner) {
                unsafe {
                    let _ = UpdateWindow(h);
                }
            }
            let total = start.elapsed().as_secs_f64() * 1000.;
            c.check("render latest", ready && markdown_text(owner).contains(&label));
            log(&format!(
                "md input {i} {input:.2} ms {total:.2} ms {:.2} MiB",
                markdown_memory()
            ));
            cmd(MdEdit);
            let _ = markdown_wait(500, || false);
            log(&format!("md closed {i} {:.2} MiB", markdown_memory()));
            c.check("release controls", md::reader(owner).is_none() && !md::ready(owner));
            c.eq("release image cache", md::image_count(owner), 0);
        }
        return;
    }
    if std::env::var_os("LIGHTWRITE_MD_DARK").is_some() {
        settings::update(|s| s.appearance = lightwrite_editor::settings::AppearanceMode::Dark);
    }
    view::with_view(editor, |v| {
        set_text(v, "- [x] 完了");
        v.newline();
        c.eq("continue task", text(v), "- [x] 完了\n- [ ] ".into());
        v.newline();
        c.eq("empty task exits", text(v), "- [x] 完了\n".into());
        v.composition(None, CompUpdate::Text(units("日本"), vec![ATTR_INPUT as u8; 2], 2));
        c.check("composing blocks formatting", v.markdown_edit("bold").is_err());
        v.set_comp(None);
    });
    let sample = "# LightWrite の使い方\n\n日本語の文章と **太字**、~~取り消し線~~、`inline code` を表示します。\n\n## 作業リスト\n\n- [x] 原稿を書く\n- [ ] [リンク](https://example.org) を確認する\n- 分割で仕上がりを確認する\n\n| 項目 | 内容 | 状態 |\n| --- | --- | --- |\n| 文字 | 日本語 🦉 | 完了 |\n| 保存 | UTF-8 | 確認中 |\n\n> 原文の文字コードと改行を保持します。\n\n```rust\nfn main() { println!(\"LightWrite\"); }\n```";
    view::with_view(editor, |v| {
        set_text(v, sample);
        v.set_selections(vec![Selection::new(2, 12)]);
    });
    cmd(MdBold);
    view::with_view(editor, |v| c.check("bold", text(v).starts_with("# **LightWrite**")));
    cmd(Undo);
    view::with_view(editor, |v| {
        c.eq("one undo", text(v), sample.into());
        v.set_caret(0, false);
    });
    let state = view::with_view(editor, |v| v.model.state_id());
    cmd(Split);
    cmd(MdSplit);
    c.check("initial render", markdown_wait(8000, || md::ready(owner)));
    let Some(reader) = md::reader(owner) else {
        c.check("reader", false);
        return;
    };
    let body = markdown_text(owner);
    log(&format!("md rendered {body:?}"));
    c.check(
        "render Rich Edit",
        body.contains("☑ 原稿を書く") && body.contains("太字") && !body.contains("**") && body.contains("println!"),
    );
    c.check(
        "native read only",
        unsafe { GetWindowLongW(reader, GWL_STYLE) } & ES_READONLY != 0,
    );
    let starts = ["状態", "完了", "確認中"].map(|s| position(reader, &body, s).x);
    log(&format!("md column positions {starts:?}"));
    c.check(
        "aligned table after emoji",
        starts[0] > 0 && starts[0] == starts[1] && starts[1] == starts[2],
    );
    if let Ok(ms) = std::env::var("LIGHTWRITE_MD_HOLD") {
        let _ = markdown_wait(ms.parse::<u64>().unwrap_or(0).min(30000), || false);
    }
    cmd(MdPreview);
    c.check("hide source", unsafe { !IsWindowVisible(editor).as_bool() });
    cmd(FontBigger);
    c.check("independent zoom", md::metrics(owner).is_some_and(|m| m.2 == 110));
    cmd(FontReset);
    let hit = md::check_find(owner, "リンク");
    c.check("preview search", hit.is_some_and(|(a, b)| b - a == 3));
    let mut selected = vec![0u16; body.encode_utf16().count() + 2];
    let n = unsafe {
        SendMessageW(
            reader,
            windows::Win32::UI::Controls::RichEdit::EM_GETSELTEXT,
            None,
            Some(LPARAM(selected.as_mut_ptr() as isize)),
        )
        .0 as usize
    };
    c.check(
        "selection ready for plain-text copy",
        n == 3 && String::from_utf16_lossy(&selected[..n]) == "リンク",
    );
    cmd(MdSource);
    c.check("jump mode", md::mode(owner) == Some(MdSplit));
    c.eq(
        "jump to source",
        view::with_view(editor, |v| v.head()),
        sample.find("- [ ]"),
    );
    c.eq(
        "source unchanged",
        view::with_view(editor, |v| v.model.state_id()),
        state,
    );
    cmd(MdFollow);
    c.check("stop following", md::metrics(owner).is_some_and(|m| !m.3));
    cmd(MdEdit);
    c.check(
        "restore reference",
        frame::reference_of(owner).is_some_and(|other| unsafe { IsWindowVisible(other).as_bool() }),
    );
    cmd(Split);
    cmd(MdSplit);
    view::with_view(editor, |v| v.set_caret(v.model.table().len(), false));
    for s in ["\n\n未", "保", "存", "の変更"] {
        view::with_view(editor, |v| v.type_text(s));
    }
    c.check(
        "coalesced updates",
        markdown_wait(8000, || md::ready(owner)) && markdown_text(owner).contains("未保存の変更"),
    );
    view::with_view(editor, |v| v.extra.read_only = true);
    let id = view::with_view(editor, |v| v.model.state_id());
    cmd(MdBold);
    c.eq("read-only guard", view::with_view(editor, |v| v.model.state_id()), id);
    view::with_view(editor, |v| {
        v.extra.read_only = false;
        let sample = format!(
            "|a|b|\n|---|---|\n|項目{}|右端|\n\n本文{}末尾",
            "12345".repeat(28),
            "あいうえお".repeat(24)
        );
        set_text(v, &sample);
        v.set_caret(0, false);
    });
    cmd(MdRefresh);
    if markdown_wait(8000, || md::ready(owner)) {
        let h = md::reader(owner).unwrap();
        let body = markdown_text(owner);
        let mut info = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_ALL,
            ..Default::default()
        };
        unsafe {
            let _ = GetScrollInfo(h, SB_HORZ, &mut info);
        }
        let row = position(h, &body, "項目");
        let last = position(h, &body, "右端");
        let body_start = position(h, &body, "本文");
        let end = position(h, &body, "末尾");
        log(&format!(
            "md wide {}..{} / {} row {row:?} .. {last:?} body {body_start:?} .. {end:?}",
            info.nMin, info.nMax, info.nPage
        ));
        c.check("wide table scrolls", info.nMax > info.nPage as i32 && row.y == last.y);
        c.check("body stays wrapped", end.y > body_start.y);
    } else {
        c.check("wide table preview", false);
    }
    view::with_view(editor, |v| {
        set_text(v, &"## 項目\n\nあいうえお\n\n".repeat(39_000));
        v.set_caret(0, false);
    });
    markdown_wait(260, || false);
    c.check(
        "manual update",
        !md::ready(owner) && markdown_text(owner).contains("右端"),
    );
    cmd(MdRefresh);
    c.check(
        "large doc pages",
        markdown_wait(15000, || md::ready(owner)) && md::metrics(owner).is_some_and(|m| m.1 > 1),
    );
    cmd(MdNext);
    c.check("next page", md::metrics(owner).is_some_and(|m| m.0 == 1));
    cmd(MdPrior);
    cmd(MdRefresh);
    cmd(MdEdit);
    c.check("cancel on close", md::reader(owner).is_none());
    view::with_view(editor, |v| {
        set_text(v, &format!("{}\n", "x".repeat(1023)).repeat(8193));
        v.set_caret(0, false);
    });
    cmd(MdPreview);
    c.check(
        "reject oversized",
        md::mode(owner) == Some(MdEdit) && md::reader(owner).is_none(),
    );
    view::with_view(editor, |v| v.set_language(None));
    c.check("teardown", md::mode(owner).is_none());
    file_checks(owner, editor, c);
}

fn file_checks(owner: HWND, editor: HWND, c: &mut Checks) {
    use crate::markdown as md;
    let file = std::env::temp_dir().join(format!("lightwrite-md-{}.md", std::process::id()));
    let bytes = "\u{feff}# 同名\r\n\r\n前半\r\n\r\n# 同名\r\n\r\n後半 🦉\r\n".as_bytes();
    if fs::write(&file, bytes).is_err() {
        c.check("write Markdown fixture", false);
        return;
    }
    let previous = settings::current().markdown_open_in_preview;
    settings::update(|s| s.markdown_open_in_preview = true);
    let opened = file::load_view_sync(editor, &file, None).is_ok();
    c.check(
        "open Markdown in preview",
        opened && md::mode(owner) == Some(Command::MdPreview) && markdown_wait(5000, || md::ready(owner)),
    );
    frame_command(owner, Command::MdSplit);
    frame_command(owner, Command::MdEdit);
    c.check(
        "preserve BOM, CRLF, dirty state and bytes",
        fs::read(&file).is_ok_and(|s| s == bytes)
            && view::with_view(editor, |v| {
                !v.is_dirty() && v.doc.has_bom && v.doc.line_ending == LineEnding::Crlf
            }) == Some(true),
    );
    frame_command(owner, Command::MdPreview);
    let _ = markdown_wait(5000, || md::ready(owner));
    c.check(
        "external reload updates preview",
        fs::write(&file, "## 再読み込み後の本文\n").is_ok()
            && file::revert_view_sync(editor).is_ok()
            && markdown_wait(5000, || md::ready(owner))
            && markdown_text(owner).contains("再読み込み後")
            && !view::is_dirty(editor),
    );
    settings::update(|s| s.markdown_open_in_preview = previous);
    let _ = fs::remove_file(&file);
}
