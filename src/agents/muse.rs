//! Muse Code writes sessions/YYYY/MM/DD/<session>/session.jsonl, one record per line. Subagents'
//! sessions, in folders below a session's, are not read.

use super::{
    Agent, Entry, Part, Session, Visit, counted_time, data_dir, files, items, joined, lines,
    project_name, text,
};
use anyhow::Result;
use std::path::PathBuf;

pub static AGENT: Agent = Agent { name: "muse", label: "Muse Code", roots, list, describe, read };

fn roots() -> Vec<PathBuf> {
    vec![data_dir().join("muse/sessions")]
}

fn list() -> Result<Vec<Session>> {
    let mut sessions = files(&AGENT, &roots()[0], "*/*/*/*/session.jsonl");
    for session in &mut sessions {
        session.id = session.folder(1).into();
    }
    Ok(sessions)
}

/// The project is the workspace, which the record about the session has.
fn describe(session: &mut Session) -> Result<()> {
    let mut folder = String::new();
    lines(session, Part::default(), |record| {
        if text(&record["payload_type"]) == "runtime.session.metadata" {
            folder = project_name(text(&record["payload"]["record"]["workspace_root"]));
        }
        folder.is_empty()
    })?;
    session.project = folder;
    Ok(())
}

fn read(session: &Session, part: Part, visit: Visit) -> Result<u64> {
    lines(session, part, |record| {
        let (time, payload) = (counted_time(&record["recorded_at"], 1.0), &record["payload"]);
        let event = &payload["event"];
        match (text(&record["payload_type"]), text(&event["kind"])) {
            ("runtime.user_intent.accepted", _)
                if text(&payload["semantic_kind"]["kind"]) == "chat" =>
            {
                let parts = items(&payload["model_messages"])
                    .flat_map(|message| items(&message["content"]));
                visit(Entry::user(
                    time,
                    joined(
                        parts
                            .filter(|part| text(&part["kind"]) == "text")
                            .map(|part| text(&part["text"])),
                    ),
                ));
            }
            ("runtime.session", "assistant_message_committed") => {
                visit(Entry::assistant(time, text(&event["text"])))
            }
            // The full reasoning is encrypted, so these are summaries.
            ("runtime.session", "reasoning_committed" | "reasoning_summary_committed") => {
                visit(Entry::thinking(time, text(&event["text"])))
            }
            ("runtime.session", "assistant_tool_calls_committed") => {
                items(&event["tool_calls"])
                    .for_each(|call| visit(Entry::call(time, &call["name"], &call["args"], "")));
            }
            ("runtime.session", "tool_result_batch_committed") => {
                items(&event["results"])
                    .for_each(|result| visit(Entry::output(time, text(&result["text"]))));
            }
            _ => {}
        }
        true
    })
}
