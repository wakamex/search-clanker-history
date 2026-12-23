//! Which agents are searched by default, and how that is saved.

use crate::home::{CLAUDE_SESSION, CODEX_SESSION, Home, SCH, rollout, time, user};
use sonic_rs::json;
use std::fs;

const CLAUDE: &str = env!("CARGO_BIN_EXE_search-claude-history");
const CODEX: &str = env!("CARGO_BIN_EXE_search-codex-history");
const CONFIG: &str = ".config/search-history/config.json";

/// A home with a session of Claude Code and one of Codex.
fn home() -> Home {
    let home = Home::new();
    home.records(CLAUDE_SESSION, &[user("xyzzy from claude", &time(2, 0))]);
    let content = json!([{"type": "input_text", "text": "xyzzy from codex"}]);
    let message = json!({"type": "message", "role": "user", "content": content});
    let start = rollout(json!({"cwd": "/code/demo"}), &time(2, 0));
    home.records(CODEX_SESSION, &[start, rollout(message, &time(2, 0))]);
    home
}

#[test]
fn each_package_has_its_default_until_another_is_saved() {
    let home = home();
    let run = |command: &str, arguments: &[&str]| home.run(command, arguments, &[]);
    run(CLAUDE, &["xyzzy"]).has(&["xyzzy from claude"]).count(1);
    run(CODEX, &["xyzzy"]).has(&["xyzzy from codex"]).count(1);
    run(SCH, &["xyzzy"]).count(2);
    run(CLAUDE, &["xyzzy", "--agent", "codex"]).has(&["xyzzy from codex"]).count(1);
    let version = env!("CARGO_PKG_VERSION");
    let names =
        ["search-codex-history", "(search-codex-history); default agents: Codex (package default)"];
    run(CODEX, &["--version"]).has(&[&format!("{} {version} {}\n", names[0], names[1])]);
    run(SCH, &["--version"]).has(&["default agents: every agent with history (built-in default)"]);
    run(CLAUDE, &["--default-agents"]).has(&["default agents: claude (package default)"]);

    run(CLAUDE, &["--default-agents", "claude", "codex", "codex"])
        .has(&["default agents: claude, codex (config file)", CONFIG]);
    for command in [CLAUDE, CODEX, SCH] {
        run(command, &["xyzzy"]).count(2);
    }
    run(CLAUDE, &["--default-agents", "all"]).has(&["every agent with history (config file)"]);
    run(CLAUDE, &["--default-agents", "reset"]).has(&["claude (package default)"]);
    run(CLAUDE, &["xyzzy"]).count(1);
}

#[test]
fn a_default_says_what_it_left_out() {
    let home = home();
    let run = |arguments: &[&str]| home.run(CLAUDE, arguments, &[]);
    let hint = "not searched: Codex; the default agents come from the package default, \
                use --agent or `search-claude-history --default-agents all`\n";
    assert_eq!(run(&["zzz"]).err, hint);
    assert_eq!(run(&["xyzzy"]).err, "");
    assert_eq!(run(&["zzz", "--agent", "claude"]).err, "");
    run(&["--default-agents", "hermes"]);
    run(&["xyzzy"]).says(1, "no hermes history found\nnot searched: Claude Code, Codex;");
    Home::new().sch(&["xyzzy"]).says(1, "no agent history found");
}

#[test]
fn settings_are_not_combined_with_a_search() {
    let home = home();
    for arguments in [
        &["xyzzy", "--default-agents", "codex"][..],
        &["--agent", "codex", "--default-agents"],
        &["--default-agents", "all", "claude"],
        &["--default-agents", "nobody"],
        &["--default", "codex"], // not taken for an abbreviation
        &["xyzzy", "--index", "off"],
        &["--index", "maybe"],
        &[],
    ] {
        assert_eq!(home.sch(arguments).code, 2, "{arguments:?}");
    }
    assert!(!home.path(CONFIG).exists());
}

#[test]
fn settings_that_cannot_be_used_do_not_stop_a_search() {
    let home = home();
    for (saved, warning) in [
        ("{not json", "ignoring"),
        ("[\"codex\"]", "expected a JSON object"),
        ("{\"agents\": \"codex\"}", "expected a non-empty list"),
        ("{\"agents\": []}", "expected a non-empty list"),
        ("{\"agents\": [\"Claude\"]}", "unknown agents"),
    ] {
        home.write(CONFIG, saved);
        home.sch(&["xyzzy"]).says(0, warning).count(2);
    }
    home.write(CONFIG, "{\"agents\": [\"Claude\", \"codex\"]}");
    home.sch(&["xyzzy"]).says(0, "Claude").has(&["xyzzy from codex"]).count(1);
}

#[test]
fn other_settings_are_kept() {
    let home = home();
    let saved = || {
        fs::read_to_string(home.path(CONFIG))
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>()
            .concat()
    };
    home.write(CONFIG, "{\"future\": 1}");
    home.sch(&["--default-agents", "codex"]);
    assert!(
        [r#"{"future":1,"agents":["codex"]}"#, r#"{"agents":["codex"],"future":1}"#]
            .contains(&&*saved())
    );
    home.sch(&["--default-agents", "reset"]);
    assert_eq!(saved(), r#"{"future":1}"#);
    fs::remove_file(home.path(CONFIG)).unwrap();
    home.sch(&["--default-agents", "codex"]);
    home.sch(&["--default-agents", "reset"]);
    assert!(!home.path(CONFIG).exists());
}

#[test]
fn a_folder_that_cannot_be_written_is_an_error() {
    let home = home();
    home.write("file", "in the way");
    let folder = home.path("file").to_string_lossy().into_owned();
    let found = home.run(SCH, &["--default-agents", "codex"], &[("XDG_CONFIG_HOME", &folder)]);
    found.says(1, "cannot save settings in");
    // An empty variable is as good as none.
    let found = home.run(SCH, &["--default-agents", "codex"], &[("XDG_CONFIG_HOME", "")]);
    found.has(&[home.path(CONFIG).to_str().unwrap()]);
}
