//! What is found in the history of each agent, in the format the agent writes.

use crate::home::{CLAUDE_SESSION, CODEX_SESSION, Home, assistant, lines, rollout, user};
use rusqlite::params;
use sha2::{Digest, Sha256};
use sonic_rs::{Value, json};
use std::fs;

const OPENCODE: &str = "
    CREATE TABLE session(id TEXT PRIMARY KEY, directory TEXT);
    CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT, data TEXT);
    CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER,
        time_updated INTEGER, data TEXT);
    INSERT INTO session VALUES ('ses_abc12345', '/code/demo');
    INSERT INTO message VALUES ('m1', 'ses_abc12345', '{\"role\": \"user\"}');
    INSERT INTO message VALUES ('m2', 'ses_abc12345', '{\"role\": \"assistant\"}');";
const HERMES: &str = "
    CREATE TABLE sessions(id TEXT PRIMARY KEY, source TEXT, cwd TEXT,
        transcript_revision INTEGER DEFAULT 0);
    CREATE TABLE messages(id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT, role TEXT,
        content TEXT, tool_calls TEXT, tool_name TEXT, timestamp REAL);
    INSERT INTO sessions(id, source) VALUES ('20260102_abc', 'cli');";

fn add_part(home: &Home, name: &str, message: &str, data: Value) {
    let database = rusqlite::Connection::open(home.path(name)).unwrap();
    let insert = "INSERT INTO part SELECT COUNT(*), ?, 'ses_abc12345', 1767323045000 + COUNT(*),
        1767323045000 + COUNT(*), ? FROM part";
    database.execute(insert, params![message, data.to_string()]).unwrap();
}

/// Claude Code writes each block of an answer as a record of its own.
#[test]
fn claude_code() {
    let home = Home::new();
    let block = |block: Value| assistant(json!([block]), "2026-01-02T03:04:06Z");
    let call =
        |name: &str, input: Value| block(json!({"type": "tool_use", "name": name, "input": input}));
    home.records(
        CLAUDE_SESSION,
        &[
            user("where is the frobnicate helper", "2026-01-02T03:04:05Z"),
            block(json!({"type": "thinking", "thinking": "frobnicate may be in utils"})),
            block(json!({"type": "text", "text": "it lives in utils"})),
            call("Bash", json!({"command": "grep frobnicate", "description": "look for it"})),
            call("Task", json!({"prompt": "read about frobnicate"})),
        ],
    );
    let session = CLAUDE_SESSION.trim_end_matches(".jsonl");
    let subagent = format!("{session}/subagents/agent-1.jsonl");
    home.records(&subagent, &[user("frobnicate for a subagent", "2026-01-02T03:04:07Z")]);

    home.search(&["frobnicate"])
        .has(&[
            "── 2026-01-02 03:04 | claude | -code-demo | session:0123abcd ──\n",
            "  [user] where is the frobnicate helper\n",
        ])
        .count(1);
    home.search(&["frobnicate", "--thinking", "-t", "assistant"])
        .has(&["[thinking] frobnicate may be in utils"])
        .count(1);
    home.search(&["frobnicate", "--tools"]).has(&["[assistant] [Bash: grep frobnicate]"]).count(3);
    // A call is also found by what it was given and does not show.
    home.search(&["look for it", "--tools"]).has(&["[assistant] [Bash: grep"]).count(1);
    home.search(&["read about", "--tools"]).has(&["[assistant] [Task]"]).count(1);
}

