//! Devin CLI keeps its sessions in a database whose `message_nodes` are a tree of every version of
//! a conversation. A turn that is retried or resumed copies the earlier messages with their
//! message_id, so each of those is read once.

use super::{
    Agent, Entry, Part, Session, Visit, data_dir, from_seconds, items, open_database, parse, rows,
    text, variable,
};
use anyhow::Result;
use sonic_rs::JsonValueTrait;
use std::collections::HashSet;
use std::path::PathBuf;

pub static AGENT: Agent =
    Agent { name: "devin", label: "Devin CLI", roots, list, describe: |_| Ok(()), read };

/// `DEVIN_SESSIONS_DIR` moves only this database, and `XDG_DATA_HOME` all of Devin's data.
fn roots() -> Vec<PathBuf> {
    vec![variable("DEVIN_SESSIONS_DIR", || data_dir().join("devin")).join("cli/sessions.db")]
}

fn list() -> Result<Vec<Session>> {
    // The latest of all times would take reading every message, as a row has its time after its
    // text.
    rows(
        &AGENT,
        "SELECT session_id, format('%s %s %s', count, last, last_activity_at),
         (SELECT created_at FROM message_nodes WHERE row_id = last) * 1000000, working_directory
         FROM (SELECT session_id, COUNT(*) AS count, MAX(row_id) AS last
               FROM message_nodes GROUP BY session_id)
         LEFT JOIN sessions ON id = session_id",
    )
}

fn read(session: &Session, _: Part, visit: Visit) -> Result<u64> {
    let database = open_database(&roots()[0])?;
    let mut query = database.prepare(
        "SELECT chat_message, created_at FROM message_nodes WHERE session_id = ?
         ORDER BY created_at, node_id",
    )?;
    let (mut nodes, mut seen) = (query.query([&session.key])?, HashSet::new());
    while let Some(row) = nodes.next()? {
        let Ok(message) = parse(row.get_ref(0)?.as_bytes()?) else {
            continue;
        };
        if !seen.insert(text(&message["message_id"]).to_owned()) {
            continue;
        }
        let time = row.get::<_, Option<f64>>(1)?.map(from_seconds);
        let content = text(&message["content"]);
        match text(&message["role"]) {
            "user" if message["metadata"]["is_user_input"].is_true() => {
                visit(Entry::user(time, content))
            } // others are injected context
            "assistant" => {
                visit(Entry::thinking(time, text(&message["thinking"]["thinking"])));
                visit(Entry::assistant(time, content));
                items(&message["tool_calls"]).for_each(|call| {
                    visit(Entry::call(time, &call["name"], &call["arguments"], ""))
                });
            }
            "tool" => visit(Entry::output(time, content)),
            _ => {}
        }
    }
    Ok(0)
}
