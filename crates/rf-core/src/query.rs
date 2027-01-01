//! Unified query AST for filtering the open folder and searching subfolders or indexed drives.
//!
//! Parses Everything-style macros alongside plain text, wildcards (`*`, `?`), `;` lists and `re:`
//! regular expressions:
//! - `ext:pdf,docx` / `ext:pdf;docx` / `-ext:lnk` (compound extensions like `tar.gz` supported)
//! - `kind:image` / `-kind:video` (kept unexpanded in [`Query`] so the UI never turns one word into 20 extensions)
//! - `size:>10mb`, `size:<=100kb`, `size:1mb..10mb`, `size:tiny|small|medium|large|huge`
//! - `dm:24h|7d|30d|90d|1y|YYYY-MM-DD|>=YYYY-MM-DD|YYYY-MM-DD..YYYY-MM-DD` (and `dc:` for created date)
//! - `tag:Work`, `tag:"To Do"`, `-tag:Archive`, `alltags:`, `untagged:` (`tag:none`)
//! - `file:` (`nofolders:`, `type:file`), `folder:` (`type:folder`)
//!
//! Any macro whose value is empty or unrecognized stays in `text` so a half-typed filter still matches
//! normally instead of hiding everything.

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use chrono::{Datelike, NaiveDate, TimeZone, Utc};
use regex::Regex;
use unicode_normalization::UnicodeNormalization as _;

use crate::Entry;
use crate::entry::{contains_folded, fold_case, matches_folded, regex_query};
use crate::namefilter::NameFilter;

const DAY_MS: i64 = 86_400_000;
const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
const GIB: u64 = 1024 * MIB;
const TIB: u64 = 1024 * GIB;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SizePreset {
    Tiny,
    Small,
    Medium,
    Large,
    Huge,
}

impl SizePreset {
    pub const ALL: [Self; 5] = [Self::Tiny, Self::Small, Self::Medium, Self::Large, Self::Huge];

    pub fn range(self) -> (u64, u64) {
        match self {
            Self::Tiny => (0, 100 * KIB - 1),
            Self::Small => (100 * KIB, MIB - 1),
            Self::Medium => (MIB, 10 * MIB - 1),
            Self::Large => (10 * MIB, 100 * MIB),
            Self::Huge => (100 * MIB + 1, u64::MAX),
        }
    }

