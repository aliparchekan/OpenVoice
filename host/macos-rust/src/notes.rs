//! The user's notes folders, indexed on this Mac, as Python's
//! host/sessions/notes.py (#318): the index, answers from it and terms in
//! dictation.
//!
//! OPENVOICE_NOTES names a JSON settings file (host/notes.example.json).
//! Notes are split into short passages, embedded by the `embed` route and
//! kept in the same SQLite file, with the same tables, as the Python host's
//! (`notes.sqlite` in its data folder), so either host can read what the
//! other indexed. Nothing here logs a path, a passage or a term.
//!
//! PDF text comes from the pdf-extract crate, not Python's pypdf: the same
//! PDF can give text laid out differently, so its passages can differ.
//! Chinese names come from jieba-rs, not Python's jieba: a name its
//! dictionary lacks can differ.

use std::{
    collections::{HashMap, HashSet},
    fs::{self, DirBuilder},
    io::{self, Read},
    ops::RangeInclusive,
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

use quick_xml::{
    events::Event,
    name::{Namespace, ResolveResult},
    reader::NsReader,
};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params, types::ValueRef};
use serde_json::{Value, json};

use crate::{
    noise::{casefold, space},
    worker::Worker,
};

pub const PASSAGE_CHARS: usize = 800;
const SETTINGS_MAX_BYTES: u64 = 256 * 1024;
const BATCH: usize = 32;
const QUERY: &str = "Instruct: Given a request or a dictated sentence, retrieve passages from the user's notes about the same \
subject\nQuery: ";
/// A request waits this long for the embedding server, then goes on
/// without notes.
const QUERY_SECONDS: Duration = Duration::from_secs(2);
/// Answers written from notes that are remembered (by hash), newest first.
const NOTED: i64 = 10_000;
/// A PDF or Word file is mostly layout and pictures: its file may be 20
/// times the size of a text note.
const DOCUMENT_SCALE: u64 = 20;
const DOCX_XML_MAX: u64 = 64 << 20;
const WORD: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";

// ---------------------------------------------------------------- settings

/// Python's `Settings`: pydantic, strict, no extra keys.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub folders: Vec<String>,
    pub extensions: Vec<String>,
    pub max_file_kb: u64,
    pub max_files: usize,
    pub min_score: f64,
    pub rescan_minutes: f64,
    pub answers: bool,
    pub dictation: bool,
    pub exclude_terms: Vec<String>,
    pub extra_terms: Vec<String>,
}

static EXTENSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\.[A-Za-z0-9]{1,10}$").unwrap());

/// A list of strings, as pydantic's `list[Annotated[str, ...]]` with
/// `Field(min_length, max_length)`: lengths in characters.
fn strings(
    value: &Value,
    items: RangeInclusive<usize>,
    chars: RangeInclusive<usize>,
    pattern: Option<&Regex>,
) -> Option<Vec<String>> {
    let list = value.as_array().filter(|l| items.contains(&l.len()))?;
    list.iter()
        .map(|v| {
            let s = v.as_str()?;
            (chars.contains(&s.chars().count()) && pattern.is_none_or(|p| p.is_match(s)))
                .then(|| s.to_owned())
        })
        .collect()
}

/// A strict int: a JSON integer, not 5.0.
fn int(value: &Value, range: RangeInclusive<i64>) -> Option<i64> {
    value.as_i64().filter(|n| range.contains(n))
}

/// A strict float: any JSON number, not a bool or a string.
fn float(value: &Value, range: RangeInclusive<f64>) -> Option<f64> {
    value.as_f64().filter(|n| range.contains(n))
}

/// The settings file's content, or None where pydantic raises.
pub fn parse_settings(bytes: &[u8]) -> Option<Settings> {
    let Value::Object(map) = serde_json::from_slice(bytes).ok()? else {
        return None;
    };
    let mut folders = None;
    let mut s = Settings {
        folders: Vec::new(),
        extensions: [".md", ".markdown", ".txt", ".pdf", ".docx"]
            .map(String::from)
            .to_vec(),
        max_file_kb: 1024,
        max_files: 5000,
        min_score: 0.45,
        rescan_minutes: 5.0,
        answers: true,
        dictation: true,
        exclude_terms: Vec::new(),
        extra_terms: Vec::new(),
    };
    for (key, value) in &map {
        match key.as_str() {
            "folders" => folders = Some(strings(value, 1..=20, 1..=4096, None)?),
            "extensions" => {
                s.extensions = strings(value, 1..=20, 0..=usize::MAX, Some(&EXTENSION))?
            }
            "max_file_kb" => s.max_file_kb = int(value, 1..=102_400)? as u64,
            "max_files" => s.max_files = int(value, 1..=100_000)? as usize,
            "min_score" => s.min_score = float(value, 0.0..=1.0)?,
            "rescan_minutes" => s.rescan_minutes = float(value, 0.5..=1440.0)?,
            "use_for" => {
                for (key, value) in value.as_object()? {
                    match key.as_str() {
                        "answers" => s.answers = value.as_bool()?,
                        "dictation" => s.dictation = value.as_bool()?,
                        _ => return None,
                    }
                }
            }
            "exclude_terms" => s.exclude_terms = strings(value, 0..=500, 1..=100, None)?,
            "extra_terms" => s.extra_terms = strings(value, 0..=500, 1..=100, None)?,
            _ => return None,
        }
    }
    s.folders = folders?;
    Some(s)
}

/// Python's `load_settings`: a regular file of at most 256 KiB that parses.
fn load_settings(path: &Path) -> Option<Settings> {
    let loaded = fs::metadata(path)
        .ok()
        .filter(|m| m.is_file() && m.len() <= SETTINGS_MAX_BYTES)
        .and_then(|_| fs::read(path).ok())
        .and_then(|bytes| parse_settings(&bytes));
    if loaded.is_none() {
        eprintln!("OPENVOICE_NOTES is missing or not a valid notes settings file");
    }
    loaded
}

/// Python's `SettingsFile`: re-read when it changes; an invalid edit keeps
/// the last valid settings.
struct SettingsFile {
    path: PathBuf,
    key: Option<(i64, i64, u64, u64)>,
    value: Option<Arc<Settings>>,
}

impl SettingsFile {
    fn get(&mut self) -> Option<Arc<Settings>> {
        let key = fs::metadata(&self.path)
            .ok()
            .map(|m| (m.mtime(), m.mtime_nsec(), m.size(), m.ino()));
        if key != self.key {
            self.key = key;
            if let Some(settings) = load_settings(&self.path) {
                self.value = Some(Arc::new(settings));
            }
        }
        self.value.clone()
    }
}

/// Python's `Path.expanduser`, for `~` and `~/...`.
pub fn expand_user(path: &str) -> PathBuf {
    let rest = match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => rest,
        _ => return PathBuf::from(path),
    };
    let Some(home) = std::env::var_os("HOME") else {
        return PathBuf::from(path);
    };
    let home = home.to_string_lossy().trim_end_matches('/').to_owned();
    let joined = format!("{home}{rest}");
    PathBuf::from(if joined.is_empty() {
        "/".into()
    } else {
        joined
    })
}

/// Python's `Path.resolve()`: absolute, with links followed where the path
/// exists.
fn resolve(path: &Path) -> PathBuf {
    fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_owned())
}

// ------------------------------------------------------------- the files

/// Python's `PurePath.suffix`.
fn suffix(name: &str) -> &str {
    match name.rfind('.') {
        Some(i) if i > 0 && i < name.len() - 1 => &name[i..],
        _ => "",
    }
}

fn document(suffix: &str) -> bool {
    matches!(suffix, ".pdf" | ".docx")
}

/// Python's `note_files`: (the notes to index, how many were skipped for
/// size or count). Hidden files and folders and symbolic links are never
/// followed, so nothing outside the chosen folders is read.
pub fn note_files(settings: &Settings) -> (Vec<PathBuf>, usize) {
    let exts: HashSet<String> = settings
        .extensions
        .iter()
        .map(|e| e.to_lowercase())
        .collect();
    let limit = settings.max_file_kb * 1024;
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let mut skipped = 0;
    for folder in &settings.folders {
        let root = resolve(&expand_user(folder));
        if !root.is_dir() {
            continue;
        }
        // As os.walk(followlinks=False), top-down: a folder's files, then
        // its folders in order.
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            let (mut dirs, mut files) = (Vec::new(), Vec::new());
            for entry in entries.flatten() {
                let name = entry.file_name();
                // os.walk's is_dir() follows links.
                if fs::metadata(entry.path()).is_ok_and(|m| m.is_dir()) {
                    dirs.push(name);
                } else {
                    files.push(name);
                }
            }
            dirs.retain(|d| !d.as_encoded_bytes().starts_with(b"."));
            dirs.sort();
            files.sort();
            for name in files {
                let Some(name) = name.to_str() else { continue };
                let ext = suffix(name).to_lowercase();
                let p = dir.join(name);
                if name.starts_with('.') || !exts.contains(&ext) || seen.contains(&p) {
                    continue;
                }
                let Ok(st) = fs::symlink_metadata(&p) else {
                    continue;
                };
                if !st.file_type().is_file() {
                    continue; // a symbolic link, a device or a pipe
                }
                let scale = if document(&ext) { DOCUMENT_SCALE } else { 1 };
                if st.len() > limit * scale || found.len() >= settings.max_files {
                    skipped += 1;
                    continue;
                }
                seen.insert(p.clone());
                found.push(p);
            }
            for d in dirs.into_iter().rev() {
                let path = dir.join(d);
                if !fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
                    stack.push(path);
                }
            }
        }
    }
    (found, skipped)
}

