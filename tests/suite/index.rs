//! The index follows the history, and a search works without it. That both give the same results is
//! checked by every other search in these tests.

use crate::home::{CLAUDE_SESSION, CODEX_SESSION, Home, lines, rollout, time, user};
use rusqlite::Connection;
use sonic_rs::json;
use std::fs;
use std::thread;

const CONFIG: &str = ".config/search-history/config.json";
const INDEX: &str = ".cache/search-history/index.db";

/// A home in which the index is turned on, with a session of these messages.
fn home(messages: &[&str]) -> Home {
    let home = Home::new();
    home.write(CONFIG, "{\"index\": true}");
    write(&home, messages);
    home
}

fn records(messages: &[&str]) -> String {
    lines(&messages.iter().map(|text| user(text, &time(2, 0))).collect::<Vec<_>>())
}

fn write(home: &Home, messages: &[&str]) {
    home.write(CLAUDE_SESSION, records(messages));
}

/// What a search finds, which gives no warning.
#[track_caller]
fn found(home: &Home, pattern: &str) -> Vec<String> {
    let found = home.sch(&[pattern, "--json"]);
    assert_eq!(found.err, "");
    found.texts()
}

fn open(home: &Home) -> Connection {
    Connection::open(home.path(INDEX)).unwrap()
}

fn indexed_sessions(home: &Home) -> i64 {
    open(home).query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0)).unwrap()
}

/// How often the index has a text, in both of its copies.
fn copies(home: &Home, text: &str) -> usize {
    let mut texts = Vec::new();
    for table in ["messages", "everything"] {
        let database = open(home);
        let mut query = database.prepare(&format!("SELECT entries FROM {table}")).unwrap();
        for chunk in query.query_map([], |row| row.get::<_, Vec<u8>>(0)).unwrap() {
            let chunk = chunk.unwrap();
            let chunk =
                if table == "messages" { chunk } else { zstd::decode_all(&*chunk).unwrap() };
            texts.push(String::from_utf8_lossy(&chunk).into_owned());
        }
    }
    texts.iter().map(|chunk| chunk.matches(text).count()).sum()
}

#[test]
fn it_is_made_shown_and_deleted() {
    let home = Home::new();
    write(&home, &["needle one"]);
    home.write(CONFIG, "{\"agents\": [\"claude\"]}");
    home.sch(&["--index"]).has(&["index: off\nindex folder: ", CONFIG]).lacks(&["sessions:"]);
    assert_eq!(found(&home, "needle"), ["needle one"]);
    assert!(!home.path(INDEX).exists());

    home.sch(&["--index", "on"]).has(&["index: on\nsessions: 1, in 0.3 MB, made in "]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let folder = home.path(INDEX).parent().unwrap().metadata().unwrap();
        assert_eq!(folder.permissions().mode() & 0o777, 0o700); // it has everything that was said
    }
    home.sch(&["--index", "status"]).has(&["index: on\nsessions: 1, in 0.3 MB\n"]);
    home.sch(&["--default-agents"]).has(&["default agents: claude (config file)"]);
    assert_eq!(found(&home, "needle"), ["needle one"]);

    home.sch(&["--index", "off"]).has(&["index: off\nindex folder: "]);
    assert!(!home.path(INDEX).parent().unwrap().exists());
    assert_eq!(found(&home, "needle"), ["needle one"]);
    assert!(!home.path(INDEX).exists());
}

#[test]
fn one_that_cannot_be_made_is_not_turned_on() {
    let home = Home::new();
    write(&home, &["needle"]);
    let file = home.write("file", "in the way");
    let variables = [("XDG_CACHE_HOME", file.to_str().unwrap())];
    let made = home.run(crate::home::SCH, &["--index", "on"], &variables);
    made.says(1, "error: cannot build the index in");
    assert!(!home.path(CONFIG).exists());
}

#[test]
fn every_change_to_the_history_is_found() {
    let home = home(&["needle one"]);
    assert_eq!(found(&home, "needle"), ["needle one"]);
    home.append(CLAUDE_SESSION, &records(&["needle two"]));
    let other = ".claude/projects/-code-demo/other.jsonl";
    home.write(other, records(&["needle in another"]));
    assert_eq!(found(&home, "needle").len(), 3);

    let record = records(&["needle three"]);
    let (start, end) = record.trim_end().split_at(60);
    home.append(CLAUDE_SESSION, start); // the agent is still writing it
    assert_eq!(found(&home, "needle").len(), 3);
    home.append(CLAUDE_SESSION, end); // complete, but for its line break
    assert_eq!(found(&home, "three"), ["needle three"]);
    home.append(CLAUDE_SESSION, &format!("\n{}", records(&["needle four"])));
    assert_eq!(found(&home, "needle").len(), 5);

    write(&home, &["rewritten needle"]);
    assert_eq!(found(&home, "needle").len(), 2);
    fs::remove_file(home.path(CLAUDE_SESSION)).unwrap();
    assert_eq!(found(&home, "needle"), ["needle in another"]);
    assert_eq!(indexed_sessions(&home), 1);
}