/// Some of what Claude Code writes in the user's name starts no turn, and counts as tool output.
#[test]
fn claude_code_notices() {
    let notice = |text: &str| user(text, "2026-01-02T00:00:00Z");
    let blocks =
        |blocks: Value| json!({"type": "user", "message": {"role": "user", "content": blocks}});
    let queued = |text: &str, meta: bool| {
        json!({"type": "attachment", "timestamp": "2026-01-02T00:00:01Z", "attachment":
            {"type": "queued_command", "commandMode": "prompt", "prompt": text, "isMeta": meta}})
    };
    let home = Home::new();
    home.records(
        CLAUDE_SESSION,
        &[
            notice("turn one: run the probe"),
            json!({"type": "user", "isMeta": true, "message": {"role": "user", "content": "a probe skill"}}),
            notice("<command-name>/clear</command-name>\n<command-message>clear probe</command-message>"),
            notice("<local-command-stdout>probe cleared</local-command-stdout>"),
            blocks(json!([{"type": "text", "text": "[Request interrupted by user for tool use] probe"}])),
            blocks(json!([
                {"type": "tool_result", "tool_use_id": "t", "content": "probe output"},
                {"type": "text", "text": "<system-reminder>probe reminder</system-reminder>"},
            ])),
            notice("<task-notification>\nprobe job finished\n</task-notification>"),
            json!({"type": "api-request-blob", "message": {"role": "user", "content": [
                {"type": "text", "text": "<system-reminder>probe instructions</system-reminder>"},
                {"type": "text", "text": "turn one: run the probe"}]}}),
            queued("now a second probe", false),
            queued("a peer's probe", true),
        ],
    );
    let turns = home.search(&["probe", "-t", "user", "--json"]).texts();
    let notification = "<task-notification>\nprobe job finished\n</task-notification>";
    assert_eq!(turns, ["turn one: run the probe", notification, "now a second probe"]);
    home.search(&["probe", "-t", "user", "--tools"]).count(10);
}

#[test]
fn codex() {
    let home = Home::new();
    let text = |role: &str, text: &str| json!({"type": "message", "role": role, "content": [{"type": "input_text", "text": text}]});
    home.records(
        CODEX_SESSION,
        &[
            rollout(json!({"cwd": "/code/demo"}), "2026-01-02T03:04:04Z"),
            rollout(text("user", "find the quuxify helper"), "2026-01-02T03:04:05Z"),
            rollout(text("user", "# AGENTS.md instructions about quuxify"), "2026-01-02T03:04:05Z"),
            rollout(text("developer", "quuxify developer note"), "2026-01-02T03:04:06Z"),
            rollout(
                json!({"type": "reasoning", "encrypted_content": "quuxify", "summary":
                    [{"type": "summary_text", "text": "Looking for quuxify"}]}),
                "2026-01-02T03:04:06Z",
            ),
            rollout(
                json!({"type": "function_call", "name": "shell",
                    "arguments": json!({"cmd": format!("{} grep quuxify", "x".repeat(200))}).to_string()}),
                "2026-01-02T03:04:07Z",
            ),
            rollout(json!({"type": "function_call_output", "output": "quuxify.py"}), "2026-01-02T03:04:07Z"),
            rollout(text("assistant", "quuxify is in utils"), "2026-01-02T03:04:08Z"),
        ],
    );
    home.search(&["quuxify", "--agent", "codex", "-A", "1"])
        .has(&[
            "| codex | -code-demo | session:01a10334",
            "find the quuxify helper",
            "quuxify is in utils",
        ])
        .lacks(&["note", "AGENTS.md", "[shell:"])
        .count(2);
    // The call is shown shortened, but found by what was cut off.
    home.search(&["quuxify", "--tools", "--thinking"])
        .has(&[
            "[thinking] Looking for quuxify",
            "[shell: {\"cmd\":\"xxx",
            "xxx...]",
            "[tool] quuxify.py",
        ])
        .count(5);
    home.search(&["quuxify", "-p", "nothing"]).count(0);
}

