//! An optional copy of every session's entries, which searches read instead of the history.
//! index-design.md has the reasons and measurements. Every search first brings it up to date, which
//! also removes the sessions that the history no longer has.

use crate::agents::{Agent, Entry, Label, Part, Session, Visit, home, now, variable};
use crate::parallel::in_parallel;
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, FileControl, MAIN_DB, OpenFlags, TransactionBehavior};
use sha2::{Digest, Sha256};
use std::cmp::Reverse;
use std::collections::HashMap;
use std::fs::{self, DirBuilder, File};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;
use zstd::bulk::{Decompressor, compress};

/// Raise this when a change alters which entries a session has or how they are stored: indexes are
/// then made anew.
pub const FORMAT: i64 = 2;
/// `messages` has the messages and reasoning as they are, and `everything` also the tool calls and
/// their output, compressed.
const TABLES: &str = "
    DROP TABLE IF EXISTS sessions;
    DROP TABLE IF EXISTS messages;
    DROP TABLE IF EXISTS everything;
    CREATE TABLE sessions(
        number INTEGER PRIMARY KEY AUTOINCREMENT, agent TEXT, root TEXT, key TEXT, stamp TEXT,
        listed INTEGER, project TEXT, id TEXT, read_to INTEGER, tail BLOB, UNIQUE(agent, root, key)
    );
    CREATE TABLE messages(session INTEGER, entries BLOB);
    CREATE TABLE everything(session INTEGER, entries BLOB);
    CREATE INDEX messages_of ON messages(session);
    CREATE INDEX everything_of ON everything(session);
";
/// About how many bytes of entries are stored together.
const CHUNK: usize = 1 << 20;
/// How long to wait for another search that is updating the index.
const PATIENCE: Duration = Duration::from_secs(20);

pub fn folder() -> PathBuf {
    let base = if cfg!(windows) {
        variable("LOCALAPPDATA", || home().join("AppData/Local"))
    } else {
        variable("XDG_CACHE_HOME", || home().join(".cache"))
    };
    base.join("search-history")
}

fn path() -> PathBuf {
    folder().join("index.db")
}

fn open() -> Result<Connection> {
    let mut folders = DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut folders, 0o700);
    folders.recursive(true).create(folder())?;
    let mut database = Connection::open(path())?;
    database.busy_timeout(PATIENCE)?;
    // SQLite's usual 4 KB make long reads from disk slow. Only a new file takes this over.
    database.pragma_update(None, "page_size", 32 << 10)?;
    // Text that is removed from the history is to leave the index too.
    database.pragma_update(None, "secure_delete", true)?;

    let format = |database: &Connection| {
        database.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
    };
    if format(&database)? > FORMAT {
        bail!("a newer version of this program made it");
    }
    if format(&database)? < FORMAT {
        let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Another search may have made the tables while this one waited to begin.
        if format(&transaction)? < FORMAT {
            transaction.execute_batch(TABLES)?;
            transaction.pragma_update(None, "user_version", FORMAT)?;
        }
        transaction.commit()?;
    }

    // With a log, others can read the index while it is updated. Turning that on fails while
    // another search has the index open, and then the next search tries again.
    let _ = database.pragma_update(None, "journal_mode", "WAL");
    database.pragma_update(None, "synchronous", "NORMAL")?;
    // The log stays, emptied, when the database is closed: a search in a sandbox, which cannot
    // create files, can then still read the index.
    database.file_control(Some(MAIN_DB), FileControl::PersistWal(&mut 1))?;
    database.pragma_update(None, "journal_size_limit", 0)?;
    Ok(database)
}

/// What has to be read of a session that has changed: everything, unless its file still has what
/// was read before and more.
struct Change {
    session: usize,
    read_to: u64,
    tail: Vec<u8>,
}

