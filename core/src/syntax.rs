//! Syntax highlighting (Swift `Syntax.swift`): declarative language definitions, a line
//! tokenizer with a one-byte state for multiline spans, and an incremental per-line state cache.
//!
//! The built-in definitions are `core/data/languages.json` (first written from the former Swift
//! core's `BuiltinLanguages`; edit it directly now). User definitions use the same JSON shape.

use std::collections::HashMap;
use std::fs;
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::model::TextChange;
use crate::piece::PieceTable;
use crate::search::{Matcher, Regex};

/// Multiline spans that can be open at a line end (the state is one byte, 0 = none).
const MAX_OPEN_SPANS: usize = 255;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TokenType {
    Plain,
    Keyword,
    Type,
    Constant,
    String,
    Comment,
    Number,
    Function,
    Attribute,
    Tag,
    Heading,
    Emphasis,
    Link,
    Operator,
    Variable,
    Preprocessor,
    Regexp,
}

impl TokenType {
    /// In declaration order (Swift `TokenType.allCases`).
    pub const ALL: [TokenType; 17] = [
        TokenType::Plain,
        TokenType::Keyword,
        TokenType::Type,
        TokenType::Constant,
        TokenType::String,
        TokenType::Comment,
        TokenType::Number,
        TokenType::Function,
        TokenType::Attribute,
        TokenType::Tag,
        TokenType::Heading,
        TokenType::Emphasis,
        TokenType::Link,
        TokenType::Operator,
        TokenType::Variable,
        TokenType::Preprocessor,
        TokenType::Regexp,
    ];
}

/// A delimited span: comments, strings, headings… An empty `end` means "until end of line".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpanRule {
    pub begin: String,
    pub end: String,
    pub token: TokenType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escape: Option<String>,
    /// May continue across lines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multiline: Option<bool>,
    /// Only matches at the first non-blank position of a line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_start: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatternRule {
    pub pattern: String,
    pub token: TokenType,
}

/// Declarative language definition (also loadable from user JSON files).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanguageDefinition {
    pub name: String,
    pub extensions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filenames: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shebangs: Option<Vec<String>>,
    pub spans: Vec<SpanRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keywords: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub types: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub constants: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_insensitive: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patterns: Option<Vec<PatternRule>>,
    /// Extra characters allowed inside identifiers (e.g. "-" for CSS, "$" for JS).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identifier_chars: Option<String>,
    /// Line comment prefix used by "toggle comment".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment_prefix: Option<String>,
}

impl LanguageDefinition {
    /// The definitions built into the app.
    pub fn builtin() -> &'static [LanguageDefinition] {
        static ALL: OnceLock<Vec<LanguageDefinition>> = OnceLock::new();
        ALL.get_or_init(|| {
            serde_json::from_str(include_str!("../data/languages.json")).expect("built-in language definitions")
        })
    }

    /// Parses one user definition file.
    pub fn from_json(json: &str) -> serde_json::Result<Self> {
        serde_json::from_str(json)
    }
}

/// A token in a line, with byte offsets relative to the line start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub range: Range<usize>,
    pub token_type: TokenType,
}

#[derive(Debug)]
struct CompiledSpan {
    begin: Vec<u8>,
    end: Vec<u8>,
    token: TokenType,
    escape: Option<u8>,
    multiline: bool,
    line_start: bool,
}

/// Compiled, immutable form of a language definition. Shareable between threads; pattern
/// matching needs a [`Tokenizer`] (per-thread matchers).
pub struct Language {
    definition: LanguageDefinition,
    spans: Vec<CompiledSpan>,
    words: HashMap<String, TokenType>,
    case_insensitive: bool,
    patterns: Vec<(Arc<Regex>, TokenType)>,
    ident_extra: [bool; 128],
    /// Bytes that can start a span (fast rejection).
    span_start: [bool; 256],
}

impl std::fmt::Debug for Language {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Language").field("name", &self.definition.name).finish_non_exhaustive()
    }
}