/// Python's `read_note`: the note's text, or "" for a binary file (a NUL
/// byte early on) or a document whose text can't be read; undecodable
/// bytes are replaced. Errors only when the file can't be opened.
pub fn read_note(path: &Path) -> io::Result<String> {
    let ext = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| suffix(n).to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        ".docx" => {
            let file = fs::File::open(path)?;
            Ok(docx_text(file).unwrap_or_else(|| {
                eprintln!("Document not read");
                String::new()
            }))
        }
        ".pdf" => {
            let data = fs::read(path)?;
            Ok(pdf_text(&data).unwrap_or_else(|| {
                eprintln!("Document not read");
                String::new()
            }))
        }
        _ => {
            let data = fs::read(path)?;
            if data[..data.len().min(8192)].contains(&0) {
                return Ok(String::new());
            }
            Ok(String::from_utf8_lossy(&data).into_owned())
        }
    }
}

/// Python's `pdf_text`, with pdf-extract for pypdf: each page's text, a
/// blank line between pages, or "" for an encrypted PDF (one that needs no
/// password too, as pypdf's `is_encrypted`). None where the reader fails or
/// panics, as Python's catches whatever pypdf raises.
fn pdf_text(data: &[u8]) -> Option<String> {
    quietly(|| {
        let doc = pdf_extract::Document::load_mem(data).ok()?;
        if doc.is_encrypted() || doc.was_encrypted() {
            return Some(String::new());
        }
        let mut pages = Vec::new();
        for &n in doc.get_pages().keys() {
            let mut text = String::new();
            pdf_extract::output_doc_page(
                &doc,
                &mut pdf_extract::PlainTextOutput::new(&mut text),
                n,
            )
            .ok()?;
            pages.push(text);
        }
        Some(pages.join("\n\n"))
    })
    .flatten()
}

thread_local!(static QUIET: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });

/// `f`'s result, or None if it panics. The panic is not printed: its
/// message could quote the document.
fn quietly<T>(f: impl FnOnce() -> T) -> Option<T> {
    static HOOK: std::sync::Once = std::sync::Once::new();
    HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if !QUIET.with(|q| q.get()) {
                previous(info)
            }
        }));
    });
    QUIET.with(|q| q.set(true));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    QUIET.with(|q| q.set(false));
    result.ok()
}

#[derive(Default)]
struct Paragraph {
    text: String,
    styled: bool,
    level: Option<usize>,
}

#[derive(Clone, Copy, PartialEq)]
enum Tag {
    Paragraph(usize),
    Properties(usize),
    /// `w:t`; true once a child element started: what follows is that
    /// child's tail, not the text.
    Text(bool),
    Other,
}

static HEADING_STYLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^Heading([1-6])$").unwrap());

/// Python's `docx_text`: a Word file's paragraphs, its headings as
/// Markdown headings. None where Python's zipfile or ElementTree raises.
pub fn docx_text<R: io::Read + io::Seek>(file: R) -> Option<String> {
    let mut zip = zip::ZipArchive::new(file).ok()?;
    let entry = zip.by_name("word/document.xml").ok()?;
    if entry.size() > DOCX_XML_MAX {
        return None; // a zip bomb
    }
    let mut xml = Vec::new();
    entry.take(DOCX_XML_MAX + 1).read_to_end(&mut xml).ok()?;
    if xml.len() as u64 > DOCX_XML_MAX {
        return None;
    }
    let paragraphs = word_paragraphs(&xml)?;
    let mut out = Vec::new();
    for p in paragraphs {
        let text = p.text.trim_matches(space);
        if !text.is_empty() {
            out.push(match p.level {
                Some(level) => format!("{} {text}", "#".repeat(level)),
                None => text.to_owned(),
            });
        }
    }
    Some(out.join("\n\n"))
}

/// Each `w:p`, in document order, with the text of its `w:t`, `w:tab` and
/// `w:br` at any depth (a nested paragraph's too, as ElementTree's iter),
/// and the first `w:pPr/w:pStyle`'s heading level.
fn word_paragraphs(xml: &[u8]) -> Option<Vec<Paragraph>> {
    let mut reader = NsReader::from_reader(xml);
    let mut buf = Vec::new();
    let mut paragraphs: Vec<Paragraph> = Vec::new();
    let mut stack: Vec<Tag> = Vec::new();
    let mut root_seen = false;
    let add = |paragraphs: &mut Vec<Paragraph>, stack: &[Tag], text: &str| {
        for tag in stack {
            if let Tag::Paragraph(i) = tag {
                paragraphs[*i].text.push_str(text);
            }
        }
    };
    loop {
        let (ns, event) = reader.read_resolved_event_into(&mut buf).ok()?;
        let word = matches!(ns, ResolveResult::Bound(Namespace(n)) if n == WORD);
        match event {
            Event::Start(ref e) | Event::Empty(ref e) => {
                if stack.is_empty() && root_seen {
                    return None; // a second root element
                }
                root_seen = true;
                if let Some(Tag::Text(started)) = stack.last_mut() {
                    *started = true;
                }
                let local = e.local_name();
                let parent = stack.last().copied();
                let tag = match (word, local.as_ref()) {
                    (true, "p") => {
                        paragraphs.push(Paragraph::default());
                        Tag::Paragraph(paragraphs.len() - 1)
                    }
                    (true, "pPr") => match parent {
                        Some(Tag::Paragraph(i)) => Tag::Properties(i),
                        _ => Tag::Other,
                    },
                    (true, "pStyle") => {
                        if let Some(Tag::Properties(i)) = parent
                            && !paragraphs[i].styled
                        {
                            paragraphs[i].styled = true;
                            let mut val = String::new();
                            for attr in e.attributes() {
                                let attr = attr.ok()?;
                                let (ns, local) = reader.resolver().resolve_attribute(attr.key);
                                if matches!(ns, ResolveResult::Bound(Namespace(n)) if n == WORD)
                                    && local.as_ref() == "val"
                                {
                                    val = attr
                                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                                        .ok()?
                                        .into_owned();
                                }
                            }
                            paragraphs[i].level = HEADING_STYLE
                                .captures(&val)
                                .map(|c| c[1].parse().unwrap_or(0));
                        }
                        Tag::Other
                    }
                    (true, "t") => Tag::Text(false),
                    (true, "tab") => {
                        add(&mut paragraphs, &stack, "\t");
                        Tag::Other
                    }
                    (true, "br") => {
                        add(&mut paragraphs, &stack, "\n");
                        Tag::Other
                    }
                    _ => Tag::Other,
                };
                if matches!(event, Event::Start(_)) {
                    stack.push(tag);
                }
            }
            Event::End(_) => {
                stack.pop()?;
            }
            Event::Text(ref t) => {
                let text = t.xml10_content();
                if !text.chars().all(xml_char) {
                    return None;
                }
                if stack.last() == Some(&Tag::Text(false)) {
                    add(&mut paragraphs, &stack, &text);
                } else if stack.is_empty() && !text.trim_matches(xml_space).is_empty() {
                    return None; // text outside the root
                }
            }
            Event::CData(ref t) => {
                let text = t.xml10_content();
                if !text.chars().all(xml_char) {
                    return None;
                }
                if stack.last() == Some(&Tag::Text(false)) {
                    add(&mut paragraphs, &stack, &text);
                }
            }
            Event::GeneralRef(ref r) => {
                let c = match r.resolve_char_ref().ok()? {
                    Some(c) => c,
                    None => match r.as_ref() {
                        "lt" => '<',
                        "gt" => '>',
                        "amp" => '&',
                        "apos" => '\'',
                        "quot" => '"',
                        _ => return None, // undefined
                    },
                };
                if !xml_char(c) {
                    return None;
                }
                if stack.last() == Some(&Tag::Text(false)) {
                    add(&mut paragraphs, &stack, c.encode_utf8(&mut [0; 4]));
                }
            }
            Event::Eof => {
                return (root_seen && stack.is_empty()).then_some(paragraphs);
            }
            _ => (),
        }
        buf.clear();
    }
}

/// XML 1.0's characters: expat rejects any other, even as `&#...;`.
fn xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..)
}

fn xml_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}

// ------------------------------------------------------------ passages

