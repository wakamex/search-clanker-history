//! Codex writes sessions/YYYY/MM/DD/rollout-<time>-<session>.jsonl, one record per line. It
//! compresses a rollout that was not used for 7 days to .jsonl.zst, and writes a plain one again
//! when the session is resumed.

use super::{
    Agent, Entry, Part, Session, Visit, content_text, files, home, items, joined, lines,
    output_text, project_name, text, time, variable,
};
use anyhow::Result;
use sonic_rs::Value;
use std::collections::HashSet;
use std::path::PathBuf;

pub static AGENT: Agent = Agent { name: "codex", label: "Codex", roots, list, describe, read };

fn roots() -> Vec<PathBuf> {
    let home = variable("CODEX_HOME", || home().join(".codex"));
    vec![home.join("sessions"), home.join("archived_sessions")]
}

fn list() -> Result<Vec<Session>> {
    let mut sessions: Vec<_> =
        roots().iter().flat_map(|root| files(&AGENT, root, "**/*.jsonl*")).collect();
    let plain: HashSet<String> = sessions
        .iter()
        .filter(|session| session.key.ends_with(".jsonl"))
        .map(|session| session.key.clone())
        .collect();
    sessions.retain(|session| {
        plain.contains(&session.key)
            || session
                .key
                .strip_suffix(".zst")
                .is_some_and(|path| path.ends_with(".jsonl") && !plain.contains(path))
    });
    for session in &mut sessions {
        let name = session.key.trim_end_matches(".zst").trim_end_matches(".jsonl");
        session.id = name.get(name.len().saturating_sub(36)..).unwrap_or_default().into();
    }
    Ok(sessions)
}

/// The project is the working directory, which the first record has.
fn describe(session: &mut Session) -> Result<()> {
    let mut folder = String::new();
    lines(session, Part::default(), |record| {
        folder = project_name(text(&record["payload"]["cwd"]));
        false
    })?;
    session.project = folder;
    Ok(())
}

fn read(session: &Session, part: Part, visit: Visit) -> Result<u64> {
    lines(session, part, |record| {
        if text(&record["type"]) == "response_item" {
            item(time(text(&record["timestamp"])), &record["payload"], visit);
        }
        true
    })
}

fn item(time: Option<i64>, item: &Value, visit: Visit) {
    match text(&item["type"]) {
        "message" => {
            let (role, said) = (text(&item["role"]), content_text(&item["content"]));
            if role == "assistant" {
                visit(Entry::assistant(time, said));
            } else if role == "user"
                && !["# AGENTS.md instructions", "<environment_context>"]
                    .iter()
                    .any(|injected| said.starts_with(injected))
            {
                visit(Entry::user(time, said));
            }
        }
        "reasoning" => {
            let thoughts = joined(
                items(&item["summary"])
                    .chain(items(&item["content"]))
                    .map(|block| text(&block["text"])),
            );
            visit(Entry::thinking(time, thoughts.trim()));
        }
        "function_call" => visit(Entry::call(time, &item["name"], &item["arguments"], "")),
        "custom_tool_call" => visit(Entry::call(time, &item["name"], &item["input"], "")),
        "function_call_output" | "custom_tool_call_output" => {
            visit(Entry::output(time, output_text(&item["output"])))
        }
        _ => {}
    }
}
