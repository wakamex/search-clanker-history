//! An optional copy of every session's entries, which searches read instead of the history.
//! index-design.md has the reasons and measurements. Every search first adds what is new. Sessions
//! and texts that are deleted from the history stay in the index.

use crate::agents::{Agent, Entry, Part, Session, Stored, Visit, data_dir, home, now, variable};
use crate::output::grouped;
use crate::pack::{self, DAMAGED, Pack, Packer, entries};
use crate::parallel::in_parallel;
use crate::search::Unread;
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, FileControl, MAIN_DB, OpenFlags, TransactionBehavior};
use sha2::{Digest, Sha256};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, DirBuilder, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;
use zstd::bulk::Decompressor;

/// The format of the tables and packs. A change to it has to convert older indexes, which can have
/// sessions that are nowhere else.
const FORMAT: i64 = 1;
/// Raise this when a change alters which entries the agents' readers give: the sessions that the
/// history still has are then read again.
pub const READERS: i64 = 1;
/// A piece is a session's part of a pack, and a session's pieces follow each other in the order of
/// their numbers.
const TABLES: &str = "
    CREATE TABLE sessions(
        number INTEGER PRIMARY KEY, agent TEXT, root TEXT, key TEXT, stamp TEXT, listed INTEGER,
        time INTEGER, project TEXT, id TEXT, read_to INTEGER, tail BLOB, readers INTEGER,
        pack INTEGER, UNIQUE(agent, root, key)
    );
    CREATE TABLE packs(number INTEGER PRIMARY KEY, messages BLOB, tools BLOB);
    CREATE TABLE pieces(
        number INTEGER PRIMARY KEY, session INTEGER, pack INTEGER, messages_from INTEGER,
        messages_to INTEGER, tools_from INTEGER, tools_to INTEGER,
        size INTEGER AS (messages_to - messages_from + tools_to - tools_from)
    );
    CREATE INDEX pieces_of ON pieces(session);
    CREATE INDEX pieces_in ON pieces(pack, size);
";
/// About how many bytes of history are read together into packs.
const BATCH: u64 = 64 << 20;
/// How many bytes in small packs are left there until they are put together in larger ones.
const LOOSE: i64 = 64 << 20;
/// How long to wait for another search that is updating the index.
const PATIENCE: Duration = Duration::from_secs(20);

pub fn folder() -> PathBuf {
    let base = if cfg!(windows) { local_app_data() } else { data_dir() };
    base.join("search-history")
}

fn local_app_data() -> PathBuf {
    variable("LOCALAPPDATA", || home().join("AppData/Local"))
}

fn path() -> PathBuf {
    folder().join("sessions.db")
}

/// Opens the index to update it, and makes it if there is none.
fn open() -> Result<Connection> {
    let mut folders = DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut folders, 0o700);
    folders.recursive(true).create(folder())?;
    let mut database = Connection::open(path())?;
    database.busy_timeout(PATIENCE)?;
    // SQLite's usual 4 KB make long reads from disk slow. Only a new file takes this over.
    database.pragma_update(None, "page_size", 32 << 10)?;

    let format = |database: &Connection| {
        database.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
    };
    if format(&database)? == 0 {
        let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Another search may have made the tables while this one waited to begin.
        if format(&transaction)? == 0 {
            transaction.execute_batch(TABLES)?;
            transaction.pragma_update(None, "user_version", FORMAT)?;
        }
        transaction.commit()?;
    }
    if format(&database)? > FORMAT {
        bail!("a newer version of this program made it");
    }

    // With a log, others can read the index while it is updated. Turning that on fails while
    // another search has the index open, and then the next search tries again.
    let mode = |row: &rusqlite::Row| row.get::<_, String>(0);
    let mode = database.pragma_update_and_check(None, "journal_mode", "WAL", mode);
    // Without one, nothing can be written before the end of an update, which reads the index too.
    database.pragma_update(None, "cache_spill", mode.is_ok_and(|mode| mode == "wal"))?;
    database.pragma_update(None, "synchronous", "NORMAL")?;
    // The log stays, emptied, when the database is closed: a search in a sandbox, which cannot
    // create files, can then still read the index.
    database.file_control(Some(MAIN_DB), FileControl::PersistWal(&mut 1))?;
    database.pragma_update(None, "journal_size_limit", 0)?;
    Ok(database)
}