/// Python's str.splitlines.
fn split_lines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let end = match c {
            '\r' => match chars.peek() {
                Some(&(j, '\n')) => {
                    chars.next();
                    j + 1
                }
                _ => i + 1,
            },
            '\n' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}'
            | '\u{2029}' => i + c.len_utf8(),
            _ => continue,
        };
        out.push(&text[start..i]);
        start = end;
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

static HEADING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^#{1,6}[\s\x1c-\x1f]+(.*?)[\s\x1c-\x1f#]*$").unwrap());

fn sentence_end(c: char) -> bool {
    matches!(c, '.' | '!' | '?' | '。' | '！' | '？')
}

fn chars(s: &str) -> usize {
    s.chars().count()
}

/// The first `n` characters, and the rest.
fn cut(s: &str, n: usize) -> (&str, &str) {
    let i = s.char_indices().nth(n).map_or(s.len(), |(i, _)| i);
    s.split_at(i)
}

/// Python's `SENTENCE_END.split` without its empty pieces: a split after
/// each sentence end, the spaces after it dropped.
fn sentences(paragraph: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut iter = paragraph.char_indices().peekable();
    while let Some((i, c)) = iter.next() {
        if !sentence_end(c) {
            continue;
        }
        let end = i + c.len_utf8();
        out.push(&paragraph[start..end]);
        start = end;
        while let Some(&(j, c)) = iter.peek() {
            if !space(c) {
                break;
            }
            start = j + c.len_utf8();
            iter.next();
        }
    }
    out.push(&paragraph[start..]);
    out.retain(|s| !s.is_empty());
    out
}

/// Python's `pieces`: a paragraph in pieces of at most PASSAGE_CHARS,
/// split at sentence ends, else cut.
pub fn pieces(paragraph: &str) -> Vec<String> {
    if chars(paragraph) <= PASSAGE_CHARS {
        return vec![paragraph.to_owned()];
    }
    let mut out = Vec::new();
    let mut buf = String::new();
    for mut sentence in sentences(paragraph) {
        while chars(sentence) > PASSAGE_CHARS {
            if !buf.is_empty() {
                out.push(std::mem::take(&mut buf));
            }
            let (head, rest) = cut(sentence, PASSAGE_CHARS);
            out.push(head.to_owned());
            sentence = rest;
        }
        if !buf.is_empty() && chars(&buf) + 1 + chars(sentence) > PASSAGE_CHARS {
            out.push(std::mem::take(&mut buf));
        }
        if buf.is_empty() {
            buf = sentence.to_owned();
        } else {
            buf = format!("{buf} {sentence}");
        }
    }
    if !buf.is_empty() {
        out.push(buf);
    }
    out
}

/// Python's `passages`: (heading, text) passages of at most PASSAGE_CHARS;
/// Markdown headings start a new one, paragraphs are packed.
pub fn passages(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut heading = String::new();
    let mut paragraphs: Vec<String> = Vec::new();
    let mut lines: Vec<&str> = Vec::new();
    let end_paragraph = |lines: &mut Vec<&str>, paragraphs: &mut Vec<String>| {
        if !lines.is_empty() {
            paragraphs.push(lines.join("\n"));
            lines.clear();
        }
    };
    let flush = |lines: &mut Vec<&str>,
                 paragraphs: &mut Vec<String>,
                 heading: &str,
                 out: &mut Vec<(String, String)>| {
        end_paragraph(lines, paragraphs);
        let mut buf = String::new();
        for piece in paragraphs.iter().flat_map(|p| pieces(p)) {
            if !buf.is_empty() && chars(&buf) + 2 + chars(&piece) > PASSAGE_CHARS {
                out.push((heading.to_owned(), std::mem::take(&mut buf)));
            }
            if buf.is_empty() {
                buf = piece;
            } else {
                buf = format!("{buf}\n\n{piece}");
            }
        }
        if !buf.is_empty() {
            out.push((heading.to_owned(), buf));
        }
        paragraphs.clear();
    };
    for line in split_lines(text) {
        if let Some(m) = HEADING.captures(line) {
            flush(&mut lines, &mut paragraphs, &heading, &mut out);
            heading = cut(&m[1], 200).0.to_owned();
        } else if !line.trim_matches(space).is_empty() {
            lines.push(line.trim_matches(space));
        } else {
            end_paragraph(&mut lines, &mut paragraphs);
        }
    }
    flush(&mut lines, &mut paragraphs, &heading, &mut out);
    out
}

// --------------------------------------------------------------- terms

/// Capitalised words that are not names worth keeping (they start many
/// sentences or are calendar words).
const COMMON: &[&str] = &[
    "i",
    "ok",
    "am",
    "pm",
    "tbd",
    "faq",
    "etc",
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];
static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z][A-Za-z0-9]*").unwrap());

fn is_upper(s: &str) -> bool {
    s.bytes().any(|b| b.is_ascii_alphabetic()) && !s.bytes().any(|b| b.is_ascii_lowercase())
}

fn is_lower(s: &str) -> bool {
    s.bytes().any(|b| b.is_ascii_alphabetic()) && !s.bytes().any(|b| b.is_ascii_uppercase())
}

/// Python's `terms`: distinctive terms in a passage, first seen first, at
/// most 20: words with an inner capital (openJiuwen), letters with digits
/// (Qwen3, GB10), acronyms (MCP) and capitalised words inside a sentence
/// (names), then Chinese names.
pub fn terms(text: &str, exclude: &[String]) -> Vec<String> {
    let skip: HashSet<String> = exclude.iter().map(|e| casefold(e)).collect();
    let mut out: Vec<String> = Vec::new();
    for m in TOKEN.find_iter(text) {
        let tok = m.as_str();
        let folded = tok.to_ascii_lowercase();
        if COMMON.contains(&folded.as_str())
            || skip.contains(&folded)
            || out.iter().any(|t| t == tok)
            || tok.len() > 40
        {
            continue;
        }
        let before = text[..m.start()]
            .trim_end_matches([' ', '\t', '"', '\'', '(', '“', '‘', '*', '_', '>', '#', '-']);
        let starts = before
            .chars()
            .next_back()
            .is_none_or(|c| matches!(c, '.' | '!' | '?' | '。' | '！' | '？' | '\n' | ':'));
        let rest = &tok[1..];
        let inner = rest.bytes().any(|b| b.is_ascii_uppercase())
            && tok.bytes().any(|b| b.is_ascii_lowercase());
        let mixed = tok.bytes().any(|b| b.is_ascii_digit());
        let acronym = (2..=6).contains(&tok.len()) && is_upper(tok);
        let name =
            tok.len() > 1 && tok.as_bytes()[0].is_ascii_uppercase() && is_lower(rest) && !starts;
        if inner || mixed || acronym || name {
            out.push(tok.to_owned());
            if out.len() == 20 {
                return out;
            }
        }
    }
    for word in chinese_names(text) {
        if !out.contains(&word) && !skip.contains(&casefold(&word)) {
            out.push(word);
            if out.len() == 20 {
                break;
            }
        }
    }
    out
}

/// jieba's tags for people, places, organisations and other proper nouns.
const NAME_TAGS: [&str; 6] = ["nr", "nrfg", "nrt", "ns", "nt", "nz"];

fn han(c: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&c)
}

/// Python's `chinese_names`, with jieba-rs for Python's jieba: the words
/// its dictionary tags as people, places, organisations or other proper
/// nouns, 2 to 8 Han characters. The dictionary loads at the first Chinese
/// note. A name the dictionary lacks can come out otherwise than Python's
/// jieba finds it (its HMM cuts and tags such runs in one pass).
pub fn chinese_names(text: &str) -> Vec<String> {
    static JIEBA: LazyLock<jieba_rs::Jieba> = LazyLock::new(jieba_rs::Jieba::new);
    if !text.chars().any(han) {
        return Vec::new();
    }
    JIEBA
        .tag(text, true)
        .into_iter()
        .filter(|t| {
            NAME_TAGS.contains(&t.tag)
                && t.word.chars().all(han)
                && (2..=8).contains(&t.word.chars().count())
        })
        .map(|t| t.word.to_owned())
        .collect()
}

/// Python's `spoken`: how a term is heard, as a dictionary alias
/// (openJiuwen -> "open jiuwen", Qwen3 -> "qwen 3"); None when it is said
/// as written. The parts are `[A-Z]+(?![a-z])|[A-Z]?[a-z]+|[0-9]+`.
pub fn spoken(term: &str) -> Option<String> {
    let b = term.as_bytes();
    let run = |from: usize, f: fn(&u8) -> bool| b[from..].iter().take_while(|c| f(c)).count();
    let mut parts = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let len = if b[i].is_ascii_uppercase() {
            let n = run(i, u8::is_ascii_uppercase);
            let lower_next = b.get(i + n).is_some_and(u8::is_ascii_lowercase);
            if !lower_next {
                n
            } else if n > 1 {
                n - 1
            } else {
                1 + run(i + 1, u8::is_ascii_lowercase)
            }
        } else if b[i].is_ascii_lowercase() {
            run(i, u8::is_ascii_lowercase)
        } else if b[i].is_ascii_digit() {
            run(i, u8::is_ascii_digit)
        } else {
            0
        };
        if len == 0 {
            // No match here: the next character (whole, if not ASCII).
            i += term[i..].chars().next().map_or(1, char::len_utf8);
            continue;
        }
        parts.push(&term[i..i + len]);
        i += len;
    }
    (parts.len() > 1).then(|| parts.join(" ").to_ascii_lowercase())
}

