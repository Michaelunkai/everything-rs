//! Query language + parallel scan engine.
//!
//! Everything-compatible subset (documented in README):
//!   plain terms (space = AND)         `invoice 2024`
//!   !negation                         `*.tmp !readme`
//!   wildcards * ?                     `*.pdf`
//!   ext:                              `ext:txt;log`
//!   path:                             `path:windows\system32`
//!   size:>10mb  size:<1kb  size:5mb
//!   dm:today|yesterday|thisweek|lastweek|thismonth|thisyear|YYYY[-MM[-DD]]
//!   file: / folder:                   kind filters
//!   case:foo  w:foo  regex:^boot
//! Ranking: exact name < prefix < word-start < substring (lower = better).

use crate::store::Store;
use crate::util::{contains_word_ci, find_ci, wildcard_ci};

// ------------------------------------------------- mini regex (Thompson NFA) ----

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Lit(char),
    Any,
    Class {
        neg: bool,
        chars: Vec<char>,
        ranges: Vec<(char, char)>,
    },
    Bol,
    Eol,
}

#[derive(Clone, Debug)]
enum Ast {
    Tok(Tok),
    Cat(Vec<Ast>),
    Alt(Vec<Ast>),
    Opt(Box<Ast>),
    Star(Box<Ast>),
    Plus(Box<Ast>),
}

#[derive(Clone, Debug)]
enum Inst {
    Tok(Tok),
    Split(usize, usize),
    Jmp(usize),
    Match,
}

/// Linear-time regex (Thompson NFA simulation). No pathological backtracking,
/// therefore no step budget is needed. Supports: literals, `.`, `[...]` with
/// ranges + negation, `(...)`, `|`, `*`, `+`, `?`, `^`, `$`, `\d \w \s \. \\`…
pub struct MiniRegex {
    prog: Vec<Inst>,
    anchored_start: bool,
    ci: bool,
}

impl MiniRegex {
    pub fn new(pat: &str, ci: bool) -> Option<MiniRegex> {
        let cs: Vec<char> = pat.chars().collect();
        let mut i = 0usize;
        let ast = parse_alt(&cs, &mut i)?;
        if i != cs.len() {
            return None; // trailing garbage (e.g. unbalanced ')')
        }
        let anchored_start =
            matches!(&ast, Ast::Cat(v) if matches!(v.first(), Some(Ast::Tok(Tok::Bol))));
        let lowered = if ci { lowercase_ast(ast) } else { ast };
        let mut prog = Vec::new();
        compile(&lowered, &mut prog);
        prog.push(Inst::Match);
        Some(MiniRegex {
            prog,
            anchored_start,
            ci,
        })
    }

    /// Unanchored substring search by default (like Everything's regex mode).
    pub fn is_match(&self, s: &str) -> bool {
        let hay: Vec<char> = if self.ci {
            s.to_lowercase().chars().collect()
        } else {
            s.chars().collect()
        };
        run(&self.prog, &hay, self.anchored_start)
    }
}

fn lowercase_ast(a: Ast) -> Ast {
    match a {
        Ast::Tok(Tok::Lit(c)) => Ast::Tok(Tok::Lit(c.to_lowercase().next().unwrap_or(c))),
        Ast::Tok(t) => Ast::Tok(t),
        Ast::Cat(v) => Ast::Cat(v.into_iter().map(lowercase_ast).collect()),
        Ast::Alt(v) => Ast::Alt(v.into_iter().map(lowercase_ast).collect()),
        Ast::Opt(b) => Ast::Opt(Box::new(lowercase_ast(*b))),
        Ast::Star(b) => Ast::Star(Box::new(lowercase_ast(*b))),
        Ast::Plus(b) => Ast::Plus(Box::new(lowercase_ast(*b))),
    }
}

fn class_digit() -> Tok {
    Tok::Class {
        neg: false,
        chars: vec![],
        ranges: vec![('0', '9')],
    }
}
fn class_word() -> Tok {
    Tok::Class {
        neg: false,
        chars: vec!['_'],
        ranges: vec![('a', 'z'), ('0', '9')],
    }
}
fn class_space() -> Tok {
    Tok::Class {
        neg: false,
        chars: vec![' ', '\t'],
        ranges: vec![],
    }
}