/// Codex compresses old rollouts, and writes a plain one again when a session is resumed.
#[test]
fn codex_compressed_rollouts() {
    let home = Home::new();
    let records = |text: &str| {
        lines(&[
            rollout(json!({"cwd": "/code/demo"}), "2026-08-13T00:15:21Z"),
            rollout(
                json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]}),
                "2026-08-13T00:16:00Z",
            ),
        ])
    };
    let packed = |text: &str| zstd::encode_all(records(text).as_bytes(), 0).unwrap();
    let session = "019ff954-f14e-76f0-b720-b0c377548adb";
    let old = format!(".codex/sessions/2026/08/13/rollout-2026-08-13T00-15-21-{session}.jsonl.zst");
    home.write(&old, packed("does a benchmark of glorbish exist"));
    let resumed = ".codex/archived_sessions/rollout-2026-08-13T01-00-00-019ff954-0000-0000-0000-000000000000.jsonl";
    home.write(resumed, records("glorbish resumed"));
    home.write(&format!("{resumed}.zst"), packed("glorbish not removed yet"));
    home.write(&format!("{resumed}.zst.tmp"), "glorbish half written");

    home.search(&["glorbish", "-p", "demo"])
        .has(&[
            "── 2026-08-13 00:16 | codex | -code-demo | session:019ff954 ──",
            "[user] does a benchmark of glorbish exist",
            "[user] glorbish resumed",
        ])
        .count(2);
    home.search(&[".", "-s", "019ff954-f14e"]).count(1);
    home.search(&["glorbish", "-P", "demo"]).count(0);
    home.write(&old, "not compressed");
    let found = home.search(&["glorbish"]);
    found.says(0, "cannot read 1 session(s), such as").count(1);
}

#[test]
fn opencode_and_zcode() {
    let home = Home::new();
    let (opencode, zcode) = (".local/share/opencode/opencode.db", ".zcode/cli/db/db.sqlite");
    for name in [opencode, zcode] {
        home.database(name, OPENCODE);
        add_part(&home, name, "m1", json!({"type": "text", "text": "where is the zorbify helper"}));
        add_part(
            &home,
            name,
            "m2",
            json!({"type": "reasoning", "text": "zorbify may be in utils"}),
        );
        add_part(
            &home,
            name,
            "m2",
            json!({"type": "tool", "tool": "bash", "state":
                {"status": "completed", "input": {"command": "grep zorbify"}, "output": "utils.py"}}),
        );
        add_part(&home, name, "m2", json!({"type": "text", "text": "zorbify lives in utils"}));
    }
    home.search(&["zorbify", "-t", "assistant"])
        .has(&[
            "── 2026-01-02 03:04 | opencode | -code-demo | session:ses_abc1 ──",
            "── 2026-01-02 03:04 | zcode | -code-demo | session:ses_abc1 ──",
            "[assistant] zorbify lives in utils",
        ])
        .count(2);
    home.search(&["zorbify", "--agent", "zcode", "--tools", "--thinking"])
        .has(&[
            "[thinking] zorbify may be",
            "[assistant] [bash: {\"command\":\"grep zorbify\"}] utils.py",
        ])
        .count(4);
}

#[test]
fn hermes() {
    let home = Home::new();
    let database = home.database(".hermes/state.db", HERMES);
    let insert = "INSERT INTO messages(session_id, role, content, tool_calls, tool_name, timestamp)
        VALUES ('20260102_abc', ?, ?, ?, ?, ?)";
    let calls = json!([{"function": {"name": "terminal", "arguments": "{\"command\": \"grep blorpify\"}"}}]);
    let mut time = 1767323045.0;
    for (role, content, calls, tool) in [
        ("user", "locate the blorpify helper", None, None),
        ("assistant", "", Some(calls.to_string()), None),
        ("tool", "utils.py: blorpify", None, Some("terminal")),
        ("assistant", "blorpify is in utils", None, None),
    ] {
        database.execute(insert, params![role, content, calls, tool, time]).unwrap();
        time += 1.0;
    }
    home.search(&["locate the blorpify", "-A", "1"])
        .has(&["| hermes | cli | session:20260102 ──", "  [assistant] blorpify is in utils"])
        .count(1);
    home.search(&["blorpify", "--tools"])
        .has(&[
            "[terminal: {\"command\": \"grep blorpify\"}]",
            "[tool] [terminal] utils.py: blorpify",
        ])
        .count(4);
    home.search(&["how", "--thinking"]).count(0); // such a database has no reasoning
    database.execute_batch("ALTER TABLE messages ADD COLUMN reasoning TEXT").unwrap();
    database
        .execute_batch("UPDATE messages SET reasoning = 'how to blorpify' WHERE id = 4")
        .unwrap();
    database.execute_batch("UPDATE sessions SET transcript_revision = 1").unwrap();
    home.search(&["how", "--thinking"]).has(&["[thinking] how to blorpify"]).count(1);
    home.search(&["blorpify", "--agent", "codex"]).says(1, "no codex history found");
}

