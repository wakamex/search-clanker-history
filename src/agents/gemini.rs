//! Gemini CLI writes tmp/<project>/chats/session-<time>-<start of the id>: older chats as one JSON
//! document, and newer ones as .jsonl, a record about the chat and then its messages, each of which
//! is written again whenever it changes.

use super::{
    Agent, Entry, Part, Session, Visit, content_text, counted_time, files, home, items, lines,
    parse, project_name, text, time, variable,
};
use anyhow::Result;
use sha2::{Digest, Sha256};
use sonic_rs::{JsonContainerTrait, JsonValueTrait, Value};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::PathBuf;

pub static AGENT: Agent =
    Agent { name: "gemini", label: "Gemini CLI", roots, list, describe, read };

fn folder() -> PathBuf {
    variable("GEMINI_CLI_HOME", home).join(".gemini")
}

fn roots() -> Vec<PathBuf> {
    vec![folder().join("tmp")]
}

fn list() -> Result<Vec<Session>> {
    let (mut sessions, projects) = (files(&AGENT, &roots()[0], "*/chats/*.json*"), projects());
    sessions.retain(|session| session.key.ends_with(".json") || session.key.ends_with(".jsonl"));
    for session in &mut sessions {
        session.project =
            projects.get(session.folder(2)).map(|path| project_name(path)).unwrap_or_default();
        // The project can change without the file.
        session.stamp = format!("{} {}", session.stamp, session.project);
    }
    Ok(sessions)
}

/// The path of the project of each folder. A folder has the name that projects.json gives the path,
/// or in older homes the path's SHA-256.
fn projects() -> HashMap<String, String> {
    let known = fs::read(folder().join("projects.json"))
        .ok()
        .and_then(|json| parse(json).ok())
        .unwrap_or_default();
    let mut projects = HashMap::new();
    for (path, name) in known["projects"].as_object().into_iter().flatten() {
        let hash: String = Sha256::digest(path).iter().map(|byte| format!("{byte:02x}")).collect();
        projects.insert(hash, path.to_owned());
        projects.insert(text(name).to_owned(), path.to_owned());
    }
    projects
}

/// The id is at the start of both kinds of file.
fn describe(session: &mut Session) -> Result<()> {
    let mut start = Vec::new();
    File::open(&session.key)?.take(1 << 12).read_to_end(&mut start)?;
    let id = sonic_rs::get(&start[..], &["sessionId"])
        .ok()
        .and_then(|id| id.as_str().map(str::to_owned));
    session.id = id.unwrap_or_else(|| session.file_stem().to_owned());
    Ok(())
}

fn read(session: &Session, _: Part, visit: Visit) -> Result<u64> {
    if !session.key.ends_with(".jsonl") {
        // One that is only half written changes again.
        let chat = parse(fs::read(&session.key)?).unwrap_or_default();
        items(&chat["messages"]).for_each(|item| message(item, visit));
        return Ok(0);
    }
    let (mut messages, mut places) = (Vec::new(), HashMap::new());
    lines(session, Part::default(), |record| {
        if record["type"].is_str() {
            let place = match text(&record["id"]) {
                "" => messages.len(),
                // Where it was first written.
                id => *places.entry(id.to_owned()).or_insert(messages.len()),
            };
            if place < messages.len() { messages[place] = record } else { messages.push(record) }
        }
        true
    })?;
    messages.iter().for_each(|item| message(item, visit));
    Ok(0)
}

fn message(message: &Value, visit: Visit) {
    let sent = &message["timestamp"];
    let (time, said) =
        (counted_time(sent, 1e3).or_else(|| time(text(sent))), content_text(&message["content"]));
    match text(&message["type"]) {
        "user" => visit(Entry::user(time, said)),
        "gemini" => {
            let thoughts: Vec<String> = items(&message["thoughts"])
                .map(|thought| match (text(&thought["subject"]), text(&thought["description"])) {
                    (subject, "") => subject.to_owned(),
                    ("", description) => description.to_owned(),
                    (subject, description) => format!("{subject}: {description}"),
                })
                .collect();
            visit(Entry::thinking(time, thoughts.join("\n")));
            visit(Entry::assistant(time, said));
            let calls = items(&message["toolCalls"]);
            calls.for_each(|call| {
                visit(Entry::call(time, &call["name"], &call["args"], text(&call["resultDisplay"])))
            });
        }
        _ => visit(Entry::output(time, said)), // info, warning and error notices
    }
}
