//! The coding agents whose history is searched: where each keeps it, and how to read it.

mod antigravity;
mod claude;
mod codex;
mod cursor;
mod devin;
mod dsh;
mod gemini;
mod grok;
mod hermes;
mod muse;
mod opencode;

use anyhow::Result;
use jiff::{Timestamp, civil::DateTime, tz::TimeZone};
use rayon::iter::{IntoParallelIterator, ParallelIterator};
use regex::Regex;
use rusqlite::{Connection, OpenFlags, Row};
use sonic_rs::{Deserializer, JsonContainerTrait, JsonValueTrait, Value};
use std::borrow::Cow;
use std::fs::{self, File};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::UNIX_EPOCH;

/// Every agent, in the order their matches are printed.
pub static AGENTS: [&Agent; 12] = [
    &claude::AGENT,
    &codex::AGENT,
    &opencode::OPENCODE,
    &hermes::AGENT,
    &antigravity::AGENT,
    &gemini::AGENT,
    &opencode::ZCODE,
    &grok::AGENT,
    &devin::AGENT,
    &dsh::AGENT,
    &cursor::AGENT,
    &muse::AGENT,
];

/// An agent, and how its history is read.
pub struct Agent {
    /// Its name on the command line.
    pub name: &'static str,
    /// Its name in messages.
    pub label: &'static str,
    /// Where its history is. The first path tells one history from another, such as that of a
    /// second `CLAUDE_CONFIG_DIR`.
    pub roots: fn() -> Vec<PathBuf>,
    /// Its sessions now.
    pub list: fn() -> Result<Vec<Session>>,
    /// Fills in a session's project and id where only its contents have them.
    pub describe: fn(&mut Session) -> Result<()>,
    /// Gives the entries of a part of a session. Returns where to read on once its file has grown.
    /// If its records depend on each other it always gives all of them, and returns 0.
    pub read: fn(&Session, Part, Visit) -> Result<u64>,
}

impl Agent {
    pub fn has_history(&self) -> bool {
        (self.roots)().iter().any(|root| root.exists())
    }
}

/// A session of an agent. `list` leaves its project and id empty if `describe` has to find them.
#[derive(Clone)]
pub struct Session {
    pub agent: &'static Agent,
    /// Its file, or its id in the agent's database.
    pub key: String,
    /// Changes whenever its entries may have. Empty if nothing tells whether they have.
    pub stamp: String,
    /// When it last changed, in microseconds since 1970: none of its entries is newer.
    pub time: i64,
    /// The size of its file, or a guess if it is in a database.
    pub size: u64,
    pub project: String,
    pub id: String,
    /// Where its entries are in the index, if they are read from there.
    pub stored: Option<Stored>,
    /// Whether the history no longer has it, so that only the index does.
    pub gone: bool,
}

/// A session's number in the index, and the pack that has the end of it, if that is known.
#[derive(Clone, Copy)]
pub struct Stored {
    pub number: i64,
    pub pack: Option<i64>,
}

/// Which of a session's records to read.
#[derive(Clone, Copy, Default)]
pub struct Part<'a> {
    /// Where in its file to start.
    pub from: u64,
    /// What a record has to contain, as it is written in the file.
    pub containing: Option<&'a regex::bytes::Regex>,
}

impl Session {
    fn file(agent: &'static Agent, path: PathBuf) -> Option<Session> {
        let metadata = fs::metadata(&path).ok()?;
        let modified = metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
        Some(Session {
            agent,
            key: path.into_os_string().into_string().ok()?,
            stamp: format!("{} {}", modified.as_nanos(), metadata.len()),
            time: modified.as_micros() as i64,
            size: metadata.len(),
            project: String::new(),
            id: String::new(),
            stored: None,
            gone: false,
        })
    }

    /// The name of the folder that is `n` levels above its file.
    fn folder(&self, n: usize) -> &str {
        self.key.rsplit(['/', '\\']).nth(n).unwrap_or_default()
    }