#[test]
fn antigravity() {
    let home = Home::new();
    let folder = ".gemini/antigravity-cli";
    let logs =
        format!("{folder}/brain/1946fe8f-0000-0000-0000-000000000000/.system_generated/logs");
    let step = |kind: &str, second: u8, content: &str, thinking: &str, calls: Value| {
        json!({"type": kind, "created_at": format!("2026-01-02T03:04:{second:02}Z"),
            "content": content, "thinking": thinking, "tool_calls": calls})
    };
    let request = "<USER_REQUEST>\nwhere is the glorpify helper\n</USER_REQUEST>";
    let call = json!([{"name": "run_command", "args": {"CommandLine": "grep glorpify"}}]);
    home.records(
        &format!("{logs}/transcript_full.jsonl"),
        &[
            step("USER_INPUT", 5, request, "", json!([])),
            step("PLANNER_RESPONSE", 6, "", "glorpify might be in utils, check first", call),
            step("GENERIC", 7, "utils.py: def glorpify", "", json!([])),
            step("PLANNER_RESPONSE", 8, "glorpify is in utils", "found it, so report", json!([])),
        ],
    );
    home.write(&format!("{logs}/transcript.jsonl"), "{\"content\": \"glorpify duplicate\"}\n");
    home.database(
        &format!("{folder}/conversation_summaries.db"),
        "CREATE TABLE conversation_summaries(conversation_id TEXT, workspace_uris TEXT NOT NULL);
         INSERT INTO conversation_summaries
         VALUES ('1946fe8f-0000-0000-0000-000000000000', '[\"file:///code/demo\"]');",
    );
    home.search(&["glorpify", "-B", "1", "-p", "demo"])
        .has(&[
            "── 2026-01-02 03:04 | antigravity | -code-demo | session:1946fe8f ──",
            "> [user] where is the glorpify helper",
            "  [user] where is the glorpify helper\n> [assistant] glorpify is in utils",
        ])
        .count(2);
    home.search(&["glorpify", "--tools", "--thinking"])
        .has(&[
            "[thinking] glorpify might be in utils, check first",
            "[run_command: {\"CommandLine\":\"grep glorpify\"}]",
            "[tool] utils.py: def glorpify",
        ])
        .count(5);
    home.search(&["so report", "--thinking", "-A", "1"])
        .has(&["> [thinking] found it, so report\n  [assistant] glorpify is in utils"]);
}