impl Language {
    pub fn new(d: LanguageDefinition) -> Self {
        let case_insensitive = d.case_insensitive.unwrap_or(false);
        let spans: Vec<CompiledSpan> = d
            .spans
            .iter()
            .map(|s| CompiledSpan {
                begin: s.begin.as_bytes().to_vec(),
                end: s.end.as_bytes().to_vec(),
                token: s.token,
                escape: s.escape.as_ref().and_then(|e| e.as_bytes().first().copied()),
                multiline: s.multiline.unwrap_or(false),
                line_start: s.line_start.unwrap_or(false),
            })
            .collect();
        let fold = |k: &String| if case_insensitive { k.to_lowercase() } else { k.clone() };
        let mut words = HashMap::new();
        // Later lists win, as in Swift: keywords over types over constants.
        for (list, t) in [(&d.constants, TokenType::Constant), (&d.types, TokenType::Type), (&d.keywords, TokenType::Keyword)] {
            for k in list.iter().flatten() {
                words.insert(fold(k), t);
            }
        }
        // Invalid patterns are dropped, as in Swift.
        let patterns = d
            .patterns
            .iter()
            .flatten()
            .filter_map(|r| Regex::from_raw(&r.pattern, case_insensitive).ok().map(|re| (Arc::new(re), r.token)))
            .collect();
        let mut ident_extra = [false; 128];
        for c in d.identifier_chars.iter().flat_map(|s| s.bytes()).filter(|&c| c < 128) {
            ident_extra[c as usize] = true;
        }
        let mut span_start = [false; 256];
        for s in spans.iter().filter(|s| !s.begin.is_empty()) {
            span_start[s.begin[0] as usize] = true;
        }
        Self { definition: d, spans, words, case_insensitive, patterns, ident_extra, span_start }
    }

    pub fn name(&self) -> &str {
        &self.definition.name
    }

    pub fn definition(&self) -> &LanguageDefinition {
        &self.definition
    }

    /// State at the end of `line` (without its LF) given the state at its start. 0 means no open
    /// span; otherwise 1 + the index of the open multiline span.
    pub fn line_state(&self, line: &[u8], state: u8) -> u8 {
        self.tokenize(line, state, None)
    }

    /// A tokenizer with its own regex matchers, for one thread.
    pub fn tokenizer(self: &Arc<Self>) -> Tokenizer {
        Tokenizer { matchers: self.patterns.iter().map(|(re, _)| re.matcher()).collect(), language: Arc::clone(self) }
    }

    #[inline]
    fn is_ident(&self, b: u8) -> bool {
        b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80 || (b < 128 && self.ident_extra[b as usize])
    }

    fn tokenize(&self, p: &[u8], state: u8, mut out: Option<(&mut Vec<Token>, &mut [Matcher])>) -> u8 {
        let n = p.len();
        // A state from another (e.g. replaced) definition means no open span.
        let open = self.span(state);
        let state = if open.is_some() { state } else { 0 };
        if n == 0 {
            return match open {
                Some(s) if s.multiline => state,
                _ => 0,
            };
        }
        let emit = |out: &mut Option<(&mut Vec<Token>, &mut [Matcher])>, r: Range<usize>, t: TokenType| {
            if let Some((tokens, _)) = out {
                if !r.is_empty() {
                    tokens.push(Token { range: r, token_type: t });
                }
            }
        };
        let mut i = 0;
        // Continue an open span.
        if let Some(s) = open {
            let (end, closed) = self.scan_span_end(p, 0, s);
            emit(&mut out, 0..end, s.token);
            if !closed {
                return state;
            }
            i = end;
        }
        let mut first_non_blank = true;
        while i < n {
            let b = p[i];
            if b == b' ' || b == b'\t' {
                i += 1;
                continue;
            }
            let at_line_start = first_non_blank;
            first_non_blank = false;
            if self.span_start[b as usize] {
                let found = self
                    .spans
                    .iter()
                    .enumerate()
                    .find(|(_, s)| (!s.line_start || at_line_start) && self.has_prefix(p, i, &s.begin));
                if let Some((k, s)) = found {
                    let (end, closed) = self.scan_span_end(p, i + s.begin.len(), s);
                    emit(&mut out, i..end, s.token);
                    // States are one byte: a span past the 255th cannot stay open across lines.
                    if !closed && s.multiline && k < MAX_OPEN_SPANS {
                        return (k + 1) as u8;
                    }
                    i = end;
                    continue;
                }
            }
            // Pattern rules and keyword lookup only matter when producing tokens.
            if let Some((_, matchers)) = &mut out {
                if let Some((end, t)) = self.match_pattern(matchers, p, i) {
                    emit(&mut out, i..end, t);
                    i = end;
                    continue;
                }
            }
            if b.is_ascii_digit() && (i == 0 || !self.is_ident(p[i - 1])) {
                let mut j = i + 1;
                while j < n && (self.is_ident(p[j]) || p[j] == b'.') {
                    j += 1;
                }
                emit(&mut out, i..j, TokenType::Number);
                i = j;
                continue;
            }
            if self.is_ident(b) {
                let mut j = i + 1;
                while j < n && self.is_ident(p[j]) {
                    j += 1;
                }
                if out.is_some() && !self.words.is_empty() {
                    if let Some(t) = self.word(&p[i..j]) {
                        emit(&mut out, i..j, t);
                    }
                }
                i = j;
                continue;
            }
            i += 1;
        }
        0
    }

