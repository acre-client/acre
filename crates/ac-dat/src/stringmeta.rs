//! The string meta-language — the clause grammar inside STRING_TABLE fragments
//! (`specs/dat/stringmeta.md`, item SM1).
//!
//! The whole pass, in the spec's order: `LoadTokenizer` (§3.3) builds one UTF-16 stream with
//! every substituted value fenced by `U+0001`; the STATE-DEPENDENT lexer (§3.4) reads it a token
//! at a time while the parser (§3.5) builds the node tree through the semantic actions (§3.6) —
//! the lexer's "inside a choice block" test is the parser's open block, so a token is never
//! read ahead of the action that decides how it lexes; `RenderNodes` (§3.7) buckets the nodes
//! (pass 1), appends them (pass 2) picking each block's alternative by `ChooseChoice` (§3.8),
//! and adds the `{{item}}` tail (pass 3); `RenderString` (§3.2) trims the result (§3.10). The
//! escape / strip / capitalize helpers are §3.9 / §3.10; the letter pools §3.13; the failure
//! law (what the caller's buffer holds) is §3.1.1, built on [`crate::stringtable::TableString`].
//!
//! Everything works on UTF-16 code units, as retail's `PStringW` does — the lexer's `end` is the
//! character count (§4).

use crate::stringtable::LanguageInfo;

/// A wide string, as `PStringW` holds it.
pub type W = Vec<u16>;

/// §3.3: the variable fence.
const FENCE: u16 = 0x0001;

fn w(s: &str) -> W {
    s.encode_utf16().collect()
}

/// `RenderErrorCode` (§3.2, PDB).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderErrorCode {
    Success = 0,
    SyntaxError = 1,
    DuplicateIds = 2,
    DuplicateChoices = 3,
    InternalError = 4,
}

/// `GetStringErrorCode` (§3.1, PDB).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GetStringErrorCode {
    Success = 0,
    Uninitialized = 1,
    MissingString = 2,
    MissingTable = 3,
    MissingPrivateString = 4,
    MissingPrivateTable = 5,
    MissingVariable = 6,
    MetaLanguageError = 7,
    GenericError = 8,
}

/// What `RenderString` leaves (§3.1.1's rows): a success, a failure before `RenderNodes`
/// cleared `out` (a parse error, a value's `[` with no `]`, two default alternatives, a pass-1
/// duplicate id — `out` untouched), or a pass-2 failure after it did (the partial render).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderOutcome {
    Ok { out: W, outside_vars: Vec<W> },
    Abandoned(RenderErrorCode),
    Partial { out: W, code: RenderErrorCode },
}

// -------------------------------------------------------------------------------------
// The language record's shims (§3.6 `IsNumberSingular`, §3.13 the letter pools)
// -------------------------------------------------------------------------------------

/// `CLanguageInfoInterface::IsNumberSingular` (§3.6): the five STRING_STATE bools; with no
/// record loaded the shim falls back to `n == 1`.
pub fn is_number_singular(lang: Option<&LanguageInfo>, n: i32) -> bool {
    let Some(li) = lang else {
        return n == 1;
    };
    let [zero, one, neg_one, two_or_more, neg_two_or_less] = li.plural;
    match n {
        0 => zero,
        1 => one,
        -1 => neg_one,
        n if n > 1 => two_or_more,
        _ => neg_two_or_less,
    }
}

/// `GetMaleMetaLetters` (§3.13): `malePlayerLetters`, or `"mn"` with no record.
fn male_letters(lang: Option<&LanguageInfo>) -> W {
    lang.map_or_else(|| w("mn"), |l| l.male_player_letters.clone())
}

/// `GetFemaleMetaLetters` (§3.13): `femalePlayerLetters`, or `"fn"` with no record.
fn female_letters(lang: Option<&LanguageInfo>) -> W {
    lang.map_or_else(|| w("fn"), |l| l.female_player_letters.clone())
}