/// Older chats are one document, and newer ones have a message again whenever it changes.
#[test]
fn gemini() {
    let home = Home::new();
    let projects = json!({"projects": {"/code/demo": "demo", "/code/old": "old"}});
    home.write(".gemini/projects.json", projects.to_string());
    let old: String =
        Sha256::digest("/code/old").iter().map(|byte| format!("{byte:02x}")).collect();
    let document = json!({"sessionId": "aaaa1111-0000", "messages": [
        {"id": "1", "timestamp": "2026-01-01T00:00:00Z", "type": "user", "content": "where is the snorfle helper"},
        {"id": "2", "timestamp": "2026-01-01T00:00:01Z", "type": "gemini", "content": "snorfle is in utils",
            "thoughts": [{"subject": "Searching", "description": "snorfle may be in utils"}],
            "toolCalls": [{"name": "grep", "args": {"pattern": "snorfle"}, "resultDisplay": "utils.py"}]},
    ]});
    let name = format!(".gemini/tmp/{old}/chats/session-2026-01-01T00-00-aaaa1111.json");
    home.write(&name, document.to_string());
    let answer = |text: &str| json!({"id": "g", "timestamp": "2026-01-02T00:00:01Z", "type": "gemini", "content": text});
    home.records(
        ".gemini/tmp/demo/chats/session-2026-01-02T00-00-bbbb2222.jsonl",
        &[
            json!({"sessionId": "bbbb2222-0000", "projectHash": "x"}),
            json!({"id": "u", "timestamp": "2026-01-02T00:00:00Z", "type": "user", "content": [{"text": "snorfle again"}]}),
            answer("draft of snorfle"),
            json!({"$set": {"lastUpdated": "2026-01-02T00:00:02Z"}}),
            answer("snorfle final answer"),
        ],
    );
    home.search(&["snorfle"])
        .has(&[
            "── 2026-01-01 00:00 | gemini | -code-old | session:aaaa1111 ──",
            "── 2026-01-02 00:00 | gemini | -code-demo | session:bbbb2222 ──\n  [assistant] snorfle final answer",
        ])
        .lacks(&["draft"])
        .count(4);
    home.search(&["snorfle", "--thinking", "--tools", "-p", "old"])
        .has(&[
            "[thinking] Searching: snorfle may be in utils",
            "[grep: {\"pattern\":\"snorfle\"}] utils.py",
        ])
        .count(4);
    home.search(&["snorfle final", "-s", "bbbb", "-B", "1"])
        .has(&["  [user] snorfle again"])
        .count(1);
}

#[test]
fn grok() {
    let home = Home::new();
    let folder = ".grok/sessions/%2Fcode%2Fdemo/01a15448-0000";
    home.write(
        &format!("{folder}/summary.json"),
        r#"{"created_at": "2026-01-02T03:04:05.123456789Z"}"#,
    );
    home.records(
        &format!("{folder}/chat_history.jsonl"),
        &[
            json!({"type": "system", "content": "you are grok, blimpify everything"}),
            json!({"type": "user", "content": [{"type": "text", "text": "where is blimpify"}]}),
            json!({"type": "user", "content": [{"type": "text", "text": "blimpify reminder"}], "synthetic_reason": "system_reminder"}),
            json!({"type": "reasoning", "summary": [{"type": "summary_text", "text": "blimpify is probably in utils"}]}),
            json!({"type": "assistant", "content": "blimpify is in utils", "tool_calls":
                [{"id": "c", "name": "read_file", "arguments": "{\"target_file\": \"blimpify.py\"}"}]}),
            json!({"type": "tool_result", "tool_call_id": "c", "content": "def blimpify(): pass"}),
        ],
    );
    home.search(&["blimpify"])
        .has(&[
            "── 2026-01-02 03:04 | grok | -code-demo | session:01a15448 ──",
            "[user] where is blimpify",
            "[assistant] blimpify is in utils",
        ])
        .count(2);
    home.search(&["blimpify", "--thinking", "--tools"])
        .has(&[
            "[thinking] blimpify is probably",
            "[read_file: {\"target_file\"",
            "[tool] def blimpify",
        ])
        .count(5);
}