/// A string as Python's `json.dumps` writes it: ASCII only.
pub(crate) fn py_ascii_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ' '..='~' => out.push(c),
            c => {
                let mut units = [0u16; 2];
                for u in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{u:04x}"));
                }
            }
        }
    }
    out.push('"');
}

/// Python's `json.dumps(list_of_str)`: ASCII only, `", "` between.
fn dumps(words: &[String]) -> String {
    let mut out = String::from("[");
    for (i, w) in words.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        py_ascii_string(&mut out, w);
    }
    out.push(']');
    out
}

// --------------------------------------------------------------- index

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT);
    CREATE TABLE IF NOT EXISTS files(path TEXT PRIMARY KEY, mtime_ns INTEGER, size INTEGER);
    CREATE TABLE IF NOT EXISTS passages(id INTEGER PRIMARY KEY, path TEXT, heading TEXT, text TEXT,
                                        terms TEXT, vector BLOB);
    CREATE INDEX IF NOT EXISTS passages_path ON passages(path);
    CREATE TABLE IF NOT EXISTS noted(key TEXT PRIMARY KEY, at REAL);";

/// Why the index file was started again: Python's exception names.
enum Damaged {
    Database,
    Value,
    Io(io::Error),
}

impl From<rusqlite::Error> for Damaged {
    fn from(_: rusqlite::Error) -> Self {
        Damaged::Database
    }
}

/// What `load` reads: each passage's file and terms, and the counts.
#[derive(Default)]
struct Loaded {
    rows: Vec<Row>,
    /// The normalized vectors, `width` floats per row, as Python's matrix.
    matrix: Vec<f32>,
    width: usize,
    files: i64,
}

/// A passage as Python's `rows` hold it.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub path: String,
    pub heading: String,
    pub text: String,
    pub terms: Vec<String>,
}

/// Python's `Hit`: a passage that matched, with its score.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub row: Row,
    pub score: f32,
}

/// The index as requests see it.
struct View {
    state: &'static str,
    skipped: usize,
    /// The folders of the last scan, resolved, for `label`.
    folders: Vec<PathBuf>,
    loaded: Loaded,
}

pub struct Index {
    db: Mutex<Connection>,
    scanning: tokio::sync::Mutex<()>,
    view: Mutex<View>,
}

fn open_db(path: &Path, model: &str) -> Result<(Connection, Loaded), Damaged> {
    let mut db = Connection::open(path)?;
    // The folder may be open to other users; the passages are the user's notes.
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(Damaged::Io)?;
    db.execute_batch(SCHEMA)?;
    let same = db
        .query_row("SELECT value FROM meta WHERE key = 'model'", [], |row| {
            Ok(matches!(row.get_ref(0)?, ValueRef::Text(t) if t == model.as_bytes()))
        })
        .optional()?
        .unwrap_or(false);
    if !same {
        let tx = db.transaction()?;
        tx.execute("DELETE FROM passages", [])?;
        tx.execute("DELETE FROM files", [])?;
        tx.execute("INSERT OR REPLACE INTO meta VALUES ('model', ?)", [model])?;
        tx.commit()?;
    }
    let loaded = load(&db)?;
    Ok((db, loaded))
}

/// Python's `load`: the passages' rows, which must parse; their vectors
/// must make one matrix.
fn load(db: &Connection) -> Result<Loaded, Damaged> {
    let mut statement =
        db.prepare("SELECT path, heading, text, terms, vector FROM passages ORDER BY id")?;
    let mut rows = statement.query([])?;
    let mut loaded = Loaded::default();
    let mut width = None;
    let text = |value: ValueRef| match value {
        ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned(),
        _ => String::new(),
    };
    while let Some(row) = rows.next()? {
        let path = match row.get_ref(0)? {
            ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned(),
            _ => return Err(Damaged::Value),
        };
        let (heading, body) = (text(row.get_ref(1)?), text(row.get_ref(2)?));
        let terms = match row.get_ref(3)? {
            ValueRef::Text(t) => {
                serde_json::from_slice::<Vec<String>>(t).map_err(|_| Damaged::Value)?
            }
            _ => return Err(Damaged::Value),
        };
        let vector = match row.get_ref(4)? {
            ValueRef::Blob(v) if v.len() % 4 == 0 => v,
            _ => return Err(Damaged::Value),
        };
        if *width.get_or_insert(vector.len()) != vector.len() {
            return Err(Damaged::Value);
        }
        loaded.matrix.extend(
            vector
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes(*b)),
        );
        loaded.rows.push(Row {
            path,
            heading,
            text: body,
            terms,
        });
    }
    loaded.width = width.unwrap_or(0) / 4;
    loaded.files = db.query_row("SELECT COUNT(*) FROM files", [], |row| row.get(0))?;
    Ok(loaded)
}

/// What stopped a scan, by Python's exception names (logged, never the
/// text).
type Stopped = &'static str;