/// Brings the index up to date with the sessions of these agents as they were listed at a time, and
/// marks each session that is to be read from the index.
pub fn update(agents: &[&'static Agent], sessions: &mut [Session], listed: i64) -> Result<()> {
    let mut database = open()?;
    let (gone, changed) = compare(&database, agents, sessions, listed)?;
    if gone.is_empty() && changed.is_empty() {
        return Ok(());
    }
    let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Again, as another search may just have updated it.
    let (gone, changed) = compare(&transaction, agents, sessions, listed)?;
    for number in gone {
        remove_entries(&transaction, number)?;
        transaction.prepare_cached("DELETE FROM sessions WHERE number = ?")?.execute([number])?;
    }
    refresh(&transaction, sessions, &changed, listed)?;
    Ok(transaction.commit()?)
}

/// Marks the sessions to read from the index when it cannot be updated, as in a sandbox: those that
/// have not changed, or none if it cannot be read either.
pub fn use_as_it_is(agents: &[&'static Agent], sessions: &mut [Session], listed: i64) {
    sessions.iter_mut().for_each(|session| session.stored = None);
    if let Ok((_, changed)) =
        open().and_then(|database| compare(&database, agents, sessions, listed))
    {
        changed.iter().for_each(|change| sessions[change.session].stored = None);
    }
}

/// The sessions in the index that the history no longer has, and the listed ones that are not in it
/// or have changed.
fn compare(
    database: &Connection,
    agents: &[&'static Agent],
    sessions: &mut [Session],
    listed: i64,
) -> Result<(Vec<i64>, Vec<Change>)> {
    let roots: HashMap<&str, String> =
        agents.iter().map(|agent| (agent.name, root(agent))).collect();
    let places: HashMap<(&str, &str), usize> = sessions
        .iter()
        .zip(0..)
        .map(|(session, i)| ((session.agent.name, &*session.key), i))
        .collect();
    let (now, mut exists) = (now(), HashMap::new());
    let (mut gone, mut changed, mut found) = (Vec::new(), Vec::new(), Vec::new());
    let mut query = database.prepare(
        "SELECT number, agent, root, key, stamp, listed, project, id, read_to, tail FROM sessions",
    )?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let (number, agent, root) =
            (row.get(0)?, row.get_ref(1)?.as_str()?, row.get_ref(2)?.as_str()?);
        if roots.get(agent).is_none_or(|searched| searched != root) {
            // Another agent's session, or one in another folder, goes when that folder does.
            if !*exists.entry(root.to_owned()).or_insert_with(|| Path::new(root).exists()) {
                gone.push(number);
            }
            continue;
        }
        // Another search may have listed the sessions after this one did.
        let stored_at: i64 = row.get(5)?;
        let is_newer = stored_at > listed && stored_at <= now;
        match places.get(&(agent, row.get_ref(3)?.as_str()?)) {
            Some(&session) => {
                if row.get_ref(4)?.as_str()? != sessions[session].stamp && !is_newer {
                    let (read_to, tail) = (row.get::<_, i64>(8)? as u64, row.get(9)?);
                    changed.push(Change { session, read_to, tail });
                }
                found.push((session, (number, row.get(6)?, row.get(7)?)));
            }
            None if !is_newer => gone.push(number),
            None => {}
        }
    }
    drop(places);
    sessions.iter_mut().for_each(|session| session.stored = None);
    for (session, stored) in found {
        mark(&mut sessions[session], stored);
    }
    for (session, i) in sessions.iter().zip(0..) {
        if session.stored.is_none() && !session.stamp.is_empty() {
            changed.push(Change { session: i, read_to: 0, tail: Vec::new() });
        }
    }
    Ok((gone, changed))
}

/// A session's number in the index, and its project and id, which the index also has.
type Stored = (i64, String, String);

/// Marks a session as one to be read from the index.
fn mark(session: &mut Session, (number, project, id): Stored) {
    (session.stored, session.project, session.id) = (Some(number), project, id);
}

/// The path that tells one history of an agent from another.
fn root(agent: &Agent) -> String {
    (agent.roots)()[0].to_string_lossy().into_owned()
}

fn remove_entries(database: &Connection, number: i64) -> Result<()> {
    database.prepare_cached("DELETE FROM messages WHERE session = ?")?.execute([number])?;
    database.prepare_cached("DELETE FROM everything WHERE session = ?")?.execute([number])?;
    Ok(())
}

/// Reads what is new in the sessions that have changed.
fn refresh(
    database: &Connection,
    sessions: &mut [Session],
    changed: &[Change],
    listed: i64,
) -> Result<()> {
    let unread = |change: &Change| {
        let size = sessions[change.session].size;
        size.checked_sub(change.read_to).unwrap_or(size)
    };
    if changed.iter().map(unread).sum::<u64>() > 256 << 20 {
        eprintln!("indexing {} sessions...", crate::output::grouped(changed.len()));
    }
    // The largest first, so that none is left running alone at the end.
    let mut changed: Vec<&Change> = changed.iter().collect();
    changed.sort_by_key(|change| Reverse(unread(change)));
    let (mut results, mut failed) = (Vec::new(), None);
    let read =
        |_: &mut _, change: &Change| (change.session, read(&sessions[change.session], change));
    in_parallel(
        changed.into_iter(),
        || (),
        read,
        |(session, read)| {
            match read.map(|read| store(database, &sessions[session], listed, read)) {
                Ok(Ok(stored)) => results.push((session, Some(stored))),
                Ok(Err(error)) => failed = Some(error),
                // The search tries to read it from the history, and says what is wrong.
                Err(_) => results.push((session, None)),
            }
        },
    );
    for (session, stored) in results {
        sessions[session].stored = None;
        if let Some(stored) = stored {
            mark(&mut sessions[session], stored);
        }
    }
    failed.map_or(Ok(()), Err)
}

/// What was read of a session, ready to be stored.
struct Contents {
    from: u64,
    read_to: u64,
    tail: Vec<u8>,
    project: String,
    id: String,
    messages: Vec<Vec<u8>>,
    everything: Vec<Vec<u8>>,
}

fn read(session: &Session, change: &Change) -> Result<Contents> {
    let grew = change.read_to > 0
        && session.size > change.read_to
        && tail(&session.key, change.read_to)? == change.tail;
    let from = if grew { change.read_to } else { 0 };
    let mut messages = Chunks::default();
    let mut everything = Chunks { packed: true, ..Chunks::default() };
    let read_to = session.read(Part { from, containing: None }, &mut |entry| {
        if entry.kind != Label::Tool {
            messages.add(&entry, "");
        }
        everything.add(&entry, &entry.input);
    })?;
    let tail = if read_to > 0 { tail(&session.key, read_to)? } else { Vec::new() };
    let mut described = session.clone();
    (session.agent.describe)(&mut described)?;
    let Session { project, id, .. } = described;
    let (messages, everything) = (messages.finish()?, everything.finish()?);
    Ok(Contents { from, read_to, tail, project, id, messages, everything })
}

/// A hash of the last bytes before a place in a file, and of which file it is, since editors
/// replace the file they change.
fn tail(path: &str, end: u64) -> Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let start = end.saturating_sub(1 << 10);
    file.seek(SeekFrom::Start(start))?;
    let mut hash = Sha256::new();
    #[cfg(unix)]
    hash.update(std::os::unix::fs::MetadataExt::ino(&file.metadata()?).to_le_bytes());
    let mut bytes = Vec::new();
    file.take(end - start).read_to_end(&mut bytes)?;
    hash.update(bytes);
    Ok(hash.finalize().to_vec())
}

/// Stores what was read.
fn store(database: &Connection, session: &Session, listed: i64, read: Contents) -> Result<Stored> {
    let values = (
        session.agent.name,
        root(session.agent),
        &session.key,
        &session.stamp,
        listed,
        &read.project,
        &read.id,
        read.read_to as i64,
        &read.tail,
    );
    let number = database
        .prepare_cached(
            "INSERT INTO sessions(agent, root, key, stamp, listed, project, id, read_to, tail)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT DO UPDATE SET stamp = excluded.stamp, listed = excluded.listed,
             project = excluded.project, id = excluded.id, read_to = excluded.read_to,
             tail = excluded.tail RETURNING number",
        )?
        .query_row(values, |row| row.get(0))?;
    if read.from == 0 {
        remove_entries(database, number)?;
    }
    for chunk in read.messages {
        database.prepare_cached("INSERT INTO messages VALUES (?, ?)")?.execute((number, chunk))?;
    }
    for chunk in read.everything {
        database
            .prepare_cached("INSERT INTO everything VALUES (?, ?)")?
            .execute((number, chunk))?;
    }
    Ok((number, read.project, read.id))
}

/// Entries as the index stores them: the time, kind, role, and lengths of the text and the input,
/// and then both of these.
#[derive(Default)]
struct Chunks {
    packed: bool,
    open: Vec<u8>,
    full: Vec<Vec<u8>>,
    error: Option<std::io::Error>,
}

const HEAD: usize = 18;

impl Chunks {
    fn add(&mut self, entry: &Entry, input: &str) {
        self.open.extend(entry.time.unwrap_or(i64::MIN).to_le_bytes());
        self.open.extend([entry.kind as u8, entry.role as u8]);
        self.open.extend((entry.text.len() as u32).to_le_bytes());
        self.open.extend((input.len() as u32).to_le_bytes());
        self.open.extend(entry.text.as_bytes());
        self.open.extend(input.as_bytes());
        if self.open.len() > CHUNK {
            self.close();
        }
    }

    fn close(&mut self) {
        let chunk = std::mem::take(&mut self.open);
        match if self.packed { compress(&chunk, 3) } else { Ok(chunk) } {
            Ok(chunk) => self.full.push(chunk),
            Err(error) => self.error = Some(error),
        }
    }

    fn finish(mut self) -> Result<Vec<Vec<u8>>> {
        if !self.open.is_empty() {
            self.close();
        }
        self.error.map_or(Ok(self.full), |error| Err(error.into()))
    }
}

/// Gives the entries of a chunk.
fn entries(mut chunk: &[u8], visit: Visit) -> Result<()> {
    let damaged = "the index is damaged, and --index on makes a new one";
    let mut take = |length: usize| {
        let (taken, rest) = chunk.split_at_checked(length)?;
        chunk = rest;
        Some(taken)
    };
    while let Some(head) = take(HEAD) {
        let length = |at: usize| {
            u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]) as usize
        };
        let label = |at: usize| Label::ALL.get(head[at] as usize).copied().context(damaged);
        let time = i64::from_le_bytes(head[..8].try_into()?);
        let time = (time != i64::MIN).then_some(time);
        let text = std::str::from_utf8(take(length(10)).context(damaged)?)?;
        let input = std::str::from_utf8(take(length(14)).context(damaged)?)?;
        visit(Entry { input: input.into(), ..Entry::new(time, label(8)?, label(9)?, text) });
    }
    Ok(())
}