#[test]
fn only_what_was_added_to_a_session_is_read() {
    let home = home(&["first needle", &"x".repeat(2000)]);
    assert_eq!(found(&home, "needle"), ["first needle"]);
    // This edit is not noticed, as only the end of what was read before is compared.
    let session = fs::read_to_string(home.path(CLAUDE_SESSION)).unwrap();
    fs::write(home.path(CLAUDE_SESSION), session.replace("first needle", "other needle")).unwrap();
    home.append(CLAUDE_SESSION, &records(&["second needle"]));
    assert_eq!(found(&home, "needle"), ["first needle", "second needle"]);
}

#[test]
fn text_edited_out_of_a_session_leaves_the_index() {
    let home = home(&["the key is s3cret", &"x".repeat(2000)]);
    assert_eq!((found(&home, "s3cret").len(), copies(&home, "s3cret")), (1, 2));
    let path = home.path(CLAUDE_SESSION);
    let masked = fs::read_to_string(&path).unwrap().replace("s3cret", "******");
    fs::write(&path, &masked).unwrap(); // in place, with nothing added
    assert_eq!((found(&home, "s3cret").len(), copies(&home, "s3cret")), (0, 0));
    // Nor is the old text left in a free part of the file.
    let file = fs::read(home.path(INDEX)).unwrap();
    assert!(!file.windows(6).any(|bytes| bytes == b"s3cret"));

    write(&home, &["the key is s3cret", &"x".repeat(2000)]);
    assert_eq!(found(&home, "s3cret").len(), 1);
    home.write("copy", masked);
    fs::rename(home.path("copy"), &path).unwrap(); // as editors do
    home.append(CLAUDE_SESSION, &records(&["a later message"]));
    assert_eq!(found(&home, "s3cret|later"), ["a later message"]);
}

#[test]
fn a_rollout_stays_one_session_when_codex_compresses_it() {
    let home = home(&[]);
    let content = json!([{"type": "input_text", "text": "needle"}]);
    let message = json!({"type": "message", "role": "user", "content": content});
    let start = rollout(json!({"cwd": "/code/demo"}), &time(2, 0));
    let plain = lines(&[start, rollout(message, &time(2, 0))]);
    home.write(CODEX_SESSION, &plain);
    assert_eq!(found(&home, "needle"), ["needle"]);
    let packed = zstd::encode_all(plain.as_bytes(), 0).unwrap();
    home.write(&format!("{CODEX_SESSION}.zst"), packed);
    fs::remove_file(home.path(CODEX_SESSION)).unwrap();
    assert_eq!(found(&home, "needle"), ["needle"]);
    assert_eq!(copies(&home, "needle"), 2);
}

#[test]
fn an_edited_database_row_is_read_again() {
    let home = home(&[]);
    let database = home.database(
        ".hermes/state.db",
        "CREATE TABLE sessions(id TEXT PRIMARY KEY, source TEXT, cwd TEXT, transcript_revision INTEGER);
         CREATE TABLE messages(id INTEGER PRIMARY KEY, session_id TEXT, role TEXT, content TEXT,
             tool_calls TEXT, tool_name TEXT, timestamp REAL);
         INSERT INTO sessions VALUES ('s', 'cli', NULL, 0);
         INSERT INTO messages VALUES (1, 's', 'user', 'password needle', NULL, NULL, 1767312000);",
    );
    assert_eq!(found(&home, "password"), ["password needle"]);
    // Hermes counts such an edit. The number of rows and the highest id stay the same.
    database.execute_batch("UPDATE messages SET content = 'password masked'").unwrap();
    database.execute_batch("UPDATE sessions SET transcript_revision = 1").unwrap();
    assert_eq!(found(&home, "password"), ["password masked"]);
}

