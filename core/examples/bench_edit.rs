//! Benchmark binary for Stage 2b: loads a file, measures 1,000 single-char insertions
//! at the middle, undo, and `TextSnapshot` creation (both zero-copy and edited).

use std::env;
use std::hint::black_box;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use lightwrite_core::{
    load_file, EditKind, PieceTable, Selection, TextEdit, TextModel, TextSnapshot,
};

const INSERT_COUNT: usize = 1_000;

#[cfg(target_os = "macos")]
fn peak_memory_bytes() -> Option<u64> {
    // SAFETY: `rusage` is a plain C struct safe to zero-initialize; `getrusage` writes into it.
    unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        if libc::getrusage(libc::RUSAGE_SELF, &mut usage) == 0 {
            Some(usage.ru_maxrss as u64)
        } else {
            None
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn peak_memory_bytes() -> Option<u64> {
    // SAFETY: `rusage` is a plain C struct safe to zero-initialize; `getrusage` writes into it.
    unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        if libc::getrusage(libc::RUSAGE_SELF, &mut usage) == 0 {
            Some((usage.ru_maxrss as u64) * 1024)
        } else {
            None
        }
    }
}

#[cfg(windows)]
fn peak_memory_bytes() -> Option<u64> {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    // SAFETY: `PROCESS_MEMORY_COUNTERS` is a plain C struct with `cb` initialized to its exact size.
    unsafe {
        let mut pmc: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        if GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb) != 0 {
            Some(pmc.PeakWorkingSetSize as u64)
        } else {
            None
        }
    }
}

#[cfg(not(any(unix, windows)))]
fn peak_memory_bytes() -> Option<u64> {
    None
}

fn format_mib(bytes: u64) -> String {
    format!("{:.2} MiB ({bytes} B)", bytes as f64 / (1024.0 * 1024.0))
}

fn main() -> ExitCode {
    let Some(arg) = env::args_os().nth(1) else {
        eprintln!("Usage: bench_edit <file>");
        return ExitCode::FAILURE;
    };
    let path = PathBuf::from(arg);

    let t_load = Instant::now();
    let loaded = match load_file(&path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("failed to load {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
    };
    let load_elapsed = t_load.elapsed();

    let table = PieceTable::from_buffer(Arc::new(loaded.buffer));
    let mut model = TextModel::new(table);

    let orig_len = model.table().len();
    let orig_lines = model.table().line_count();
    let mut mid = orig_len / 2;
    while mid < orig_len && model.table().byte_at(mid) & 0xC0 == 0x80 {
        mid += 1;
    }

    // 1. Zero-copy TextSnapshot on unedited single-piece document.
    let t_snap_unedited = Instant::now();
    let snap_unedited = TextSnapshot::new(model.table()).expect("snapshot");
    let snap_unedited_elapsed = t_snap_unedited.elapsed();
    black_box(snap_unedited.len());
    drop(snap_unedited);

    // 2. 1,000 single-character typing inserts at the middle (coalesced, tail-piece extension).
    model.set_selections(vec![Selection::caret(mid)]);
    let t_typing = Instant::now();
    for i in 0..INSERT_COUNT {
        let pos = mid + i;
        let res = model.apply(&[TextEdit::new(pos..pos, "a")], EditKind::Typing);
        black_box(res.change);
    }
    let typing_elapsed = t_typing.elapsed();
    let edited_pieces = model.table().piece_count();

    // 3. TextSnapshot on the edited (multi-piece) document.
    let t_snap_edited = Instant::now();
    let snap_edited = TextSnapshot::new(model.table()).expect("snapshot");
    let snap_edited_elapsed = t_snap_edited.elapsed();
    let check_byte = snap_edited.bytes(mid..(mid + 1))[0];
    black_box(check_byte);
    drop(snap_edited);

    // 4. Undo of the coalesced typing step.
    let t_undo_coalesced = Instant::now();
    let undo_change = model.undo();
    let undo_coalesced_elapsed = t_undo_coalesced.elapsed();
    black_box(undo_change);
    assert_eq!(model.table().len(), orig_len);

    // 5. 1,000 separate (non-coalesced) single-character inserts at the middle + 1,000 undos.
    model.set_selections(vec![Selection::caret(mid)]);
    let t_sep_insert = Instant::now();
    for i in 0..INSERT_COUNT {
        let pos = mid + i;
        let res = model.apply(&[TextEdit::new(pos..pos, "b")], EditKind::Other);
        black_box(res.change);
    }
    let sep_insert_elapsed = t_sep_insert.elapsed();

    let t_sep_undo = Instant::now();
    for _ in 0..INSERT_COUNT {
        let ch = model.undo();
        black_box(ch);
    }
    let sep_undo_elapsed = t_sep_undo.elapsed();
    assert_eq!(model.table().len(), orig_len);
    assert!(!model.can_undo());

    let peak_mem = peak_memory_bytes();

    println!("file: {}", path.display());
    println!("size: {orig_len} bytes, lines: {orig_lines}, mid offset: {mid}");
    println!(
        "load + index: {:.3} ms ({:.3} s)",
        load_elapsed.as_secs_f64() * 1e3,
        load_elapsed.as_secs_f64()
    );
    println!(
        "snapshot (unedited, zero-copy): {:.3} us",
        snap_unedited_elapsed.as_secs_f64() * 1e6
    );
    println!(
        "{INSERT_COUNT}x typing insert at mid: total {:.3} ms, avg {:.3} us (pieces={edited_pieces})",
        typing_elapsed.as_secs_f64() * 1e3,
        typing_elapsed.as_secs_f64() * 1e6 / INSERT_COUNT as f64
    );
    println!(
        "snapshot (edited, materialized): {:.3} ms ({:.3} s)",
        snap_edited_elapsed.as_secs_f64() * 1e3,
        snap_edited_elapsed.as_secs_f64()
    );
    println!(
        "undo (coalesced typing): {:.3} us",
        undo_coalesced_elapsed.as_secs_f64() * 1e6
    );
    println!(
        "{INSERT_COUNT}x separate inserts at mid: total {:.3} ms, avg {:.3} us",
        sep_insert_elapsed.as_secs_f64() * 1e3,
        sep_insert_elapsed.as_secs_f64() * 1e6 / INSERT_COUNT as f64
    );
    println!(
        "{INSERT_COUNT}x undo: total {:.3} ms, avg {:.3} us",
        sep_undo_elapsed.as_secs_f64() * 1e3,
        sep_undo_elapsed.as_secs_f64() * 1e6 / INSERT_COUNT as f64
    );
    if let Some(bytes) = peak_mem {
        println!("peak memory: {}", format_mib(bytes));
    }

    ExitCode::SUCCESS
}