impl Index {
    /// Python's `Index(path, embed, model)`: the folder is made private, a
    /// damaged file is started again. An error turns notes off.
    pub fn open(path: &Path, model: &str) -> io::Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)?;
        }
        let (db, loaded) = match open_db(path, model) {
            Ok(opened) => opened,
            Err(Damaged::Io(e)) => return Err(e),
            Err(damaged) => {
                let kind = if matches!(damaged, Damaged::Value) {
                    "ValueError"
                } else {
                    "DatabaseError"
                };
                eprintln!("Notes index unreadable ({kind}); starting it again");
                fs::remove_file(path)?;
                match open_db(path, model) {
                    Ok(opened) => opened,
                    Err(Damaged::Io(e)) => return Err(e),
                    Err(_) => return Err(io::Error::other("Notes index unusable")),
                }
            }
        };
        let state = if loaded.rows.is_empty() {
            "indexing"
        } else {
            "ready"
        };
        Ok(Self {
            db: Mutex::new(db),
            scanning: tokio::sync::Mutex::new(()),
            view: Mutex::new(View {
                state,
                skipped: 0,
                folders: Vec::new(),
                loaded,
            }),
        })
    }

    /// An index of these rows (path, terms), for tests.
    #[cfg(test)]
    fn in_memory(rows: Vec<Row>, matrix: Vec<f32>, folders: Vec<PathBuf>) -> Self {
        let width = if rows.is_empty() {
            0
        } else {
            matrix.len() / rows.len()
        };
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        Self {
            db: Mutex::new(db),
            scanning: tokio::sync::Mutex::new(()),
            view: Mutex::new(View {
                state: "ready",
                skipped: 0,
                folders,
                loaded: Loaded {
                    rows,
                    matrix,
                    width,
                    files: 0,
                },
            }),
        }
    }

    /// `/v1/capabilities`' counts.
    fn counts(&self) -> Value {
        let view = self.view.lock().unwrap();
        json!({"enabled": true, "files": view.loaded.files, "passages": view.loaded.rows.len(),
               "skipped": view.skipped, "indexing": view.state})
    }

    /// Python's `scan`: one pass, indexing new and changed notes and
    /// dropping vanished ones. Stops (state "failed") when the embedding
    /// server fails; the next pass retries what is left.
    pub async fn scan(&self, settings: &Settings, worker: &Worker) {
        let _scanning = self.scanning.lock().await;
        {
            let mut view = self.view.lock().unwrap();
            view.state = "indexing";
            view.folders = settings
                .folders
                .iter()
                .map(|f| resolve(&expand_user(f)))
                .collect();
        }
        let mut changed = false;
        let result = self.pass(settings, worker, &mut changed).await;
        self.view.lock().unwrap().state = match result {
            Ok(()) => "ready",
            Err(kind) => {
                eprintln!("Notes scan stopped: {kind}");
                "failed"
            }
        };
        if changed {
            // As Python's `finally: self.load()`; its error ends the pass.
            let loaded = load(&self.db.lock().unwrap());
            match loaded {
                Ok(loaded) => self.view.lock().unwrap().loaded = loaded,
                Err(_) => eprintln!("Notes pass failed: ValueError"),
            }
        }
    }

    async fn pass(
        &self,
        settings: &Settings,
        worker: &Worker,
        changed: &mut bool,
    ) -> Result<(), Stopped> {
        let walk = settings.clone();
        let (found, skipped) = tokio::task::spawn_blocking(move || note_files(&walk))
            .await
            .map_err(|_| "RuntimeError")?;
        self.view.lock().unwrap().skipped = skipped;
        let mut current: HashMap<String, (i64, i64)> = HashMap::new();
        for p in found {
            let (Ok(st), Some(key)) = (fs::metadata(&p), p.to_str()) else {
                continue;
            };
            let mtime_ns = st.mtime() * 1_000_000_000 + st.mtime_nsec();
            current.insert(key.to_owned(), (mtime_ns, st.size() as i64));
        }
        let known: HashMap<String, (Option<i64>, Option<i64>)> = {
            let db = self.db.lock().unwrap();
            let mut statement = db
                .prepare("SELECT path, mtime_ns, size FROM files")
                .map_err(|_| "DatabaseError")?;
            let rows = statement
                .query_map([], |row| {
                    Ok((row.get(0)?, (row.get(1).ok(), row.get(2).ok())))
                })
                .map_err(|_| "DatabaseError")?;
            rows.collect::<Result<_, _>>()
                .map_err(|_| "DatabaseError")?
        };
        let gone: Vec<&String> = known.keys().filter(|p| !current.contains_key(*p)).collect();
        let mut new: Vec<&String> = current
            .iter()
            .filter(|(p, (m, s))| known.get(*p) != Some(&(Some(*m), Some(*s))))
            .map(|(p, _)| p)
            .collect();
        new.sort();
        *changed = !gone.is_empty() || !new.is_empty();
        {
            let mut db = self.db.lock().unwrap();
            let tx = db.transaction().map_err(|_| "DatabaseError")?;
            for p in gone {
                tx.execute("DELETE FROM passages WHERE path = ?", [p])
                    .and_then(|_| tx.execute("DELETE FROM files WHERE path = ?", [p]))
                    .map_err(|_| "DatabaseError")?;
            }
            tx.commit().map_err(|_| "DatabaseError")?;
        }
        for p in new {
            self.add(p, current[p], worker).await?;
        }
        Ok(())
    }

    /// Python's `add`: a note's passages, their terms and vectors, in place
    /// of what the index had for it.
    async fn add(&self, path: &str, stamp: (i64, i64), worker: &Worker) -> Result<(), Stopped> {
        let file = PathBuf::from(path);
        let read = tokio::task::spawn_blocking(move || {
            read_note(&file).map(|text| {
                let parts = passages(&text);
                let found: Vec<Vec<String>> = parts
                    .iter()
                    .map(|(h, t)| terms(&format!("{h}. {t}"), &[]))
                    .collect();
                (parts, found)
            })
        })
        .await
        .map_err(|_| "RuntimeError")?;
        let Ok((parts, found)) = read else {
            return Ok(()); // gone or unreadable since the walk; the next pass sees it again
        };
        let mut vectors = Vec::with_capacity(parts.len());
        for batch in parts.chunks(BATCH) {
            let texts: Vec<String> = batch
                .iter()
                .map(|(h, t)| {
                    if h.is_empty() {
                        t.clone()
                    } else {
                        format!("{h}\n{t}")
                    }
                })
                .collect();
            vectors.extend(worker.embed(&texts).await?);
        }
        if vectors.len() != parts.len() {
            return Err("ValueError");
        }
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction().map_err(|_| "DatabaseError")?;
        let write = || -> rusqlite::Result<()> {
            tx.execute("DELETE FROM passages WHERE path = ?", [path])?;
            for (((heading, body), vector), words) in parts.iter().zip(&vectors).zip(&found) {
                tx.execute(
                    "INSERT INTO passages(path, heading, text, terms, vector) VALUES (?, ?, ?, ?, ?)",
                    params![path, heading, body, dumps(words), normalized(vector)],
                )?;
            }
            tx.execute(
                "INSERT OR REPLACE INTO files VALUES (?, ?, ?)",
                params![path, stamp.0, stamp.1],
            )?;
            Ok(())
        };
        write().map_err(|_| "DatabaseError")?;
        tx.commit().map_err(|_| "DatabaseError")
    }

    /// Python's `remember`: `answer` was written with the user's notes in
    /// the prompt; the newest 10,000 are kept, by hash only.
    pub fn remember(&self, answer: &str) {
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        let mut db = self.db.lock().unwrap();
        let written = db.transaction().and_then(|tx| {
            tx.execute(
                "INSERT OR REPLACE INTO noted VALUES (?, ?)",
                params![noted_key(answer), at],
            )?;
            tx.execute(
                "DELETE FROM noted WHERE key NOT IN (SELECT key FROM noted ORDER BY at DESC LIMIT ?)",
                [NOTED],
            )?;
            tx.commit()
        });
        if written.is_err() {
            eprintln!("Notes answer not remembered: DatabaseError");
        }
    }

    /// Python's `carries`: whether any of these earlier answers was written
    /// from the user's notes.
    pub fn carries<'a>(&self, answers: impl IntoIterator<Item = &'a str>) -> bool {
        let keys: Vec<String> = answers.into_iter().map(noted_key).collect();
        if keys.is_empty() {
            return false;
        }
        let db = self.db.lock().unwrap();
        let sql = format!(
            "SELECT 1 FROM noted WHERE key IN ({}) LIMIT 1",
            vec!["?"; keys.len()].join(",")
        );
        db.prepare(&sql)
            .and_then(|mut s| s.exists(rusqlite::params_from_iter(&keys)))
            .unwrap_or(false)
    }

    /// Python's `search`: the best `k` passages for a vector, at least
    /// `min_score`; none when its width differs.
    pub fn search(&self, vector: &[f32], k: usize, min_score: f64) -> Vec<Hit> {
        let view = self.view.lock().unwrap();
        let loaded = &view.loaded;
        if loaded.rows.is_empty() || vector.len() != loaded.width {
            return Vec::new();
        }
        let norm = norm(vector);
        let q: Vec<f32> = vector.iter().map(|&x| x / norm).collect();
        let mut scores: Vec<(usize, f32)> = loaded
            .matrix
            .chunks_exact(loaded.width.max(1))
            .map(|row| {
                row.iter()
                    .zip(&q)
                    .map(|(a, b)| f64::from(*a) * f64::from(*b))
                    .sum::<f64>() as f32
            })
            .enumerate()
            .collect();
        // Python's argsort(-scores): best first.
        scores.sort_by(|a, b| b.1.total_cmp(&a.1));
        scores
            .into_iter()
            .take(k)
            .filter(|&(_, score)| f64::from(score) >= min_score)
            .map(|(i, score)| Hit {
                row: loaded.rows[i].clone(),
                score,
            })
            .collect()
    }

    /// Python's `query`: the best passages for a request; none when the
    /// index is empty or the embedding server fails or takes over 2 s.
    pub async fn query(&self, worker: &Worker, text: &str, k: usize, min_score: f64) -> Vec<Hit> {
        if self.view.lock().unwrap().loaded.rows.is_empty() {
            return Vec::new();
        }
        let embedded =
            tokio::time::timeout(QUERY_SECONDS, worker.embed(&[format!("{QUERY}{text}")])).await;
        let vector = match embedded {
            Ok(Ok(vectors)) => match vectors.into_iter().next() {
                Some(vector) => vector,
                None => {
                    eprintln!("Notes query failed: IndexError");
                    return Vec::new();
                }
            },
            Ok(Err(kind)) => {
                eprintln!("Notes query failed: {kind}");
                return Vec::new();
            }
            Err(_) => {
                eprintln!("Notes query failed: TimeoutError");
                return Vec::new();
            }
        };
        self.search(&vector, k, min_score)
    }

    /// Python's `label`: what the model is shown for a note, its folder's
    /// name and the path inside it.
    pub fn label(&self, path: &str) -> String {
        let p = Path::new(path);
        for folder in &self.view.lock().unwrap().folders {
            if let Ok(inside) = p.strip_prefix(folder) {
                let name = folder
                    .file_name()
                    .map_or(String::new(), |n| n.to_string_lossy().into_owned());
                return format!("{name}/{}", inside.to_string_lossy());
            }
        }
        p.file_name()
            .map_or(String::new(), |n| n.to_string_lossy().into_owned())
    }

    /// Python's `term_list`: the terms found in the notes, by how many
    /// files use them, for the user to review.
    pub fn term_list(&self, exclude: &[String], extra: &[String]) -> Value {
        let skip: HashSet<String> = exclude.iter().map(|e| casefold(e)).collect();
        let view = self.view.lock().unwrap();
        // In the order first seen, as Python's dict, for its stable sort.
        let mut order: Vec<&str> = Vec::new();
        let mut files: HashMap<&str, HashSet<&str>> = HashMap::new();
        for Row {
            path, terms: found, ..
        } in &view.loaded.rows
        {
            for t in found {
                if skip.contains(&casefold(t)) {
                    continue;
                }
                files
                    .entry(t)
                    .or_insert_with(|| {
                        order.push(t);
                        HashSet::new()
                    })
                    .insert(path);
            }
        }
        let mut ranked: Vec<(usize, String, &str)> = order
            .iter()
            .map(|t| (files[t].len(), casefold(t), *t))
            .collect();
        ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        ranked.truncate(2000);
        let terms: Vec<Value> = ranked
            .iter()
            .map(|(n, _, t)| json!({"term": t, "alias": spoken(t), "files": n}))
            .collect();
        json!({"terms": terms, "excluded": exclude, "extra": extra})
    }
}

