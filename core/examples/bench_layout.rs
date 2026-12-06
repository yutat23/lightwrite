//! Benchmark binary for Stage 2e:
//! - 1 MiB single-line `LineLayout` (ASCII and mixed Japanese/UTF-8, unwrapped and wrapped)
//! - `CellWidthTable::collect_missing` and checkpoint-accelerated `CellWalker` lookups
//! - 10,000,000-line `RowIndex` construction, updates, and lookup latency.

use std::hint::black_box;
use std::time::Instant;

use lightwrite_core::{
    CellWalker, CellWidthTable, LayoutParams, LineLayout, RowIndex, TextChange, CELLS_PER_HALF,
};

const ONE_MIB: usize = 1024 * 1024;
const TEN_MILLION_LINES: usize = 10_000_000;
const LINE_ITERS: usize = 20;
const LOOKUP_COUNT: usize = 100_000;

struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

fn make_ascii_line(target_bytes: usize) -> Vec<u8> {
    let chunk = b"The quick brown fox jumps over the lazy dog 0123456789 ";
    let mut out = Vec::with_capacity(target_bytes + chunk.len());
    while out.len() < target_bytes {
        out.extend_from_slice(chunk);
    }
    out.truncate(target_bytes);
    out
}

fn make_mixed_line(target_bytes: usize) -> Vec<u8> {
    let chunk = "日本語テキストの折り返しテスト、hello world\t12345。😀👨‍👩‍👧 ".as_bytes();
    let mut out = Vec::with_capacity(target_bytes + chunk.len());
    while out.len() < target_bytes {
        out.extend_from_slice(chunk);
    }
    // Trim cleanly on a UTF-8 scalar boundary.
    let mut end = target_bytes.min(out.len());
    while end > 0 && out[end - 1] & 0xC0 == 0x80 {
        end -= 1;
    }
    if end > 0 && out[end - 1] >= 0xC0 {
        end -= 1;
    }
    out.truncate(end);
    out
}