/// `GetTreasureMetaLetters(&prefix, &middle, &suffix)` (§3.7 pass 3 / §3.13): the three
/// treasure fields, or `"v"` / `"mfnp"` / `"s"` with no record.
fn treasure_letters(lang: Option<&LanguageInfo>) -> (W, W, W) {
    match lang {
        Some(l) => (
            l.treasure_prefix_letters.clone(),
            l.treasure_middle_letters.clone(),
            l.treasure_suffix_letters.clone(),
        ),
        None => (w("v"), w("mfnp"), w("s")),
    }
}

// -------------------------------------------------------------------------------------
// §3.9 — escapes and meta letters
// -------------------------------------------------------------------------------------

/// `IsEscapeChar` (§3.9): the ten characters `[ ] ! { } # \ | ^ $`.
pub fn is_escape_char(c: u16) -> bool {
    matches!(
        c,
        0x5B | 0x5D | 0x21 | 0x7B | 0x7D | 0x23 | 0x5C | 0x7C | 0x5E | 0x24
    )
}

/// `GetUnEscapedChar` (§3.9): an escape letter → its character — the ten punctuation
/// characters stand for themselves; `t n r q` are tab, LF, CR and `"`.
fn unescaped_char(c: u16) -> Option<u16> {
    if is_escape_char(c) {
        return Some(c);
    }
    match c {
        0x74 => Some(0x09),
        0x6E => Some(0x0A),
        0x72 => Some(0x0D),
        0x71 => Some(0x22),
        _ => None,
    }
}

/// `UnescapeString` (§3.9): `\` + an escape letter collapses back; a `\` followed by anything
/// else is left alone (both characters copied).
pub fn unescape_string(s: &[u16]) -> W {
    let mut out = W::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i] == 0x5C {
            if let Some(c) = s.get(i + 1).copied().and_then(unescaped_char) {
                out.push(c);
                i += 2;
                continue;
            }
        }
        out.push(s[i]);
        i += 1;
    }
    out
}