    /// The name of its file without the extension.
    fn file_stem(&self) -> &str {
        Path::new(&self.key).file_stem().and_then(|stem| stem.to_str()).unwrap_or_default()
    }

    /// Gives the entries of a part of it that have a text, and returns what `Agent::read` does.
    pub fn read(&self, part: Part, visit: Visit) -> Result<u64> {
        (self.agent.read)(self, part, &mut |entry| {
            if !entry.text.is_empty() {
                visit(entry)
            }
        })
    }
}

/// Who an entry is from, and what kind of entry it is.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Label {
    User,
    Assistant,
    Tool,
    Thinking,
    System,
    Chat,
}

impl Label {
    pub const ALL: [Label; 6] =
        [Label::User, Label::Assistant, Label::Tool, Label::Thinking, Label::System, Label::Chat];

    pub fn name(self) -> &'static str {
        ["user", "assistant", "tool", "thinking", "system", "chat"][self as usize]
    }
}

/// One entry of a session: a message, reasoning, or a tool call or its output, the same for every
/// agent.
pub struct Entry<'a> {
    /// In microseconds since 1970.
    pub time: Option<i64>,
    pub kind: Label,
    pub role: Label,
    pub text: Cow<'a, str>,
    /// What tools were given, which the text of a call shortens: each string of it, followed by a
    /// zero byte.
    pub input: Cow<'a, str>,
    /// Its line in a chat log.
    pub line: usize,
    /// Whether its session no longer has it, so that only the index does.
    pub gone: bool,
}

pub type Visit<'a> = &'a mut dyn FnMut(Entry);

impl<'a> Entry<'a> {
    pub fn new(
        time: Option<i64>,
        kind: Label,
        role: Label,
        text: impl Into<Cow<'a, str>>,
    ) -> Entry<'a> {
        let input = Cow::Borrowed("");
        Entry { time, kind, role, text: text.into(), input, line: 0, gone: false }
    }

    pub fn into_owned(self) -> Entry<'static> {
        let Entry { time, kind, role, text, input, line, gone } = self;
        let (text, input) = (text.into_owned().into(), input.into_owned().into());
        Entry { time, kind, role, text, input, line, gone }
    }

    /// The same for entries that a session cannot be told apart by.
    pub fn hash(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        (self.time, self.kind, self.role, &self.text, &self.input).hash(&mut hasher);
        hasher.finish()
    }

    fn user(time: Option<i64>, text: impl Into<Cow<'a, str>>) -> Entry<'a> {
        Entry::new(time, Label::User, Label::User, text)
    }

    fn assistant(time: Option<i64>, text: impl Into<Cow<'a, str>>) -> Entry<'a> {
        Entry::new(time, Label::Assistant, Label::Assistant, text)
    }

    fn thinking(time: Option<i64>, text: impl Into<Cow<'a, str>>) -> Entry<'a> {
        Entry::new(time, Label::Thinking, Label::Assistant, text)
    }

    fn output(time: Option<i64>, text: impl Into<Cow<'a, str>>) -> Entry<'a> {
        Entry::new(time, Label::Tool, Label::Tool, text)
    }

    /// A tool call, followed by its output if the agent keeps both together.
    fn call(time: Option<i64>, name: &Value, input: &Value, output: &str) -> Entry<'a> {
        let (mut text, mut given) =
            (format!("[{}: {}]", text(name), shortened(&json(input))), String::new());
        if !output.is_empty() {
            text = format!("{text}\n{output}");
        }
        match input.as_str().map(parse) {
            // Some agents keep the arguments as JSON text.
            Some(Ok(parsed)) => strings(&parsed, &mut given),
            _ => strings(input, &mut given),
        }
        Entry { input: given.into(), ..Entry::new(time, Label::Tool, Label::Assistant, text) }
    }
}

/// The start of what a tool was given, as its call shows it.
fn shortened(input: &str) -> Cow<'_, str> {
    match input.char_indices().nth(120) {
        Some((end, _)) => format!("{}...", &input[..end]).into(),
        None => input.into(),
    }
}

/// Adds every string inside a JSON value, each followed by a zero byte.
fn strings(value: &Value, found: &mut String) {
    if let Some(text) = value.as_str() {
        found.push_str(text);
        found.push('\0');
    } else if let Some(items) = value.as_array() {
        items.iter().for_each(|item| strings(item, found));
    } else if let Some(members) = value.as_object() {
        members.iter().for_each(|(_, item)| strings(item, found));
    }
}

pub fn parse(json: impl AsRef<[u8]>) -> sonic_rs::Result<Value> {
    // Tools cut characters in half. Numbers stay as they are written.
    Deserializer::from_slice(json.as_ref()).utf8_lossy().use_rawnumber().deserialize()
}

/// A JSON string's text, and nothing for any other value.
fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

/// A JSON string's text, or any other value as JSON without the data of its images, and nothing for
/// null.
fn json(value: &Value) -> Cow<'_, str> {
    static IMAGE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("(data:image/[^;]*;base64,)[A-Za-z0-9+/=]+").expect("a valid pattern")
    });
    match value.as_str() {
        Some(text) => text.into(),
        None if value.is_null() => "".into(),
        None => IMAGE
            .replace_all(&sonic_rs::to_string(value).unwrap_or_default(), "$1...")
            .into_owned()
            .into(),
    }
}

