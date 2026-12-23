//! Hermes keeps its sessions in a database with `sessions` and `messages` tables.

use super::{
    Agent, Entry, Label, Part, Session, Visit, from_seconds, home, items, open_database, parse,
    rows, variable,
};
use anyhow::Result;
use std::path::PathBuf;

pub static AGENT: Agent =
    Agent { name: "hermes", label: "Hermes", roots, list, describe: |_| Ok(()), read };

fn roots() -> Vec<PathBuf> {
    vec![variable("HERMES_HOME", || home().join(".hermes")).join("state.db")]
}

fn list() -> Result<Vec<Session>> {
    // Hermes counts the edits of a session's messages. Older databases do not have the count, so
    // nothing tells whether a session has changed.
    let database = open_database(&roots()[0])?;
    let counts = database.column_exists(None, "sessions", "transcript_revision")?;
    let revision = if counts { "transcript_revision" } else { "NULL" };
    let query = format!(
        "SELECT session_id, COALESCE(COUNT(*) || ' ' || MAX(id) || ' ' ||
             (SELECT {revision} FROM sessions WHERE id = session_id), ''),
         MAX(timestamp) * 1000000,
         (SELECT COALESCE(NULLIF(cwd, ''), source) FROM sessions WHERE id = session_id)
         FROM messages GROUP BY session_id"
    );
    rows(&AGENT, &query)
}

fn read(session: &Session, _: Part, visit: Visit) -> Result<u64> {
    let database = open_database(&roots()[0])?;
    let reasoning =
        if database.column_exists(None, "messages", "reasoning")? { "reasoning" } else { "NULL" };
    let mut query = database.prepare(&format!(
        "SELECT role, COALESCE(content, ''), COALESCE(tool_calls, ''), COALESCE(tool_name, 'tool'),
         timestamp, COALESCE({reasoning}, '')
         FROM messages WHERE session_id = ? ORDER BY timestamp, id"
    ))?;
    let mut messages = query.query([&session.key])?;
    while let Some(row) = messages.next()? {
        let role = match row.get_ref(0)?.as_str()? {
            "user" => Label::User,
            "assistant" => Label::Assistant,
            "tool" => Label::Tool,
            _ => continue,
        };
        let content = row.get_ref(1)?.as_str()?;
        let time = row.get::<_, Option<f64>>(4)?.map(from_seconds);
        if role == Label::Tool {
            visit(Entry::output(time, format!("[{}]\n{content}", row.get_ref(3)?.as_str()?)));
            continue;
        }
        visit(Entry::new(time, Label::Thinking, role, row.get_ref(5)?.as_str()?));
        visit(Entry::new(time, role, role, content));
        let calls = parse(row.get_ref(2)?.as_str()?).unwrap_or_default();
        items(&calls).for_each(|call| {
            visit(Entry::call(time, &call["function"]["name"], &call["function"]["arguments"], ""))
        });
    }
    Ok(0)
}