fn parse_alt(cs: &[char], i: &mut usize) -> Option<Ast> {
    let mut alts = vec![parse_seq(cs, i)?];
    while *i < cs.len() && cs[*i] == '|' {
        *i += 1;
        alts.push(parse_seq(cs, i)?);
    }
    Some(if alts.len() == 1 {
        alts.pop().unwrap()
    } else {
        Ast::Alt(alts)
    })
}

fn parse_seq(cs: &[char], i: &mut usize) -> Option<Ast> {
    let mut items = Vec::new();
    while *i < cs.len() && cs[*i] != '|' && cs[*i] != ')' {
        let atom = parse_atom(cs, i)?;
        let ast = match cs.get(*i) {
            Some('*') => {
                *i += 1;
                Ast::Star(Box::new(atom))
            }
            Some('+') => {
                *i += 1;
                Ast::Plus(Box::new(atom))
            }
            Some('?') => {
                *i += 1;
                Ast::Opt(Box::new(atom))
            }
            _ => atom,
        };
        items.push(ast);
    }
    Some(match items.len() {
        0 => Ast::Cat(vec![]), // empty match
        1 => items.pop().unwrap(),
        _ => Ast::Cat(items),
    })
}

fn parse_atom(cs: &[char], i: &mut usize) -> Option<Ast> {
    let c = *cs.get(*i)?;
    match c {
        '.' => {
            *i += 1;
            Some(Ast::Tok(Tok::Any))
        }
        '^' => {
            *i += 1;
            Some(Ast::Tok(Tok::Bol))
        }
        '$' => {
            *i += 1;
            Some(Ast::Tok(Tok::Eol))
        }
        '(' => {
            *i += 1;
            let inner = parse_alt(cs, i)?;
            if cs.get(*i) != Some(&')') {
                return None;
            }
            *i += 1;
            Some(inner)
        }
        ')' => None, // handled by caller
        '[' => {
            *i += 1;
            let mut neg = false;
            // '^' (regex) or '!' (glob/fnmatch style) both negate the class
            if cs.get(*i) == Some(&'^') || cs.get(*i) == Some(&'!') {
                neg = true;
                *i += 1;
            }
            let mut chars = Vec::new();
            let mut ranges = Vec::new();
            let mut first = true;
            while *i < cs.len() && (cs[*i] != ']' || first) {
                first = false;
                let a = if cs[*i] == '\\' && *i + 1 < cs.len() {
                    *i += 1;
                    cs[*i]
                } else {
                    cs[*i]
                };
                *i += 1;
                if *i + 1 < cs.len() && cs[*i] == '-' && cs[*i + 1] != ']' {
                    *i += 1;
                    let b = if cs[*i] == '\\' && *i + 1 < cs.len() {
                        *i += 1;
                        cs[*i]
                    } else {
                        cs[*i]
                    };
                    *i += 1;
                    if b < a {
                        return None;
                    }
                    ranges.push((a, b));
                } else {
                    chars.push(a);
                }
            }
            if cs.get(*i) != Some(&']') {
                return None; // unterminated class
            }
            *i += 1;
            Some(Ast::Tok(Tok::Class { neg, chars, ranges }))
        }
        '\\' => {
            *i += 1;
            let e = *cs.get(*i)?;
            *i += 1;
            Some(Ast::Tok(match e {
                'd' => class_digit(),
                'w' => class_word(),
                's' => class_space(),
                'n' => Tok::Lit('\n'),
                't' => Tok::Lit('\t'),
                other => Tok::Lit(other),
            }))
        }
        lit => {
            *i += 1;
            Some(Ast::Tok(Tok::Lit(lit)))
        }
    }
}

