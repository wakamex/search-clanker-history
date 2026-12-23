//! Searches a session that an installed DeepSeek Harness writes. This runs only when asked for:
//! `SCH_TEST_DSH_BIN=$(command -v dsh) cargo test -- --ignored`
//!
//! dsh runs in a temporary home, and the server answers in the format of Anthropic's streaming
//! Messages API, so no key or quota is used. The model first thinks and calls the bash tool, and
//! then answers.

use crate::home::Home;
use sonic_rs::{JsonContainerTrait, JsonValueTrait, Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;

#[test]
#[ignore = "needs a dsh binary, named by SCH_TEST_DSH_BIN"]
fn a_session_written_by_dsh() {
    let dsh = std::env::var("SCH_TEST_DSH_BIN").expect("the path of a dsh binary");
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = server.local_addr().unwrap();
    thread::spawn(move || {
        let mut called = false;
        for connection in server.incoming() {
            answer(connection.unwrap(), &mut called);
        }
    });

    let home = Home::new();
    let settings =
        format!("llm-deepseek:\n  apiKeyEnv: SCH_TEST_KEY\n  baseURL: http://{address}\n");
    home.write("dsh/settings.yaml", settings);
    fs::create_dir(home.path("work")).unwrap();
    let (folder, work) = (home.path("dsh"), home.path("work"));
    let run = format!("cd '{}' && '{dsh}' headless 'find the zibble'", work.display());
    let path = std::env::var("PATH").unwrap();
    let variables =
        [("DSH_HOME", folder.to_str().unwrap()), ("SCH_TEST_KEY", "none"), ("PATH", &path)];
    let ran = home.run("/bin/sh", &["-c", &run], &variables);
    assert_eq!(ran.code, 0, "{}", ran.err);

    let project = work.to_str().unwrap().replace('/', "-");
    home.search_with(&["zibble", "-C", "0"], &variables[..1])
        .has(&[
            &format!("| dsh | {project} | session:"),
            "[user] find the zibble",
            "[assistant] the zibble is in utils",
        ])
        .count(2);
    home.search_with(&["zibble", "-C", "0", "--thinking", "--tools"], &variables[..1])
        .has(&[
            "[thinking] the zibble may be in utils",
            "[assistant] [bash: {\"command\":\"echo zibble-tool-output\"",
            "[tool] zibble-tool-output",
        ])
        .count(5);
    // What dsh itself adds to the conversation is not searched.
    home.search_with(&["runtime context|skill"], &variables[..1]).count(0);
}

/// Answers a request: with a thought and a tool call the first time that there are tools, and with
/// a text otherwise.
fn answer(mut connection: TcpStream, called: &mut bool) {
    let mut request = BufReader::new(connection.try_clone().unwrap());
    let (mut line, mut length) = (String::new(), 0);
    while request.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
        if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
        line.clear();
    }
    let mut body = vec![0; length];
    request.read_exact(&mut body).unwrap();
    let request: Value = sonic_rs::from_slice(&body).unwrap_or_default();

    let block = |index: usize, start: Value, delta: Value| {
        [
            json!({"type": "content_block_start", "index": index, "content_block": start}),
            json!({"type": "content_block_delta", "index": index, "delta": delta}),
            json!({"type": "content_block_stop", "index": index}),
        ]
    };
    let has_tools = request["tools"].as_array().is_some_and(|tools| !tools.is_empty());
    let (blocks, stop) = if has_tools && !std::mem::replace(called, true) {
        let input = json!({"command": "echo zibble-tool-output", "description": "find the zibble"});
        let thought = block(
            0,
            json!({"type": "thinking", "thinking": "", "signature": ""}),
            json!({"type": "thinking_delta", "thinking": "the zibble may be in utils"}),
        );
        let call = block(
            1,
            json!({"type": "tool_use", "id": "tool-1", "name": "bash", "input": {}}),
            json!({"type": "input_json_delta", "partial_json": input.to_string()}),
        );
        ([thought, call].concat(), "tool_use")
    } else {
        let start = json!({"type": "text", "text": ""});
        let text = json!({"type": "text_delta", "text": "the zibble is in utils"});
        (block(0, start, text).to_vec(), "end_turn")
    };
    let start = json!({"type": "message_start", "message": {
        "id": "msg", "type": "message", "role": "assistant", "model": request["model"], "content": [],
        "stop_reason": null, "stop_sequence": null, "usage": {"input_tokens": 10, "output_tokens": 0}}});
    let end = [
        json!({"type": "message_delta", "delta": {"stop_reason": stop, "stop_sequence": null},
            "usage": {"output_tokens": 4}}),
        json!({"type": "message_stop"}),
    ];
    let mut events = String::new();
    for event in [start].iter().chain(&blocks).chain(&end) {
        events += &format!("event: {}\ndata: {event}\n\n", event["type"].as_str().unwrap());
    }
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
    let _ = connection.write_all((head.to_owned() + &events).as_bytes());
}