/// Python's `np.linalg.norm(v) or 1`, in float32.
fn norm(vector: &[f32]) -> f32 {
    let norm = vector
        .iter()
        .map(|&x| f64::from(x) * f64::from(x))
        .sum::<f64>()
        .sqrt() as f32;
    if norm == 0.0 { 1.0 } else { norm }
}

/// A vector as Python stores it: float32, divided by its norm (unless 0),
/// little-endian bytes.
fn normalized(vector: &[f32]) -> Vec<u8> {
    let norm = norm(vector);
    vector
        .iter()
        .flat_map(|&x| (x / norm).to_le_bytes())
        .collect()
}

/// Python's `noted_key`: an answer's fingerprint, the same whether the app
/// sends it back, cut at 8,000 characters, or a labelled session keeps it
/// as "[To S1] ...". Only the hash is stored, never the text.
pub fn noted_key(text: &str) -> String {
    use sha2::{Digest, Sha256};
    static LABEL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\[To [^\]]*\][\s\x1c-\x1f]*").unwrap());
    let stripped = text.trim_matches(space);
    let plain = LABEL.replace(stripped, "");
    let hash = Sha256::digest(cut(&plain, 2000).0.as_bytes());
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

// --------------------------------------------------------------- notes

struct Inner {
    file: Mutex<SettingsFile>,
    index: Index,
    worker: Worker,
    rescan: tokio::sync::Notify,
}

/// Notes on: the settings file, the index, and the model that embeds.
#[derive(Clone)]
pub struct Notes(Arc<Inner>);

/// Python's `notes_db`: OPENVOICE_DATA_DIR (default `~/.openvoice`), then
/// notes.sqlite.
fn notes_db() -> PathBuf {
    data_dir().join("notes.sqlite")
}

/// OPENVOICE_DATA_DIR as Python reads it: `~/.openvoice` by default.
pub(crate) fn data_dir() -> PathBuf {
    let dir = std::env::var("OPENVOICE_DATA_DIR").unwrap_or_else(|_| "~/.openvoice".into());
    if dir.is_empty() {
        PathBuf::from(".")
    } else {
        expand_user(&dir)
    }
}

impl Notes {
    /// As Python at start-up: off, and the index deleted, unless
    /// OPENVOICE_NOTES is set; then the embedding route joins the worker's
    /// stages. A data folder that can't be written leaves notes off.
    pub fn start(worker: Option<&mut Worker>) -> io::Result<Option<Self>> {
        let db = notes_db();
        let settings = std::env::var("OPENVOICE_NOTES").unwrap_or_default();
        if settings.is_empty() {
            // Turned off: the index goes; the notes themselves are never touched.
            return match fs::remove_file(&db) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(None),
            };
        }
        let Some(worker) = worker else {
            eprintln!("Notes off: no model servers");
            return Ok(None);
        };
        let route = Worker::embed_route()?;
        let index = match Index::open(&db, route.model()) {
            Ok(index) => index,
            Err(e) => {
                eprintln!("Notes off: data folder unusable ({})", io_kind(&e));
                return Ok(None);
            }
        };
        worker.add_embed(route);
        Ok(Some(Self(Arc::new(Inner {
            file: Mutex::new(SettingsFile {
                path: expand_user(&settings),
                key: None,
                value: None,
            }),
            index,
            worker: worker.clone(),
            rescan: tokio::sync::Notify::new(),
        }))))
    }

    /// Python's `notes_settings()`: None until a valid settings file was
    /// read.
    pub fn settings(&self) -> Option<Arc<Settings>> {
        self.0.file.lock().unwrap().get()
    }

    /// Python's `keep_notes`: index at start-up, then every rescan_minutes
    /// or on POST /v1/notes/reindex.
    pub fn keep(&self) {
        let notes = self.clone();
        tokio::spawn(async move {
            loop {
                let settings = notes.settings();
                if let Some(settings) = &settings {
                    notes.0.index.scan(settings, &notes.0.worker).await;
                }
                let minutes = settings.map_or(5.0, |s| s.rescan_minutes);
                let _ = tokio::time::timeout(
                    Duration::from_secs_f64(minutes * 60.0),
                    notes.0.rescan.notified(),
                )
                .await;
            }
        });
    }

    /// Python's `searches_notes`: whether a request looks in the notes: not
    /// for selected text, nor with answers off.
    pub fn searches(&self, selected_text: &str) -> bool {
        self.settings()
            .is_some_and(|s| s.answers && selected_text.is_empty())
    }

    /// Python's `notes_for`: passages that match a request, at most 4 and
    /// about 3,000 characters.
    pub async fn notes_for(&self, raw: &str, selected_text: &str) -> Vec<Hit> {
        let Some(settings) = self.settings().filter(|_| self.searches(selected_text)) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        let mut room = 3000;
        for hit in self
            .0
            .index
            .query(&self.0.worker, raw, 4, settings.min_score)
            .await
        {
            let len = hit.row.text.chars().count();
            if len > room {
                break;
            }
            room -= len;
            found.push(hit);
        }
        found
    }

    pub fn carries<'a>(&self, answers: impl IntoIterator<Item = &'a str>) -> bool {
        self.0.index.carries(answers)
    }

    pub fn remember(&self, answer: &str) {
        self.0.index.remember(answer)
    }

    pub fn label(&self, path: &str) -> String {
        self.0.index.label(path)
    }

    /// The embedding model's name, for results' `models`.
    pub fn model(&self) -> String {
        self.0.worker.models().embed.clone()
    }

    /// Python's `learn_terms`: after an utterance's final in a dictation
    /// mode, terms from notes that match it join the session's (the latest
    /// 20), for the recognizer's next utterances.
    pub async fn learn_terms(&self, raw: &str, known: &[String], session: &Mutex<Vec<String>>) {
        let Some(settings) = self.settings() else {
            return;
        };
        if raw.is_empty() || !settings.dictation || !worth_looking_up(raw) {
            return;
        }
        let hits = self
            .0
            .index
            .query(&self.0.worker, raw, 3, settings.min_score)
            .await;
        let new = dictation_terms(&hits, &settings, known);
        let mut terms = session.lock().unwrap();
        let mut all: Vec<String> = terms.iter().filter(|t| !new.contains(t)).cloned().collect();
        all.extend(new);
        let extra = all.len().saturating_sub(DICTATION_TERMS);
        all.drain(..extra);
        *terms = all;
    }

    /// POST /v1/notes/reindex: a pass now, or right after the one running.
    pub fn reindex(&self) {
        self.0.rescan.notify_one();
    }

    pub fn term_list(&self, settings: &Settings) -> Value {
        self.0
            .index
            .term_list(&settings.exclude_terms, &settings.extra_terms)
    }

    /// `/v1/capabilities`' `notes`.
    pub fn capabilities(notes: Option<&Self>) -> Value {
        match notes {
            Some(notes) if notes.settings().is_some() => notes.0.index.counts(),
            _ => json!({"enabled": false}),
        }
    }
}

/// At most this many spelling hints from notes per dictation.
pub const DICTATION_TERMS: usize = 20;

/// Python's `dictation_terms`: spelling hints for a dictation from its best
/// 3 matching passages: their terms, plus extra_terms a passage mentions,
/// without exclude_terms or terms already in `known` (case-folded), at
/// most 20.
pub fn dictation_terms(hits: &[Hit], settings: &Settings, known: &[String]) -> Vec<String> {
    let mut skip: HashSet<String> = settings
        .exclude_terms
        .iter()
        .chain(known)
        .map(|t| casefold(t))
        .collect();
    let best = &hits[..hits.len().min(3)];
    let mentioned = casefold(
        &best
            .iter()
            .map(|h| h.row.text.as_str())
            .collect::<Vec<_>>()
            .join(" "),
    );
    let found = best.iter().flat_map(|h| h.row.terms.iter()).chain(
        settings
            .extra_terms
            .iter()
            .filter(|t| mentioned.contains(&casefold(t))),
    );
    let mut out = Vec::new();
    for t in found {
        if skip.insert(casefold(t)) {
            out.push(t.clone());
        }
    }
    out.truncate(DICTATION_TERMS);
    out
}

/// Python's `worth_looking_up`: a dictation long enough to say what it is
/// about, 3 words or 6 Han characters.
pub fn worth_looking_up(text: &str) -> bool {
    static WORD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\p{L}\p{N}&&[^\p{Nd}]]+|\p{Nd}+").unwrap());
    let han = |c: char| ('\u{4e00}'..='\u{9fff}').contains(&c);
    let spaced: String = text.chars().map(|c| if han(c) { ' ' } else { c }).collect();
    WORD.find_iter(&spaced).count() >= 3 || text.chars().filter(|&c| han(c)).count() >= 6
}