fn compile(a: &Ast, prog: &mut Vec<Inst>) {
    match a {
        Ast::Tok(t) => prog.push(Inst::Tok(t.clone())),
        Ast::Cat(v) => {
            for x in v {
                compile(x, prog);
            }
        }
        Ast::Alt(alts) => {
            // chain of splits
            let mut jmp_ends = Vec::new();
            for (n, alt) in alts.iter().enumerate() {
                if n + 1 == alts.len() {
                    compile(alt, prog);
                } else {
                    let split_at = prog.len();
                    prog.push(Inst::Split(0, 0)); // patched below
                    let body_start = prog.len();
                    compile(alt, prog);
                    jmp_ends.push(prog.len());
                    prog.push(Inst::Jmp(0)); // patched after
                    let after = prog.len();
                    prog[split_at] = Inst::Split(body_start, after);
                }
            }
            let end = prog.len();
            for j in jmp_ends {
                prog[j] = Inst::Jmp(end);
            }
        }
        Ast::Opt(b) => {
            let split_at = prog.len();
            prog.push(Inst::Split(0, 0));
            let body = prog.len();
            compile(b, prog);
            let after = prog.len();
            prog[split_at] = Inst::Split(body, after);
        }
        Ast::Star(b) => {
            let l1 = prog.len();
            prog.push(Inst::Split(0, 0));
            let body = prog.len();
            compile(b, prog);
            prog.push(Inst::Jmp(l1));
            let after = prog.len();
            prog[l1] = Inst::Split(body, after);
        }
        Ast::Plus(b) => {
            let l1 = prog.len();
            compile(b, prog);
            let split_at = prog.len();
            prog.push(Inst::Split(0, 0));
            let after = prog.len();
            prog[split_at] = Inst::Split(l1, after);
        }
    }
}

fn tok_match_char(t: &Tok, c: char) -> bool {
    match t {
        Tok::Lit(l) => *l == c,
        Tok::Any => true,
        Tok::Class { neg, chars, ranges } => {
            let inside = chars.contains(&c) || ranges.iter().any(|(a, b)| c >= *a && c <= *b);
            inside != *neg
        }
        Tok::Bol | Tok::Eol => false,
    }
}

/// Add a thread (pc) plus everything reachable by epsilon moves.
/// Bol/Eol are zero-width, resolved here with the current position.
fn add_thread(prog: &[Inst], list: &mut Vec<usize>, pc: usize, pos: usize, len: usize) {
    if list.contains(&pc) {
        return;
    }
    list.push(pc);
    match &prog[pc] {
        Inst::Split(a, b) => {
            add_thread(prog, list, *a, pos, len);
            add_thread(prog, list, *b, pos, len);
        }
        Inst::Jmp(a) => add_thread(prog, list, *a, pos, len),
        Inst::Tok(Tok::Bol) => {
            if pos == 0 {
                add_thread(prog, list, pc + 1, pos, len);
            }
        }
        Inst::Tok(Tok::Eol) => {
            if pos == len {
                add_thread(prog, list, pc + 1, pos, len);
            }
        }
        _ => {}
    }
}

fn run(prog: &[Inst], hay: &[char], anchored: bool) -> bool {
    let len = hay.len();
    let mut clist: Vec<usize> = Vec::new();
    let mut nlist: Vec<usize> = Vec::new();
    add_thread(prog, &mut clist, 0, 0, len);
    let mut pos = 0usize;
    loop {
        if !anchored && pos <= len && pos > 0 {
            add_thread(prog, &mut clist, 0, pos, len); // unanchored: new start
        }
        nlist.clear();
        let mut k = 0;
        while k < clist.len() {
            let pc = clist[k];
            k += 1;
            match &prog[pc] {
                Inst::Match => return true,
                Inst::Tok(t) => {
                    if pos < len && tok_match_char(t, hay[pos]) {
                        add_thread(prog, &mut nlist, pc + 1, pos + 1, len);
                    }
                }
                _ => {}
            }
        }
        if pos >= len {
            return false;
        }
        std::mem::swap(&mut clist, &mut nlist);
        pos += 1;
    }
}

