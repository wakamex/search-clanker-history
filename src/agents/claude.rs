//! Claude Code writes projects/<project>/<session>.jsonl, one record per line.

use super::{
    Agent, Entry, Label, Part, Session, Visit, files, home, items, json, lines, shortened, strings,
    text, time, variable,
};
use anyhow::Result;
use sonic_rs::{JsonValueTrait, Value};
use std::path::{Path, PathBuf};

pub static AGENT: Agent =
    Agent { name: "claude", label: "Claude Code", roots, list, describe: |_| Ok(()), read };

fn roots() -> Vec<PathBuf> {
    vec![variable("CLAUDE_CONFIG_DIR", || home().join(".claude")).join("projects")]
}

fn list() -> Result<Vec<Session>> {
    let root = roots().remove(0);
    let mut sessions = files(&AGENT, &root, "**/*.jsonl");
    for session in &mut sessions {
        let mut parts =
            Path::new(&session.key).strip_prefix(&root)?.iter().filter_map(|part| part.to_str());
        session.project = parts.next().unwrap_or_default().into();
        session.id = parts.next().unwrap_or_default().trim_end_matches(".jsonl").into();
    }
    Ok(sessions)
}

fn read(session: &Session, part: Part, visit: Visit) -> Result<u64> {
    lines(session, part, |record| {
        message(&record, visit);
        true
    })
}

/// How records start that Claude Code writes as the user's but that start no model turn: interrupt
/// notices, and slash commands with their output. Those marked `isMeta` (command caveats, expanded
/// skills, image notes) are the same.
const NOTICES: [&str; 6] = [
    "[Request interrupted by user",
    "<command-name>",
    "<command-message>",
    "<local-command-stdout>",
    "<local-command-stderr>",
    "<local-command-caveat>",
];

fn message(record: &Value, visit: Visit) {
    let (kind, attachment, message) =
        (text(&record["type"]), &record["attachment"], &record["message"]);
    if matches!(kind, "file-history-snapshot" | "progress") {
        return;
    }
    // The user sent these while the agent was working.
    let queued = kind == "attachment" && text(&attachment["type"]) == "queued_command";
    let content = if queued { &attachment["prompt"] } else { &message["content"] };
    let role = match message["role"].as_str().unwrap_or(kind) {
        "assistant" => Label::Assistant,
        "system" => Label::System,
        _ => Label::User,
    };

    let (mut shown, mut thoughts, mut input) = (Vec::new(), Vec::new(), String::new());
    let (mut said, mut result) = (false, false);
    if let Some(text) = content.as_str().filter(|_| queued || kind == "user") {
        said = true;
        shown.push(text.to_owned());
    }
    for block in items(content) {
        match text(&block["type"]) {
            "text" => {
                said = true;
                shown.push(text(&block["text"]).to_owned());
            }
            "thinking" => thoughts.push(text(&block["thinking"])),
            "tool_use" => {
                shown.push(call(text(&block["name"]), &block["input"]));
                strings(&block["input"], &mut input);
            }
            "tool_result" => {
                result = true;
                shown.extend(block["content"].as_str().map(str::to_owned));
                shown.extend(
                    items(&block["content"])
                        .filter(|part| text(&part["type"]) == "text")
                        .map(|part| text(&part["text"]).to_owned()),
                );
            }
            _ => {}
        }
    }

    let (time, shown) = (time(text(&record["timestamp"])), shown.join("\n"));
    visit(Entry::thinking(time, thoughts.join("\n").trim()));
    let notice = role == Label::User
        && (result
            || record["isMeta"].is_true()
            || attachment["isMeta"].is_true()
            || NOTICES.iter().any(|notice| shown.trim_start().starts_with(notice)));
    // An API request's record repeats the conversation, together with the context that was injected
    // into it.
    let kind = if !said || notice || kind == "api-request-blob" { Label::Tool } else { role };
    visit(Entry { input: input.into(), ..Entry::new(time, kind, role, shown) });
}

/// A tool call as it is shown, with what matters most of its input.
fn call(name: &str, input: &Value) -> String {
    let main = ["command", "file_path", "pattern"]
        .map(|key| &input[key])
        .into_iter()
        .find(|value| !json(value).is_empty());
    match name {
        "Bash" | "Read" | "Write" | "Edit" | "Glob" | "Grep" => {
            format!("[{name}: {}]", shortened(&main.map(json).unwrap_or_default()))
        }
        _ => format!("[{name}]"),
    }
}