/// `PSUtils::wcschr_skipescapes(s, c, '\\')`: the first `c` not preceded by an escaping `\`
/// (a `\` escapes the character after it).
fn find_unescaped(s: &[u16], c: u16) -> Option<usize> {
    let mut i = 0;
    while i < s.len() {
        if s[i] == 0x5C {
            i += 2;
            continue;
        }
        if s[i] == c {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// `iswspace` in the C locale: space and U+0009–U+000D.
fn is_wspace(c: u16) -> bool {
    c == 0x20 || (0x09..=0x0D).contains(&c)
}

fn trim_end_ws(s: &mut W) {
    while s.last().is_some_and(|&c| is_wspace(c)) {
        s.pop();
    }
}

/// `StripMetaLetters` (§3.9): truncate at the first unescaped `[` and right-trim whitespace.
pub fn strip_meta_letters(s: &[u16]) -> W {
    let mut out = match find_unescaped(s, 0x5B) {
        Some(b) => s[..b].to_vec(),
        None => s.to_vec(),
    };
    trim_end_ws(&mut out);
    out
}

// -------------------------------------------------------------------------------------
// §3.10 — whitespace and capitalization
// -------------------------------------------------------------------------------------

/// `StringTableMetaLanguage::TrimExcessSpaces` (§3.10): left-trim whitespace, then
/// `PSUtils::TrimExcessSpaces` — each run of space/tab collapses to its FIRST character.
/// Trailing whitespace is not trimmed.
pub fn trim_excess_spaces(s: &[u16]) -> W {
    let start = s.iter().position(|&c| !is_wspace(c)).unwrap_or(s.len());
    let mut out = W::with_capacity(s.len() - start);
    let mut in_run = false;
    for &c in &s[start..] {
        let blank = c == 0x20 || c == 0x09;
        if blank && in_run {
            continue;
        }
        in_run = blank;
        out.push(c);
    }
    out
}

/// ASCII punctuation for `CapitalizeFirstLetter` — with `\`, `/` and `@` NOT punctuation —
/// plus `¿` (U+00BF) and `¡` (U+00A1).
fn is_cap_punct(c: u16) -> bool {
    if c == 0xBF || c == 0xA1 {
        return true;
    }
    if c == 0x5C || c == 0x2F || c == 0x40 {
        return false;
    }
    c < 0x80 && (c as u8).is_ascii_punctuation()
}

/// `CapitalizeFirstLetter` (§3.10, the `^` operator): the first character that is neither
/// whitespace nor punctuation is upper-cased, and nothing else changes.
pub fn capitalize_first_letter(s: &[u16]) -> W {
    let mut out = s.to_vec();
    for c in &mut out {
        if is_wspace(*c) || is_cap_punct(*c) {
            continue;
        }
        if let Some(ch) = char::from_u32(u32::from(*c)) {
            let mut up = ch.to_uppercase();
            if let (Some(u), None) = (up.next(), up.next()) {
                if let Ok(u) = u16::try_from(u32::from(u)) {
                    *c = u;
                }
            }
        }
        break;
    }
    out
}

// -------------------------------------------------------------------------------------
// §3.3 — the tokenizer
// -------------------------------------------------------------------------------------

/// `LoadTokenizer` (§3.3): the fragments, each followed — while a value is left — by the value
/// fenced by `U+0001` on both sides (an empty value is two adjacent fences).
pub fn load_tokenizer(fragments: &[W], values: &[W]) -> W {
    let mut input = W::new();
    for (i, frag) in fragments.iter().enumerate() {
        input.extend_from_slice(frag);
        if let Some(v) = values.get(i) {
            input.push(FENCE);
            input.extend_from_slice(v);
            input.push(FENCE);
        }
    }
    input
}

// -------------------------------------------------------------------------------------
// §3.4 — the lexer
// -------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Eof,
    Var(W),
    Info(W),
    LBrace,
    RBrace,
    Bar,
    Caret,
    Number(i32),
    Flags(W),
    Text(W),
}

/// `wcstol(s, &end, 10)`: leading `iswspace`, an optional sign, decimal digits; answers the
/// value (clamped to the 32-bit `long`) and how many units it consumed (0 when no digit).
fn wcstol(s: &[u16]) -> (i32, usize) {
    let mut i = 0;
    while i < s.len() && is_wspace(s[i]) {
        i += 1;
    }
    let mut neg = false;
    if i < s.len() && (s[i] == 0x2D || s[i] == 0x2B) {
        neg = s[i] == 0x2D;
        i += 1;
    }
    let start = i;
    let mut v: i64 = 0;
    while i < s.len() && (0x30..=0x39).contains(&s[i]) {
        v = (v * 10 + i64::from(s[i] - 0x30)).min(i64::from(i32::MAX) + 1);
        i += 1;
    }
    if i == start {
        return (0, 0);
    }
    let v = if neg { -v } else { v };
    (v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32, i)
}

fn is_ws_tab(c: u16) -> bool {
    c == 0x20 || c == 0x09
}

struct Lexer<'a> {
    input: &'a [u16],
    idx: usize,
}

impl Lexer<'_> {
    /// `IsSpecialChar` (§3.4): `}` and `|` only inside a choice block, `{` and `^` only
    /// outside one.
    fn special(c: u16, in_choice: bool) -> Option<Tok> {
        match (c, in_choice) {
            (0x7D, true) => Some(Tok::RBrace),
            (0x7C, true) => Some(Tok::Bar),
            (0x7B, false) => Some(Tok::LBrace),
            (0x5E, false) => Some(Tok::Caret),
            _ => None,
        }
    }

    /// `IsNumberLabel` (§3.4), never inside a block: `'#' ws* '-'? ws* digit+ ws* ':' ws*`,
    /// matching only when the next character is `U+0001`, `^` or `{`. Answers the
    /// `wcstol(base 10)` value (which may be negative) and the index after the label.
    fn number_label(&self, at: usize) -> Option<(i32, usize)> {
        let s = self.input;
        if s.get(at) != Some(&0x23) {
            return None;
        }
        let mut j = at + 1;
        while j < s.len() && is_ws_tab(s[j]) {
            j += 1;
        }
        if j < s.len() && s[j] == 0x2D {
            j += 1;
        }
        while j < s.len() && is_ws_tab(s[j]) {
            j += 1;
        }
        let digits = j;
        while j < s.len() && (0x30..=0x39).contains(&s[j]) {
            j += 1;
        }
        if j == digits {
            return None;
        }
        while j < s.len() && is_ws_tab(s[j]) {
            j += 1;
        }
        if s.get(j) != Some(&0x3A) {
            return None;
        }
        j += 1;
        while j < s.len() && is_ws_tab(s[j]) {
            j += 1;
        }
        match s.get(j) {
            Some(&FENCE) | Some(&0x5E) | Some(&0x7B) => Some((wcstol(&s[at + 1..j]).0, j)),
            _ => None,
        }
    }

    /// `IsFlagsBlock` (§3.4), only inside a block: `'[' anychar* ']'`. Answers the lexeme —
    /// the characters between, NULs dropped and spaces removed — and the index after the `]`
    /// and any spaces / tabs that follow it.
    fn flags_block(&self, at: usize) -> Option<(W, usize)> {
        let s = self.input;
        if s.get(at) != Some(&0x5B) {
            return None;
        }
        let close = at + 1 + s[at + 1..].iter().position(|&c| c == 0x5D)?;
        let lexeme: W = s[at + 1..close]
            .iter()
            .copied()
            .filter(|&c| c != 0 && c != 0x20)
            .collect();
        let mut j = close + 1;
        while j < s.len() && is_ws_tab(s[j]) {
            j += 1;
        }
        Some((lexeme, j))
    }

    /// `_stringmeta_lex` (§3.4): one token, lexed under the parser's CURRENT block state.
    fn next(&mut self, in_choice: bool) -> Tok {
        let s = self.input;
        let end = s.len();
        if self.idx >= end {
            return Tok::Eof;
        }
        let c = s[self.idx];
        // VAR: everything up to the next fence; both fences consumed.
        if c == FENCE {
            let from = self.idx + 1;
            let to = s[from..]
                .iter()
                .position(|&c| c == FENCE)
                .map_or(end, |k| from + k);
            self.idx = (to + 1).min(end);
            return Tok::Var(s[from..to].to_vec());
        }
        // INFO: `{{`…`}}` (or to the end), outside a block only.
        if !in_choice && c == 0x7B && s.get(self.idx + 1) == Some(&0x7B) {
            let from = self.idx + 2;
            let mut k = from;
            while k < end && !(s[k] == 0x7D && s.get(k + 1) == Some(&0x7D)) && s[k] != 0 {
                k += 1;
            }
            let lexeme = s[from..k].to_vec();
            self.idx = if k + 1 < end && s[k] == 0x7D {
                k + 2
            } else {
                end
            };
            return Tok::Info(lexeme);
        }
        if let Some(t) = Self::special(c, in_choice) {
            self.idx += 1;
            return t;
        }
        if !in_choice {
            if let Some((n, after)) = self.number_label(self.idx) {
                self.idx = after;
                return Tok::Number(n);
            }
        } else if let Some((f, after)) = self.flags_block(self.idx) {
            self.idx = after;
            return Tok::Flags(f);
        }
        // TEXT: the run up to a fence, a special character of this state, a label (outside)
        // or a flags block (inside); `\` + an escapable character is appended whole.
        let mut text = W::new();
        while self.idx < end {
            let c = s[self.idx];
            if c == FENCE || Self::special(c, in_choice).is_some() {
                break;
            }
            if !text.is_empty() {
                if !in_choice && self.number_label(self.idx).is_some() {
                    break;
                }
                if in_choice && self.flags_block(self.idx).is_some() {
                    break;
                }
            }
            if c == 0x5C && s.get(self.idx + 1).copied().is_some_and(is_escape_char) {
                text.push(c);
                text.push(s[self.idx + 1]);
                self.idx += 2;
                continue;
            }
            text.push(c);
            self.idx += 1;
        }
        Tok::Text(text)
    }
}