// ---------------------------------------------------------------- query ----

#[derive(Clone, Debug, PartialEq)]
pub enum SizeOp {
    Gt,
    Lt,
    Eq,
}

const DAY_FT: u64 = 86_400 * 10_000_000; // one day in FILETIME units

#[derive(Clone, Debug)]
pub struct Term {
    pub text: String,
    pub negated: bool,
    pub whole_word: bool,
    pub case_sensitive: bool,
    pub is_regex: bool,
    pub has_wildcard: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Filters {
    pub exts: Vec<String>,
    pub path_subs: Vec<String>,
    pub size: Option<(SizeOp, u64)>,
    pub size_max: Option<u64>,
    pub dm_min: Option<u64>,
    pub dm_max: Option<u64>,
    pub only_files: bool,
    pub only_dirs: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Query {
    pub terms: Vec<Term>,
    pub filters: Filters,
    pub empty: bool,
}

/// Parse "12", "12kb", "1.5MB", "2gb" into bytes.
pub fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let lower = s.to_lowercase();
    let (num, mult): (&str, u64) = if let Some(x) = lower.strip_suffix("tb") {
        (x, 1 << 40)
    } else if let Some(x) = lower.strip_suffix("gb") {
        (x, 1 << 30)
    } else if let Some(x) = lower.strip_suffix("mb") {
        (x, 1 << 20)
    } else if let Some(x) = lower.strip_suffix("kb") {
        (x, 1 << 10)
    } else if let Some(x) = lower.strip_suffix('t') {
        (x, 1 << 40)
    } else if let Some(x) = lower.strip_suffix('g') {
        (x, 1 << 30)
    } else if let Some(x) = lower.strip_suffix('m') {
        (x, 1 << 20)
    } else if let Some(x) = lower.strip_suffix('k') {
        (x, 1 << 10)
    } else {
        (lower.as_str(), 1)
    };
    let v: f64 = num.trim().parse().ok()?;
    if v < 0.0 {
        return None;
    }
    Some((v * mult as f64) as u64)
}

fn dm_bounds(spec: &str) -> Option<(u64, u64)> {
    use crate::util::{civil_from_days, days_from_civil, local_today_filetime};
    let l = spec.to_lowercase();
    if !l.contains('-')
        && !l
            .chars()
            .all(|c| c.is_ascii_alphabetic() || c.is_ascii_digit())
    {
        return None;
    }
    if l.chars().all(|c| c.is_ascii_alphabetic()) {
        let today0 = local_today_filetime();
        return Some(match l.as_str() {
            "today" => (today0, today0 + DAY_FT),
            "yesterday" => (today0 - DAY_FT, today0),
            "thisweek" => (today0.saturating_sub(6 * DAY_FT), u64::MAX),
            "lastweek" => (
                today0.saturating_sub(13 * DAY_FT),
                today0.saturating_sub(6 * DAY_FT),
            ),
            "thismonth" => (today0.saturating_sub(29 * DAY_FT), u64::MAX),
            "thisyear" => (today0.saturating_sub(364 * DAY_FT), u64::MAX),
            _ => return None,
        });
    }
    let parts: Vec<i64> = spec
        .split('-')
        .map(|p| p.parse::<i64>().ok())
        .collect::<Option<_>>()?;
    let (y, mo, dd) = match parts.len() {
        1 => (parts[0], 1, 1),
        2 => (parts[0], parts[1], 1),
        3 => (parts[0], parts[1], parts[2]),
        _ => return None,
    };
    if !(1..=12).contains(&mo) || !(1..=31).contains(&dd) || y < 1601 {
        return None;
    }
    let to_ft = |days: i64| ((days * 86_400 + 11_644_473_600) as u64).saturating_mul(10_000_000);
    let start = to_ft(days_from_civil(y, mo as u32, dd as u32));
    let next = to_ft(days_from_civil(y, mo as u32, dd as u32) + 1);
    let (ny, nm, nd) = civil_from_days(days_from_civil(y, mo as u32, dd as u32) + 1);
    let _ = (ny, nm, nd);
    Some((start, next))
}

pub fn parse_query(q: &str) -> Query {
    let mut out = Query::default();
    let mut pending_case = false;
    let mut pending_word = false;
    let mut pending_regex = false;
    for t in q.split_whitespace() {
        if t.is_empty() {
            continue;
        }
        let mut standalone_modifier = false;
        if t.eq_ignore_ascii_case("case:") {
            pending_case = true;
            standalone_modifier = true;
        } else if t.eq_ignore_ascii_case("w:") || t.eq_ignore_ascii_case("wholeword:") {
            pending_word = true;
            standalone_modifier = true;
        } else if t.eq_ignore_ascii_case("regex:") {
            pending_regex = true;
            standalone_modifier = true;
        } else if let Some(v) = t.strip_prefix("ext:") {
            for e in v.split(';').filter(|s| !s.is_empty()) {
                out.filters
                    .exts
                    .push(e.trim_start_matches('.').to_lowercase());
            }
        } else if let Some(v) = t.strip_prefix("path:") {
            if !v.is_empty() {
                out.filters.path_subs.push(v.to_lowercase());
            }
        } else if let Some(v) = t.strip_prefix("size:") {
            if let Some((op, n)) = parse_sizecmp(v) {
                match op {
                    SizeOp::Gt => out.filters.size = Some((SizeOp::Gt, n)),
                    SizeOp::Lt => out.filters.size = Some((SizeOp::Lt, n)),
                    SizeOp::Eq => {
                        out.filters.size = Some((SizeOp::Gt, n.saturating_sub(1)));
                        out.filters.size_max = Some(n + 1);
                    }
                }
            }
        } else if let Some(v) = t.strip_prefix("dm:") {
            if let Some((lo, hi)) = dm_bounds(v) {
                out.filters.dm_min = Some(lo);
                out.filters.dm_max = Some(hi);
            }
        } else if t.eq_ignore_ascii_case("file:") {
            out.filters.only_files = true;
        } else if t.eq_ignore_ascii_case("folder:") || t.eq_ignore_ascii_case("dir:") {
            out.filters.only_dirs = true;
        } else {
            // attached modifiers: case:foo  w:foo  wholeword:foo  regex:^foo
            // (also stackable: case:regex:boot, and ! negation in front)
            let negated = t.starts_with('!');
            let mut text = t.trim_start_matches('!').to_string();
            let mut cs = pending_case;
            let mut ww = pending_word;
            let mut rx = pending_regex;
            loop {
                if let Some(rest) = text.strip_prefix("case:") {
                    cs = true;
                    text = rest.to_string();
                } else if let Some(rest) = text.strip_prefix("wholeword:") {
                    ww = true;
                    text = rest.to_string();
                } else if let Some(rest) = text.strip_prefix("w:") {
                    ww = true;
                    text = rest.to_string();
                } else if let Some(rest) = text.strip_prefix("regex:") {
                    rx = true;
                    text = rest.to_string();
                } else {
                    break;
                }
            }
            if !text.is_empty() {
                out.terms.push(Term {
                    has_wildcard: text.contains('*') || text.contains('?'),
                    is_regex: rx,
                    case_sensitive: cs,
                    whole_word: ww,
                    negated,
                    text,
                });
            }
        }
        if !standalone_modifier {
            pending_case = false;
            pending_word = false;
            pending_regex = false;
        }
    }
    out.empty = out.terms.is_empty()
        && out.filters.exts.is_empty()
        && out.filters.path_subs.is_empty()
        && out.filters.size.is_none()
        && out.filters.size_max.is_none()
        && out.filters.dm_min.is_none()
        && !out.filters.only_files
        && !out.filters.only_dirs;
    out
}

fn parse_sizecmp(v: &str) -> Option<(SizeOp, u64)> {
    let v = v.trim();
    if let Some(n) = v.strip_prefix('>') {
        return parse_size(n).map(|x| (SizeOp::Gt, x));
    }
    if let Some(n) = v.strip_prefix('<') {
        return parse_size(n).map(|x| (SizeOp::Lt, x));
    }
    parse_size(v).map(|x| (SizeOp::Eq, x))
}

/// Rank one term against the entry (0 exact … 3 substring), None = no match.
#[inline]
fn term_rank(term: &Term, name: &str, lc: &str) -> Option<u8> {
    let (hay, needle): (&str, String) = if term.case_sensitive {
        (name, term.text.clone())
    } else {
        (lc, term.text.to_lowercase())
    };
    if term.has_wildcard {
        return if wildcard_ci(hay, &needle) {
            Some(2)
        } else {
            None
        };
    }
    if term.whole_word {
        return if contains_word_ci(hay, &needle) {
            Some(2)
        } else {
            None
        };
    }
    if hay == needle {
        return Some(0);
    }
    if hay.starts_with(&needle) {
        return Some(1);
    }
    match find_ci(hay, &needle) {
        Some(0) => Some(1),
        Some(i) => {
            let prev_sep = hay[..i]
                .chars()
                .next_back()
                .map(|c| !(c.is_alphanumeric() || c == '_' || c == '-'))
                .unwrap_or(true);
            Some(if prev_sep { 2 } else { 3 })
        }
        None => None,
    }
}

pub struct SearchHit {
    pub idx: u32,
    pub rank: u8,
}

/// Parallel scan of the whole store. Empty query -> None.
pub fn search(store: &Store, q: &Query) -> Option<Vec<SearchHit>> {
    if q.empty {
        return None;
    }
    let n = store.entries.len();
    if n == 0 {
        return Some(Vec::new());
    }
    let regexes: Vec<Option<std::sync::Arc<MiniRegex>>> = q
        .terms
        .iter()
        .map(|t| {
            if t.is_regex {
                MiniRegex::new(&t.text, !t.case_sensitive).map(std::sync::Arc::new)
            } else {
                None
            }
        })
        .collect();

    let threads = std::thread::available_parallelism()
        .map(|t| t.get())
        .unwrap_or(4)
        .clamp(1, 16);
    let chunk = (n + threads - 1) / threads;
    let hits = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for t in 0..threads {
            let start = t * chunk;
            let end = ((t + 1) * chunk).min(n);
            let rx = &regexes;
            handles.push(scope.spawn(move || {
                let mut local: Vec<SearchHit> = Vec::new();
                for i in start..end {
                    if let Some(rank) = matches_entry(store, q, rx, i as u32) {
                        local.push(SearchHit {
                            idx: i as u32,
                            rank,
                        });
                    }
                }
                local
            }));
        }
        let mut hits = Vec::new();
        for h in handles {
            if let Ok(mut l) = h.join() {
                hits.append(&mut l);
            }
        }
        hits
    });
    Some(hits)
}