    pub fn token(self) -> &'static str {
        match self {
            Self::Tiny => "tiny",
            Self::Small => "small",
            Self::Medium => "medium",
            Self::Large => "large",
            Self::Huge => "huge",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "tiny" => Some(Self::Tiny),
            "small" => Some(Self::Small),
            "medium" | "med" => Some(Self::Medium),
            "large" | "big" => Some(Self::Large),
            "huge" | "gigantic" => Some(Self::Huge),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SizeSpec {
    Preset(SizePreset),
    Lt(u64),
    Le(u64),
    Gt(u64),
    Ge(u64),
    Eq(u64),
    Range(u64, u64),
}

impl SizeSpec {
    pub fn matches(self, size: u64) -> bool {
        match self {
            Self::Preset(p) => {
                let (lo, hi) = p.range();
                (lo..=hi).contains(&size)
            }
            Self::Lt(n) => size < n,
            Self::Le(n) => size <= n,
            Self::Gt(n) => size > n,
            Self::Ge(n) => size >= n,
            Self::Eq(n) => size == n,
            Self::Range(lo, hi) => (lo..=hi).contains(&size),
        }
    }

    pub fn to_syntax(self) -> String {
        match self {
            Self::Preset(p) => format!("size:{}", p.token()),
            Self::Lt(n) => format!("size:<{}", format_size_token(n)),
            Self::Le(n) => format!("size:<={}", format_size_token(n)),
            Self::Gt(n) => format!("size:>{}", format_size_token(n)),
            Self::Ge(n) => format!("size:>={}", format_size_token(n)),
            Self::Eq(n) => format!("size:{}", format_size_token(n)),
            Self::Range(lo, hi) => format!("size:{}..{}", format_size_token(lo), format_size_token(hi)),
        }
    }

    fn to_aqs(self) -> String {
        match self {
            Self::Preset(p) => {
                let (lo, hi) = p.range();
                if hi == u64::MAX {
                    format!("System.Size:>={lo}")
                } else {
                    format!("System.Size:{lo}..{hi}")
                }
            }
            Self::Lt(n) => format!("System.Size:<{n}"),
            Self::Le(n) => format!("System.Size:<={n}"),
            Self::Gt(n) => format!("System.Size:>{n}"),
            Self::Ge(n) => format!("System.Size:>={n}"),
            Self::Eq(n) => format!("System.Size:={n}"),
            Self::Range(lo, hi) => format!("System.Size:{lo}..{hi}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DatePreset {
    Day,
    Week,
    Month,
    Quarter,
    Year,
}

impl DatePreset {
    pub const ALL: [Self; 5] = [Self::Day, Self::Week, Self::Month, Self::Quarter, Self::Year];

    pub fn span_ms(self) -> i64 {
        match self {
            Self::Day => DAY_MS,
            Self::Week => 7 * DAY_MS,
            Self::Month => 30 * DAY_MS,
            Self::Quarter => 90 * DAY_MS,
            Self::Year => 365 * DAY_MS,
        }
    }

    pub fn token(self) -> &'static str {
        match self {
            Self::Day => "24h",
            Self::Week => "7d",
            Self::Month => "30d",
            Self::Quarter => "90d",
            Self::Year => "1y",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "24h" | "1d" | "day" | "today" | "bugün" => Some(Self::Day),
            "7d" | "1w" | "week" | "thisweek" | "lastweek" => Some(Self::Week),
            "30d" | "1m" | "month" | "thismonth" | "lastmonth" => Some(Self::Month),
            "90d" | "3m" | "quarter" => Some(Self::Quarter),
            "365d" | "1y" | "year" | "thisyear" | "lastyear" => Some(Self::Year),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateFilter {
    Preset(DatePreset),
    Since(i64),
    Before(i64),
    Range(i64, i64),
}

impl DateFilter {
    pub fn matches(self, ts_ms: i64, anchor_ms: i64) -> bool {
        match self {
            Self::Preset(p) => ts_ms >= anchor_ms - p.span_ms(),
            Self::Since(lo) => ts_ms >= lo,
            Self::Before(hi) => ts_ms <= hi,
            Self::Range(lo, hi) => ts_ms >= lo && ts_ms <= hi,
        }
    }

    pub fn to_syntax(self, key: &str) -> String {
        match self {
            Self::Preset(p) => format!("{key}:{}", p.token()),
            Self::Since(ms) => format!("{key}:>={}", fmt_date(ms)),
            Self::Before(ms) => format!("{key}:<={}", fmt_date(ms)),
            Self::Range(lo, hi) => format!("{key}:{}..{}", fmt_date(lo), fmt_date(hi)),
        }
    }

    fn to_aqs(self, prop: &str, anchor_ms: i64) -> String {
        match self {
            Self::Preset(p) => format!("{prop}:>={}", fmt_date(anchor_ms - p.span_ms())),
            Self::Since(ms) => format!("{prop}:>={}", fmt_date(ms)),
            Self::Before(ms) => format!("{prop}:<={}", fmt_date(ms)),
            Self::Range(lo, hi) => format!("{prop}:{}..{}", fmt_date(lo), fmt_date(hi)),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EntryFilter {
    #[default]
    Any,
    FilesOnly,
    FoldersOnly,
}

/// One removable structured chip produced from a [`Query`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PillKind {
    Kind(String, bool),
    Ext(String, bool),
    Size(SizeSpec),
    Modified(DateFilter),
    Created(DateFilter),
    Tag(String, bool),
    AllTags,
    Untagged,
    Entry(EntryFilter),
}

/// Parsed unified query holding plain text alongside structured filters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub text: String,
    pub exts: BTreeSet<String>,
    pub not_exts: BTreeSet<String>,
    pub kinds: Vec<String>,
    pub not_kinds: Vec<String>,
    pub sizes: Vec<SizeSpec>,
    pub modified: Option<DateFilter>,
    pub created: Option<DateFilter>,
    pub tags: Vec<String>,
    pub not_tags: Vec<String>,
    pub all_tags: bool,
    pub untagged: bool,
    pub entry: EntryFilter,
}

impl Query {
    /// Parses `input` using canonical English kind names only (callers with localized aliases use [`Self::parse_with`]).
    pub fn parse(input: &str) -> Self {
        Self::parse_with(input, &default_kind_canon)
    }

    /// Parses `input`, mapping localized or synonym kind names through `kind_canon`.
    pub fn parse_with(input: &str, kind_canon: &dyn Fn(&str) -> Option<&'static str>) -> Self {
        let mut q = Query::default();
        let mut text_parts: Vec<String> = Vec::new();
        for token in split_tokens(input) {
            if !q.take_macro(token, kind_canon) {
                text_parts.push(token.to_string());
            }
        }
        q.text = text_parts.join(" ");
        q
    }

    fn take_macro(&mut self, raw: &str, kind_canon: &dyn Fn(&str) -> Option<&'static str>) -> bool {
        let (neg, word) = match raw.strip_prefix('-') {
            Some(rest) if !rest.is_empty() => (true, rest),
            _ => (false, raw),
        };
        let Some((key_raw, val_raw)) = word.split_once(':') else { return false };
        let key = key_raw.to_lowercase();
        let val = val_raw.trim_start_matches('=');
        let unquoted = strip_quotes(val);
        let val_low = unquoted.to_lowercase();

        match key.as_str() {
            "ext" => {
                if unquoted.trim_matches(['.', ',', ';']).is_empty() {
                    return false;
                }
                let target = if neg { &mut self.not_exts } else { &mut self.exts };
                for part in unquoted.split([',', ';']) {
                    let e = normalize_ext(part);
                    if !e.is_empty() {
                        target.insert(e);
                    }
                }
                true
            }
            "kind" | "type" | "tür" | "tur" | "art" | "typ" | "tipo" | "clase" | "genre" | "soort" | "rodzaj" | "вид" | "тип" | "نوع" => {
                if val_low.is_empty() {
                    return false;
                }
                if !neg && matches!(val_low.as_str(), "file" | "files" | "dosya") {
                    self.entry = EntryFilter::FilesOnly;
                    return true;
                }
                if !neg && matches!(val_low.as_str(), "folder" | "folders" | "dir" | "dirs" | "directory" | "klasör" | "klasor") {
                    self.entry = EntryFilter::FoldersOnly;
                    return true;
                }
                let Some(canon) = kind_canon(&val_low) else { return false };
                let list = if neg { &mut self.not_kinds } else { &mut self.kinds };
                if !list.iter().any(|k| k == canon) {
                    list.push(canon.to_string());
                }
                true
            }
            "size" if !neg => {
                let Some(spec) = parse_size_spec(&val_low) else { return false };
                if !self.sizes.contains(&spec) {
                    self.sizes.push(spec);
                }
                true
            }
            "dm" | "modified" | "datemodified" if !neg => {
                let Some(df) = parse_date_filter(&val_low) else { return false };
                self.modified = Some(df);
                true
            }
            "dc" | "created" | "datecreated" if !neg => {
                let Some(df) = parse_date_filter(&val_low) else { return false };
                self.created = Some(df);
                true
            }
            "tag" => {
                if unquoted.is_empty() {
                    return false;
                }
                if !neg && matches!(val_low.as_str(), "none" | "untagged") {
                    self.untagged = true;
                    self.tags.clear();
                    return true;
                }
                if !neg && val_low == "all" {
                    self.all_tags = true;
                    return true;
                }
                let list = if neg { &mut self.not_tags } else { &mut self.tags };
                if !neg {
                    self.untagged = false;
                }
                if !list.iter().any(|t| t.eq_ignore_ascii_case(unquoted)) {
                    list.push(unquoted.to_string());
                }
                true
            }
            "untagged" | "notag" if !neg && val_low.is_empty() => {
                self.untagged = true;
                self.tags.clear();
                true
            }
            "alltags" if !neg && val_low.is_empty() => {
                self.all_tags = true;
                true
            }
            "tagmode" if !neg && val_low == "all" => {
                self.all_tags = true;
                true
            }
            "file" | "files" | "nofolders" if !neg && val_low.is_empty() => {
                self.entry = EntryFilter::FilesOnly;
                true
            }
            "folder" | "folders" | "dir" if !neg && val_low.is_empty() => {
                self.entry = EntryFilter::FoldersOnly;
                true
            }
            _ => false,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.active_filter_count() == 0
    }

    /// Number of active structured filter clauses (excluding plain name text).
    pub fn active_filter_count(&self) -> usize {
        self.kinds.len()
            + self.not_kinds.len()
            + self.exts.len()
            + self.not_exts.len()
            + self.sizes.len()
            + usize::from(self.modified.is_some())
            + usize::from(self.created.is_some())
            + self.tags.len()
            + self.not_tags.len()
            + usize::from(self.all_tags)
            + usize::from(self.untagged)
            + usize::from(self.entry != EntryFilter::Any)
    }

    pub fn has_metadata(&self) -> bool {
        !self.sizes.is_empty() || self.modified.is_some() || self.created.is_some()
    }

    pub fn has_tags(&self) -> bool {
        self.untagged || !self.tags.is_empty() || !self.not_tags.is_empty()
    }

    pub fn has_ext_or_kind(&self) -> bool {
        !self.exts.is_empty() || !self.not_exts.is_empty() || !self.kinds.is_empty() || !self.not_kinds.is_empty()
    }

    /// Returns whether the type/extension choices are currently inverted (hide mode).
    pub fn types_inverted(&self) -> bool {
        (!self.not_kinds.is_empty() || !self.not_exts.is_empty()) && self.kinds.is_empty() && self.exts.is_empty()
    }

    /// Flips active kinds and extensions between show-only and hide-these modes.
    pub fn flip_types_inverted(&mut self) {
        std::mem::swap(&mut self.kinds, &mut self.not_kinds);
        std::mem::swap(&mut self.exts, &mut self.not_exts);
    }

    pub fn toggle_kind(&mut self, canon: &str) {
        let hide = self.types_inverted();
        let list = if hide { &mut self.not_kinds } else { &mut self.kinds };
        if let Some(i) = list.iter().position(|k| k == canon) {
            list.remove(i);
        } else {
            list.push(canon.to_string());
        }
    }

    pub fn toggle_ext(&mut self, ext: &str) {
        let e = normalize_ext(ext);
        if e.is_empty() {
            return;
        }
        if self.types_inverted() {
            if !self.not_exts.remove(&e) {
                self.not_exts.insert(e);
            }
        } else if !self.exts.remove(&e) {
            self.exts.insert(e);
        }
    }

    pub fn toggle_size(&mut self, preset: SizePreset) {
        let spec = SizeSpec::Preset(preset);
        if let Some(i) = self.sizes.iter().position(|s| *s == spec) {
            self.sizes.remove(i);
        } else {
            self.sizes.push(spec);
        }
    }

    pub fn set_date(&mut self, preset: Option<DatePreset>, by_created: bool) {
        let val = preset.map(DateFilter::Preset);
        if by_created {
            self.created = val;
            self.modified = None;
        } else {
            self.modified = val;
            self.created = None;
        }
    }

    pub fn toggle_by_created(&mut self) {
        if self.created.is_some() {
            self.modified = self.created.take();
        } else if self.modified.is_some() {
            self.created = self.modified.take();
        }
    }

    pub fn toggle_tag(&mut self, name: &str) {
        self.untagged = false;
        if let Some(i) = self.tags.iter().position(|t| t.eq_ignore_ascii_case(name)) {
            self.tags.remove(i);
        } else {
            self.tags.push(name.to_string());
        }
    }

    pub fn toggle_untagged(&mut self) {
        self.untagged = !self.untagged;
        if self.untagged {
            self.tags.clear();
            self.all_tags = false;
        }
    }

    pub fn toggle_all_tags(&mut self) {
        self.all_tags = !self.all_tags;
    }

    pub fn clear_filters(&mut self) {
        let text = std::mem::take(&mut self.text);
        *self = Query { text, ..Default::default() };
    }

    /// Removes the structured clause represented by `pill`.
    pub fn remove_pill(&mut self, pill: &PillKind) {
        match pill {
            PillKind::Kind(k, false) => self.kinds.retain(|x| x != k),
            PillKind::Kind(k, true) => self.not_kinds.retain(|x| x != k),
            PillKind::Ext(e, false) => {
                self.exts.remove(e);
            }
            PillKind::Ext(e, true) => {
                self.not_exts.remove(e);
            }
            PillKind::Size(s) => self.sizes.retain(|x| x != s),
            PillKind::Modified(_) => self.modified = None,
            PillKind::Created(_) => self.created = None,
            PillKind::Tag(t, false) => self.tags.retain(|x| !x.eq_ignore_ascii_case(t)),
            PillKind::Tag(t, true) => self.not_tags.retain(|x| !x.eq_ignore_ascii_case(t)),
            PillKind::AllTags => self.all_tags = false,
            PillKind::Untagged => self.untagged = false,
            PillKind::Entry(_) => self.entry = EntryFilter::Any,
        }
    }

    /// All active structured clauses in display order.
    pub fn pills(&self) -> Vec<PillKind> {
        let mut out = Vec::with_capacity(self.active_filter_count());
        for k in &self.kinds {
            out.push(PillKind::Kind(k.clone(), false));
        }
        for k in &self.not_kinds {
            out.push(PillKind::Kind(k.clone(), true));
        }
        for e in &self.exts {
            out.push(PillKind::Ext(e.clone(), false));
        }
        for e in &self.not_exts {
            out.push(PillKind::Ext(e.clone(), true));
        }
        if let Some(df) = self.modified {
            out.push(PillKind::Modified(df));
        }
        if let Some(df) = self.created {
            out.push(PillKind::Created(df));
        }
        for s in &self.sizes {
            out.push(PillKind::Size(*s));
        }
        for t in &self.tags {
            out.push(PillKind::Tag(t.clone(), false));
        }
        for t in &self.not_tags {
            out.push(PillKind::Tag(t.clone(), true));
        }
        if self.all_tags {
            out.push(PillKind::AllTags);
        }
        if self.untagged {
            out.push(PillKind::Untagged);
        }
        if self.entry != EntryFilter::Any {
            out.push(PillKind::Entry(self.entry));
        }
        out
    }

    /// Serializes this query back into compact Everything-style syntax without expanding `kind:`.
    pub fn to_syntax(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        let trimmed = self.text.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed.to_string());
        }
        for k in &self.kinds {
            parts.push(format!("kind:{k}"));
        }
        for k in &self.not_kinds {
            parts.push(format!("-kind:{k}"));
        }
        if !self.exts.is_empty() {
            let joined = self.exts.iter().cloned().collect::<Vec<_>>().join(",");
            parts.push(format!("ext:{joined}"));
        }
        if !self.not_exts.is_empty() {
            let joined = self.not_exts.iter().cloned().collect::<Vec<_>>().join(",");
            parts.push(format!("-ext:{joined}"));
        }
        if let Some(df) = self.modified {
            parts.push(df.to_syntax("dm"));
        }
        if let Some(df) = self.created {
            parts.push(df.to_syntax("dc"));
        }
        for s in &self.sizes {
            parts.push(s.to_syntax());
        }
        for t in &self.tags {
            parts.push(format!("tag:{}", quote_if_spaced(t)));
        }
        for t in &self.not_tags {
            parts.push(format!("-tag:{}", quote_if_spaced(t)));
        }
        if self.all_tags {
            parts.push("alltags:".to_string());
        }
        if self.untagged {
            parts.push("untagged:".to_string());
        }
        match self.entry {
            EntryFilter::Any => {}
            EntryFilter::FilesOnly => parts.push("file:".to_string()),
            EntryFilter::FoldersOnly => parts.push("folder:".to_string()),
        }
        parts.join(" ")
    }

    /// Compiles this query once for evaluating many entries or dispatching to search backends.
    pub fn compile(
        &self,
        anchor_ms: i64,
        keep_folders: bool,
        kind_exts: &dyn Fn(&str) -> Option<&'static [&'static str]>,
    ) -> CompiledQuery {
        let mut exts = self.exts.clone();
        let mut not_exts = self.not_exts.clone();
        for k in &self.kinds {
            if let Some(list) = kind_exts(k) {
                exts.extend(list.iter().map(|e| normalize_ext(e)));
            }
        }
        for k in &self.not_kinds {
            if let Some(list) = kind_exts(k) {
                not_exts.extend(list.iter().map(|e| normalize_ext(e)));
            }
        }
        let conds = compile_text_conds(&self.text);
        CompiledQuery {
            query: self.clone(),
            anchor_ms,
            keep_folders,
            exts,
            not_exts,
            conds,
        }
    }
}

enum TextCond {
    Regex(Regex),
    Patterns(Vec<String>),
    Text(String),
}

fn strip_trailing_incomplete_macros(s: &str) -> &str {
    let mut end = s.trim_end().len();
    loop {
        let cur = s[..end].trim_end();
        let Some((head, tail)) = cur.rsplit_once(char::is_whitespace) else { break };
        let t = tail.strip_prefix('-').unwrap_or(tail).to_ascii_lowercase();
        let incomplete = matches!(t.as_str(), "ext:" | "kind:" | "type:" | "size:" | "size:>" | "size:<" | "size:>=" | "size:<=" | "dm:" | "dc:" | "tag:");
        if incomplete {
            end = head.len();
        } else {
            break;
        }
    }
    &s[..end]
}

fn compile_text_conds(text: &str) -> Vec<TextCond> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let has_regex = trimmed.split(';').any(|p| p.trim_start().get(..3).is_some_and(|q| q.eq_ignore_ascii_case("re:")));
    let one = |p: &str| {
        let cleaned = if p.trim_start().get(..3).is_some_and(|q| q.eq_ignore_ascii_case("re:")) {
            strip_trailing_incomplete_macros(p)
        } else {
            p
        };
        match regex_query(cleaned) {
            Some(re) => TextCond::Regex(re),
            None if p.contains(['*', '?']) => TextCond::Patterns(p.split(';').map(|s| fold_case(s.trim())).filter(|s| !s.is_empty()).collect()),
            None => TextCond::Text(fold_case(p)),
        }
    };
    if has_regex {
        trimmed.split(';').map(str::trim).filter(|p| !p.is_empty()).map(one).collect()
    } else {
        vec![one(trimmed)]
    }
}

/// A compiled [`Query`] ready for repeated evaluation without reparsing.
pub struct CompiledQuery {
    pub query: Query,
    pub anchor_ms: i64,
    /// Keep directories visible when only file predicates (`ext:`, `kind:`, `size:`, `dm:`, `dc:`, `tag:`) are active.
    pub keep_folders: bool,
    pub exts: BTreeSet<String>,
    pub not_exts: BTreeSet<String>,
    conds: Vec<TextCond>,
}

impl CompiledQuery {
    pub fn has_ext_filter(&self) -> bool {
        !self.exts.is_empty() || !self.not_exts.is_empty()
    }

    pub fn needs_metadata(&self) -> bool {
        self.query.has_metadata()
    }

    pub fn needs_tags(&self) -> bool {
        self.query.has_tags()
    }

    pub fn has_regex(&self) -> bool {
        self.conds.iter().any(|c| matches!(c, TextCond::Regex(_)))
    }

    pub fn matches_text(&self, name: &str) -> bool {
        self.conds.is_empty()
            || self.conds.iter().any(|c| match c {
                TextCond::Regex(re) => re.is_match(name),
                TextCond::Patterns(p) => matches_folded(p, name),
                TextCond::Text(t) => contains_folded(name, t),
            })
    }

    pub fn matches_ext(&self, name: &str) -> bool {
        if self.exts.is_empty() && self.not_exts.is_empty() {
            return true;
        }
        let nf = NameFilter {
            name: String::new(),
            exts: self.exts.iter().cloned().collect(),
            not_exts: self.not_exts.iter().cloned().collect(),
        };
        nf.ext_ok(name)
    }

    /// Cheap name/type check suitable for `rf_win::nameindex` or before allocating full entries.
    pub fn matches_name(&self, name: &str, is_dir: bool) -> bool {
        match self.query.entry {
            EntryFilter::FilesOnly if is_dir => return false,
            EntryFilter::FoldersOnly if !is_dir => return false,
            _ => {}
        }
        if !self.matches_text(name) {
            return false;
        }
        if is_dir && self.keep_folders {
            return true;
        }
        if is_dir && self.query.entry == EntryFilter::FoldersOnly {
            return true;
        }
        self.matches_ext(name)
    }

    /// Zero-allocation metadata check suitable for `WIN32_FIND_DATAW` during recursive walks.
    pub fn matches_meta(&self, size: u64, modified_ms: i64, created_ms: i64, is_dir: bool) -> bool {
        match self.query.entry {
            EntryFilter::FilesOnly if is_dir => return false,
            EntryFilter::FoldersOnly if !is_dir => return false,
            _ => {}
        }
        if is_dir && (self.keep_folders || self.query.entry == EntryFilter::FoldersOnly || !self.needs_metadata()) {
            return true;
        }
        let size_ok = self.query.sizes.is_empty() || self.query.sizes.iter().any(|s| s.matches(size));
        let mod_ok = self.query.modified.is_none_or(|d| d.matches(modified_ms, self.anchor_ms));
        let cre_ok = self.query.created.is_none_or(|d| d.matches(created_ms, self.anchor_ms));
        size_ok && mod_ok && cre_ok
    }

    /// Full check against an [`Entry`] (caller supplies tag check only when `needs_tags()` is true).
    pub fn matches_entry(&self, entry: &Entry, tags_ok: impl FnOnce() -> bool) -> bool {
        let is_dir = entry.is_dir();
        match self.query.entry {
            EntryFilter::FilesOnly if is_dir => return false,
            EntryFilter::FoldersOnly if !is_dir => return false,
            _ => {}
        }
        let text_ok = self.matches_text(&entry.name) || entry.label.as_deref().is_some_and(|l| self.matches_text(l));
        if !text_ok {
            return false;
        }
        if is_dir && (self.keep_folders || self.query.entry == EntryFilter::FoldersOnly) {
            return true;
        }
        if !self.ext_ok_entry(entry) {
            return false;
        }
        if !self.matches_meta(entry.size, entry.modified_ms, entry.created_ms, is_dir) {
            return false;
        }
        if self.needs_tags() && !tags_ok() {
            return false;
        }
        true
    }

    fn ext_ok_entry(&self, entry: &Entry) -> bool {
        if self.exts.is_empty() && self.not_exts.is_empty() {
            return true;
        }
        let has_compound = self.exts.iter().any(|e| e.contains('.')) || self.not_exts.iter().any(|e| e.contains('.'));
        if !has_compound {
            if entry.ext.is_empty() {
                return self.exts.is_empty();
            }
            return !self.not_exts.contains(&*entry.ext) && (self.exts.is_empty() || self.exts.contains(&*entry.ext));
        }
        self.matches_ext(&entry.name)
    }

    /// Checks whether a file carrying `tag_ids` satisfies this query's tag constraints, given `tag_names` (`id -> lowercase name`).
    pub fn matches_tag_names(&self, has_names: &[&str]) -> bool {
        if self.query.untagged {
            return has_names.is_empty();
        }
        if self.query.not_tags.iter().any(|bad| has_names.iter().any(|h| h.eq_ignore_ascii_case(bad))) {
            return false;
        }
        if self.query.tags.is_empty() {
            return true;
        }
        if self.query.all_tags {
            self.query.tags.iter().all(|want| has_names.iter().any(|h| h.eq_ignore_ascii_case(want)))
        } else {
            self.query.tags.iter().any(|want| has_names.iter().any(|h| h.eq_ignore_ascii_case(want)))
        }
    }

    /// Pattern understood by `rf_win::indexer::search` and `rf_win::search::Matcher` (name + `ext:`/`-ext:`).
    pub fn index_pattern(&self) -> String {
        let mut parts = Vec::new();
        let text = self.query.text.trim();
        if !text.is_empty() {
            parts.push(text.to_string());
        }
        if !self.exts.is_empty() {
            parts.push(format!("ext:{}", self.exts.iter().cloned().collect::<Vec<_>>().join(",")));
        }
        if !self.not_exts.is_empty() {
            parts.push(format!("-ext:{}", self.not_exts.iter().cloned().collect::<Vec<_>>().join(",")));
        }
        parts.join(" ")
    }

    /// Language-independent canonical Windows Search AQS for `rf_win::wsearch`.
    /// Returns `None` when nothing can be represented meaningfully (empty query or regex-only).
    pub fn to_aqs(&self) -> Option<String> {
        let text = self.query.text.trim();
        if text.split(';').any(|p| p.trim_start().get(..3).is_some_and(|q| q.eq_ignore_ascii_case("re:"))) {
            return None;
        }
        let mut parts: Vec<String> = Vec::new();
        if !text.is_empty() {
            parts.push(text.to_string());
        }
        if !self.exts.is_empty() {
            let exts = self.exts.iter().map(|e| format!("System.FileExtension:.{e}")).collect::<Vec<_>>().join(" OR ");
            parts.push(if self.exts.len() > 1 { format!("({exts})") } else { exts });
        }
        for e in &self.not_exts {
            parts.push(format!("-System.FileExtension:.{e}"));
        }
        if let Some(df) = self.query.modified {
            parts.push(df.to_aqs("System.DateModified", self.anchor_ms));
        }
        if let Some(df) = self.query.created {
            parts.push(df.to_aqs("System.DateCreated", self.anchor_ms));
        }
        if !self.query.sizes.is_empty() {
            let sizes = self.query.sizes.iter().map(|s| s.to_aqs()).collect::<Vec<_>>().join(" OR ");
            parts.push(if self.query.sizes.len() > 1 { format!("({sizes})") } else { sizes });
        }
        match self.query.entry {
            EntryFilter::Any => {}
            EntryFilter::FilesOnly => parts.push("-System.Kind:=folder".to_string()),
            EntryFilter::FoldersOnly => parts.push("System.Kind:=folder".to_string()),
        }
        (!parts.is_empty()).then(|| parts.join(" "))
    }

    pub fn to_name_filter(&self) -> NameFilter {
        NameFilter {
            name: self.query.text.clone(),
            exts: self.exts.iter().cloned().collect(),
            not_exts: self.not_exts.iter().cloned().collect(),
        }
    }
}

/// Wrapper stored inside `rf_core::entry::Filter` so `Filter` keeps cheap `Clone`/`PartialEq`/`Eq`.
#[derive(Clone)]
pub struct CompiledFilter {
    pub query: Query,
    pub anchor_ms: i64,
    pub keep_folders: bool,
    pub compiled: Arc<CompiledQuery>,
    /// Optional precomputed lowercase file names (single-folder tag view) or normalized paths (multi-folder view).
    pub tagged_names: Option<Arc<HashSet<String>>>,
    pub tagged_paths: Option<Arc<HashSet<String>>>,
    pub invert_tagged: bool,
}

impl std::fmt::Debug for CompiledFilter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledFilter")
            .field("query", &self.query)
            .field("anchor_ms", &self.anchor_ms)
            .field("keep_folders", &self.keep_folders)
            .field("invert_tagged", &self.invert_tagged)
            .finish()
    }
}

impl PartialEq for CompiledFilter {
    fn eq(&self, other: &Self) -> bool {
        self.query == other.query
            && self.anchor_ms == other.anchor_ms
            && self.keep_folders == other.keep_folders
            && self.invert_tagged == other.invert_tagged
            && match (&self.tagged_names, &other.tagged_names) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a == b,
                _ => false,
            }
            && match (&self.tagged_paths, &other.tagged_paths) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a == b,
                _ => false,
            }
    }
}

impl Eq for CompiledFilter {}

impl CompiledFilter {
    pub fn accepts(&self, entry: &Entry) -> bool {
        self.compiled.matches_entry(entry, || match &self.tagged_names {
            Some(names) => names.contains(&entry.name.to_lowercase()) != self.invert_tagged,
            None => true,
        })
    }
}

// ---------- helpers ----------

fn default_kind_canon(word: &str) -> Option<&'static str> {
    match word {
        "picture" | "pictures" | "image" | "images" | "photo" | "photos" | "pic" | "pics" => Some("image"),
        "video" | "videos" | "movie" | "movies" => Some("video"),
        "music" | "audio" | "song" | "songs" | "sound" => Some("audio"),
        "model" | "models" | "3d" | "mesh" => Some("model"),
        "document" | "documents" | "doc" | "docs" => Some("document"),
        "archive" | "archives" | "zip" | "compressed" => Some("archive"),
        "code" => Some("code"),
        "text" | "txt" => Some("text"),
        "spreadsheet" | "spreadsheets" | "sheet" => Some("spreadsheet"),
        "pdf" => Some("pdf"),
        "program" | "programs" | "app" | "apps" | "exe" => Some("program"),
        _ => None,
    }
}