// -------------------------------------------------------------------------------------
// §3.5 / §3.6 — the grammar and the node tree
// -------------------------------------------------------------------------------------

/// `NodeType` (§3.6, PDB).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeType {
    Text = 2,
    Var = 3,
    ChoiceBlock = 4,
    OutsideVar = 5,
}

/// `Node` (§3.6): the fields the render reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub kind: NodeType,
    pub text: W,
    pub children: Vec<Node>,
    pub id: i32,
    pub force_capital: bool,
    pub flags: W,
}

impl Node {
    fn new(kind: NodeType, text: W) -> Node {
        Node {
            kind,
            text,
            children: Vec::new(),
            id: 0,
            force_capital: false,
            flags: W::new(),
        }
    }
}

/// `r_Var(value, id, capitalize)` (§3.6): the variable node, its flags read off the VALUE —
/// `1` for a whole number `IsNumberSingular` calls singular, `b` for an empty value, or the
/// letters of the value's own trailing `[...]` (`M` / `F` expanded to the player letter
/// pools plus the letter). A `[` with no `]`, or anything but spaces / tabs after the `]`, is
/// `recSyntaxError`.
fn r_var(
    value: &[u16],
    id: i32,
    capitalize: bool,
    lang: Option<&LanguageInfo>,
) -> Result<Node, RenderErrorCode> {
    let mut n = Node::new(NodeType::Var, W::new());
    n.id = id;
    n.force_capital = capitalize;
    match find_unescaped(value, 0x5B) {
        None => {
            n.text = value.to_vec();
            let (num, used) = wcstol(value);
            if used == value.len() && used > 0 && is_number_singular(lang, num) {
                n.flags.push(0x31);
            }
            if value.is_empty() {
                n.flags.push(0x62);
            }
        }
        Some(b) => {
            n.text = value[..b].to_vec();
            trim_end_ws(&mut n.text);
            let e = find_unescaped(value, 0x5D).ok_or(RenderErrorCode::SyntaxError)?;
            if e > b + 1 {
                for &c in &value[b + 1..e] {
                    match c {
                        0x4D => {
                            n.flags.extend(male_letters(lang));
                            n.flags.push(0x4D);
                        }
                        0x46 => {
                            n.flags.extend(female_letters(lang));
                            n.flags.push(0x46);
                        }
                        0x20 => {}
                        c => n.flags.push(c),
                    }
                }
            }
            if value[e + 1..].iter().any(|&c| !is_ws_tab(c)) {
                return Err(RenderErrorCode::SyntaxError);
            }
        }
    }
    Ok(n)
}

