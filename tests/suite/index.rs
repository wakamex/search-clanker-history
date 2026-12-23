//! The index follows the history and keeps what is deleted from it, and a search works without it.
//! That both find the same as long as nothing is deleted is checked by every other search in these
//! tests.

use crate::home::{CLAUDE_SESSION, CODEX_SESSION, Found, Home, SCH, lines, rollout, time, user};
use rusqlite::Connection;
use sonic_rs::{JsonValueTrait, json};
use std::fs;
use std::thread;

const CONFIG: &str = ".config/search-history/config.json";
const INDEX: &str = ".local/share/search-history/sessions.db";
const OTHER_SESSION: &str = ".claude/projects/-code-demo/other.jsonl";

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

/// The texts that a search gives, which has no warning. Those that only the index still has start
/// with a minus.
#[track_caller]
fn texts(found: &Found) -> Vec<String> {
    assert_eq!((found.code, found.err.as_str()), (0, ""));
    let mark = |only_in_index| if only_in_index { "-" } else { "" };
    let text = |hit: &sonic_rs::Value| {
        mark(hit["only_in_index"].is_true()).to_owned() + hit["text"].as_str().unwrap()
    };
    found.json().iter().map(text).collect()
}

#[track_caller]
fn found(home: &Home, pattern: &str) -> Vec<String> {
    texts(&home.sch(&[pattern, "--json"]))
}

fn open(home: &Home) -> Connection {
    Connection::open(home.path(INDEX)).unwrap()
}

fn count(home: &Home, table: &str) -> i64 {
    let query = format!("SELECT COUNT(*) FROM {table}");
    open(home).query_row(&query, [], |row| row.get(0)).unwrap()
}

/// How often the index has a text.
fn copies(home: &Home, text: &str) -> usize {
    let database = open(home);
    let mut query =
        database.prepare("SELECT messages FROM packs UNION ALL SELECT tools FROM packs").unwrap();
    let packs = query.query_map([], |row| row.get::<_, Vec<u8>>(0)).unwrap();
    let unpack = |pack: Vec<u8>| zstd::decode_all(&*pack).unwrap();
    packs.map(|pack| String::from_utf8_lossy(&unpack(pack.unwrap())).matches(text).count()).sum()
}

#[test]
fn it_is_made_shown_and_turned_off() {
    let home = Home::new();
    write(&home, &["needle one"]);
    home.write(CONFIG, "{\"agents\": [\"claude\"]}");
    home.sch(&["--index"]).has(&["index: off\nindex folder: ", CONFIG]).lacks(&["sessions:"]);
    assert_eq!(found(&home, "needle"), ["needle one"]);
    assert!(!home.path(INDEX).exists());

    home.sch(&["--index", "on"]).has(&["index: on\nsessions: 1, in 0.2 MB, after "]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let folder = home.path(INDEX).parent().unwrap().metadata().unwrap();
        assert_eq!(folder.permissions().mode() & 0o777, 0o700); // it has everything that was said
    }
    home.sch(&["--index", "status"]).has(&["index: on\nsessions: 1, in 0.2 MB\n"]);
    home.sch(&["--default-agents"]).has(&["default agents: claude (config file)"]);
    assert_eq!(found(&home, "needle"), ["needle one"]);

    // Turned off, it stays as it is, and it goes on from there when it is turned on again.
    fs::remove_file(home.path(CLAUDE_SESSION)).unwrap();
    home.sch(&["--index", "off"]).has(&["index: off\nsessions: 1, in 0.2 MB, which stay in"]);
    home.write(OTHER_SESSION, records(&["needle two"]));
    assert_eq!(found(&home, "needle"), ["needle two"]);
    assert_eq!(count(&home, "sessions"), 1);
    home.sch(&["--index", "on"]).has(&["index: on\nsessions: 2"]);
    assert_eq!(found(&home, "needle"), ["-needle one", "needle two"]);
}

#[test]
fn one_that_cannot_be_made_is_not_turned_on() {
    let home = Home::new();
    write(&home, &["needle"]);
    let file = home.write("file", "in the way");
    let variables = [("XDG_DATA_HOME", file.to_str().unwrap())];
    let made = home.run(SCH, &["--index", "on"], &variables);
    made.says(1, "error: cannot build the index in");
    assert!(!home.path(CONFIG).exists());
}