pub fn normalize_ext(raw: &str) -> String {
    raw.trim().trim_start_matches(['*', '.']).nfc().flat_map(char::to_lowercase).collect()
}

fn strip_quotes(s: &str) -> &str {
    s.strip_prefix('"').and_then(|r| r.strip_suffix('"')).unwrap_or(s)
}

fn quote_if_spaced(s: &str) -> String {
    if s.chars().any(char::is_whitespace) {
        format!("\"{s}\"")
    } else {
        s.to_string()
    }
}

/// Splits `input` by whitespace while keeping `"quoted sections"` (including `tag:"My Tag"`) together.
fn split_tokens(input: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        let mut quoted = false;
        while i < bytes.len() {
            let b = bytes[i];
            if b == b'"' {
                quoted = !quoted;
            } else if !quoted && b.is_ascii_whitespace() {
                break;
            }
            i += 1;
        }
        // Handle non-ASCII whitespace cleanly if a slice stops inside UTF-8? ASCII check only breaks on 0x09..0x20.
        out.push(&input[start..i]);
    }
    out
}

fn parse_size_bytes(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let split = s.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(s.len());
    let (num_str, unit) = s.split_at(split);
    if num_str.is_empty() {
        return None;
    }
    let value: f64 = num_str.parse().ok()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let mult = match unit.trim() {
        "" | "b" | "byte" | "bytes" => 1.0,
        "k" | "kb" | "kib" => KIB as f64,
        "m" | "mb" | "mib" => MIB as f64,
        "g" | "gb" | "gib" => GIB as f64,
        "t" | "tb" | "tib" => TIB as f64,
        _ => return None,
    };
    let bytes = value * mult;
    (bytes <= u64::MAX as f64).then_some(bytes.round() as u64)
}