/// Opens the index as it is now, whatever others change meanwhile.
fn open_to_read() -> Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let database = Connection::open_with_flags(path(), flags)?;
    database.busy_timeout(PATIENCE)?;
    database.execute_batch("BEGIN")?;
    Ok(database)
}

/// What the index has of a session.
struct Row {
    stored: Stored,
    read_to: u64,
    tail: Vec<u8>,
    readers: i64,
}

/// A listed session that is new or has changed.
struct Change {
    session: usize,
    row: Option<Row>,
}

/// Brings the index up to date with the sessions of these agents as they were listed at a time,
/// marks each session that is to be read from the index, and adds those that only the index has.
pub fn update(agents: &[&'static Agent], sessions: &mut Vec<Session>, listed: i64) -> Result<()> {
    let mut database = open()?;
    // It changes when another search updates the index.
    let version = |database: &Connection| {
        database.pragma_query_value(None, "data_version", |row| row.get::<_, i64>(0))
    };
    let compared = version(&database)?;
    let (mut gone, mut changed) = compare(&database, agents, sessions, listed)?;
    if !changed.is_empty() {
        let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if version(&transaction)? != compared {
            (gone, changed) = compare(&transaction, agents, sessions, listed)?;
        }
        put_together(&transaction)?;
        refresh(&transaction, sessions, changed, listed)?;
        transaction.commit()?;
        delete_old_index();
    }
    sessions.extend(gone);
    Ok(())
}

/// Does what can be done when the index cannot be updated, as in a sandbox: only the sessions that
/// have not changed are read from it, or none if it cannot be read either.
pub fn use_as_it_is(agents: &[&'static Agent], sessions: &mut Vec<Session>, listed: i64) {
    sessions.iter_mut().for_each(|session| session.stored = None);
    if let Ok((gone, changed)) =
        open().and_then(|database| compare(&database, agents, sessions, listed))
    {
        changed.iter().for_each(|change| sessions[change.session].stored = None);
        sessions.extend(gone);
    }
}

/// Marks the listed sessions that the index has. Returns the sessions that only the index has, and
/// the changes to the listed ones.
fn compare(
    database: &Connection,
    agents: &[&'static Agent],
    sessions: &mut [Session],
    listed: i64,
) -> Result<(Vec<Session>, Vec<Change>)> {
    let agents: HashMap<&str, (&'static Agent, String)> =
        agents.iter().map(|agent| (agent.name, (*agent, root(agent)))).collect();
    let places: HashMap<(&str, &str), usize> = sessions
        .iter()
        .zip(0..)
        .map(|(session, i)| ((session.agent.name, &*session.key), i))
        .collect();
    let (now, mut exists) = (now(), HashMap::new());
    let (mut gone, mut changed, mut found) = (Vec::new(), Vec::new(), Vec::new());
    let mut query = database.prepare(
        "SELECT number, agent, root, key, stamp, listed, time, project, id, read_to, tail, readers,
         pack FROM sessions",
    )?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let Some((agent, searched)) = agents.get(row.get_ref(1)?.as_str()?) else { continue };
        let (root, key) = (row.get_ref(2)?.as_str()?, row.get_ref(3)?.as_str()?);
        if root != searched
            && *exists.entry(root.to_owned()).or_insert_with(|| Path::new(root).exists())
        {
            continue; // from another folder, such as that of a second `CLAUDE_CONFIG_DIR`
        }
        // Another search may have listed the sessions after this one did.
        let stored_at: i64 = row.get(5)?;
        let is_newer = stored_at > listed && stored_at <= now;
        let stored = Stored { number: row.get(0)?, pack: row.get(12)? };
        let (project, id, readers) = (row.get(7)?, row.get(8)?, row.get(11)?);
        let details = || -> Result<Row> {
            Ok(Row { stored, read_to: row.get::<_, i64>(9)? as u64, tail: row.get(10)?, readers })
        };
        match places.get(&(agent.name, key)).filter(|_| root == searched) {
            Some(&session) => {
                let is_same = row.get_ref(4)?.as_str()? == sessions[session].stamp;
                if !is_newer && (!is_same || readers < READERS) {
                    changed.push(Change { session, row: Some(details()?) });
                }
                found.push((session, stored, project, id));
            }
            None if is_newer => {}
            None => {
                let session = Session {
                    agent,
                    key: key.to_owned(),
                    stamp: String::new(),
                    time: row.get(6)?,
                    size: 0,
                    project,
                    id,
                    stored: Some(stored),
                    gone: true,
                };
                gone.push((session, details()?));
            }
        }
    }
    drop(places);
    sessions.iter_mut().for_each(|session| session.stored = None);
    for (session, stored, project, id) in found {
        mark(&mut sessions[session], stored, project, id);
    }
    for (session, i) in sessions.iter_mut().zip(0..) {
        if session.stored.is_some() || session.stamp.is_empty() {
            continue;
        }
        if session.id.is_empty() && !gone.is_empty() {
            let _ = (session.agent.describe)(session); // it may have none
        }
        // Its file may only have been moved or compressed.
        let is_same = |(old, _): &(Session, Row)| {
            old.agent.name == session.agent.name && old.id == session.id && !old.id.is_empty()
        };
        let row = gone.iter().position(is_same).map(|at| gone.swap_remove(at).1);
        session.stored = row.as_ref().map(|row| row.stored);
        changed.push(Change { session: i, row });
    }
    changed.sort_by_key(|change| change.session);
    Ok((gone.into_iter().map(|(session, _)| session).collect(), changed))
}

/// Marks a session as one to be read from the index, which also has its project and id.
fn mark(session: &mut Session, stored: Stored, project: String, id: String) {
    (session.stored, session.project, session.id) = (Some(stored), project, id);
}

/// The path that tells one history of an agent from another.
fn root(agent: &Agent) -> String {
    (agent.roots)()[0].to_string_lossy().into_owned()
}

/// Reads what is new in the sessions that have changed, and stores it.
fn refresh(
    database: &Connection,
    sessions: &mut [Session],
    changed: Vec<Change>,
    listed: i64,
) -> Result<()> {
    let unread = |change: &Change| {
        let size = sessions[change.session].size;
        let read_to = change.row.as_ref().map_or(0, |row| row.read_to);
        size.checked_sub(read_to).unwrap_or(size)
    };
    let all = changed.iter().map(unread).sum::<u64>();
    if all > 256 << 20 {
        eprintln!("indexing {} sessions...", grouped(changed.len()));
    }
    // Small additions to a few sessions get a pack each, or reading one of the sessions would mean
    // unpacking all of them until they are put together with others.
    let mut batches = batches(changed, if all < BATCH / 2 { 0 } else { BATCH }, unread);
    // The largest first, so that none is left running alone at the end.
    batches.sort_by_key(|batch| Reverse(batch.iter().map(unread).sum::<u64>()));

    let (mut results, mut emptied) = (Vec::new(), HashSet::new());
    let mut unreadable = Unread::default();
    let read = |change: Change, packer: &mut Packer, reader: &mut Reader| {
        packer.begin(change.session as i64);
        let contents = read(&sessions[change.session], change.row.as_ref(), packer, reader);
        if contents.is_err() {
            packer.undo();
        }
        (change, contents)
    };
    pack_batches(batches, read, |read, packs| {
        let mut numbers = HashMap::new();
        for (Change { session, row }, contents) in read {
            let contents = match contents {
                Ok(contents) => contents,
                Err(error) => {
                    // The search tries to read a new session itself, and says what is wrong.
                    if row.is_some() {
                        unreadable.add(&sessions[session], &error);
                    }
                    continue;
                }
            };
            let number = row.map(|row| row.stored.number);
            let number = store(database, number, &sessions[session], listed, &contents)?;
            if contents.replaces {
                emptied.extend(remove_pieces(database, number, 0)?);
            }
            numbers.insert(session as i64, number);
            let stored = Stored { number, pack: None };
            results.push((session, stored, contents.project, contents.id));
        }
        store_packs(database, packs, |session| numbers.get(&session).copied())
    })?;
    delete_unused(database, emptied)?;
    unreadable.report();
    for (session, stored, project, id) in results {
        mark(&mut sessions[session], stored, project, id);
    }
    Ok(())
}

/// Puts what is in small packs together in larger ones, in the order of the sessions' last changes,
/// once it is so much that searches would become slower.
fn put_together(database: &Connection) -> Result<()> {
    let small = format!(
        "WITH small AS (SELECT pack, SUM(size) AS size FROM pieces GROUP BY pack
         HAVING SUM(size) < {})",
        pack::SIZE / 2
    );
    // Finding a pack takes as long as unpacking 64 KB.
    let query = format!("{small} SELECT COALESCE(SUM(MAX(size, 65536)), 0) FROM small");
    if database.query_row(&query, [], |row| row.get::<_, i64>(0))? < LOOSE {
        return Ok(());
    }
    // Of each session, all from its first piece in such a pack on, so that its pieces stay in their
    // order.
    let mut query = database.prepare(&format!(
        "{small}, parts AS (SELECT session, MIN(number) AS first FROM pieces
         WHERE pack IN (SELECT pack FROM small) GROUP BY session)
         SELECT parts.session, first, SUM(size) FROM parts
         JOIN pieces ON pieces.session = parts.session AND pieces.number >= first
         JOIN sessions ON sessions.number = parts.session
         GROUP BY parts.session ORDER BY agent, time, key"
    ))?;
    let parts = query
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<Vec<(i64, i64, i64)>>>()?;
    let read = |(session, first, _), packer: &mut Packer, reader: &mut Reader| -> Result<_> {
        packer.begin(session);
        reader.read(session, first, &mut |entry| packer.add(&entry))?;
        Ok((session, first))
    };
    let mut emptied = HashSet::new();
    let batches = batches(parts, pack::SIZE as u64, |(_, _, size)| *size as u64);
    pack_batches(batches, read, |parts, packs| {
        for part in parts {
            let (session, first) = part?;
            emptied.extend(remove_pieces(database, session, first)?);
        }
        store_packs(database, packs, Some)
    })?;
    delete_unused(database, emptied)
}

/// Puts items together with the next ones as long as they have at most this size.
fn batches<T>(items: Vec<T>, limit: u64, size: impl Fn(&T) -> u64) -> Vec<Vec<T>> {
    let (mut batches, mut total) = (Vec::<Vec<T>>::new(), 0);
    for item in items {
        total += size(&item);
        match batches.last_mut() {
            Some(batch) if total <= limit => batch.push(item),
            _ => {
                total = size(&item);
                batches.push(vec![item]);
            }
        }
    }
    batches
}

/// Reads the entries of batches in parallel, and stores each as soon as it is packed.
fn pack_batches<T: Send, R: Send>(
    batches: Vec<Vec<T>>,
    read: impl Fn(T, &mut Packer, &mut Reader) -> R + Send + Sync,
    mut store: impl FnMut(Vec<R>, Vec<Pack>) -> Result<()>,
) -> Result<()> {
    let mut stored = Ok(());
    in_parallel(
        batches.into_iter(),
        || (Packer::new(), Reader::new(true)),
        |(packer, reader), batch| {
            let read: Vec<R> = batch.into_iter().map(|item| read(item, packer, reader)).collect();
            (read, packer.finish())
        },
        |(read, packs)| {
            if stored.is_ok() {
                stored = store(read, packs);
            }
        },
    );
    stored
}

/// What was read of a session, besides its entries.
struct Contents {
    read_to: u64,
    tail: Vec<u8>,
    project: String,
    id: String,
    /// Whether the entries replace the ones that the index has, and are not only what follows them.
    replaces: bool,
}

/// Packs what the index does not have yet of a session.
fn read(
    session: &Session,
    row: Option<&Row>,
    packer: &mut Packer,
    reader: &mut Reader,
) -> Result<Contents> {
    let has_grown = |row: &&Row| {
        row.readers == READERS
            && row.read_to > 0
            && session.size > row.read_to
            && tail(&session.key, row.read_to).is_ok_and(|tail| tail == row.tail)
    };
    let grown = row.filter(has_grown);
    let part = Part { from: grown.map_or(0, |row| row.read_to), containing: None };
    // If it is read from its start, what the index has of it most often still comes first.
    let mut known = Vec::new();
    if let Some(row) = row.filter(|_| grown.is_none()) {
        reader.read(row.stored.number, 0, &mut |entry| {
            if !entry.gone {
                known.push(entry.hash());
            }
        })?;
    }
    let (mut known, mut is_same) = (known.into_iter(), true);
    let mut read_to = session.read(part, &mut |entry| match known.next() {
        Some(hash) => is_same &= entry.hash() == hash,
        None if is_same => packer.add(&entry),
        None => {}
    })?;
    let replaces = !is_same || known.next().is_some();
    if let Some(row) = row.filter(|_| replaces) {
        let (mut old, mut new) = (Vec::new(), Vec::new());
        reader.read(row.stored.number, 0, &mut |entry| old.push(entry.into_owned()))?;
        if row.readers != READERS {
            // The older readers gave these, except for what the session had already lost.
            old.retain(|entry| entry.gone);
        }
        read_to = session.read(part, &mut |entry| new.push(entry.into_owned()))?;
        with_lost(new, old).iter().for_each(|entry| packer.add(entry));
    }
    let tail = if read_to > 0 { tail(&session.key, read_to)? } else { Vec::new() };
    let mut described = session.clone();
    (session.agent.describe)(&mut described)?;
    let Session { project, id, .. } = described;
    Ok(Contents { read_to, tail, project, id, replaces })
}

/// The entries of a session, and those that it had before and no longer has, each of them where it
/// was. What is still being written in an agent's database only grows, and is not kept twice.
fn with_lost(new: Vec<Entry<'static>>, old: Vec<Entry<'static>>) -> Vec<Entry<'static>> {
    // Where the entries of each time, kind and role are, until an old one is found to be the same.
    let alike = |entry: &Entry| (entry.time, entry.kind, entry.role);
    let mut places = HashMap::<_, Vec<usize>>::new();
    for (entry, i) in new.iter().zip(0..) {
        places.entry(alike(entry)).or_default().push(i);
    }
    let find = |entry: &Entry| {
        let places = places.get_mut(&alike(entry))?;
        let same = |&i: &usize| new[i].text == entry.text && new[i].input == entry.input;
        places.iter().position(same).map(|at| places.remove(at))
    };
    let found: Vec<Option<usize>> = old.iter().map(find).collect();
    let has_grown = |entry: &Entry| {
        let mut places = places.get(&alike(entry)).into_iter().flatten();
        !entry.gone && places.any(|&i| new[i].text.starts_with(&*entry.text))
    };
    let (mut lost, mut next) = (BTreeMap::<usize, Vec<Entry>>::new(), 0);
    for (entry, found) in old.into_iter().zip(found) {
        match found {
            Some(place) => next = place + 1,
            None if has_grown(&entry) => {}
            None => lost.entry(next).or_default().push(Entry { gone: true, ..entry }),
        }
    }
    let mut all = Vec::with_capacity(new.len() + lost.len());
    for (entry, i) in new.into_iter().zip(0..) {
        all.extend(lost.remove(&i).into_iter().flatten());
        all.push(entry);
    }
    all.extend(lost.into_values().flatten());
    all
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

/// Stores what was read of a session besides its entries, and returns its number.
fn store(
    database: &Connection,
    number: Option<i64>,
    session: &Session,
    listed: i64,
    read: &Contents,
) -> Result<i64> {
    let values = (
        number,
        session.agent.name,
        root(session.agent),
        &session.key,
        &session.stamp,
        listed,
        session.time,
        &read.project,
        &read.id,
        read.read_to as i64,
        &read.tail,
        READERS,
    );
    Ok(database
        .prepare_cached(
            "REPLACE INTO sessions VALUES (?1, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?,
             (SELECT pack FROM sessions WHERE number = ?1)) RETURNING number",
        )?
        .query_row(values, |row| row.get(0))?)
}