/// Every version of a conversation has its messages again.
#[test]
fn devin() {
    let home = Home::new();
    let name = ".local/share/devin/cli/sessions.db";
    let database = home.database(
        name,
        "CREATE TABLE sessions(id TEXT PRIMARY KEY, working_directory TEXT, last_activity_at INTEGER);
         CREATE TABLE message_nodes(row_id INTEGER PRIMARY KEY, session_id TEXT, node_id INTEGER,
             chat_message TEXT, created_at INTEGER);
         INSERT INTO sessions VALUES ('tested-plantain', '/code/demo', 1767312000);",
    );
    let messages = [
        json!({"message_id": "s", "role": "system", "content": "frobulate system prompt"}),
        json!({"message_id": "u", "role": "user", "content": "please frobulate", "metadata": {"is_user_input": true}}),
        json!({"message_id": "x", "role": "user", "content": "frobulate context", "metadata": {"is_user_input": false}}),
        json!({"message_id": "a", "role": "assistant", "content": "frobulated", "thinking": {"thinking": "how to frobulate"},
            "tool_calls": [{"id": "t", "name": "exec", "arguments": "{\"command\": \"frobulate\"}"}]}),
        json!({"message_id": "r", "role": "tool", "content": "frobulate ok", "tool_call_id": "t"}),
    ];
    let insert = "INSERT INTO message_nodes SELECT NULL, 'tested-plantain', COUNT(*), ?, 1767323045 + COUNT(*)
        FROM message_nodes";
    for message in messages.iter().chain(&messages) {
        database.execute(insert, [message.to_string()]).unwrap();
    }
    drop(database);
    home.search(&["frobulat"])
        .has(&[
            "| devin | -code-demo | session:tested-p ──",
            "[user] please frobulate",
            "[assistant] frobulated",
        ])
        .count(2);
    home.search(&["frobulat", "--thinking", "--tools"])
        .has(&["[thinking] how to frobulate", "[exec: {\"command\"", "[tool] frobulate ok"])
        .count(5);

    fs::rename(home.path(".local/share"), home.path("moved")).unwrap();
    let (data, sessions) = (home.path("moved"), home.path("moved/devin"));
    for variable in [("XDG_DATA_HOME", data), ("DEVIN_SESSIONS_DIR", sessions)] {
        home.search_with(&["frobulat"], &[(variable.0, variable.1.to_str().unwrap())]).count(2);
    }
}

#[test]
fn deepseek_harness() {
    let home = Home::new();
    let event =
        |kind: &str, data: Value| json!({"type": kind, "time": 1767323045000_u64, "data": data});
    let user = |text: &str, source: &str| {
        event(
            "user/message",
            json!({"content": [{"type": "text", "text": text}], "source": {"kind": source}}),
        )
    };
    let events = lines(&[
        json!({"type": "session", "id": "session-89a80a14-0000", "cwd": "/code/demo"}),
        user("find the zibble", "user"),
        user("zibble notice", "plugin"),
        event(
            "assistant/chunk",
            json!({"chunk": {"type": "text-delta", "text": "zibble partial"}}),
        ),
        event(
            "assistant/message",
            json!({"message": {"content": [
                {"type": "reasoning", "text": "the zibble may be in utils"},
                {"type": "text", "text": "the zibble is in utils"},
                {"type": "tool-call", "id": "c", "name": "grep", "arguments": "{\"pattern\": \"zibble\"}"},
            ]}}),
        ),
        event(
            "tool/result",
            json!({"message": {"content": [
            {"type": "tool-result", "content": [{"type": "text", "text": "utils.py: zibble"}]}]}}),
        ),
    ]);
    let name = ".dsh/sessions/--code-demo--/session-89a80a14-0000/session.v4.jsonl.zstd";
    home.write(name, zstd::encode_all(events.as_bytes(), 0).unwrap());
    home.search(&["zibble"])
        .has(&[
            "── 2026-01-02 03:04 | dsh | -code-demo | session:89a80a14 ──",
            "[user] find the zibble",
            "[assistant] the zibble is in utils",
        ])
        .count(2);
    home.search(&["zibble", "--thinking", "--tools"])
        .has(&["[thinking] the zibble may be", "[grep: {\"pattern\"", "[tool] utils.py: zibble"])
        .count(5);
}