/// `stringmeta_parse` with the §3.6 actions (§3.5's grammar — `input : list?`, `item : text
/// | var | choice | info`, `var : NUMBER? '^'? VAR`, `choice : NUMBER? '{' altlist '}'`,
/// `altlist : alt ('|' alt)*`, `alt : text flags?`). Each token is lexed only after the action
/// before it ran, so a choice block is open — and `}` / `|` / `[...]` lex as tokens — from
/// the token after its `{` (§4). Answers the root's children.
fn parse(input: &[u16], lang: Option<&LanguageInfo>) -> Result<Vec<Node>, RenderErrorCode> {
    use RenderErrorCode::SyntaxError;
    let mut lx = Lexer { input, idx: 0 };
    let mut items: Vec<Node> = Vec::new();
    loop {
        match lx.next(false) {
            Tok::Eof => return Ok(items),
            Tok::Text(t) => items.push(Node::new(NodeType::Text, t)),
            Tok::Info(t) => items.push(Node::new(NodeType::OutsideVar, t)),
            Tok::Var(v) => items.push(r_var(&v, 0, false, lang)?),
            Tok::Caret => match lx.next(false) {
                Tok::Var(v) => items.push(r_var(&v, 0, true, lang)?),
                _ => return Err(SyntaxError),
            },
            Tok::Number(n) => match lx.next(false) {
                Tok::Var(v) => items.push(r_var(&v, n, false, lang)?),
                Tok::Caret => match lx.next(false) {
                    Tok::Var(v) => items.push(r_var(&v, n, true, lang)?),
                    _ => return Err(SyntaxError),
                },
                Tok::LBrace => items.push(choice_block(&mut lx, n)?),
                _ => return Err(SyntaxError),
            },
            Tok::LBrace => items.push(choice_block(&mut lx, 0)?),
            _ => return Err(SyntaxError),
        }
    }
}