/// Reads sessions from the index, in one thread.
pub struct Reader {
    database: Connection,
    unpack: Decompressor<'static>,
    unpacked: Vec<u8>,
}

impl Reader {
    pub fn open() -> Result<Reader> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let database = Connection::open_with_flags(path(), flags)?;
        database.busy_timeout(PATIENCE)?;
        Ok(Reader { database, unpack: Decompressor::new()?, unpacked: Vec::new() })
    }

    /// Gives the entries of a session, with or without those of tools.
    pub fn read(&mut self, number: i64, tools: bool, visit: Visit) -> Result<()> {
        let table = if tools { "everything" } else { "messages" };
        let query = format!("SELECT entries FROM {table} WHERE session = ? ORDER BY rowid");
        let mut query = self.database.prepare_cached(&query)?;
        let mut chunks = query.query([number])?;
        while let Some(row) = chunks.next()? {
            let chunk = row.get_ref(0)?.as_blob()?;
            if tools {
                self.unpacked.clear();
                self.unpacked.reserve(Decompressor::upper_bound(chunk).unwrap_or_default());
                self.unpack.decompress_to_buffer(chunk, &mut self.unpacked)?;
                entries(&self.unpacked, visit)?;
            } else {
                entries(chunk, visit)?;
            }
        }
        Ok(())
    }
}

/// How many sessions the index has, and how many bytes it takes up, or None if there is no index.
pub fn size() -> Option<(usize, u64)> {
    let database = Connection::open_with_flags(path(), OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let sessions: i64 =
        database.query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0)).ok()?;
    Some((sessions as usize, fs::metadata(path()).ok()?.len()))
}

pub fn delete() -> Result<()> {
    for end in ["", "-wal", "-shm"] {
        match fs::remove_file(folder().join(format!("index.db{end}"))) {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
    }
    let _ = fs::remove_dir(folder()); // unless it was not made yet, or has something else in it
    Ok(())
}
