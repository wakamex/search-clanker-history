//! Cursor Agent keeps each chat in chats/<hash of the workspace>/<chat>/store.db. Its `blobs` are
//! the messages as JSON objects, in order, among binary records. Only the chat has a time, in row 0
//! of `meta` as JSON in hexadecimal.

use super::{
    Agent, Entry, Part, Session, Visit, content_text, counted_time, files, home, items, json,
    open_database, parse, project_name, text,
};
use anyhow::Result;
use rusqlite::Connection;
use sonic_rs::{JsonValueTrait, Value};
use std::path::{Path, PathBuf};

pub static AGENT: Agent =
    Agent { name: "cursor", label: "Cursor Agent", roots, list, describe, read };

fn roots() -> Vec<PathBuf> {
    vec![home().join(".cursor/chats")]
}

fn list() -> Result<Vec<Session>> {
    let mut sessions = files(&AGENT, &roots()[0], "*/*/store.db");
    for session in &mut sessions {
        session.id = session.folder(1).into();
        if let Some(log) = Session::file(&AGENT, format!("{}-wal", session.key).into()) {
            session.stamp = format!("{} {}", session.stamp, log.stamp);
            session.time = session.time.max(log.time);
        }
    }
    Ok(sessions)
}

/// Gives each message of a chat until `visit` returns false.
fn messages(database: &Connection, mut visit: impl FnMut(&Value) -> bool) -> Result<()> {
    let mut query = database
        .prepare("SELECT data FROM blobs WHERE substr(data, 1, 1) = X'7B' ORDER BY rowid")?; // {
    let mut blobs = query.query([])?;
    while let Some(row) = blobs.next()? {
        if parse(row.get_ref(0)?.as_bytes()?).is_ok_and(|message| !visit(&message)) {
            break;
        }
    }
    Ok(())
}

/// The project is the workspace, which a message that Cursor adds at the start names.
fn describe(session: &mut Session) -> Result<()> {
    let database = open_database(Path::new(&session.key))?;
    messages(&database, |message| {
        let workspace = text(&message["content"])
            .lines()
            .find_map(|line| line.strip_prefix("Workspace Path: "));
        session.project = project_name(workspace.unwrap_or_default().trim());
        workspace.is_none()
    })
}

fn read(session: &Session, _: Part, visit: Visit) -> Result<u64> {
    let database = open_database(Path::new(&session.key))?;
    let about = database.query_row(
        "SELECT CAST(unhex(value) AS TEXT) FROM meta WHERE key = '0'",
        [],
        |row| row.get::<_, Option<String>>(0),
    );
    let time =
        about.ok().flatten().and_then(|about| counted_time(&parse(about).ok()?["createdAt"], 1e3));
    messages(&database, |message| {
        match text(&message["role"]) {
            "user" if message["content"].is_array() => {
                visit(Entry::user(time, content_text(&message["content"])))
            }
            "assistant" => {
                for part in items(&message["content"]) {
                    match text(&part["type"]) {
                        "text" => visit(Entry::assistant(time, text(&part["text"]))),
                        "tool-call" => {
                            visit(Entry::call(time, &part["toolName"], &part["args"], ""))
                        }
                        _ => {}
                    }
                }
            }
            "tool" => {
                let results =
                    items(&message["content"]).filter(|part| text(&part["type"]) == "tool-result");
                results.for_each(|part| visit(Entry::output(time, json(&part["result"]))));
            }
            _ => {}
        }
        true
    })?;
    Ok(0)
}