fn items(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

/// The texts, those that are not empty, on lines of their own.
fn joined<'a>(texts: impl IntoIterator<Item = &'a str>) -> String {
    texts.into_iter().filter(|text| !text.is_empty()).collect::<Vec<_>>().join("\n")
}

/// The text of a message's content, which is a string or a list of blocks.
fn content_text(content: &Value) -> Cow<'_, str> {
    match content.as_str() {
        Some(text) => text.into(),
        None => joined(items(content).map(|block| text(&block["text"]))).into(),
    }
}

/// What a tool gave back: a message's content, or anything else as JSON.
fn output_text(output: &Value) -> Cow<'_, str> {
    let text = content_text(output);
    if text.is_empty() { json(output) } else { text }
}

/// An ISO 8601 time in microseconds since 1970. One without an offset is local time.
pub fn time(text: &str) -> Option<i64> {
    let time = text
        .parse::<Timestamp>()
        .or_else(|_| TimeZone::system().to_timestamp(text.parse::<DateTime>()?));
    Some(time.ok()?.as_microsecond())
}

/// The time now in microseconds since 1970.
pub fn now() -> i64 {
    Timestamp::now().as_microsecond()
}

/// A time counted in units of so many microseconds.
fn counted_time(value: &Value, unit: f64) -> Option<i64> {
    value.as_f64().map(|count| (count * unit).round() as i64)
}

fn from_seconds(seconds: f64) -> i64 {
    (seconds * 1e6).round() as i64
}

/// A folder as agents name projects, which is how Claude Code names its folders.
fn project_name(folder: &str) -> String {
    folder.replace('/', "-")
}

pub fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

/// The path in an environment variable, or the default if it is unset or empty.
pub fn variable(name: &str, default: impl FnOnce() -> PathBuf) -> PathBuf {
    std::env::var_os(name).filter(|value| !value.is_empty()).map_or_else(default, PathBuf::from)
}

pub fn data_dir() -> PathBuf {
    variable("XDG_DATA_HOME", || home().join(".local/share"))
}

