//! The Antigravity CLI (agy) writes
//! brain/<conversation>/.system_generated/logs/transcript_full.jsonl, one step per line.

use super::{
    Agent, Entry, Part, Session, Visit, files, home, items, lines, open_database, parse,
    project_name, text, time,
};
use anyhow::Result;
use std::collections::HashMap;
use std::path::PathBuf;

pub static AGENT: Agent =
    Agent { name: "antigravity", label: "Antigravity", roots, list, describe: |_| Ok(()), read };

fn folder() -> PathBuf {
    home().join(".gemini/antigravity-cli")
}

fn roots() -> Vec<PathBuf> {
    vec![folder().join("brain")]
}

fn list() -> Result<Vec<Session>> {
    let mut sessions = files(&AGENT, &roots()[0], "*/.system_generated/logs/transcript_full.jsonl");
    let workspaces = workspaces().unwrap_or_else(|error| {
        crate::warn(format!("cannot read Antigravity's workspaces: {error}"));
        HashMap::new()
    });
    for session in &mut sessions {
        session.id = session.folder(3).into();
        session.project =
            workspaces.get(&session.id).map(|folder| project_name(folder)).unwrap_or_default();
        // The project can change without the file.
        session.stamp = format!("{} {}", session.stamp, session.project);
    }
    Ok(sessions)
}

/// The workspace of each conversation.
fn workspaces() -> Result<HashMap<String, String>> {
    let path = folder().join("conversation_summaries.db");
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let database = open_database(&path)?;
    let mut query = database.prepare(
        "SELECT conversation_id, workspace_uris FROM conversation_summaries
         WHERE workspace_uris != ''",
    )?;
    let rows: Vec<(String, String)> = query
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let first = |uris: String| {
        parse(uris)
            .map(|uris| text(&uris[0]).trim_start_matches("file://").to_owned())
            .unwrap_or_default()
    };
    Ok(rows.into_iter().map(|(id, uris)| (id, first(uris))).collect())
}

fn read(session: &Session, part: Part, visit: Visit) -> Result<u64> {
    lines(session, part, |step| {
        let (time, content) = (time(text(&step["created_at"])), text(&step["content"]));
        match text(&step["type"]) {
            "USER_INPUT" => {
                let request = content.strip_prefix("<USER_REQUEST>").unwrap_or(content);
                visit(Entry::user(
                    time,
                    request.strip_suffix("</USER_REQUEST>").unwrap_or(request).trim(),
                ));
            }
            "PLANNER_RESPONSE" => {
                visit(Entry::thinking(time, text(&step["thinking"])));
                visit(Entry::assistant(time, content));
                items(&step["tool_calls"])
                    .for_each(|call| visit(Entry::call(time, &call["name"], &call["args"], "")));
            }
            _ => visit(Entry::output(time, content)), // tool output, notices and summaries
        }
        true
    })
}