#[test]
fn histories_in_different_folders_are_kept_apart() {
    let home = home(&["needle at home"]);
    home.write("other/projects/-code-demo/session.jsonl", records(&["needle elsewhere"]));
    let other = home.path("other").to_string_lossy().into_owned();
    let elsewhere = || {
        home.run(crate::home::SCH, &["needle", "--json"], &[("CLAUDE_CONFIG_DIR", &other)]).texts()
    };
    assert_eq!(found(&home, "needle"), ["needle at home"]);
    assert_eq!(elsewhere(), ["needle elsewhere"]);
    assert_eq!(found(&home, "needle"), ["needle at home"]);
    assert_eq!(indexed_sessions(&home), 2);
    fs::remove_dir_all(&other).unwrap();
    assert_eq!(found(&home, "needle"), ["needle at home"]);
    assert_eq!(indexed_sessions(&home), 1);
}

#[test]
fn the_history_is_searched_when_the_index_cannot_be_used() {
    let home = home(&["needle"]);
    assert_eq!(found(&home, "needle"), ["needle"]);
    let good = fs::read(home.path(INDEX)).unwrap();
    let warning = "warning: the index cannot be updated";

    home.write(INDEX, "not a database".repeat(1000));
    home.sch(&["needle"]).says(0, warning).count(1);
    home.sch(&["--index", "on"]).has(&["index: on\nsessions: 1"]);
    assert_eq!(found(&home, "needle"), ["needle"]);

    open(&home).pragma_update(None, "user_version", 99).unwrap();
    home.sch(&["needle"]).says(0, "a newer version of this program made it").count(1);

    // One in an older format is made anew.
    home.write(INDEX, good);
    open(&home).execute_batch("DROP TABLE messages; PRAGMA user_version = 0").unwrap();
    assert_eq!(found(&home, "needle"), ["needle"]);
    assert_eq!(copies(&home, "needle"), 2);

    // Damage that only shows when a session is read is reported, and not taken for nothing found.
    open(&home).execute_batch("UPDATE messages SET entries = substr(entries, 1, 20)").unwrap();
    home.sch(&["needle"]).says(0, "--index on makes a new one").count(0);
}

/// Agents often search from a sandbox in which the index cannot be changed.
#[cfg(unix)]
#[test]
fn an_index_that_can_only_be_read_is_still_used() {
    use std::os::unix::fs::PermissionsExt;
    let home = home(&["needle"]);
    assert_eq!(found(&home, "needle"), ["needle"]);
    let folder = home.path(INDEX).parent().unwrap().to_owned();
    let allow = |folder_mode, file_mode| {
        for file in fs::read_dir(&folder).unwrap() {
            let mode = fs::Permissions::from_mode(file_mode);
            fs::set_permissions(file.unwrap().path(), mode).unwrap();
        }
        fs::set_permissions(&folder, fs::Permissions::from_mode(folder_mode)).unwrap();
    };
    allow(0o500, 0o400);
    if fs::write(folder.join("new"), "").is_err() {
        assert_eq!(found(&home, "needle"), ["needle"]); // there is nothing to write
        home.append(CLAUDE_SESSION, &records(&["needle two"]));
        home.sch(&["needle"]).says(0, "warning: the index cannot be updated").count(2);
    }
    allow(0o700, 0o600);
    assert_eq!(
        found(&home, "needle").last().unwrap(),
        home.sch(&["needle", "--json"]).texts().last().unwrap()
    );
}

#[test]
fn one_that_cannot_be_deleted_is_turned_off() {
    let home = home(&["needle"]);
    assert_eq!(found(&home, "needle"), ["needle"]);
    fs::remove_file(home.path(INDEX)).unwrap();
    fs::create_dir(home.path(INDEX)).unwrap();
    home.sch(&["--index", "off"]).says(1, "cannot delete the index in");
    home.sch(&["--index"]).has(&["index: off"]);
}

#[test]
fn an_agent_whose_history_cannot_be_read_is_left_out() {
    let home = home(&["needle"]);
    home.write(".local/share/opencode/opencode.db", "not a database".repeat(1000));
    home.sch(&["needle"]).says(0, "warning: cannot read opencode history at").count(1);
}

/// Several searches that start at once all make or update the index.
#[test]
fn searches_at_the_same_time_agree() {
    let home = home(&["needle"]);
    for round in 2..6 {
        thread::scope(|scope| {
            let searches: Vec<_> =
                (0..8).map(|_| scope.spawn(|| home.sch(&["needle", "--json"]))).collect();
            for search in searches {
                let search = search.join().unwrap();
                assert_eq!((search.err.as_str(), search.texts().len()), ("", round - 1));
            }
        });
        assert_eq!(copies(&home, "needle"), 2 * (round - 1));
        home.append(CLAUDE_SESSION, &records(&["needle"]));
        if round == 4 {
            open(&home).pragma_update(None, "user_version", 0).unwrap(); // in an older format
        }
    }
}