/// The files at a pattern below a folder, in which `*` stands for any part of a name, and a folder
/// `**` for folders at any depth except `subagents`.
fn files(agent: &'static Agent, folder: &Path, pattern: &str) -> Vec<Session> {
    let (part, rest) = pattern.split_once('/').unwrap_or((pattern, ""));
    if !part.contains('*') {
        let path = folder.join(part);
        if rest.is_empty() {
            return Session::file(agent, path).into_iter().collect();
        }
        return files(agent, &path, rest);
    }
    let (mut folders, mut found) = (Vec::new(), Vec::new());
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let (Ok(kind), Ok(name)) = (entry.file_type(), entry.file_name().into_string()) else {
            continue;
        };
        let is_folder = kind.is_dir() || kind.is_symlink() && part != "**" && entry.path().is_dir();
        if is_folder && part == "**" {
            if name != "subagents" {
                folders.push((entry.path(), pattern));
            }
        } else if is_folder && !rest.is_empty() && matches(part, &name) {
            folders.push((entry.path(), rest));
        } else if !is_folder
            && (part == "**" && matches(rest, &name) || rest.is_empty() && matches(part, &name))
        {
            found.push(entry.path());
        }
    }
    let below =
        folders.into_par_iter().flat_map(|(folder, pattern)| files(agent, &folder, pattern));
    found.into_par_iter().filter_map(|path| Session::file(agent, path)).chain(below).collect()
}

fn matches(pattern: &str, name: &str) -> bool {
    let Some((start, rest)) = pattern.split_once('*') else {
        return pattern == name;
    };
    let Some(name) = name.strip_prefix(start) else {
        return false;
    };
    name.char_indices().map(|(i, _)| i).chain([name.len()]).any(|i| matches(rest, &name[i..]))
}

fn is_packed(path: &str) -> bool {
    path.ends_with(".zst") || path.ends_with(".zstd")
}

/// A session's file from a place in it on, up to the size it had when it was listed, unpacked if it
/// is compressed.
fn open(session: &Session, from: u64) -> Result<Box<dyn BufRead>> {
    let mut file = File::open(&session.key)?;
    if is_packed(&session.key) {
        return Ok(Box::new(BufReader::with_capacity(1 << 17, zstd::Decoder::new(file)?)));
    }
    file.seek(SeekFrom::Start(from))?;
    Ok(Box::new(BufReader::with_capacity(1 << 17, file.take(session.size.saturating_sub(from)))))
}

/// Gives each record of a part of a session whose file has one JSON record per line, until `record`
/// returns false. Returns what `Agent::read` does, which is before a last line that is still being
/// written.
fn lines(session: &Session, part: Part, mut record: impl FnMut(Value) -> bool) -> Result<u64> {
    let (mut file, mut line, mut end) = (open(session, part.from)?, Vec::new(), part.from);
    while file.read_until(b'\n', &mut line)? > 0 {
        let left_out = part.containing.is_some_and(|words| !words.is_match(&line));
        let wants_more = left_out
            || match parse(&line) {
                Ok(value) => record(value),
                Err(_) => line.ends_with(b"\n"),
            };
        if !wants_more {
            break;
        }
        end += line.len() as u64;
        line.clear();
    }
    Ok(if is_packed(&session.key) { 0 } else { end })
}

fn open_database(path: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
}

/// The sessions in an agent's database, from a query for the id, stamp, time in microseconds and
/// project of each.
fn rows(agent: &'static Agent, query: &str) -> Result<Vec<Session>> {
    let database = open_database(&(agent.roots)()[0])?;
    let session = |row: &Row| {
        let id: String = row.get(0)?;
        let time = row.get::<_, Option<f64>>(2)?.unwrap_or_default().round() as i64;
        let project = row.get::<_, Option<String>>(3)?.unwrap_or_default();
        Ok(Session {
            agent,
            key: id.clone(),
            stamp: row.get(1)?,
            time,
            size: 1 << 20,
            project: project_name(&project),
            id,
            stored: None,
            gone: false,
        })
    };
    Ok(database.prepare(query)?.query_map([], session)?.collect::<rusqlite::Result<_>>()?)
}