fn main() {
    let widths = CellWidthTable::new(true);
    let params_nowrap = LayoutParams::new(4, None, CELLS_PER_HALF);
    let params_wrap = LayoutParams::new(4, Some(80 * CELLS_PER_HALF), CELLS_PER_HALF);

    let ascii_1m = make_ascii_line(ONE_MIB);
    let mixed_1m = make_mixed_line(ONE_MIB);

    println!("=== 1 MiB single-line LineLayout ({LINE_ITERS} iters each) ===");

    // 1. ASCII 1 MiB, no wrap
    let t0 = Instant::now();
    let mut last_cells = 0usize;
    for _ in 0..LINE_ITERS {
        let l = LineLayout::new(black_box(&ascii_1m), params_nowrap, |v| widths.cells(v));
        last_cells = black_box(l.total_cells());
    }
    let dt = t0.elapsed();
    println!(
        "ASCII 1 MiB (no wrap):   avg {:.3} ms ({:.1} MiB/s, cells={last_cells})",
        dt.as_secs_f64() * 1e3 / LINE_ITERS as f64,
        (ONE_MIB as f64 * LINE_ITERS as f64) / (1024.0 * 1024.0) / dt.as_secs_f64()
    );

    // 2. ASCII 1 MiB, wrap 80 cols
    let t0 = Instant::now();
    let mut last_rows = 0usize;
    for _ in 0..LINE_ITERS {
        let l = LineLayout::new(black_box(&ascii_1m), params_wrap, |v| widths.cells(v));
        last_rows = black_box(l.row_count());
    }
    let dt = t0.elapsed();
    println!(
        "ASCII 1 MiB (wrap 80):   avg {:.3} ms ({:.1} MiB/s, rows={last_rows})",
        dt.as_secs_f64() * 1e3 / LINE_ITERS as f64,
        (ONE_MIB as f64 * LINE_ITERS as f64) / (1024.0 * 1024.0) / dt.as_secs_f64()
    );

    // 3. Mixed UTF-8/JP 1 MiB, no wrap
    let t0 = Instant::now();
    for _ in 0..LINE_ITERS {
        let l = LineLayout::new(black_box(&mixed_1m), params_nowrap, |v| widths.cells(v));
        last_cells = black_box(l.total_cells());
    }
    let dt = t0.elapsed();
    println!(
        "Mixed 1 MiB (no wrap):   avg {:.3} ms ({:.1} MiB/s, cells={last_cells})",
        dt.as_secs_f64() * 1e3 / LINE_ITERS as f64,
        (mixed_1m.len() as f64 * LINE_ITERS as f64) / (1024.0 * 1024.0) / dt.as_secs_f64()
    );

    // 4. Mixed UTF-8/JP 1 MiB, wrap 80 cols
    let t0 = Instant::now();
    let mut mixed_layout = LineLayout::new(&mixed_1m, params_wrap, |v| widths.cells(v));
    for _ in 0..LINE_ITERS {
        mixed_layout = LineLayout::new(black_box(&mixed_1m), params_wrap, |v| widths.cells(v));
        last_rows = black_box(mixed_layout.row_count());
    }
    let dt = t0.elapsed();
    println!(
        "Mixed 1 MiB (wrap 80):   avg {:.3} ms ({:.1} MiB/s, rows={last_rows})",
        dt.as_secs_f64() * 1e3 / LINE_ITERS as f64,
        (mixed_1m.len() as f64 * LINE_ITERS as f64) / (1024.0 * 1024.0) / dt.as_secs_f64()
    );

    // 5. CellWidthTable::collect_missing on warm 1 MiB mixed line
    let mut missing = Vec::new();
    let t0 = Instant::now();
    for _ in 0..LINE_ITERS {
        missing.clear();
        widths.collect_missing(black_box(&mixed_1m), &mut missing);
        black_box(missing.len());
    }
    let dt = t0.elapsed();
    println!(
        "collect_missing 1 MiB:   avg {:.3} ms (missing={})",
        dt.as_secs_f64() * 1e3 / LINE_ITERS as f64,
        missing.len()
    );

    // 6. Random byte<->cell lookups on 1 MiB line using checkpoints
    let walker = CellWalker::with_params(&mixed_1m, params_wrap, |v| widths.cells(v));
    let mut rng = SplitMix64::new(0x1111_2222);
    let mut acc = 0usize;
    let t0 = Instant::now();
    for _ in 0..LOOKUP_COUNT {
        let mut b = (rng.next() as usize) % mixed_1m.len();
        while b < mixed_1m.len() && mixed_1m[b] & 0xC0 == 0x80 {
            b += 1;
        }
        let c = walker.cell_at_byte(b, mixed_layout.mark_before_byte(b));
        let back = walker.byte_nearest_cell(
            c as f64 + 0.1,
            mixed_layout.mark_before_cell(c),
            mixed_1m.len(),
        );
        acc = acc.wrapping_add(back);
    }
    let dt = t0.elapsed();
    black_box(acc);
    println!(
        "1 MiB byte<->cell ({LOOKUP_COUNT}x): total {:.3} ms, avg {:.3} us",
        dt.as_secs_f64() * 1e3,
        dt.as_secs_f64() * 1e6 / LOOKUP_COUNT as f64
    );

    println!();
    println!("=== 10,000,000-line RowIndex ===");

    // 1. Initialization
    let t0 = Instant::now();
    let mut row_index = RowIndex::new(TEN_MILLION_LINES);
    let init_dt = t0.elapsed();
    black_box(row_index.total_rows());
    println!(
        "RowIndex::new(10M):      {:.3} ms (total_rows={})",
        init_dt.as_secs_f64() * 1e3,
        row_index.total_rows()
    );

    // 2. Populating 100,000 wrapped lines (1% of 10M lines wrap to 2..=5 rows)
    let wrap_updates = 100_000usize;
    let t0 = Instant::now();
    for i in 0..wrap_updates {
        let line = i * (TEN_MILLION_LINES / wrap_updates);
        let rows = 2 + (i % 4);
        row_index.set_row_count(line, rows);
    }
    let update_dt = t0.elapsed();
    println!(
        "{wrap_updates}x set_row_count:     total {:.3} ms, avg {:.3} us (total_rows={})",
        update_dt.as_secs_f64() * 1e3,
        update_dt.as_secs_f64() * 1e6 / wrap_updates as f64,
        row_index.total_rows()
    );

    // 3. Random first_row lookups
    let mut rng = SplitMix64::new(0xAAAA_BBBB);
    let mut sum = 0usize;
    let t0 = Instant::now();
    for _ in 0..LOOKUP_COUNT {
        let line = (rng.next() as usize) % TEN_MILLION_LINES;
        sum = sum.wrapping_add(row_index.first_row(line));
    }
    let first_dt = t0.elapsed();
    black_box(sum);
    println!(
        "first_row ({LOOKUP_COUNT}x):      total {:.3} ms, avg {:.3} ns",
        first_dt.as_secs_f64() * 1e3,
        first_dt.as_secs_f64() * 1e9 / LOOKUP_COUNT as f64
    );

    // 4. Random position_of_row lookups (Fenwick binary lifting)
    let total_rows = row_index.total_rows();
    let mut rng = SplitMix64::new(0xCCCC_DDDD);
    let mut sum_pos = 0usize;
    let t0 = Instant::now();
    for _ in 0..LOOKUP_COUNT {
        let r = (rng.next() as usize) % total_rows;
        let p = row_index.position_of_row(r);
        sum_pos = sum_pos.wrapping_add(p.line ^ p.sub);
    }
    let pos_dt = t0.elapsed();
    black_box(sum_pos);
    println!(
        "position_of_row ({LOOKUP_COUNT}x): total {:.3} ms, avg {:.3} ns",
        pos_dt.as_secs_f64() * 1e3,
        pos_dt.as_secs_f64() * 1e9 / LOOKUP_COUNT as f64
    );

    // 5. Newline insert & delete on 10M lines with wrapped lines present (triggers O(N) Fenwick rebuild).
    let edit_iters = 5usize;
    let sites = [
        ("start (line 0)", 0usize),
        ("middle (line 5M)", TEN_MILLION_LINES / 2),
        ("end (line 10M-2)", TEN_MILLION_LINES - 2),
    ];
    for (label, line) in sites {
        let mut insert_ns = 0u128;
        let mut delete_ns = 0u128;
        for _ in 0..edit_iters {
            let n = row_index.line_count();
            let ins_change = TextChange {
                first_line: line,
                old_last_line: line,
                new_last_line: line + 1,
            };
            let t_ins = Instant::now();
            row_index.apply_change_with_counts(ins_change, n + 1, Some(&[1, 2]));
            insert_ns += t_ins.elapsed().as_nanos();
            black_box(row_index.total_rows());

            let del_change = TextChange {
                first_line: line,
                old_last_line: line + 1,
                new_last_line: line,
            };
            let t_del = Instant::now();
            row_index.apply_change_with_counts(del_change, n, Some(&[2]));
            delete_ns += t_del.elapsed().as_nanos();
            black_box(row_index.total_rows());
        }
        println!(
            "newline insert @ {label:<16} ({edit_iters}x): avg {:.3} ms",
            insert_ns as f64 / 1e6 / edit_iters as f64
        );
        println!(
            "newline delete @ {label:<16} ({edit_iters}x): avg {:.3} ms",
            delete_ns as f64 / 1e6 / edit_iters as f64
        );
    }
}