    fn span(&self, state: u8) -> Option<&CompiledSpan> {
        (state as usize).checked_sub(1).and_then(|i| self.spans.get(i))
    }

    fn word(&self, w: &[u8]) -> Option<TokenType> {
        let w = String::from_utf8_lossy(w);
        if !self.case_insensitive || (w.is_ascii() && !w.bytes().any(|b| b.is_ascii_uppercase())) {
            return self.words.get(w.as_ref()).copied();
        }
        self.words.get(&w.to_lowercase()).copied()
    }

    fn has_prefix(&self, p: &[u8], i: usize, s: &[u8]) -> bool {
        if s.is_empty() || i + s.len() > p.len() {
            return false;
        }
        s.iter().zip(&p[i..]).all(|(&e, &b)| {
            // Swift folds any pair that differs only in bit 0x20 when the rule's byte is >= 'A'.
            b == e || (self.case_insensitive && b | 0x20 == e | 0x20 && e >= 0x41)
        })
    }

    fn scan_span_end(&self, p: &[u8], from: usize, s: &CompiledSpan) -> (usize, bool) {
        let n = p.len();
        if s.end.is_empty() {
            return (n, true);
        }
        let mut j = from;
        while j < n {
            if s.escape == Some(p[j]) {
                j += 2;
                continue;
            }
            if self.has_prefix(p, j, &s.end) {
                return (j + s.end.len(), true);
            }
            j += 1;
        }
        // An unterminated single-line span ends at the end of the line.
        (n, !s.multiline)
    }

    fn match_pattern(&self, matchers: &mut [Matcher], p: &[u8], i: usize) -> Option<(usize, TokenType)> {
        for (m, (_, t)) in matchers.iter_mut().zip(&self.patterns) {
            if let Some(found) = m.find_at(p, i, Some(i), false) {
                let r = found.range();
                if r.start == i && r.end > i {
                    return Some((r.end, *t));
                }
            }
        }
        None
    }
}

/// Produces tokens for lines of one language on one thread.
pub struct Tokenizer {
    language: Arc<Language>,
    matchers: Vec<Matcher>,
}

impl Tokenizer {
    pub fn language(&self) -> &Arc<Language> {
        &self.language
    }

    /// Tokens of `line` (without its LF) starting in `state`, and the state at its end.
    pub fn tokens(&mut self, line: &[u8], state: u8) -> (Vec<Token>, u8) {
        let mut tokens = Vec::new();
        let end = self.language.tokenize(line, state, Some((&mut tokens, &mut self.matchers)));
        (tokens, end)
    }
}

/// Incremental per-line state cache for one document.
pub struct SyntaxHighlighter {
    tokenizer: Tokenizer,
    /// State at the start of line i, known for i < valid.
    states: Vec<u8>,
    valid: usize,
    /// States from here on were known before an edit further up and still follow from one another:
    /// once `advance` computes the same state for one of these lines, all of them hold again.
    /// `valid..resume` holds leftovers. Without such states, valid == resume == states.len().
    resume: usize,
}

impl SyntaxHighlighter {
    /// Huge lines (minified data) are not highlighted; they are assumed to close any open span.
    const MAX_LINE: usize = 256 * 1024;
    /// Longer lines get no tokens (the Swift editor's drawing limit, kept here for both apps).
    pub const MAX_TOKENIZED_LINE: usize = 64 * 1024;

    pub fn new(language: Arc<Language>) -> Self {
        Self { tokenizer: language.tokenizer(), states: vec![0], valid: 1, resume: 1 }
    }

    pub fn language(&self) -> &Arc<Language> {
        self.tokenizer.language()
    }

    pub fn valid_lines(&self) -> usize {
        self.valid
    }

    /// Forgets the states after the first changed line. Those below the change are kept aside,
    /// so an edit that opens or closes no span costs only the lines it touched.
    pub fn apply(&mut self, change: &TextChange) {
        let len = self.states.len();
        let known = if self.valid == len { 0 } else { self.resume };
        let tail = known.max(change.old_last_line + 1);
        self.valid = self.valid.min(change.first_line + 1);
        if tail >= len {
            self.states.truncate(self.valid);
            self.resume = self.valid;
            return;
        }
        self.resume = tail + change.new_last_line - change.old_last_line;
        if self.resume > tail {
            self.states.splice(tail..tail, std::iter::repeat_n(0, self.resume - tail));
        } else {
            self.states.drain(self.resume..tail);
        }
    }