fn format_size_token(bytes: u64) -> String {
    if bytes > 0 && bytes % TIB == 0 {
        format!("{}tb", bytes / TIB)
    } else if bytes > 0 && bytes % GIB == 0 {
        format!("{}gb", bytes / GIB)
    } else if bytes > 0 && bytes % MIB == 0 {
        format!("{}mb", bytes / MIB)
    } else if bytes > 0 && bytes % KIB == 0 {
        format!("{}kb", bytes / KIB)
    } else {
        format!("{bytes}b")
    }
}

fn parse_size_spec(s: &str) -> Option<SizeSpec> {
    if let Some(p) = SizePreset::parse(s) {
        return Some(SizeSpec::Preset(p));
    }
    if let Some((a, b)) = s.split_once("..") {
        return Some(SizeSpec::Range(parse_size_bytes(a)?, parse_size_bytes(b)?));
    }
    if let Some(rest) = s.strip_prefix(">=") {
        return Some(SizeSpec::Ge(parse_size_bytes(rest)?));
    }
    if let Some(rest) = s.strip_prefix("<=") {
        return Some(SizeSpec::Le(parse_size_bytes(rest)?));
    }
    if let Some(rest) = s.strip_prefix('>') {
        return Some(SizeSpec::Gt(parse_size_bytes(rest)?));
    }
    if let Some(rest) = s.strip_prefix('<') {
        return Some(SizeSpec::Lt(parse_size_bytes(rest)?));
    }
    if let Some((a, b)) = s.split_once('-')
        && let (Some(lo), Some(hi)) = (parse_size_bytes(a), parse_size_bytes(b))
    {
        return Some(SizeSpec::Range(lo, hi));
    }
    Some(SizeSpec::Eq(parse_size_bytes(s)?))
}