/// Stores packs, whose pieces are of sessions with these numbers.
fn store_packs(
    database: &Connection,
    packs: Vec<Pack>,
    number: impl Fn(i64) -> Option<i64>,
) -> Result<()> {
    for Pack { messages, tools, pieces } in packs {
        database
            .prepare_cached("INSERT INTO packs(messages, tools) VALUES (?, ?)")?
            .execute((messages, tools))?;
        let pack = database.last_insert_rowid();
        for piece in pieces {
            let session = number(piece.session);
            database
                .prepare_cached("UPDATE sessions SET pack = ? WHERE number = ?")?
                .execute((pack, session))?;
            database
                .prepare_cached(
                    "INSERT INTO pieces(session, pack, messages_from, messages_to, tools_from,
                     tools_to) VALUES (?, ?, ?, ?, ?, ?)",
                )?
                .execute((
                    session,
                    pack,
                    piece.messages.start as i64,
                    piece.messages.end as i64,
                    piece.tools.start as i64,
                    piece.tools.end as i64,
                ))?;
        }
    }
    Ok(())
}

/// Removes the pieces of a session from one with this number on, whose entries are stored anew, and
/// returns which packs they were in.
fn remove_pieces(database: &Connection, session: i64, first: i64) -> Result<Vec<i64>> {
    let mut query = database
        .prepare_cached("DELETE FROM pieces WHERE session = ? AND number >= ? RETURNING pack")?;
    Ok(query.query_map((session, first), |row| row.get(0))?.collect::<rusqlite::Result<_>>()?)
}

