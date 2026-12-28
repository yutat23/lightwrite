//! Bulk edits: one batch with an edit on every line (indenting or commenting out a whole file).
use lightwrite_core::{EditKind, PieceTable, Selection, TextEdit, TextModel};
use std::time::Instant;

fn main() {
    for lines in [10_000usize, 50_000, 200_000, 1_000_000] {
        let text = "2026-10-30 12:00:00 [1] lorem ipsum dolor\n".repeat(lines);
        let mut model = TextModel::new(PieceTable::from_string(&text));
        let edits: Vec<TextEdit> = (0..lines).map(|l| { let s = model.table().line_start(l); TextEdit::new(s..s, "\t") }).collect();
        let t = Instant::now();
        model.apply_with_selections(&edits, EditKind::Other, |_| vec![Selection::caret(0)]);
        let apply = t.elapsed();
        let pieces = model.table().piece_count();
        let t = Instant::now();
        let mut sum = 0;
        for i in 0..20_000 {
            sum += model.table().line_range((i * 7919) % lines).len();
        }
        let read = t.elapsed();
        let t = Instant::now();
        model.undo();
        println!("{lines:>8} edits: apply {:>9.1} ms, {pieces} pieces, 20k line reads {:>6.1} ms, undo {:>6.2} ms ({sum})", apply.as_secs_f64() * 1e3, read.as_secs_f64() * 1e3, t.elapsed().as_secs_f64() * 1e3);
        if apply.as_secs() > 8 { println!("(larger sizes skipped)"); break; }
    }
}