fn day_start_ms(date: NaiveDate) -> i64 {
    date.and_hms_opt(0, 0, 0).map(|dt| Utc.from_utc_datetime(&dt).timestamp_millis()).unwrap_or(0)
}

fn day_end_ms(date: NaiveDate) -> i64 {
    date.and_hms_milli_opt(23, 59, 59, 999).map(|dt| Utc.from_utc_datetime(&dt).timestamp_millis()).unwrap_or(0)
}

fn parse_date_value(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok()
}

fn parse_date_filter(s: &str) -> Option<DateFilter> {
    if let Some(p) = DatePreset::parse(s) {
        return Some(DateFilter::Preset(p));
    }
    if let Some((a, b)) = s.split_once("..") {
        let lo = day_start_ms(parse_date_value(a)?);
        let hi = day_end_ms(parse_date_value(b)?);
        return Some(DateFilter::Range(lo, hi));
    }
    if let Some(rest) = s.strip_prefix(">=") {
        return Some(DateFilter::Since(day_start_ms(parse_date_value(rest)?)));
    }
    if let Some(rest) = s.strip_prefix('>') {
        return Some(DateFilter::Since(day_end_ms(parse_date_value(rest)?) + 1));
    }
    if let Some(rest) = s.strip_prefix("<=") {
        return Some(DateFilter::Before(day_end_ms(parse_date_value(rest)?)));
    }
    if let Some(rest) = s.strip_prefix('<') {
        return Some(DateFilter::Before(day_start_ms(parse_date_value(rest)?) - 1));
    }
    let d = parse_date_value(s)?;
    Some(DateFilter::Range(day_start_ms(d), day_end_ms(d)))
}

