//! OS-independent text transformations matching macOS Foundation behavior used by the Mac app:
//! case conversion (`uppercase`, `lowercase`, `capitalize`), fullwidth ↔ halfwidth conversion
//! (ICU `Fullwidth-Halfwidth` / `Halfwidth-Fullwidth`), natural string comparison
//! (`localizedStandardCompare`), and trailing-whitespace trimming.

use std::cmp::Ordering;

use lightwrite_core::unicode_tables;

/// Converts `s` to uppercase (Unicode standard, matching Swift `String.uppercased()`).
pub fn to_uppercase(s: &str) -> String {
    s.to_uppercase()
}

/// Converts `s` to lowercase (Unicode standard, matching Swift `String.lowercased()`).
pub fn to_lowercase(s: &str) -> String {
    s.to_lowercase()
}

/// Capitalizes each word in `s`, matching macOS Foundation `String.capitalized`:
///
/// - A word starts at a cased letter that does not continue an active cased-letter run.
/// - Non-cased characters (digits, `_`, `-`, `.`, spaces, CJK ideographs, symbols) end a word.
/// - Combining marks (`Mn`/`Me`) and apostrophes (`'` U+0027, `’` U+2019) preserve whether we are
///   currently inside a word (so `"don't"` → `"Don't"`, `"'hello'"` → `"'Hello'"`, `"123's"` → `"123'S"`).
/// - The first letter of a word is titlecased (`ß` → `Ss`, `ﬁ` → `Fi`, `ǆ` → `ǅ`); subsequent
///   letters in the word are lowercased.
pub fn capitalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_word = false;

    for c in s.chars() {
        if unicode_tables::is_mn_or_me(c as u32) || c == '\'' || c == '\u{2019}' {
            out.push(c);
            continue;
        }
        if is_cased(c) {
            if !in_word {
                push_titlecase(&mut out, c);
                in_word = true;
            } else {
                for lc in c.to_lowercase() {
                    out.push(lc);
                }
            }
        } else {
            out.push(c);
            in_word = false;
        }
    }
    out
}

#[inline]
fn is_cased(c: char) -> bool {
    c.is_lowercase() || c.is_uppercase() || c.to_lowercase().ne(c.to_uppercase())
}

fn push_titlecase(out: &mut String, c: char) {
    match c {
        'Ǆ' | 'ǅ' | 'ǆ' => out.push('ǅ'),
        'Ǉ' | 'ǈ' | 'ǉ' => out.push('ǈ'),
        'Ǌ' | 'ǋ' | 'ǌ' => out.push('ǋ'),
        'Ǳ' | 'ǲ' | 'ǳ' => out.push('ǲ'),
        '\u{1F80}'..='\u{1F87}' | '\u{1F90}'..='\u{1F97}' | '\u{1FA0}'..='\u{1FA7}' => {
            if let Some(tc) = char::from_u32(c as u32 + 8) {
                out.push(tc);
            } else {
                out.push(c);
            }
        }
        '\u{1F88}'..='\u{1F8F}' | '\u{1F98}'..='\u{1F9F}' | '\u{1FA8}'..='\u{1FAF}' => {
            out.push(c);
        }
        _ => {
            let mut upper = c.to_uppercase();
            if let Some(first) = upper.next() {
                out.push(first);
                for rest in upper {
                    for lc in rest.to_lowercase() {
                        out.push(lc);
                    }
                }
            }
        }
    }
}

