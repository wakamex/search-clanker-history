//! Grok Build writes sessions/<URL-encoded working directory>/<session>/chat_history.jsonl, one
//! message per line. Messages have no time, so each takes the one its session was created at, from
//! summary.json beside the file.

use super::{
    Agent, Entry, Part, Session, Visit, content_text, files, home, items, lines, parse,
    project_name, text, time, variable,
};
use anyhow::Result;
use sonic_rs::JsonValueTrait;
use std::fs;
use std::path::{Path, PathBuf};

pub static AGENT: Agent =
    Agent { name: "grok", label: "Grok Build", roots, list, describe: |_| Ok(()), read };

fn roots() -> Vec<PathBuf> {
    vec![variable("GROK_HOME", || home().join(".grok")).join("sessions")]
}

fn list() -> Result<Vec<Session>> {
    let mut sessions = files(&AGENT, &roots()[0], "*/*/chat_history.jsonl");
    for session in &mut sessions {
        session.id = session.folder(1).into();
        session.project = project_name(&percent_decoded(session.folder(2)));
    }
    Ok(sessions)
}

fn percent_decoded(name: &str) -> String {
    let mut parts = name.split('%');
    let mut bytes = parts.next().unwrap_or_default().as_bytes().to_vec();
    for part in parts {
        match part.get(..2).and_then(|code| u8::from_str_radix(code, 16).ok()) {
            Some(byte) => bytes.extend([&[byte], &part.as_bytes()[2..]].concat()),
            None => bytes.extend([b"%", part.as_bytes()].concat()),
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn read(session: &Session, part: Part, visit: Visit) -> Result<u64> {
    let summary = fs::read(Path::new(&session.key).with_file_name("summary.json")).ok();
    let created = summary.and_then(|summary| time(text(&parse(summary).ok()?["created_at"])));
    let time = created.or(Some(session.time));
    lines(session, part, |message| {
        match text(&message["type"]) {
            "user" if message["synthetic_reason"].is_null() => {
                visit(Entry::user(time, content_text(&message["content"])))
            } // others are reminders
            "assistant" => {
                visit(Entry::assistant(time, text(&message["content"])));
                items(&message["tool_calls"]).for_each(|call| {
                    visit(Entry::call(time, &call["name"], &call["arguments"], ""))
                });
            }
            "reasoning" => visit(Entry::thinking(time, content_text(&message["summary"]))),
            "tool_result" => visit(Entry::output(time, text(&message["content"]))),
            _ => {}
        }
        true
    })
}
