//! DeepSeek Harness (dsh) writes sessions/<project>/session-<session>/session.v<N>.jsonl.zstd, one
//! event per line, compressed. `assistant/chunk` events are the raw stream that the assistant's
//! messages were put together from.

use super::{
    Agent, Entry, Part, Session, Visit, counted_time, files, home, items, joined, lines,
    output_text, text, variable,
};
use anyhow::Result;
use sonic_rs::Value;
use std::path::PathBuf;

pub static AGENT: Agent =
    Agent { name: "dsh", label: "DeepSeek Harness", roots, list, describe: |_| Ok(()), read };

fn roots() -> Vec<PathBuf> {
    vec![variable("DSH_HOME", || home().join(".dsh")).join("sessions")]
}

fn list() -> Result<Vec<Session>> {
    let mut sessions = files(&AGENT, &roots()[0], "*/session-*/session.v*.jsonl.zstd");
    for session in &mut sessions {
        session.id = session.folder(1).trim_start_matches("session-").into();
        // The folder is named after the working directory, with a - at both ends.
        session.project = format!("-{}", session.folder(2).trim_matches('-'));
    }
    Ok(sessions)
}

fn blocks<'a>(message: &'a Value, kind: &'a str) -> impl Iterator<Item = &'a Value> {
    items(&message["content"]).filter(move |block| text(&block["type"]) == kind)
}

fn read(session: &Session, _: Part, visit: Visit) -> Result<u64> {
    lines(session, Part::default(), |event| {
        let (time, data) = (counted_time(&event["time"], 1e3), &event["data"]);
        let message = &data["message"];
        let texts = |message, kind| joined(blocks(message, kind).map(|block| text(&block["text"])));
        match text(&event["type"]) {
            "user/message" if text(&data["source"]["kind"]) == "user" => {
                visit(Entry::user(time, texts(data, "text")))
            } // others are injected
            "assistant/message" => {
                visit(Entry::thinking(time, texts(message, "reasoning")));
                visit(Entry::assistant(time, texts(message, "text")));
                blocks(message, "tool-call").for_each(|call| {
                    visit(Entry::call(time, &call["name"], &call["arguments"], ""))
                });
            }
            "tool/result" => {
                // dsh 0.2.1 writes the output as text blocks, and its repository's snapshot has
                // them inside tool-result blocks.
                visit(Entry::output(time, texts(message, "text")));
                blocks(message, "tool-result")
                    .for_each(|result| visit(Entry::output(time, output_text(&result["content"]))));
            }
            _ => {}
        }
        true
    })
}