/// Version 0.4 had one that only repeated the history, in a folder for caches.
#[test]
fn it_replaces_the_old_one() {
    let home = home(&["needle"]);
    for name in ["index.db", "index.db-wal"] {
        home.write(&format!(".cache/search-history/{name}"), "old");
    }
    assert_eq!(found(&home, "needle"), ["needle"]);
    assert!(home.path(INDEX).exists() && !home.path(".cache/search-history").exists());
}

#[test]
fn every_change_to_the_history_is_found() {
    let home = home(&["needle one"]);
    assert_eq!(found(&home, "needle"), ["needle one"]);
    home.append(CLAUDE_SESSION, &records(&["needle two"]));
    home.write(OTHER_SESSION, records(&["needle in another"]));
    assert_eq!(found(&home, "needle").len(), 3);

    let record = records(&["needle three"]);
    let (start, end) = record.trim_end().split_at(60);
    home.append(CLAUDE_SESSION, start); // the agent is still writing it
    assert_eq!(found(&home, "needle").len(), 3);
    home.append(CLAUDE_SESSION, end); // complete, but for its line break
    assert_eq!(found(&home, "three"), ["needle three"]);
    home.append(CLAUDE_SESSION, &format!("\n{}", records(&["needle four"])));
    assert_eq!(found(&home, "needle").len(), 5);
    assert_eq!(count(&home, "sessions"), 2);
    assert_eq!(copies(&home, "needle"), 5);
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
fn a_deleted_session_is_still_found() {
    let home = home(&["needle one", "an answer"]);
    let other = ".claude/projects/-code-other/fedcba98-0000-0000-0000-000000000000.jsonl";
    home.write(other, lines(&[user("needle two", &time(3, 0))]));
    let all = ["needle one", "needle two"];
    assert_eq!(found(&home, "needle"), all);

    fs::remove_dir_all(home.path(".claude/projects/-code-other")).unwrap();
    assert_eq!(found(&home, "needle"), ["needle one", "-needle two"]);
    let header =
        "── 2026-01-03 00:00 | claude | -code-other | session:fedcba98 | only in the index ──";
    let options = ["-p", "other", "-s", "fedcba98", "--since", "2026-01-03", "-n", "5", "-A", "1"];
    home.sch(&[&["needle"], &options[..]].concat()).has(&[header]).count(1);
    home.sch(&["needle", "-P", "other"]).lacks(&["only in the index"]).count(1);

    // The whole history of an agent may be gone.
    home.write(".codex/sessions/rollout.jsonl", "");
    fs::remove_dir_all(home.path(".claude")).unwrap();
    let mut found = found(&home, "needle");
    found.sort();
    assert_eq!(found, ["-needle one", "-needle two"]);
    home.sch(&["needle", "--agent", "claude"]).count(2);
    home.sch(&["needle", "--agent", "gemini"]).says(1, "no gemini history found");

    // It may also come back.
    write(&home, &["needle one", "an answer"]);
    let found = home.sch(&["needle", "--agent", "claude", "--json"]);
    assert_eq!(texts(&found), ["-needle two", "needle one"]);
    assert_eq!(copies(&home, "needle"), 2);
}

#[test]
fn text_edited_out_of_a_session_is_kept() {
    let home = home(&["a start", "the key is s3cret", &"x".repeat(2000), "an end"]);
    assert_eq!(found(&home, "key"), ["the key is s3cret"]);
    let path = home.path(CLAUDE_SESSION);
    let session = fs::read_to_string(&path).unwrap();
    fs::write(&path, session.replace("s3cret", "******")).unwrap(); // in place, with nothing added
    let both = ["-the key is s3cret", "the key is ******"];
    for _ in 0..2 {
        assert_eq!(found(&home, "key"), both);
        // What was already lost stays, and is not taken for lost once more.
        home.append(CLAUDE_SESSION, &records(&["more"]));
    }
    home.sch(&["s3cret", "-B", "1", "-A", "1"])
        .has(&["| only in the index ──\n  [user] a start\n> [user] the key is s3cret\n"])
        .has(&["  [user] the key is ******\n"]);

    // Editors write a new file. Here the session is also shorter than before.
    home.write("copy", session.replace("s3cret", "hidden").replace("an end", ""));
    fs::rename(home.path("copy"), &path).unwrap();
    let all = ["-the key is s3cret", "-the key is ******", "the key is hidden"];
    assert_eq!(found(&home, "key"), all);
    assert_eq!(found(&home, "an end|more"), ["-an end", "-more", "-more"]);
    let first = session.lines().next().unwrap().replace("a start", "a");
    fs::write(&path, format!("{first}\n{session}")).unwrap();
    assert_eq!(found(&home, "^a( |$)"), ["a", "a start"]);
    fs::write(&path, &session).unwrap(); // it can also be undone
    assert_eq!(found(&home, "^a( |$)"), ["-a", "a start"]);
    let all = ["the key is s3cret", "-the key is ******", "-the key is hidden"];
    assert_eq!(found(&home, "key"), all);
    assert_eq!((copies(&home, "s3cret"), count(&home, "sessions")), (1, 1));
}

#[test]
fn a_moved_session_is_found_once() {
    let home = home(&["needle in claude"]);
    let content = json!([{"type": "input_text", "text": "needle in codex"}]);
    let message = json!({"type": "message", "role": "user", "content": content});
    let start = rollout(json!({"cwd": "/code/demo"}), &time(2, 0));
    let plain = lines(&[start, rollout(message, &time(2, 0))]);
    home.write(CODEX_SESSION, &plain);
    let both = ["needle in claude", "needle in codex"];
    assert_eq!(found(&home, "needle"), both);

    // Codex compresses a rollout, and archives one.
    home.write(&format!("{CODEX_SESSION}.zst"), zstd::encode_all(plain.as_bytes(), 0).unwrap());
    fs::remove_file(home.path(CODEX_SESSION)).unwrap();
    assert_eq!(found(&home, "needle"), both);
    fs::create_dir(home.path(".codex/archived_sessions")).unwrap();
    let archived =
        home.path(".codex/archived_sessions").join(home.path(CODEX_SESSION).file_name().unwrap());
    fs::write(archived, &plain).unwrap();
    fs::remove_file(home.path(&format!("{CODEX_SESSION}.zst"))).unwrap();
    assert_eq!(found(&home, "needle"), both);

    // Someone renames a project, or moves the whole history.
    let projects = home.path(".claude/projects");
    fs::rename(projects.join("-code-demo"), projects.join("-code-renamed")).unwrap();
    assert_eq!(found(&home, "needle"), both);
    home.sch(&["needle", "-p", "renamed"]).count(1);
    fs::rename(home.path(".claude"), home.path("moved")).unwrap();
    let moved = home.path("moved").to_string_lossy().into_owned();
    let search = home.run(SCH, &["needle", "--json"], &[("CLAUDE_CONFIG_DIR", &moved)]);
    assert_eq!(texts(&search), both);
    assert_eq!((copies(&home, "needle"), count(&home, "sessions")), (2, 2));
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
    assert_eq!(found(&home, "password"), ["-password needle", "password masked"]);
}

#[test]
fn what_is_still_being_written_is_not_kept_twice() {
    let home = home(&[]);
    let database = home.database(
        ".local/share/opencode/opencode.db",
        r#"CREATE TABLE session(id TEXT, directory TEXT);
           CREATE TABLE message(id TEXT, data TEXT);
           CREATE TABLE part(id TEXT, message_id TEXT, session_id TEXT, time_created INTEGER,
               time_updated INTEGER, data TEXT);
           INSERT INTO session VALUES ('s', '/code/demo');
           INSERT INTO message VALUES ('m', '{"role": "assistant"}');
           INSERT INTO part VALUES ('a', 'm', 's', 1, 1, '{"type": "text", "text": "a needle"}');"#,
    );
    let update = |id: &str, updated: i64, data: sonic_rs::Value| {
        let query = "REPLACE INTO part SELECT ?1, 'm', 's', 5, ?2, ?3";
        database.execute("DELETE FROM part WHERE id = ?", [id]).unwrap();
        database.execute(query, (id, updated, data.to_string())).unwrap();
    };
    let found = || texts(&home.sch(&["needle", "--tools", "--json"]));
    assert_eq!(found(), ["a needle"]);
    let tool = |output: Option<&str>| json!({"type": "tool", "tool": "bash", "state": {"input": {"command": "needle"}, "output": output}});
    update("b", 5, tool(None));
    update("c", 6, json!({"type": "text", "text": "needle"}));
    let call = r#"[bash: {"command":"needle"}]"#;
    assert_eq!(found(), ["a needle", call, "needle"]);
    update("b", 7, tool(Some("done")));
    update("c", 8, json!({"type": "text", "text": "needle, and more"}));
    let all = ["a needle".to_owned(), format!("{call}\ndone"), "needle, and more".to_owned()];
    assert_eq!(found(), all);
    assert_eq!(copies(&home, "needle, "), 1);
}

#[test]
fn histories_in_different_folders_are_kept_apart() {
    let home = home(&["needle at home"]);
    home.write("other/projects/-code-demo/session.jsonl", records(&["needle elsewhere"]));
    let other = home.path("other").to_string_lossy().into_owned();
    let elsewhere =
        || texts(&home.run(SCH, &["needle", "--json"], &[("CLAUDE_CONFIG_DIR", &other)]));
    assert_eq!(found(&home, "needle"), ["needle at home"]);
    assert_eq!(elsewhere(), ["needle elsewhere"]);
    assert_eq!(found(&home, "needle"), ["needle at home"]);
    assert_eq!(count(&home, "sessions"), 2);
    // Once such a folder is deleted, its sessions are part of what the agent's history once had.
    fs::remove_dir_all(&other).unwrap();
    let mut found = found(&home, "needle");
    found.sort();
    assert_eq!(found, ["-needle elsewhere", "needle at home"]);
}

#[test]
fn the_history_is_searched_when_the_index_cannot_be_used() {
    let home = home(&["needle"]);
    assert_eq!(found(&home, "needle"), ["needle"]);
    let good = fs::read(home.path(INDEX)).unwrap();
    let warning = "warning: the index cannot be updated";

    // It may have sessions that are nowhere else, so it is never made anew.
    let bad = "not a database".repeat(1000);
    home.write(INDEX, &bad);
    home.sch(&["needle"]).says(0, warning).count(1);
    home.sch(&["--index", "on"]).says(1, "error: cannot build the index in");
    assert_eq!(fs::read(home.path(INDEX)).unwrap(), bad.as_bytes());

    home.write(INDEX, good);
    open(&home).pragma_update(None, "user_version", 99).unwrap();
    home.sch(&["needle"]).says(0, "a newer version of this program made it").count(1);
    open(&home).pragma_update(None, "user_version", 1).unwrap();
    assert_eq!(found(&home, "needle"), ["needle"]);

    // Damage that only shows when a session is read is reported, and not taken for nothing found.
    open(&home).execute_batch("UPDATE packs SET messages = substr(messages, 1, 20)").unwrap();
    home.sch(&["needle"]).says(0, "the index is damaged").count(0);
}

/// Agents often search from a sandbox in which the index cannot be changed.
#[cfg(unix)]
#[test]
fn an_index_that_can_only_be_read_is_still_used() {
    use std::os::unix::fs::PermissionsExt;
    let home = home(&["needle"]);
    home.write(OTHER_SESSION, records(&["needle in another"]));
    assert_eq!(found(&home, "needle").len(), 2);
    fs::remove_file(home.path(OTHER_SESSION)).unwrap();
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
        assert_eq!(found(&home, "needle").len(), 2); // there is nothing to write
        home.append(CLAUDE_SESSION, &records(&["needle two"]));
        home.sch(&["needle"]).says(0, "warning: the index cannot be updated").count(3);
    }
    allow(0o700, 0o600);
    home.append(CLAUDE_SESSION, &records(&["needle three"]));
    assert_eq!(found(&home, "needle three"), ["needle three"]);
}