/// `@1` / `@2` (`ChoiceBlockBegin(n)`) then `altlist '}'`, then
/// `CheckForErrorsInChoiceBlock`: two alternatives with an empty flag string is
/// `recDuplicateChoices`. An alternative is a TEXT and at most one FLAGS, last.
fn choice_block(lx: &mut Lexer<'_>, id: i32) -> Result<Node, RenderErrorCode> {
    use RenderErrorCode::SyntaxError;
    let mut block = Node::new(NodeType::ChoiceBlock, W::new());
    block.id = id;
    loop {
        let Tok::Text(t) = lx.next(true) else {
            return Err(SyntaxError);
        };
        let mut alt = Node::new(NodeType::Text, t);
        let mut next = lx.next(true);
        if let Tok::Flags(f) = next {
            alt.flags = f;
            next = lx.next(true);
        }
        block.children.push(alt);
        match next {
            Tok::Bar => continue,
            Tok::RBrace => break,
            _ => return Err(SyntaxError),
        }
    }
    if block.children.iter().filter(|a| a.flags.is_empty()).count() >= 2 {
        return Err(RenderErrorCode::DuplicateChoices);
    }
    Ok(block)
}

// -------------------------------------------------------------------------------------
// §3.8 — choice scoring
// -------------------------------------------------------------------------------------

/// `GetMatchScore` (§3.8): an unconditioned alternative scores 1; otherwise each test adds 2
/// when it holds — a letter present in the variable's flags, or `!` + a letter absent. A `!`
/// that ends the string tests the terminator, which `wcschr` always finds (no score).
pub fn match_score(var_flags: &[u16], alt_flags: &[u16]) -> u32 {
    if alt_flags.is_empty() {
        return 1;
    }
    let mut score = 0;
    let mut i = 0;
    while i < alt_flags.len() {
        if alt_flags[i] == 0x21 {
            i += 1;
            if let Some(&c) = alt_flags.get(i) {
                if !var_flags.contains(&c) {
                    score += 2;
                }
            }
        } else if var_flags.contains(&alt_flags[i]) {
            score += 2;
        }
        i += 1;
    }
    score
}

/// `ChooseChoice` (§3.8): the highest score wins, a tie goes to the LAST alternative, and a
/// zero score never wins.
pub fn choose_choice<'a>(var_flags: &[u16], alts: &'a [Node]) -> Option<&'a Node> {
    let mut best: i64 = -1;
    let mut chosen = None;
    for alt in alts {
        let s = i64::from(match_score(var_flags, &alt.flags));
        if s >= best && s > 0 {
            best = s;
            chosen = Some(alt);
        }
    }
    chosen
}

// -------------------------------------------------------------------------------------
// §3.7 — RenderNodes
// -------------------------------------------------------------------------------------

/// `TakeValidLetters` (§3.7 pass 3): the flag string's characters that occur in `set`, in
/// the flag string's order.
fn take_valid_letters(flags: &[u16], set: &[u16]) -> W {
    flags.iter().copied().filter(|c| set.contains(c)).collect()
}