/// Deletes those of the packs that no session has a piece of anymore.
fn delete_unused(database: &Connection, packs: HashSet<i64>) -> Result<()> {
    let mut query = database.prepare(
        "DELETE FROM packs WHERE number = ?1
         AND NOT EXISTS (SELECT 1 FROM pieces WHERE pack = ?1)",
    )?;
    for pack in packs {
        query.execute([pack])?;
    }
    Ok(())
}

/// Deletes the index of version 0.4, which had only what the history had, in the folder for caches.
fn delete_old_index() {
    let base = if cfg!(windows) {
        local_app_data()
    } else {
        variable("XDG_CACHE_HOME", || home().join(".cache"))
    };
    let folder = base.join("search-history");
    for name in ["index.db", "index.db-wal", "index.db-shm"] {
        let _ = fs::remove_file(folder.join(name));
    }
    let _ = fs::remove_dir(folder); // unless it has something else in it
}

/// The sessions in parts, each for one thread to read: those next to each other that end in the same
/// pack are one.
pub fn parts(sessions: &[Session]) -> Vec<&[Session]> {
    let pack = |session: &Session| session.stored.and_then(|stored| stored.pack);
    sessions.chunk_by(|a, b| pack(a).is_some() && pack(a) == pack(b)).collect()
}