fn matches_entry(
    store: &Store,
    q: &Query,
    regexes: &[Option<std::sync::Arc<MiniRegex>>],
    idx: u32,
) -> Option<u8> {
    let e = &store.entries[idx as usize];
    if q.filters.only_files && e.is_dir() {
        return None;
    }
    if q.filters.only_dirs && !e.is_dir() {
        return None;
    }
    if !q.filters.exts.is_empty() {
        let ext = e
            .name
            .rfind('.')
            .filter(|&p| p + 1 < e.name.len())
            .map(|p| e.name[p + 1..].to_lowercase())
            .unwrap_or_default();
        if !q.filters.exts.iter().any(|x| *x == ext) {
            return None;
        }
    }
    if !q.filters.path_subs.is_empty() {
        let p = store.path_of_nocache(idx).to_lowercase();
        if !q.filters.path_subs.iter().all(|s| p.contains(s.as_str())) {
            return None;
        }
    }
    let mut rank_sum = 0u16;
    let mut any_pos = false;
    let all_neg = q.terms.iter().all(|t| t.negated) && !q.terms.is_empty();
    let has_filters = !q.filters.exts.is_empty()
        || !q.filters.path_subs.is_empty()
        || q.filters.size.is_some()
        || q.filters.size_max.is_some()
        || q.filters.dm_min.is_some()
        || q.filters.only_files
        || q.filters.only_dirs;
    for (ti, t) in q.terms.iter().enumerate() {
        if t.is_regex {
            if let Some(re) = regexes[ti].as_ref() {
                let hit = re.is_match(&e.name);
                if hit == t.negated {
                    return None;
                }
                any_pos = any_pos || !t.negated;
                rank_sum += 3;
                continue;
            }
            // bad regex: fall through as literal
        }
        match term_rank(t, &e.name, &e.lc) {
            Some(r) if !t.negated => {
                rank_sum += r as u16;
                any_pos = true;
            }
            None if t.negated => {}
            _ => return None,
        }
    }
    if !any_pos && !all_neg && !has_filters {
        return None;
    }
    Some(if all_neg { 3 } else { rank_sum.min(255) as u8 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_terms_and_filters() {
        let q = parse_query("invoice ext:pdf;csv path:downloads !temp size:>10mb dm:today file:");
        assert_eq!(q.terms.len(), 2);
        assert!(q.terms[1].negated);
        assert_eq!(q.filters.exts, vec!["pdf", "csv"]);
        assert_eq!(q.filters.path_subs, vec!["downloads"]);
        assert_eq!(q.filters.size, Some((SizeOp::Gt, 10 * 1024 * 1024)));
        assert!(q.filters.dm_min.is_some());
        assert!(q.filters.only_files);
        assert!(!q.empty);
    }

    #[test]
    fn prefix_modifiers() {
        let q = parse_query("case:Kernel32 w:Panic regex:^boot");
        assert!(q.terms[0].case_sensitive);
        assert!(q.terms[1].whole_word);
        assert!(q.terms[2].is_regex);
        assert_eq!(q.terms[2].text, "^boot");
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size("12"), Some(12));
        assert_eq!(parse_size("1kb"), Some(1024));
        assert_eq!(parse_size("1.5mb"), Some(1_572_864));
        assert_eq!(parse_size("2GB"), Some(2 << 30));
        assert_eq!(parse_size("bogus"), None);
    }

    #[test]
    fn regex_basics() {
        let re = MiniRegex::new("^boot.*\\.sys$", true).unwrap();
        assert!(re.is_match("bootmgr.sys"));
        assert!(re.is_match("BOOTX64.SYS"));
        assert!(!re.is_match("reboot.exe"));
        assert!(MiniRegex::new("colou?r", true)
            .unwrap()
            .is_match("my colour file"));
        assert!(MiniRegex::new("(cat|dog)s?", true)
            .unwrap()
            .is_match("hotdog stand"));
        assert!(MiniRegex::new("[a-c]x[!a-c]", true)
            .unwrap()
            .is_match("bxf"));
        assert!(MiniRegex::new("[unclosed", true).is_none());
        assert!(MiniRegex::new("(a|b", true).is_none());
        let cs = MiniRegex::new("ABC", false).unwrap();
        assert!(cs.is_match("xxABCxx"));
        assert!(!cs.is_match("abc"));
        assert!(MiniRegex::new("", true).unwrap().is_match("anything"));
    }

    #[test]
    fn regex_no_hang() {
        let re = MiniRegex::new("a*a*a*a*a*a*a*a*b", false).unwrap();
        let start = std::time::Instant::now();
        let r = re.is_match("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaac");
        assert!(!r);
        assert!(start.elapsed().as_millis() < 800, "NFA is linear");
    }

    #[test]
    fn dm_bounds_dates() {
        let (lo, hi) = dm_bounds("2026-01-02").unwrap();
        assert!(lo < hi);
        assert_eq!(dm_bounds("not-a-date"), None);
        assert!(dm_bounds("thisweek").is_some());
    }

    #[test]
    fn empty_query_detection() {
        assert!(parse_query("").empty);
        assert!(parse_query("   ").empty);
        assert!(!parse_query("x").empty);
        assert!(!parse_query("ext:txt").empty);
    }
}