#[test]
fn what_can_no_longer_be_read_is_searched_in_the_index() {
    let home = home(&["needle"]);
    let history = ".hermes/state.db";
    home.database(
        history,
        "CREATE TABLE sessions(id TEXT, source TEXT, cwd TEXT, transcript_revision INTEGER);
         CREATE TABLE messages(id INTEGER PRIMARY KEY, session_id TEXT, role TEXT, content TEXT,
             tool_calls TEXT, tool_name TEXT, timestamp REAL);
         INSERT INTO sessions VALUES ('s', 'cli', NULL, 0);
         INSERT INTO messages VALUES (1, 's', 'user', 'needle two', NULL, NULL, 1767312000);",
    );
    assert_eq!(found(&home, "needle"), ["needle", "needle two"]);
    home.write(history, "not a database".repeat(1000));
    home.sch(&["needle"]).says(0, "warning: cannot read hermes history at").count(2);
    fs::remove_file(home.path(history)).unwrap();
    assert_eq!(found(&home, "needle"), ["needle", "-needle two"]);

    let packed = format!("{CODEX_SESSION}.zst");
    let content = json!([{"type": "input_text", "text": "needle three"}]);
    let message = json!({"type": "message", "role": "user", "content": content});
    let rollout = lines(&[rollout(message, &time(2, 0))]);
    home.write(&packed, zstd::encode_all(rollout.as_bytes(), 0).unwrap());
    assert_eq!(found(&home, "needle"), ["needle", "needle three", "-needle two"]);
    home.write(&packed, "damaged");
    for _ in 0..2 {
        home.sch(&["needle"]).says(0, "warning: cannot read 1 session(s), such as").count(3);
    }
}