    pub fn reset(&mut self) {
        self.states = vec![0];
        (self.valid, self.resume) = (1, 1);
    }

    /// Advances the state cache towards `line`, spending at most `budget`. True if reached.
    pub fn advance(&mut self, t: &PieceTable, line: usize, budget: Duration) -> bool {
        let target = line.min(t.line_feeds());
        if self.valid > target {
            return true;
        }
        let deadline = Instant::now() + budget;
        let mut l = self.valid - 1;
        let mut state = self.states[l];
        let mut offset = t.line_start(l);
        let mut scratch = Vec::new();
        let mut checked = 0u32;
        while l < target {
            let end = t.line_end(l);
            state = self.line_state(t, offset..end, state, &mut scratch);
            offset = end + 1;
            l += 1;
            self.push_state(l, state);
            if self.valid > l + 1 {
                // The rest was still right: go on from its end.
                l = self.valid - 1;
                state = self.states[l];
                offset = t.line_start(l);
            }
            checked += 1;
            if checked & 255 == 0 && Instant::now() > deadline {
                return false;
            }
        }
        true
    }

    /// Records the state at the start of `line`, the first unknown one. One equal to a state kept
    /// from before the last edits confirms that state and all after it.
    fn push_state(&mut self, line: usize, state: u8) {
        debug_assert_eq!(line, self.valid);
        if line == self.states.len() {
            self.states.push(state);
        } else if line >= self.resume && self.states[line] == state {
            self.valid = self.states.len();
            self.resume = self.valid;
            return;
        } else {
            self.states[line] = state;
        }
        self.valid += 1;
        self.resume = self.resume.max(self.valid);
    }

    fn line_state(&self, t: &PieceTable, r: Range<usize>, state: u8, scratch: &mut Vec<u8>) -> u8 {
        if r.len() > Self::MAX_LINE {
            return 0;
        }
        let language = self.tokenizer.language();
        let mut result = None;
        t.for_each_span(r.clone(), |span| {
            if span.len() == r.len() {
                result = Some(language.line_state(span, state));
            }
            false
        });
        result.unwrap_or_else(|| {
            scratch.clear();
            t.for_each_span(r, |span| {
                scratch.extend_from_slice(span);
                true
            });
            language.line_state(scratch, state)
        })
    }

    /// Start state for `line` if known.
    pub fn state_at_line(&self, line: usize) -> Option<u8> {
        self.states[..self.valid].get(line).copied()
    }

    /// Tokens of `line` (its bytes without the LF), from the cached start state (0 if unknown).
    /// None for lines over [`Self::MAX_TOKENIZED_LINE`].
    pub fn tokens(&mut self, bytes: &[u8], line: usize) -> Vec<Token> {
        if bytes.len() > Self::MAX_TOKENIZED_LINE {
            return Vec::new();
        }
        let state = self.state_at_line(line).unwrap_or(0);
        self.tokenizer.tokens(bytes, state).0
    }
}

/// The known languages: built-ins plus user definitions, compiled on first use.
pub struct LanguageRegistry {
    definitions: Vec<LanguageDefinition>,
    /// Optional runtime override table populated by [`Self::replace_user_definitions`], allowing a
    /// shared `&LanguageRegistry` (such as a global `OnceLock`) to reload user definitions safely.
    dynamic: RwLock<Option<Vec<LanguageDefinition>>>,
    compiled: Mutex<HashMap<String, Arc<Language>>>,
}

impl Default for LanguageRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguageRegistry {
    pub fn new() -> Self {
        Self {
            definitions: LanguageDefinition::builtin().to_vec(),
            dynamic: RwLock::new(None),
            compiled: Mutex::new(HashMap::new()),
        }
    }

    pub fn definitions(&self) -> &[LanguageDefinition] {
        &self.definitions
    }

    /// Returns all active definitions (built-in plus any user definitions loaded via
    /// [`Self::replace_user_definitions`]).
    pub fn all_definitions(&self) -> Vec<LanguageDefinition> {
        let dyn_defs = self.dynamic.read().unwrap_or_else(|e| e.into_inner());
        dyn_defs.as_ref().unwrap_or(&self.definitions).clone()
    }

