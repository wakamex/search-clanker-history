//! A temporary home folder, and the commands run in it.

use rusqlite::Connection;
use sonic_rs::{JsonValueTrait, Value, json};
use std::fs::{self, FileTimes, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, UNIX_EPOCH};
use tempfile::TempDir;

pub const SCH: &str = env!("CARGO_BIN_EXE_search-clanker-history");
pub const CLAUDE_SESSION: &str =
    ".claude/projects/-code-demo/0123abcd-0000-0000-0000-000000000000.jsonl";
pub const CODEX_SESSION: &str = ".codex/sessions/2026/01/02/rollout-2026-01-02T03-04-04-01a10334-5465-7210-a943-b674c6eea5b6.jsonl";

pub struct Home(TempDir);

/// What a command printed, and how it ended.
#[derive(Debug, PartialEq)]
pub struct Found {
    pub code: i32,
    pub out: String,
    pub err: String,
}

impl Home {
    pub fn new() -> Home {
        Home(TempDir::new().unwrap())
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    pub fn write(&self, name: &str, contents: impl AsRef<[u8]>) -> PathBuf {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        path
    }

    pub fn records(&self, name: &str, records: &[Value]) -> PathBuf {
        self.write(name, lines(records))
    }

    pub fn append(&self, name: &str, contents: &str) {
        let mut file = OpenOptions::new().append(true).open(self.path(name)).unwrap();
        file.write_all(contents.as_bytes()).unwrap();
    }

    pub fn database(&self, name: &str, statements: &str) -> Connection {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let database = Connection::open(path).unwrap();
        database.execute_batch(statements).unwrap();
        database
    }

    /// Runs a command with only these environment variables besides HOME.
    pub fn run(&self, command: &str, arguments: &[&str], variables: &[(&str, &str)]) -> Found {
        let output = Command::new(command)
            .args(arguments)
            .env_clear()
            .env("HOME", self.0.path())
            .env("TZ", "UTC")
            .envs(variables.iter().copied())
            .output()
            .unwrap();
        Found {
            code: output.status.code().unwrap(),
            out: String::from_utf8(output.stdout).unwrap(),
            err: String::from_utf8(output.stderr).unwrap(),
        }
    }

    /// Runs `search-clanker-history`.
    pub fn sch(&self, arguments: &[&str]) -> Found {
        self.run(SCH, arguments, &[])
    }

    /// Searches the history itself and with an index, which has to find the same.
    #[track_caller]
    pub fn search(&self, arguments: &[&str]) -> Found {
        self.search_with(arguments, &[])
    }

    #[track_caller]
    pub fn search_with(&self, arguments: &[&str], variables: &[(&str, &str)]) -> Found {
        let found = self.run(SCH, arguments, variables);
        self.write("indexed/search-history/config.json", r#"{"index": true}"#);
        let folder = self.path("indexed").to_string_lossy().into_owned();
        let index = [("XDG_CONFIG_HOME", &*folder), ("XDG_CACHE_HOME", &*folder)];
        assert_eq!(self.run(SCH, arguments, &[variables, &index].concat()), found, "{arguments:?}");
        found
    }

    /// Writes `count` sessions, a day apart, each with a long message, a needle and a reply.
    pub fn sessions(&self, count: u64) {
        for n in 0..count {
            let name = format!(".claude/projects/-code-demo/0123abcd-0000-0000-0000-{n:012}.jsonl");
            let day = n + 1;
            let path = self.records(
                &name,
                &[
                    user(&format!("filler {n} {}", "x".repeat(200_000)), &time(day, 0)),
                    user(&format!("needle in session {n}"), &time(day, 1)),
                    assistant(
                        json!([{"type": "text", "text": format!("reply {n}")}]),
                        &time(day, 2),
                    ),
                ],
            );
            set_modified(&path, 1_767_225_600 + n * 86_400 + 3); // as if written with the last one
        }
    }
}

impl Found {
    #[track_caller]
    pub fn has(&self, texts: &[&str]) -> &Found {
        for text in texts {
            assert!(self.out.contains(text), "{text:?} is missing in:\n{}\n{}", self.out, self.err);
        }
        self
    }

    #[track_caller]
    pub fn lacks(&self, texts: &[&str]) -> &Found {
        for text in texts {
            assert!(!self.out.contains(text), "{text:?} is in:\n{}", self.out);
        }
        self
    }

    #[track_caller]
    pub fn count(&self, matches: usize) -> &Found {
        let last =
            if matches == 0 { "No matches found.".into() } else { format!("{matches} match(es)") };
        assert_eq!(self.out.lines().last(), Some(&*last), "{}\n{}", self.out, self.err);
        self
    }

    /// Ended with this exit code and an error or warning.
    #[track_caller]
    pub fn says(&self, code: i32, message: &str) -> &Found {
        assert_eq!(self.code, code, "{}", self.err);
        assert!(self.err.contains(message), "{message:?} is missing in:\n{}", self.err);
        self
    }

    /// The texts that a search with --json printed.
    #[track_caller]
    pub fn texts(&self) -> Vec<String> {
        assert_eq!(self.code, 0, "{}", self.err);
        self.json().iter().map(|hit| hit["text"].as_str().unwrap().to_owned()).collect()
    }

    pub fn json(&self) -> Vec<Value> {
        self.out.lines().map(|line| sonic_rs::from_str(line).unwrap()).collect()
    }
}

pub fn lines(records: &[Value]) -> String {
    records.iter().map(|record| record.to_string() + "\n").collect()
}

/// A time in January 2026.
pub fn time(day: u64, second: u64) -> String {
    format!("2026-01-{day:02}T00:00:{second:02}Z")
}

/// A record of Claude Code with a user's message.
pub fn user(content: &str, time: &str) -> Value {
    json!({"type": "user", "timestamp": time, "message": {"role": "user", "content": content}})
}

/// A record of Claude Code with blocks from the model.
pub fn assistant(blocks: Value, time: &str) -> Value {
    json!({"type": "assistant", "timestamp": time, "message": {"role": "assistant", "content": blocks}})
}

/// A record of Codex, whose first one names the working directory.
pub fn rollout(payload: Value, time: &str) -> Value {
    let kind = if payload["cwd"].is_str() { "session_meta" } else { "response_item" };
    json!({"type": kind, "timestamp": time, "payload": payload})
}

pub fn set_modified(path: &Path, seconds: u64) {
    let time = UNIX_EPOCH + Duration::from_secs(seconds);
    let file = OpenOptions::new().append(true).open(path).unwrap();
    file.set_times(FileTimes::new().set_modified(time)).unwrap();
}
