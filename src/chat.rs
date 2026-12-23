//! Chat logs, which --file searches instead of the agents' history. A .jsonl file has one object
//! per line with `sent`, `sender` and `text`. Any other file has one message per line, as
//! `YYYY-MM-DD HH:MM SENDER: TEXT`, with the line breaks inside a message written as ⏎, and a line
//! that does not start like this continues the message before it.

use crate::agents::{Agent, Entry, Label, Part, Session, Visit, parse, time};
use anyhow::Result;
use sonic_rs::JsonValueTrait;
use std::fs;
use std::path::Path;

static LOG: Agent = Agent {
    name: "file",
    label: "Chat log",
    roots: Vec::new,
    list: || Ok(Vec::new()),
    describe: |_| Ok(()),
    read,
};

/// A chat log as a session, with its name as the project.
pub fn log(path: &Path) -> Session {
    Session {
        agent: &LOG,
        key: path.to_string_lossy().into_owned(),
        stamp: String::new(),
        time: i64::MAX,
        size: 0,
        project: path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        id: String::new(),
        stored: None,
        gone: false,
    }
}

/// The sender is part of the text that is searched, as `SENDER: TEXT`.
fn read(log: &Session, _: Part, visit: Visit) -> Result<u64> {
    let bytes = fs::read(&log.key)?;
    let mut give = |(line, time, text): (usize, Option<i64>, String)| {
        visit(Entry { line, ..Entry::new(time, Label::Chat, Label::Chat, text) })
    };
    let mut last: Option<(usize, Option<i64>, String)> = None;
    for (i, line) in String::from_utf8_lossy(&bytes).lines().enumerate() {
        if log.key.ends_with(".jsonl") {
            let Ok(message) = parse(line) else { continue };
            let sender = message["sender"].as_str().unwrap_or("?");
            if let Some(text) = message["text"].as_str() {
                give((i + 1, message["sent"].as_str().and_then(time), format!("{sender}: {text}")));
            }
        } else if let Some((sent, text)) = message(line) {
            last.replace((i + 1, Some(sent), text)).map(&mut give);
        } else if let Some((_, _, text)) = &mut last
            && !line.is_empty()
        {
            *text = format!("{text}\n{line}");
        }
    }
    last.map(give);
    Ok(0)
}

fn message(line: &str) -> Option<(i64, String)> {
    let (sent, rest) = line.split_at_checked("YYYY-MM-DD HH:MM".len())?;
    let (sender, text) =
        rest.strip_prefix(' ')?.split_once(':').filter(|(sender, _)| !sender.is_empty())?;
    Some((
        time(sent)?,
        format!("{sender}: {}", text.strip_prefix(' ').unwrap_or(text).replace('⏎', "\n")),
    ))
}