    /// Adds user definitions, replacing any with the same name.
    pub fn register(&mut self, defs: impl IntoIterator<Item = LanguageDefinition>) {
        let dyn_defs = self.dynamic.get_mut().unwrap_or_else(|e| e.into_inner());
        let compiled = self.compiled.get_mut().unwrap_or_else(|e| e.into_inner());
        for d in defs {
            self.definitions.retain(|x| x.name != d.name);
            compiled.remove(&d.name);
            if let Some(active) = dyn_defs.as_mut() {
                active.retain(|x| x.name != d.name);
                active.push(d.clone());
            }
            self.definitions.push(d);
        }
    }

    /// Replaces the active user definitions on a shared registry, rebuilding from the base
    /// definitions and clearing cached compiled languages (same-name definitions override).
    pub fn replace_user_definitions(&self, defs: impl IntoIterator<Item = LanguageDefinition>) {
        let mut all = self.definitions.clone();
        for d in defs {
            all.retain(|x| x.name != d.name);
            all.push(d);
        }
        // Always lock `dynamic` before `compiled` (same order as `language_with_defs`).
        let mut dyn_defs = self.dynamic.write().unwrap_or_else(|e| e.into_inner());
        let mut compiled = self.compiled.lock().unwrap_or_else(|e| e.into_inner());
        *dyn_defs = Some(all);
        compiled.clear();
    }

    /// Loads all valid `*.json` language definitions from `dir` and replaces the active user
    /// definitions. Missing directories and invalid JSON files are ignored.
    pub fn reload_user_definitions_from_dir(&self, dir: &Path) {
        self.replace_user_definitions(load_language_definitions_from_dir(dir));
    }

    pub fn language(&self, name: &str) -> Option<Arc<Language>> {
        let dyn_defs = self.dynamic.read().unwrap_or_else(|e| e.into_inner());
        let defs = dyn_defs.as_deref().unwrap_or(&self.definitions);
        self.language_with_defs(defs, name)
    }

    fn language_with_defs(&self, defs: &[LanguageDefinition], name: &str) -> Option<Arc<Language>> {
        let mut compiled = self.compiled.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(l) = compiled.get(name) {
            return Some(Arc::clone(l));
        }
        let d = defs.iter().find(|d| d.name == name)?;
        let l = Arc::new(Language::new(d.clone()));
        compiled.insert(name.to_string(), Arc::clone(&l));
        Some(l)
    }

    /// Picks a language by file name, extension, shebang or XML declaration. Later
    /// (user) definitions win.
    pub fn detect(&self, filename: &str, first_line: &str) -> Option<Arc<Language>> {
        let dyn_defs = self.dynamic.read().unwrap_or_else(|e| e.into_inner());
        let active = dyn_defs.as_deref().unwrap_or(&self.definitions);
        let lower = filename.to_lowercase();
        let ext = path_extension(&lower);
        let defs = active.iter().rev();
        if let Some(d) = defs.clone().find(|d| d.filenames.iter().flatten().any(|f| f.to_lowercase() == lower)) {
            return self.language_with_defs(active, &d.name);
        }
        if !ext.is_empty() {
            if let Some(d) = defs.clone().find(|d| d.extensions.contains(&ext)) {
                return self.language_with_defs(active, &d.name);
            }
        }
        if first_line.starts_with("#!") {
            if let Some(d) = defs.clone().find(|d| d.shebangs.iter().flatten().any(|s| first_line.contains(s.as_str()))) {
                return self.language_with_defs(active, &d.name);
            }
        }
        if first_line.starts_with("<?xml") {
            return self.language_with_defs(active, "XML");
        }
        None
    }
}

/// Reads all valid `*.json` language definition files in `dir` (sorted by path).
/// Missing directories and invalid files are ignored (matching Swift `SettingsStore.loadUserSyntaxes`).
pub fn load_language_definitions_from_dir(dir: &Path) -> Vec<LanguageDefinition> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<_> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("json")))
        .collect();
    paths.sort();

    let mut defs = Vec::new();
    for path in paths {
        if let Ok(text) = fs::read_to_string(&path) {
            if let Ok(def) = LanguageDefinition::from_json(&text) {
                defs.push(def);
            }
        }
    }
    defs
}

/// Foundation's `NSString.pathExtension`: the part after the last dot of the last component
/// (trailing slashes ignored). Empty when the part before it is only dots (`.bashrc`, `..md`),
/// when nothing follows the dot (`file.`), or when it contains a space (`a.m d`).
fn path_extension(path: &str) -> String {
    let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.trim_start_matches('.').is_empty() && !ext.is_empty() && !ext.contains(' ') => {
            ext.to_string()
        }
        _ => String::new(),
    }
}