#[test]
fn cursor() {
    let home = Home::new();
    let database = home.database(
        ".cursor/chats/0123456789abcdef/78e751b3-0000/store.db",
        "CREATE TABLE blobs(id INTEGER PRIMARY KEY, data BLOB);
         CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT);
         INSERT INTO meta VALUES ('0', hex('{\"createdAt\": 1767323045000}'));
         INSERT INTO blobs(data) VALUES (CAST('binary quaxle record' AS BLOB));",
    );
    for message in [
        json!({"role": "system", "content": "cursor system prompt about quaxle"}),
        json!({"role": "user", "content": "<user_info>\nOS Version: linux\nWorkspace Path: /code/demo\n</user_info> quaxle"}),
        json!({"role": "user", "content": [{"type": "text", "text": "where is the quaxle"}]}),
        json!({"role": "assistant", "content": [
            {"type": "redacted-reasoning", "data": "quaxle"},
            {"type": "text", "text": "the quaxle is in utils"},
            {"type": "tool-call", "toolCallId": "c", "toolName": "Grep", "args": {"pattern": "quaxle"}},
        ]}),
        json!({"role": "tool", "content": [{"type": "tool-result", "toolName": "Grep", "result": "utils.py: quaxle"}]}),
    ] {
        let insert = "INSERT INTO blobs(data) VALUES (CAST(? AS BLOB))";
        database.execute(insert, [message.to_string()]).unwrap();
    }
    home.search(&["quaxle", "-p", "demo"])
        .has(&[
            "── 2026-01-02 03:04 | cursor | -code-demo | session:78e751b3 ──",
            "[user] where is the quaxle",
            "[assistant] the quaxle is in utils",
        ])
        .count(2);
    home.search(&["quaxle", "--tools", "--thinking"])
        .has(&["[Grep: {\"pattern\":\"quaxle\"}]", "[tool] utils.py: quaxle"])
        .count(4);
}

#[test]
fn muse() {
    let home = Home::new();
    let record = |kind: &str, payload: Value| json!({"payload_type": kind, "recorded_at": 1767323045000000_u64, "payload": payload});
    let intent = |kind: &str, text: &str| {
        let messages = json!([{"content": [{"kind": "text", "text": text}]}]);
        let payload = json!({"semantic_kind": {"kind": kind}, "model_messages": messages});
        record("runtime.user_intent.accepted", payload)
    };
    let run = |event: Value| record("runtime.session", json!({"kind": "run", "event": event}));
    let folder = ".local/share/muse/sessions/2026/01/02/01a1739f-0000";
    let said = json!({"kind": "assistant_message_committed", "text": "the plonk is in utils"});
    home.records(
        &format!("{folder}/session.jsonl"),
        &[
            record("runtime.session.metadata", json!({"record": {"workspace_root": "/code/demo"}})),
            intent("chat", "where is the plonk"),
            intent("reminder", "plonk reminder"),
            run(json!({"kind": "reasoning_committed", "text": "", "encrypted_content": "plonk"})),
            run(json!({"kind": "reasoning_summary_committed", "text": "the plonk may be in utils"})),
            run(json!({"kind": "assistant_tool_calls_committed", "tool_calls":
                [{"name": "bash", "args": "{\"command\": \"grep plonk\"}"}]})),
            run(json!({"kind": "tool_result_batch_committed", "results": [{"text": "utils.py: plonk"}]})),
            run(said.clone()),
            run(json!({"kind": "model_completed", "model": "plonk-model"})),
        ],
    );
    home.records(&format!("{folder}/subagent/x/session.jsonl"), &[run(said)]);
    home.search(&["plonk", "-p", "demo"])
        .has(&[
            "── 2026-01-02 03:04 | muse | -code-demo | session:01a1739f ──",
            "[user] where is the plonk",
            "[assistant] the plonk is in utils",
        ])
        .count(2);
    home.search(&["plonk", "--thinking", "--tools"])
        .has(&["[thinking] the plonk may be", "[bash: {\"command\"", "[tool] utils.py: plonk"])
        .count(5);
}

/// Images in tool output are left out, as no search looks for their data.
#[test]
fn image_data_is_left_out() {
    let home = Home::new();
    let image = json!([{"type": "input_image", "image_url": "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAA"}]);
    home.records(
        CODEX_SESSION,
        &[rollout(
            json!({"type": "function_call_output", "output": image}),
            "2026-01-02T03:04:07Z",
        )],
    );
    home.search(&["input_image", "--tools"]).has(&["\"data:image/png;base64,...\""]).count(1);
}