/// Several searches that start at once all make or update the index.
#[test]
fn searches_at_the_same_time_agree() {
    let home = home(&["needle"]);
    for round in 1..5 {
        thread::scope(|scope| {
            let searches: Vec<_> =
                (0..8).map(|_| scope.spawn(|| home.sch(&["needle", "--json"]))).collect();
            for search in searches {
                let search = search.join().unwrap();
                assert_eq!((search.err.as_str(), search.texts().len()), ("", round));
            }
        });
        assert_eq!(copies(&home, "needle"), round);
        home.append(CLAUDE_SESSION, &records(&["needle"]));
    }
}

/// Every search adds what is new in a small pack.
#[test]
fn small_packs_are_put_together() {
    let home = home(&["needle 0"]);
    assert_eq!(found(&home, "needle"), ["needle 0"]);
    for n in 1..4 {
        home.append(CLAUDE_SESSION, &records(&[&format!("needle {n}")]));
        assert_eq!(found(&home, "needle").len(), n + 1);
    }
    assert_eq!((count(&home, "packs"), count(&home, "pieces")), (4, 4));
    // As if many other sessions had been searched, and deleted since.
    open(&home)
        .execute_batch(
            "CREATE TEMP TABLE numbers AS WITH RECURSIVE numbers(n) AS
                 (SELECT 10 UNION ALL SELECT n + 1 FROM numbers WHERE n < 1100) SELECT n FROM numbers;
             INSERT INTO packs SELECT n, messages, tools FROM packs, numbers WHERE number = 1;
             INSERT INTO pieces(number, session, pack, messages_from, messages_to, tools_from, tools_to)
                 SELECT n, n, n, messages_from, messages_to, tools_from, tools_to
                 FROM pieces, numbers WHERE number = 1;
             INSERT INTO sessions SELECT n, agent, root, 'gone ' || n, '', listed, n, project, n,
                 read_to, tail, readers, n FROM sessions, numbers WHERE number = 1;",
        )
        .unwrap();
    home.append(CLAUDE_SESSION, &records(&["needle 4"]));
    let found = found(&home, "needle");
    assert_eq!(found[..1091], *vec!["-needle 0"; 1091]);
    let last: Vec<_> = (0..5).map(|n| format!("needle {n}")).collect();
    assert_eq!(found[1091..], last);
    // One pack has what was in all of them, and the other what this search added.
    assert_eq!((count(&home, "packs"), count(&home, "pieces")), (2, 1093));
    let old =
        "sessions WHERE pack IS NOT (SELECT MAX(pack) FROM pieces WHERE session = sessions.number)";
    assert_eq!(count(&home, old), 0);
}

/// A new version of this program may read other entries from the same history.
#[test]
fn sessions_are_read_again_with_new_readers() {
    let home = home(&["the key is s3cret", "as read before"]);
    assert_eq!(found(&home, "as read"), ["as read before"]);
    write(&home, &["the key is ******", "as read before"]);
    assert_eq!(found(&home, "key"), ["-the key is s3cret", "the key is ******"]);

    // What older readers gave is replaced, except for what the session has lost.
    write(&home, &["the key is ******", "as read now"]);
    open(&home).execute_batch("UPDATE sessions SET readers = 0").unwrap();
    assert_eq!(found(&home, "as read"), ["as read now"]);
    assert_eq!(found(&home, "key"), ["-the key is s3cret", "the key is ******"]);
}