/// Converts fullwidth characters to halfwidth, matching macOS Foundation
/// `String.applyingTransform(.fullwidthToHalfwidth, reverse: false)` across all Unicode scalars.
pub fn to_halfwidth(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let v = c as u32;
        if (0xFF01..=0xFF5E).contains(&v) {
            out.push(char::from_u32(v - 0xFEE0).unwrap());
        } else if let Some((c1, c2)) = fullwidth_to_halfwidth_scalar(c) {
            out.push(c1);
            if let Some(c2) = c2 {
                out.push(c2);
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Converts halfwidth characters to fullwidth, matching macOS Foundation
/// `String.applyingTransform(.fullwidthToHalfwidth, reverse: true)` across all Unicode scalars.
///
/// Halfwidth katakana followed by halfwidth dakuten (`ﾞ` U+FF9E) or handakuten (`ﾟ` U+FF9F)
/// combines into the corresponding precomposed fullwidth katakana (e.g. `ｶﾞ` → `ガ`, `ﾊﾟ` → `パ`,
/// `ｳﾞ` → `ヴ`, `ﾜﾞ` → `ヷ`, `ｦﾞ` → `ヺ`).
pub fn to_fullwidth(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(&next) = chars.peek() {
            if let Some(combined) = combine_halfwidth_katakana(c, next) {
                chars.next();
                out.push(combined);
                continue;
            }
        }
        let v = c as u32;
        if (0x0021..=0x007E).contains(&v) {
            out.push(char::from_u32(v + 0xFEE0).unwrap());
        } else if let Some(mapped) = halfwidth_to_fullwidth_scalar(c) {
            out.push(mapped);
        } else {
            out.push(c);
        }
    }
    out
}

fn fullwidth_to_halfwidth_scalar(c: char) -> Option<(char, Option<char>)> {
    let one = |x: char| Some((x, None));
    let two = |x: char, y: char| Some((x, Some(y)));
    match c {
        // Space & currency/punctuation
        '\u{3000}' => one(' '),
        '\u{FFE0}' => one('\u{00A2}'), // ￠ -> ¢
        '\u{FFE1}' => one('\u{00A3}'), // ￡ -> £
        '\u{FFE2}' => one('\u{00AC}'), // ￢ -> ¬
        '\u{FFE3}' => one('\u{00AF}'), // ￣ -> ¯
        '\u{FFE4}' => one('\u{00A6}'), // ￤ -> ¦
        '\u{FFE5}' => one('\u{00A5}'), // ￥ -> ¥
        '\u{FFE6}' => one('\u{20A9}'), // ￦ -> ₩

        // CJK punctuation & combining voice marks
        '\u{3001}' => one('\u{FF64}'), // 、 -> ､
        '\u{3002}' => one('\u{FF61}'), // 。 -> ｡
        '\u{300C}' => one('\u{FF62}'), // 「 -> ｢
        '\u{300D}' => one('\u{FF63}'), // 」 -> ｣
        '\u{3099}' => one('\u{FF9E}'), // combining dakuten -> ﾞ
        '\u{309A}' => one('\u{FF9F}'), // combining handakuten -> ﾟ
        '\u{30FB}' => one('\u{FF65}'), // ・ -> ･
        '\u{30FC}' => one('\u{FF70}'), // ー -> ｰ

        // Katakana
        'ァ' => one('ｧ'),
        'ア' => one('ｱ'),
        'ィ' => one('ｨ'),
        'イ' => one('ｲ'),
        'ゥ' => one('ｩ'),
        'ウ' => one('ｳ'),
        'ェ' => one('ｪ'),
        'エ' => one('ｴ'),
        'ォ' => one('ｫ'),
        'オ' => one('ｵ'),
        'カ' => one('ｶ'),
        'ガ' => two('ｶ', 'ﾞ'),
        'キ' => one('ｷ'),
        'ギ' => two('ｷ', 'ﾞ'),
        'ク' => one('ｸ'),
        'グ' => two('ｸ', 'ﾞ'),
        'ケ' => one('ｹ'),
        'ゲ' => two('ｹ', 'ﾞ'),
        'コ' => one('ｺ'),
        'ゴ' => two('ｺ', 'ﾞ'),
        'サ' => one('ｻ'),
        'ザ' => two('ｻ', 'ﾞ'),
        'シ' => one('ｼ'),
        'ジ' => two('ｼ', 'ﾞ'),
        'ス' => one('ｽ'),
        'ズ' => two('ｽ', 'ﾞ'),
        'セ' => one('ｾ'),
        'ゼ' => two('ｾ', 'ﾞ'),
        'ソ' => one('ｿ'),
        'ゾ' => two('ｿ', 'ﾞ'),
        'タ' => one('ﾀ'),
        'ダ' => two('ﾀ', 'ﾞ'),
        'チ' => one('ﾁ'),
        'ヂ' => two('ﾁ', 'ﾞ'),
        'ッ' => one('ｯ'),
        'ツ' => one('ﾂ'),
        'ヅ' => two('ﾂ', 'ﾞ'),
        'テ' => one('ﾃ'),
        'デ' => two('ﾃ', 'ﾞ'),
        'ト' => one('ﾄ'),
        'ド' => two('ﾄ', 'ﾞ'),
        'ナ' => one('ﾅ'),
        'ニ' => one('ﾆ'),
        'ヌ' => one('ﾇ'),
        'ネ' => one('ﾈ'),
        'ノ' => one('ﾉ'),
        'ハ' => one('ﾊ'),
        'バ' => two('ﾊ', 'ﾞ'),
        'パ' => two('ﾊ', 'ﾟ'),
        'ヒ' => one('ﾋ'),
        'ビ' => two('ﾋ', 'ﾞ'),
        'ピ' => two('ﾋ', 'ﾟ'),
        'フ' => one('ﾌ'),
        'ブ' => two('ﾌ', 'ﾞ'),
        'プ' => two('ﾌ', 'ﾟ'),
        'ヘ' => one('ﾍ'),
        'ベ' => two('ﾍ', 'ﾞ'),
        'ペ' => two('ﾍ', 'ﾟ'),
        'ホ' => one('ﾎ'),
        'ボ' => two('ﾎ', 'ﾞ'),
        'ポ' => two('ﾎ', 'ﾟ'),
        'マ' => one('ﾏ'),
        'ミ' => one('ﾐ'),
        'ム' => one('ﾑ'),
        'メ' => one('ﾒ'),
        'モ' => one('ﾓ'),
        'ャ' => one('ｬ'),
        'ヤ' => one('ﾔ'),
        'ュ' => one('ｭ'),
        'ユ' => one('ﾕ'),
        'ョ' => one('ｮ'),
        'ヨ' => one('ﾖ'),
        'ラ' => one('ﾗ'),
        'リ' => one('ﾘ'),
        'ル' => one('ﾙ'),
        'レ' => one('ﾚ'),
        'ロ' => one('ﾛ'),
        'ワ' => one('ﾜ'),
        'ヲ' => one('ｦ'),
        'ン' => one('ﾝ'),
        'ヴ' => two('ｳ', 'ﾞ'),
        'ヷ' => two('ﾜ', 'ﾞ'),
        'ヺ' => two('ｦ', 'ﾞ'),

        // Hangul Jamo
        '\u{1160}' => one('\u{FFA0}'),
        '\u{1100}' => one('\u{FFA1}'),
        '\u{1101}' => one('\u{FFA2}'),
        '\u{11AA}' => one('\u{FFA3}'),
        '\u{1102}' => one('\u{FFA4}'),
        '\u{11AC}' => one('\u{FFA5}'),
        '\u{11AD}' => one('\u{FFA6}'),
        '\u{1103}' => one('\u{FFA7}'),
        '\u{1104}' => one('\u{FFA8}'),
        '\u{1105}' => one('\u{FFA9}'),
        '\u{11B0}' => one('\u{FFAA}'),
        '\u{11B1}' => one('\u{FFAB}'),
        '\u{11B2}' => one('\u{FFAC}'),
        '\u{11B3}' => one('\u{FFAD}'),
        '\u{11B4}' => one('\u{FFAE}'),
        '\u{11B5}' => one('\u{FFAF}'),
        '\u{111A}' => one('\u{FFB0}'),
        '\u{1106}' => one('\u{FFB1}'),
        '\u{1107}' => one('\u{FFB2}'),
        '\u{1108}' => one('\u{FFB3}'),
        '\u{1121}' => one('\u{FFB4}'),
        '\u{1109}' => one('\u{FFB5}'),
        '\u{110A}' => one('\u{FFB6}'),
        '\u{110B}' => one('\u{FFB7}'),
        '\u{110C}' => one('\u{FFB8}'),
        '\u{110D}' => one('\u{FFB9}'),
        '\u{110E}' => one('\u{FFBA}'),
        '\u{110F}' => one('\u{FFBB}'),
        '\u{1110}' => one('\u{FFBC}'),
        '\u{1111}' => one('\u{FFBD}'),
        '\u{1112}' => one('\u{FFBE}'),
        '\u{1161}' => one('\u{FFC2}'),
        '\u{1162}' => one('\u{FFC3}'),
        '\u{1163}' => one('\u{FFC4}'),
        '\u{1164}' => one('\u{FFC5}'),
        '\u{1165}' => one('\u{FFC6}'),
        '\u{1166}' => one('\u{FFC7}'),
        '\u{1167}' => one('\u{FFCA}'),
        '\u{1168}' => one('\u{FFCB}'),
        '\u{1169}' => one('\u{FFCC}'),
        '\u{116A}' => one('\u{FFCD}'),
        '\u{116B}' => one('\u{FFCE}'),
        '\u{116C}' => one('\u{FFCF}'),
        '\u{116D}' => one('\u{FFD2}'),
        '\u{116E}' => one('\u{FFD3}'),
        '\u{116F}' => one('\u{FFD4}'),
        '\u{1170}' => one('\u{FFD5}'),
        '\u{1171}' => one('\u{FFD6}'),
        '\u{1172}' => one('\u{FFD7}'),
        '\u{1173}' => one('\u{FFDA}'),
        '\u{1174}' => one('\u{FFDB}'),
        '\u{1175}' => one('\u{FFDC}'),

        // Arrows & geometric shapes
        '\u{2502}' => one('\u{FFE8}'),
        '\u{2190}' => one('\u{FFE9}'),
        '\u{2191}' => one('\u{FFEA}'),
        '\u{2192}' => one('\u{FFEB}'),
        '\u{2193}' => one('\u{FFEC}'),
        '\u{25A0}' => one('\u{FFED}'),
        '\u{25CB}' => one('\u{FFEE}'),

        _ => None,
    }
}

fn combine_halfwidth_katakana(base: char, mark: char) -> Option<char> {
    match (base, mark) {
        ('ｶ', 'ﾞ') => Some('ガ'),
        ('ｷ', 'ﾞ') => Some('ギ'),
        ('ｸ', 'ﾞ') => Some('グ'),
        ('ｹ', 'ﾞ') => Some('ゲ'),
        ('ｺ', 'ﾞ') => Some('ゴ'),
        ('ｻ', 'ﾞ') => Some('ザ'),
        ('ｼ', 'ﾞ') => Some('ジ'),
        ('ｽ', 'ﾞ') => Some('ズ'),
        ('ｾ', 'ﾞ') => Some('ゼ'),
        ('ｿ', 'ﾞ') => Some('ゾ'),
        ('ﾀ', 'ﾞ') => Some('ダ'),
        ('ﾁ', 'ﾞ') => Some('ヂ'),
        ('ﾂ', 'ﾞ') => Some('ヅ'),
        ('ﾃ', 'ﾞ') => Some('デ'),
        ('ﾄ', 'ﾞ') => Some('ド'),
        ('ﾊ', 'ﾞ') => Some('バ'),
        ('ﾋ', 'ﾞ') => Some('ビ'),
        ('ﾌ', 'ﾞ') => Some('ブ'),
        ('ﾍ', 'ﾞ') => Some('ベ'),
        ('ﾎ', 'ﾞ') => Some('ボ'),
        ('ｳ', 'ﾞ') => Some('ヴ'),
        ('ﾜ', 'ﾞ') => Some('ヷ'),
        ('ｦ', 'ﾞ') => Some('ヺ'),
        ('ﾊ', 'ﾟ') => Some('パ'),
        ('ﾋ', 'ﾟ') => Some('ピ'),
        ('ﾌ', 'ﾟ') => Some('プ'),
        ('ﾍ', 'ﾟ') => Some('ペ'),
        ('ﾎ', 'ﾟ') => Some('ポ'),
        _ => None,
    }
}

fn halfwidth_to_fullwidth_scalar(c: char) -> Option<char> {
    match c {
        ' ' => Some('\u{3000}'),
        '\u{00A2}' => Some('\u{FFE0}'),
        '\u{00A3}' => Some('\u{FFE1}'),
        '\u{00A5}' => Some('\u{FFE5}'),
        '\u{00A6}' => Some('\u{FFE4}'),
        '\u{00AC}' => Some('\u{FFE2}'),
        '\u{00AF}' => Some('\u{FFE3}'),
        '\u{20A9}' => Some('\u{FFE6}'),

        // Halfwidth katakana & punctuation
        '｡' => Some('。'),
        '｢' => Some('「'),
        '｣' => Some('」'),
        '､' => Some('、'),
        '･' => Some('・'),
        'ｦ' => Some('ヲ'),
        'ｧ' => Some('ァ'),
        'ｨ' => Some('ィ'),
        'ｩ' => Some('ゥ'),
        'ｪ' => Some('ェ'),
        'ｫ' => Some('ォ'),
        'ｬ' => Some('ャ'),
        'ｭ' => Some('ュ'),
        'ｮ' => Some('ョ'),
        'ｯ' => Some('ッ'),
        'ｰ' => Some('ー'),
        'ｱ' => Some('ア'),
        'ｲ' => Some('イ'),
        'ｳ' => Some('ウ'),
        'ｴ' => Some('エ'),
        'ｵ' => Some('オ'),
        'ｶ' => Some('カ'),
        'ｷ' => Some('キ'),
        'ｸ' => Some('ク'),
        'ｹ' => Some('ケ'),
        'ｺ' => Some('コ'),
        'ｻ' => Some('サ'),
        'ｼ' => Some('シ'),
        'ｽ' => Some('ス'),
        'ｾ' => Some('セ'),
        'ｿ' => Some('ソ'),
        'ﾀ' => Some('タ'),
        'ﾁ' => Some('チ'),
        'ﾂ' => Some('ツ'),
        'ﾃ' => Some('テ'),
        'ﾄ' => Some('ト'),
        'ﾅ' => Some('ナ'),
        'ﾆ' => Some('ニ'),
        'ﾇ' => Some('ヌ'),
        'ﾈ' => Some('ネ'),
        'ﾉ' => Some('ノ'),
        'ﾊ' => Some('ハ'),
        'ﾋ' => Some('ヒ'),
        'ﾌ' => Some('フ'),
        'ﾍ' => Some('ヘ'),
        'ﾎ' => Some('ホ'),
        'ﾏ' => Some('マ'),
        'ﾐ' => Some('ミ'),
        'ﾑ' => Some('ム'),
        'ﾒ' => Some('メ'),
        'ﾓ' => Some('モ'),
        'ﾔ' => Some('ヤ'),
        'ﾕ' => Some('ユ'),
        'ﾖ' => Some('ヨ'),
        'ﾗ' => Some('ラ'),
        'ﾘ' => Some('リ'),
        'ﾙ' => Some('ル'),
        'ﾚ' => Some('レ'),
        'ﾛ' => Some('ロ'),
        'ﾜ' => Some('ワ'),
        'ﾝ' => Some('ン'),
        'ﾞ' => Some('\u{3099}'),
        'ﾟ' => Some('\u{309A}'),

        // Halfwidth Hangul Jamo
        '\u{FFA0}' => Some('\u{1160}'),
        '\u{FFA1}' => Some('\u{1100}'),
        '\u{FFA2}' => Some('\u{1101}'),
        '\u{FFA3}' => Some('\u{11AA}'),
        '\u{FFA4}' => Some('\u{1102}'),
        '\u{FFA5}' => Some('\u{11AC}'),
        '\u{FFA6}' => Some('\u{11AD}'),
        '\u{FFA7}' => Some('\u{1103}'),
        '\u{FFA8}' => Some('\u{1104}'),
        '\u{FFA9}' => Some('\u{1105}'),
        '\u{FFAA}' => Some('\u{11B0}'),
        '\u{FFAB}' => Some('\u{11B1}'),
        '\u{FFAC}' => Some('\u{11B2}'),
        '\u{FFAD}' => Some('\u{11B3}'),
        '\u{FFAE}' => Some('\u{11B4}'),
        '\u{FFAF}' => Some('\u{11B5}'),
        '\u{FFB0}' => Some('\u{111A}'),
        '\u{FFB1}' => Some('\u{1106}'),
        '\u{FFB2}' => Some('\u{1107}'),
        '\u{FFB3}' => Some('\u{1108}'),
        '\u{FFB4}' => Some('\u{1121}'),
        '\u{FFB5}' => Some('\u{1109}'),
        '\u{FFB6}' => Some('\u{110A}'),
        '\u{FFB7}' => Some('\u{110B}'),
        '\u{FFB8}' => Some('\u{110C}'),
        '\u{FFB9}' => Some('\u{110D}'),
        '\u{FFBA}' => Some('\u{110E}'),
        '\u{FFBB}' => Some('\u{110F}'),
        '\u{FFBC}' => Some('\u{1110}'),
        '\u{FFBD}' => Some('\u{1111}'),
        '\u{FFBE}' => Some('\u{1112}'),
        '\u{FFC2}' => Some('\u{1161}'),
        '\u{FFC3}' => Some('\u{1162}'),
        '\u{FFC4}' => Some('\u{1163}'),
        '\u{FFC5}' => Some('\u{1164}'),
        '\u{FFC6}' => Some('\u{1165}'),
        '\u{FFC7}' => Some('\u{1166}'),
        '\u{FFCA}' => Some('\u{1167}'),
        '\u{FFCB}' => Some('\u{1168}'),
        '\u{FFCC}' => Some('\u{1169}'),
        '\u{FFCD}' => Some('\u{116A}'),
        '\u{FFCE}' => Some('\u{116B}'),
        '\u{FFCF}' => Some('\u{116C}'),
        '\u{FFD2}' => Some('\u{116D}'),
        '\u{FFD3}' => Some('\u{116E}'),
        '\u{FFD4}' => Some('\u{116F}'),
        '\u{FFD5}' => Some('\u{1170}'),
        '\u{FFD6}' => Some('\u{1171}'),
        '\u{FFD7}' => Some('\u{1172}'),
        '\u{FFDA}' => Some('\u{1173}'),
        '\u{FFDB}' => Some('\u{1174}'),
        '\u{FFDC}' => Some('\u{1175}'),

        // Halfwidth arrows & shapes
        '\u{FFE8}' => Some('\u{2502}'),
        '\u{FFE9}' => Some('\u{2190}'),
        '\u{FFEA}' => Some('\u{2191}'),
        '\u{FFEB}' => Some('\u{2192}'),
        '\u{FFEC}' => Some('\u{2193}'),
        '\u{FFED}' => Some('\u{25A0}'),
        '\u{FFEE}' => Some('\u{25CB}'),

        _ => None,
    }
}

/// Natural string ordering modeled after macOS `NSString.localizedStandardCompare`:
///
/// 1. Primary pass: contiguous ASCII digit runs (`0..=9`) are compared by arbitrary-precision
///    numeric value (leading zeros ignored); other characters are compared case-insensitively
///    (`char::to_lowercase()`).
/// 2. Case tie-breaker: when primary comparison is equal, non-digit characters are compared with
///    lowercase before uppercase (`"a" < "A"`, `"a01" < "A1"`).
/// 3. Digit-length tie-breaker: when case is also equal, shorter digit runs (fewer leading zeros)
///    come first (`"file2" < "file02" < "file002"`).
/// 4. Final tie-breaker: standard UTF-8 code-point order `a.cmp(b)`.
///
/// Forms a strict total order suitable for `slice::sort_by`.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    // Pass 1: primary (case-insensitive + numeric value).
    let ord = natural_primary_cmp(a, b);
    if ord != Ordering::Equal {
        return ord;
    }
    // Pass 2: case tie-breaker (lowercase before uppercase on non-digit characters).
    let ord = natural_case_cmp(a, b);
    if ord != Ordering::Equal {
        return ord;
    }
    // Pass 3: digit-run length tie-breaker (fewer leading zeros first).
    let ord = natural_digit_len_cmp(a, b);
    if ord != Ordering::Equal {
        return ord;
    }
    a.cmp(b)
}

#[inline]
fn split_ascii_digits(s: &str) -> (&str, &str) {
    let n = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    (&s[..n], &s[n..])
}

#[inline]
fn strip_leading_zeros(digits: &str) -> &str {
    let n = digits.bytes().take_while(|&b| b == b'0').count();
    &digits[n..]
}

fn natural_primary_cmp(mut a: &str, mut b: &str) -> Ordering {
    loop {
        if a.is_empty() || b.is_empty() {
            return a.is_empty().cmp(&b.is_empty()).reverse();
        }
        let a_digit = a.as_bytes()[0].is_ascii_digit();
        let b_digit = b.as_bytes()[0].is_ascii_digit();
        if a_digit && b_digit {
            let (da, ra) = split_ascii_digits(a);
            let (db, rb) = split_ascii_digits(b);
            let sa = strip_leading_zeros(da);
            let sb = strip_leading_zeros(db);
            let ord = sa.len().cmp(&sb.len()).then_with(|| sa.cmp(sb));
            if ord != Ordering::Equal {
                return ord;
            }
            a = ra;
            b = rb;
            continue;
        }
        let ca = a.chars().next().unwrap();
        let cb = b.chars().next().unwrap();
        let ord = ca.to_lowercase().cmp(cb.to_lowercase());
        if ord != Ordering::Equal {
            return ord;
        }
        a = &a[ca.len_utf8()..];
        b = &b[cb.len_utf8()..];
    }
}

#[inline]
fn case_rank(c: char) -> u8 {
    if c.is_lowercase() {
        0
    } else if c.is_uppercase() {
        2
    } else {
        1
    }
}

fn natural_case_cmp(mut a: &str, mut b: &str) -> Ordering {
    while !a.is_empty() && !b.is_empty() {
        if a.as_bytes()[0].is_ascii_digit() && b.as_bytes()[0].is_ascii_digit() {
            (_, a) = split_ascii_digits(a);
            (_, b) = split_ascii_digits(b);
            continue;
        }
        let ca = a.chars().next().unwrap();
        let cb = b.chars().next().unwrap();
        let ord = case_rank(ca).cmp(&case_rank(cb)).then_with(|| ca.cmp(&cb));
        if ord != Ordering::Equal {
            return ord;
        }
        a = &a[ca.len_utf8()..];
        b = &b[cb.len_utf8()..];
    }
    Ordering::Equal
}

fn natural_digit_len_cmp(mut a: &str, mut b: &str) -> Ordering {
    while !a.is_empty() && !b.is_empty() {
        if a.as_bytes()[0].is_ascii_digit() && b.as_bytes()[0].is_ascii_digit() {
            let (da, ra) = split_ascii_digits(a);
            let (db, rb) = split_ascii_digits(b);
            let ord = da.len().cmp(&db.len());
            if ord != Ordering::Equal {
                return ord;
            }
            a = ra;
            b = rb;
            continue;
        }
        let ca = a.chars().next().unwrap();
        let cb = b.chars().next().unwrap();
        a = &a[ca.len_utf8()..];
        b = &b[cb.len_utf8()..];
    }
    Ordering::Equal
}

/// Strips trailing halfwidth spaces (`' '`), tabs (`'\t'`), and fullwidth spaces (`'\u{3000}'`)
/// from a single line, matching Swift `trimTrailingWhitespace`.
pub fn trim_trailing_whitespace_line(line: &str) -> &str {
    line.trim_end_matches([' ', '\t', '\u{3000}'])
}