/// Python's exception names for the errors a data folder gives.
fn io_kind(e: &io::Error) -> &'static str {
    match e.kind() {
        io::ErrorKind::PermissionDenied => "PermissionError",
        io::ErrorKind::NotFound => "FileNotFoundError",
        io::ErrorKind::AlreadyExists => "FileExistsError",
        io::ErrorKind::NotADirectory => "NotADirectoryError",
        io::ErrorKind::IsADirectory => "IsADirectoryError",
        _ => "OSError",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cases(name: &str) -> Vec<Value> {
        let all: Value =
            serde_json::from_str(include_str!("../tests/fixtures/notes-parity.json")).unwrap();
        all[name].as_array().unwrap().clone()
    }

    fn strings(v: &Value) -> Vec<String> {
        serde_json::from_value(v.clone()).unwrap()
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// What Python's `model_dump()` gives for these settings.
    fn dumped(s: &Settings) -> Value {
        json!({
            "folders": s.folders, "extensions": s.extensions, "max_file_kb": s.max_file_kb,
            "max_files": s.max_files, "min_score": s.min_score, "rescan_minutes": s.rescan_minutes,
            "use_for": {"answers": s.answers, "dictation": s.dictation},
            "exclude_terms": s.exclude_terms, "extra_terms": s.extra_terms,
        })
    }

    #[test]
    fn settings_match_python() {
        for case in cases("settings") {
            let got = parse_settings(case["json"].as_str().unwrap().as_bytes()).map(|s| dumped(&s));
            let want = Some(&case["settings"]).filter(|v| !v.is_null());
            // Python dumps 5 for an int field and 5.0 for a float one.
            let same = match (&got, want) {
                (Some(g), Some(w)) => {
                    g.as_object()
                        .unwrap()
                        .iter()
                        .all(|(k, v)| match (v, &w[k]) {
                            (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
                            (a, b) => a == b,
                        })
                }
                (None, None) => true,
                _ => false,
            };
            assert!(same, "{}: {got:?} != {want:?}", case["json"]);
        }
    }

    #[test]
    fn passages_match_python() {
        for case in cases("passages") {
            let got: Vec<Value> = passages(case["text"].as_str().unwrap())
                .into_iter()
                .map(|(h, t)| json!([h, t]))
                .collect();
            assert_eq!(Value::from(got), case["passages"], "{:?}", case["text"]);
        }
    }

    #[test]
    fn terms_match_python() {
        for case in cases("terms") {
            let got = terms(case["text"].as_str().unwrap(), &strings(&case["exclude"]));
            assert_eq!(got, strings(&case["terms"]), "{:?}", case["text"]);
        }
    }

    #[test]
    fn spoken_matches_python() {
        for case in cases("spoken") {
            let term = case["term"].as_str().unwrap();
            assert_eq!(spoken(term).as_deref(), case["alias"].as_str(), "{term:?}");
        }
    }

    #[test]
    fn stored_terms_are_pythons_json() {
        for case in cases("dumps") {
            assert_eq!(
                dumps(&strings(&case["words"])),
                case["json"].as_str().unwrap()
            );
        }
    }

    #[test]
    fn notes_decode_as_python() {
        let dir = tempfile();
        for (i, case) in cases("decoded").iter().enumerate() {
            let path = dir.join(format!("{i}.md"));
            fs::write(&path, hex(case["hex"].as_str().unwrap())).unwrap();
            assert_eq!(
                read_note(&path).unwrap(),
                case["text"].as_str().unwrap(),
                "{}",
                case["hex"]
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pdfs_give_pythons_passages() {
        let dir = tempfile();
        for (i, case) in cases("pdf").iter().enumerate() {
            let path = dir.join(format!("{i}.pdf"));
            fs::write(&path, hex(case["hex"].as_str().unwrap())).unwrap();
            let got: Vec<Value> = passages(&read_note(&path).unwrap())
                .into_iter()
                .map(|(h, t)| json!([h, t]))
                .collect();
            assert_eq!(Value::from(got), case["passages"], "pdf {i}");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    // Where pdf-extract and pypdf differ: a line with no text between two
    // lines is a blank line here, and pypdf drops it.
    #[test]
    fn a_pdfs_blank_line_is_kept() {
        let page = cases("pdf")[2]["hex"].as_str().unwrap().to_owned();
        let one = String::from_utf8(hex(&page)).unwrap();
        let two = one.replace(
            "(Sam met Priya about openJiuwen.) Tj T*",
            "(Sam met Priya.) Tj T*\n() Tj T*\n(About openJiuwen.) Tj T*",
        );
        // The stream's length and the offsets after it move.
        let shift = two.len() - one.len();
        let fixed = fix_pdf(&two, shift);
        assert_eq!(
            pdf_text(fixed.as_bytes()).unwrap().trim(),
            "Sam met Priya.\n\nAbout openJiuwen."
        );
    }

    /// The PDF with its content stream's /Length and the cross-reference
    /// offsets after it moved on by `shift` bytes.
    fn fix_pdf(text: &str, shift: usize) -> String {
        let stream = text.find("stream\n").unwrap();
        let length = Regex::new(r"/Length (\d+)").unwrap();
        let mut out = length
            .replace(text, |c: &regex::Captures| {
                format!("/Length {}", c[1].parse::<usize>().unwrap() + shift)
            })
            .into_owned();
        let xref = Regex::new(r"(?m)^(\d{10}) 00000 n $").unwrap();
        out = xref
            .replace_all(&out, |c: &regex::Captures| {
                let at: usize = c[1].parse().unwrap();
                format!("{:010} 00000 n ", if at > stream { at + shift } else { at })
            })
            .into_owned();
        let start = Regex::new(r"startxref\n(\d+)").unwrap();
        start
            .replace(&out, |c: &regex::Captures| {
                format!("startxref\n{}", c[1].parse::<usize>().unwrap() + shift)
            })
            .into_owned()
    }

    #[test]
    fn word_files_read_as_python() {
        let dir = tempfile();
        for (i, case) in cases("docx").iter().enumerate() {
            let path = dir.join(format!("{i}.docx"));
            fs::write(&path, hex(case["hex"].as_str().unwrap())).unwrap();
            assert_eq!(
                read_note(&path).unwrap(),
                case["text"].as_str().unwrap(),
                "{}",
                case["xml"]
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn term_list_matches_python() {
        for case in cases("term_list") {
            let rows = case["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| Row {
                    path: r[0].as_str().unwrap().to_owned(),
                    heading: String::new(),
                    text: String::new(),
                    terms: strings(&r[1]),
                })
                .collect();
            let index = Index::in_memory(rows, Vec::new(), Vec::new());
            let got = index.term_list(&strings(&case["exclude"]), &strings(&case["extra"]));
            assert_eq!(got, case["list"]);
        }
    }

    #[test]
    fn noted_keys_match_python() {
        for case in cases("noted_key") {
            let text = case["text"].as_str().unwrap();
            assert_eq!(noted_key(text), case["key"].as_str().unwrap(), "{text:?}");
        }
    }

    fn floats(v: &Value) -> Vec<f32> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_f64().unwrap() as f32)
            .collect()
    }

    fn row(path: &str) -> Row {
        Row {
            path: path.into(),
            heading: String::new(),
            text: String::new(),
            terms: Vec::new(),
        }
    }

    #[test]
    fn search_matches_python() {
        for case in cases("search") {
            let matrix: Vec<Vec<f32>> = case["matrix"]
                .as_array()
                .unwrap()
                .iter()
                .map(floats)
                .collect();
            let rows = (0..matrix.len()).map(|i| row(&format!("p{i}"))).collect();
            let index = Index::in_memory(rows, matrix.concat(), Vec::new());
            let hits = index.search(
                &floats(&case["query"]),
                case["k"].as_u64().unwrap() as usize,
                case["min_score"].as_f64().unwrap(),
            );
            let want = case["hits"].as_array().unwrap();
            assert_eq!(hits.len(), want.len(), "{case}");
            for (hit, want) in hits.iter().zip(want) {
                assert_eq!(hit.row.path, format!("p{}", want[0]), "{case}");
                assert!(
                    (f64::from(hit.score) - want[1].as_f64().unwrap()).abs() < 1e-5,
                    "{case}"
                );
            }
        }
    }

    #[test]
    fn labels_match_python() {
        for case in cases("label") {
            let folders = strings(&case["folders"])
                .into_iter()
                .map(PathBuf::from)
                .collect();
            let index = Index::in_memory(Vec::new(), Vec::new(), folders);
            let path = case["path"].as_str().unwrap();
            assert_eq!(index.label(path), case["label"].as_str().unwrap(), "{case}");
        }
    }

    #[test]
    fn answers_from_notes_are_recognised_later() {
        let tmp = tempfile();
        let db = tmp.join("notes.sqlite");
        let index = Index::open(&db, "m").unwrap();
        assert!(!index.carries(["Monday."]));
        index.remember("Monday.");
        assert!(index.carries(["What?", "  Monday. "]) && index.carries(["[To S1] Monday."]));
        assert!(!index.carries(["Tuesday."]) && !index.carries([]));
        drop(index);
        // Kept across a restart, whatever the model.
        assert!(
            Index::open(&db, "another-model")
                .unwrap()
                .carries(["Monday."])
        );
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn worth_looking_up_matches_python() {
        for case in cases("worth_looking_up") {
            let text = case["text"].as_str().unwrap();
            assert_eq!(
                worth_looking_up(text),
                case["worth"].as_bool().unwrap(),
                "{text:?}"
            );
        }
    }

    // Python's test_dictation_terms_rules, and more cases from Python.
    #[test]
    fn dictation_terms_match_python() {
        for case in cases("dictation_terms") {
            let hits: Vec<Hit> = case["hits"]
                .as_array()
                .unwrap()
                .iter()
                .map(|h| Hit {
                    row: Row {
                        path: String::new(),
                        heading: String::new(),
                        text: h[0].as_str().unwrap().to_owned(),
                        terms: strings(&h[1]),
                    },
                    score: 0.9,
                })
                .collect();
            let settings = parse_settings(
                json!({"folders": ["~/n"], "exclude_terms": case["exclude"], "extra_terms": case["extra"]})
                    .to_string()
                    .as_bytes(),
            )
            .unwrap();
            let got = dictation_terms(&hits, &settings, &strings(&case["known"]));
            assert_eq!(got, strings(&case["terms"]), "{case}");
        }
    }

    /// A new, empty folder of this test's own.
    fn tempfile() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("openvoice-notes-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        resolve(&dir)
    }

    fn settings(folders: &[&Path]) -> Settings {
        let folders: Vec<String> = folders
            .iter()
            .map(|f| f.to_str().unwrap().to_owned())
            .collect();
        parse_settings(json!({"folders": folders}).to_string().as_bytes()).unwrap()
    }

    // As Python's test_note_files_stay_inside_the_folders.
    #[test]
    fn note_files_stay_inside_the_folders() {
        let tmp = tempfile();
        let (notes, outside) = (tmp.join("notes"), tmp.join("outside"));
        fs::create_dir_all(notes.join(".hidden")).unwrap();
        fs::create_dir(&outside).unwrap();
        for (name, text) in [
            ("a.md", "alpha"),
            ("b.txt", "beta"),
            ("c.jpg", "x"),
            (".d.md", "hidden file"),
            (".hidden/e.md", "hidden folder"),
        ] {
            fs::write(notes.join(name), text).unwrap();
        }
        fs::write(outside.join("f.md"), "outside").unwrap();
        std::os::unix::fs::symlink(&outside, notes.join("link")).unwrap();
        std::os::unix::fs::symlink(outside.join("f.md"), notes.join("g.md")).unwrap();
        fs::write(notes.join("big.md"), "x".repeat(3000)).unwrap();
        let mut s = settings(&[&notes]);
        s.max_file_kb = 2;
        let (found, skipped) = note_files(&s);
        let names: Vec<_> = found
            .iter()
            .map(|p| p.file_name().unwrap().to_str().unwrap())
            .collect();
        assert_eq!((names, skipped), (vec!["a.md", "b.txt"], 1));
        assert!(found.iter().all(|p| p.is_absolute()));
        fs::remove_dir_all(tmp).unwrap();
    }

    // As Python's os.walk: a folder's files, then its folders, in order;
    // folders named twice are walked once.
    #[test]
    fn note_files_walk_in_pythons_order() {
        let tmp = tempfile();
        // Not "B" beside "b": a Mac's file system ignores case.
        for p in [
            "b/z.md", "b/a.md", "a/y.md", "C/x.md", "top.md", "a/c/d.MD", "a.x/e.md", "f.Md",
        ] {
            let path = tmp.join(p);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "x").unwrap();
        }
        let (found, skipped) = note_files(&settings(&[&tmp, &tmp.join("a")]));
        let rel: Vec<_> = found
            .iter()
            .map(|p| p.strip_prefix(&tmp).unwrap().to_str().unwrap())
            .collect();
        assert_eq!(
            rel,
            [
                "f.Md", "top.md", "C/x.md", "a/y.md", "a/c/d.MD", "a.x/e.md", "b/a.md", "b/z.md"
            ]
        );
        assert_eq!(skipped, 0);
        fs::remove_dir_all(tmp).unwrap();
    }

    // As Python's test_note_files_stop_at_the_file_limit and
    // test_documents_may_be_larger_files_than_notes.
    #[test]
    fn note_files_stop_at_the_limits() {
        let tmp = tempfile();
        for i in 0..5 {
            fs::write(tmp.join(format!("{i}.md")), "x").unwrap();
        }
        let mut s = settings(&[&tmp]);
        s.max_files = 3;
        let (found, skipped) = note_files(&s);
        assert_eq!((found.len(), skipped), (3, 2));
        let docs = tempfile();
        fs::write(docs.join("a.docx"), vec![b' '; 3000]).unwrap();
        fs::write(docs.join("b.docx"), vec![b' '; 50000]).unwrap();
        fs::write(docs.join("c.md"), "x".repeat(3000)).unwrap();
        let mut s = settings(&[&docs]);
        s.max_file_kb = 2;
        let (found, skipped) = note_files(&s);
        assert_eq!(found, [docs.join("a.docx")]);
        assert_eq!(skipped, 2);
        fs::remove_dir_all(tmp).unwrap();
        fs::remove_dir_all(docs).unwrap();
    }

    #[test]
    fn the_settings_file_keeps_its_last_valid_settings() {
        let tmp = tempfile();
        let path = tmp.join("notes.json");
        let mut file = SettingsFile {
            path: path.clone(),
            key: None,
            value: None,
        };
        assert!(file.get().is_none());
        fs::write(&path, r#"{"folders": ["~/n"]}"#).unwrap();
        assert_eq!(file.get().unwrap().folders, ["~/n"]);
        fs::write(&path, "{oops").unwrap();
        assert_eq!(file.get().unwrap().folders, ["~/n"]);
        fs::write(&path, r#"{"folders": ["~/m"], "min_score": 0.5}"#).unwrap();
        assert_eq!(file.get().unwrap().folders, ["~/m"]);
        fs::write(
            &path,
            format!(
                r#"{{"folders": ["~/n"], "extra_terms": ["{}"]}}"#,
                "x".repeat(300 * 1024)
            ),
        )
        .unwrap();
        assert_eq!(file.get().unwrap().folders, ["~/m"]); // over 256 KiB
        fs::remove_file(&path).unwrap();
        assert_eq!(file.get().unwrap().folders, ["~/m"]);
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn home_is_expanded_as_python() {
        let home = std::env::var("HOME").unwrap();
        let home = home.trim_end_matches('/');
        assert_eq!(
            expand_user("~"),
            PathBuf::from(if home.is_empty() { "/" } else { home })
        );
        assert_eq!(expand_user("~/n"), PathBuf::from(format!("{home}/n")));
        assert_eq!(expand_user("a/~"), PathBuf::from("a/~"));
        assert_eq!(expand_user("~x/n"), PathBuf::from("~x/n"));
    }

    // As Python's test_a_damaged_index_file_starts_again,
    // test_the_index_file_is_private_even_in_an_open_folder and
    // test_index_survives_a_restart_and_a_model_change_resets_it.
    #[test]
    fn the_index_file_is_private_and_starts_again_when_damaged() {
        let tmp = tempfile();
        let data = tmp.join("data");
        let db = data.join("notes.sqlite");
        drop(Index::open(&db, "m").unwrap());
        assert_eq!(
            fs::metadata(&data).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&db).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::write(&db, b"not a database at all".repeat(100)).unwrap();
        let index = Index::open(&db, "m").unwrap();
        assert_eq!(index.counts()["passages"], 0);
        {
            let conn = index.db.lock().unwrap();
            conn.execute(
                "INSERT INTO passages(path, heading, text, terms, vector) VALUES ('p', '', 't', '[\"Sam\"]', ?)",
                [normalized(&[3.0, 4.0])],
            )
            .unwrap();
            conn.execute("INSERT INTO files VALUES ('p', 1, 2)", [])
                .unwrap();
        }
        drop(index);
        let again = Index::open(&db, "m").unwrap();
        assert_eq!(
            again.counts(),
            json!({"enabled": true, "files": 1, "passages": 1, "skipped": 0, "indexing": "ready"})
        );
        drop(again);
        let other = Index::open(&db, "another-model").unwrap();
        assert_eq!(other.counts()["passages"], 0);
        assert_eq!(other.counts()["indexing"], "indexing");
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn vectors_are_stored_as_python_stores_them() {
        let bytes = normalized(&[3.0, 4.0]);
        assert_eq!(bytes, [0.6f32.to_le_bytes(), 0.8f32.to_le_bytes()].concat());
        assert_eq!(
            normalized(&[0.0, 0.0]),
            [0f32.to_le_bytes(), 0f32.to_le_bytes()].concat()
        );
    }
}