/// Reads sessions from the index, in one thread.
pub struct Reader {
    /// Whether to read tool entries too.
    tools: bool,
    database: Option<Connection>,
    /// The pack that was read last, which most often has the next session too: its number, its
    /// messages, and its tool entries.
    pack: i64,
    unpacked: [Vec<u8>; 2],
}

impl Reader {
    pub fn new(tools: bool) -> Reader {
        Reader { tools, database: None, pack: 0, unpacked: Default::default() }
    }

    /// Gives the entries of a session, from its piece with this number on.
    pub fn read(&mut self, session: i64, first: i64, visit: Visit) -> Result<()> {
        let database = match &mut self.database {
            Some(database) => database,
            none => none.insert(open_to_read()?),
        };
        let mut query = database.prepare_cached(
            "SELECT pack, messages_from, messages_to, tools_from, tools_to FROM pieces
             WHERE session = ? AND number >= ? ORDER BY number",
        )?;
        let mut pieces = query.query((session, first))?;
        while let Some(piece) = pieces.next()? {
            let number = piece.get(0)?;
            if number != self.pack {
                self.pack = 0;
                let columns = if self.tools { "messages, tools" } else { "messages" };
                let query = format!("SELECT {columns} FROM packs WHERE number = ?");
                let mut query = database.prepare_cached(&query)?;
                let mut packs = query.query([number])?;
                let pack = packs.next()?.context(DAMAGED)?;
                let columns = if self.tools { 0..2 } else { 0..1 };
                for (unpacked, column) in self.unpacked.iter_mut().zip(columns) {
                    let packed = pack.get_ref(column)?.as_blob()?;
                    unpacked.clear();
                    unpacked.reserve(Decompressor::upper_bound(packed).context(DAMAGED)?);
                    Decompressor::new()?.decompress_to_buffer(packed, unpacked).context(DAMAGED)?;
                }
                self.pack = number;
            }
            let part = |column: usize| {
                let (from, to) =
                    (piece.get::<_, i64>(1 + 2 * column)?, piece.get::<_, i64>(2 + 2 * column)?);
                self.unpacked[column].get(from as usize..to as usize).context(DAMAGED)
            };
            entries(part(0)?, if self.tools { part(1)? } else { &[] }, visit)?;
        }
        Ok(())
    }
}

/// How many sessions the index has, and how many bytes it takes up, or None if there is no index.
pub fn size() -> Option<(usize, u64)> {
    let count = "SELECT COUNT(*) FROM sessions";
    let sessions: i64 = open_to_read().ok()?.query_row(count, [], |row| row.get(0)).ok()?;
    Some((sessions as usize, fs::metadata(path()).ok()?.len()))
}

/// The names of the agents that the index has sessions of.
pub fn agents() -> Result<Vec<String>> {
    let database = open_to_read()?;
    let mut query = database.prepare("SELECT DISTINCT agent FROM sessions")?;
    Ok(query.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?)
}