fn fmt_date(ms: i64) -> String {
    Utc.timestamp_millis_opt(ms)
        .single()
        .map(|dt| format!("{:04}-{:02}-{:02}", dt.year(), dt.month(), dt.day()))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EntryKind;

    fn kind_exts(k: &str) -> Option<&'static [&'static str]> {
        match k {
            "image" => Some(&["png", "jpg", "jpeg", "gif"]),
            "video" => Some(&["mp4", "mkv", "mov"]),
            "model" => Some(&["glb", "fbx", "step"]),
            _ => None,
        }
    }

    #[test]
    fn ext_and_minus_ext_tokens_round_trip_without_expanding_kind() {
        let q = Query::parse("report kind:image ext:pdf,docx -ext:lnk");
        assert_eq!(q.text, "report");
        assert_eq!(q.kinds, vec!["image"]);
        assert_eq!(q.exts, ["docx", "pdf"].into_iter().map(String::from).collect());
        assert_eq!(q.not_exts, ["lnk"].into_iter().map(String::from).collect());
        let syn = q.to_syntax();
        assert!(syn.contains("kind:image") && !syn.contains("jpg"), "kind stays compact: {syn}");
        assert_eq!(Query::parse(&syn), q);
    }

    #[test]
    fn size_comparisons_and_ranges_match_exact_boundaries() {
        let gt = Query::parse("size:>10mb").compile(0, true, &kind_exts);
        assert!(!gt.matches_meta(10 * MIB, 0, 0, false));
        assert!(gt.matches_meta(10 * MIB + 1, 0, 0, false));

        let range = Query::parse("size:1mb..10mb").compile(0, true, &kind_exts);
        assert!(!range.matches_meta(MIB - 1, 0, 0, false));
        assert!(range.matches_meta(MIB, 0, 0, false));
        assert!(range.matches_meta(10 * MIB, 0, 0, false));
        assert!(!range.matches_meta(10 * MIB + 1, 0, 0, false));

        let presets = Query::parse("size:tiny size:huge").compile(0, true, &kind_exts);
        assert!(presets.matches_meta(500, 0, 0, false));
        assert!(presets.matches_meta(200 * MIB, 0, 0, false));
        assert!(!presets.matches_meta(2 * MIB, 0, 0, false));
    }

    #[test]
    fn modified_and_created_dates_use_the_anchored_clock() {
        let now = day_start_ms(NaiveDate::from_ymd_opt(2027, 1, 10).unwrap());
        let mod_q = Query::parse("dm:7d").compile(now, true, &kind_exts);
        assert!(mod_q.matches_meta(1, now - 7 * DAY_MS, 0, false));
        assert!(!mod_q.matches_meta(1, now - 7 * DAY_MS - 1, 0, false));

        let cre_q = Query::parse("dc:>=2027-01-05").compile(now, true, &kind_exts);
        let d5 = day_start_ms(NaiveDate::from_ymd_opt(2027, 1, 5).unwrap());
        assert!(cre_q.matches_meta(1, 0, d5, false));
        assert!(!cre_q.matches_meta(1, 0, d5 - 1, false));
    }

    #[test]
    fn quoted_tag_names_and_untagged_and_all_tags_match_correctly() {
        let q = Query::parse(r#"tag:"To Do" tag:Work -tag:Archive alltags:"#);
        assert_eq!(q.tags, vec!["To Do", "Work"]);
        assert_eq!(q.not_tags, vec!["Archive"]);
        assert!(q.all_tags);
        let c = q.compile(0, true, &kind_exts);
        assert!(c.matches_tag_names(&["To Do", "Work"]));
        assert!(!c.matches_tag_names(&["Work"]));
        assert!(!c.matches_tag_names(&["To Do", "Work", "Archive"]));

        let u = Query::parse("untagged:").compile(0, true, &kind_exts);
        assert!(u.matches_tag_names(&[]));
        assert!(!u.matches_tag_names(&["Work"]));
    }

    #[test]
    fn file_and_folder_tokens_exclude_the_other_kind() {
        let file_q = Query::parse("file: kind:image").compile(0, true, &kind_exts);
        let dir = Entry::new("photos", EntryKind::Dir, 0, 0, 0, 0);
        let img = Entry::new("a.png", EntryKind::File, 10, 0, 0, 0);
        let txt = Entry::new("a.txt", EntryKind::File, 10, 0, 0, 0);
        assert!(!file_q.matches_entry(&dir, || true));
        assert!(file_q.matches_entry(&img, || true));
        assert!(!file_q.matches_entry(&txt, || true));

        let folder_q = Query::parse("folder:").compile(0, false, &kind_exts);
        assert!(folder_q.matches_entry(&dir, || true));
        assert!(!folder_q.matches_entry(&img, || true));
    }

    #[test]
    fn toggling_a_chip_preserves_unrelated_typed_text() {
        let mut q = Query::parse("invoice ext:pdf size:>1mb");
        q.toggle_kind("image");
        assert!(q.text == "invoice");
        assert_eq!(q.kinds, vec!["image"]);
        q.remove_pill(&PillKind::Size(SizeSpec::Gt(MIB)));
        assert_eq!(q.to_syntax(), "invoice kind:image ext:pdf");
    }

    #[test]
    fn hide_types_inverts_kinds_and_extensions_without_extra_flags() {
        let mut q = Query::parse("kind:image ext:tres");
        assert!(!q.types_inverted());
        q.flip_types_inverted();
        assert!(q.types_inverted());
        assert_eq!(q.to_syntax(), "-kind:image -ext:tres");
        let c = q.compile(0, true, &kind_exts);
        assert!(!c.matches_name("a.png", false));
        assert!(!c.matches_name("a.tres", false));
        assert!(c.matches_name("a.txt", false));
    }

    #[test]
    fn regex_and_plain_words_and_incomplete_macros_coexist() {
        let q = Query::parse("re:^inv_\\d+\\.pdf$ ext:");
        assert!(q.text.contains("re:^inv_\\d+\\.pdf$"));
        assert!(q.text.contains("ext:"));
        assert_eq!(q.active_filter_count(), 0);
        let c = q.compile(0, true, &kind_exts);
        assert!(c.matches_name("inv_42.pdf", false));
        assert!(!c.matches_name("note.pdf", false));
    }

    #[test]
    fn aqs_and_index_pattern_translate_cleanly() {
        let now = day_start_ms(NaiveDate::from_ymd_opt(2027, 1, 10).unwrap());
        let c = Query::parse("report kind:video size:>5mb dm:7d file:").compile(now, false, &kind_exts);
        assert_eq!(c.index_pattern(), "report ext:mkv,mov,mp4");
        let aqs = c.to_aqs().unwrap();
        assert!(aqs.contains("report") && aqs.contains("System.Size:>5242880") && aqs.contains("System.DateModified:>=2027-01-03") && aqs.contains("-System.Kind:=folder"), "{aqs}");
    }
}