/// `RenderNodes` (§3.7): pass 1 buckets and validates (a failure leaves `out` untouched);
/// pass 2 appends (a failure leaves what it had appended); pass 3 the `{{item}}` tail.
fn render_nodes(
    items: &[Node],
    outside_vars: &mut Vec<W>,
    idx: (Option<usize>, Option<usize>, Option<usize>),
    lang: Option<&LanguageInfo>,
) -> Result<W, RenderOutcome> {
    let (pre, mid, post) = idx;
    let vars: Vec<&Node> = items.iter().filter(|n| n.kind == NodeType::Var).collect();
    let mut item_flag = false;
    let mut default_blocks = 0;
    for n in items {
        match n.kind {
            NodeType::OutsideVar => {
                outside_vars.push(n.text.clone());
                if n.text == w("item") {
                    item_flag = true;
                }
            }
            NodeType::ChoiceBlock if n.id == 0 => default_blocks += 1,
            _ => {}
        }
    }
    let flags_at = |k: Option<usize>| k.and_then(|k| vars.get(k)).map(|v| v.flags.clone());
    let (pre_flags, mid_flags, post_flags) = (flags_at(pre), flags_at(mid), flags_at(post));
    for (a, va) in vars.iter().enumerate() {
        if va.id != 0 && vars[a + 1..].iter().any(|vb| vb.id == va.id) {
            return Err(RenderOutcome::Abandoned(RenderErrorCode::DuplicateIds));
        }
    }
    if vars.iter().filter(|v| v.id == 0).count() >= 2 && default_blocks > 0 {
        return Err(RenderOutcome::Abandoned(RenderErrorCode::DuplicateIds));
    }
    // Pass 2 — `out` is cleared here (11.4186 RVA 0x27C61C).
    let mut out = W::new();
    for n in items {
        match n.kind {
            NodeType::Text => out.extend_from_slice(&n.text),
            NodeType::Var => {
                if n.id >= 0 {
                    if n.force_capital {
                        out.extend(capitalize_first_letter(&n.text));
                    } else {
                        out.extend_from_slice(&n.text);
                    }
                }
            }
            NodeType::OutsideVar => {}
            NodeType::ChoiceBlock => {
                let subject = vars.iter().find(|v| v.id == n.id).or_else(|| {
                    (n.id == 0)
                        .then(|| vars.iter().find(|v| v.id == -1))
                        .flatten()
                });
                let Some(subject) = subject else {
                    return Err(RenderOutcome::Partial {
                        out,
                        code: RenderErrorCode::SyntaxError,
                    });
                };
                if let Some(alt) = choose_choice(&subject.flags, &n.children) {
                    out.extend_from_slice(&alt.text);
                }
            }
        }
    }
    // Pass 3 — the treasure-name tail, guarded by `RenderString`'s index test.
    if item_flag && mid.is_some() && (pre.is_some() || post.is_some()) {
        let (tp, tm, ts) = treasure_letters(lang);
        let mut acc = W::new();
        acc.extend(take_valid_letters(&pre_flags.unwrap_or_default(), &tp));
        acc.extend(take_valid_letters(&mid_flags.unwrap_or_default(), &tm));
        acc.extend(take_valid_letters(&post_flags.unwrap_or_default(), &ts));
        out.push(0x5B);
        out.extend(acc);
        out.push(0x5D);
    }
    Ok(out)
}

// -------------------------------------------------------------------------------------
// §3.2 — RenderString
// -------------------------------------------------------------------------------------

/// `StringTableMetaLanguage::RenderString(fragments, values, varNames, out, outsideVars,
/// flags = 1, &err)` (§3.2) — `StringTable::GetString` always passes flags 1, so the trim is
/// on unless the string carries `{{keepspaces}}`. With a `MID`/`NAME` variable and a `PRE` or
/// `POST` one, the PRE / POST values are unescaped before the tokenizer.
pub fn render_string(
    fragments: &[W],
    values: &[W],
    var_names: &[W],
    lang: Option<&LanguageInfo>,
) -> RenderOutcome {
    let index_of = |name: &str| var_names.iter().position(|n| *n == w(name));
    let pre = index_of("PRE");
    let mid = index_of("MID").or_else(|| index_of("NAME"));
    let post = index_of("POST");
    let input = if mid.is_some() && (pre.is_some() || post.is_some()) {
        let mut v = values.to_vec();
        for k in [pre, post].into_iter().flatten() {
            if let Some(x) = v.get_mut(k) {
                *x = unescape_string(x);
            }
        }
        load_tokenizer(fragments, &v)
    } else {
        load_tokenizer(fragments, values)
    };
    let items = match parse(&input, lang) {
        Ok(items) => items,
        Err(code) => return RenderOutcome::Abandoned(code),
    };
    let mut outside_vars = Vec::new();
    match render_nodes(&items, &mut outside_vars, (pre, mid, post), lang) {
        Ok(out) => {
            let out = if outside_vars.iter().any(|v| *v == w("keepspaces")) {
                out
            } else {
                trim_excess_spaces(&out)
            };
            RenderOutcome::Ok { out, outside_vars }
        }
        Err(o) => o,
    }
}

/// `<string table error; token: 0x%08X tableDID: 0x%08X>` (§3.1.1) — what
/// `InqStringInternal` writes into the buffer before it asks the table.
pub fn error_placeholder(string_id: u32, table_id: u32) -> String {
    format!("<string table error; token: 0x{string_id:08X} tableDID: 0x{table_id:08X}>")
}
