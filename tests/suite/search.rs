//! What the options of a search do, the same for every agent.

use crate::home::{
    CLAUDE_SESSION, CODEX_SESSION, Home, assistant, lines, set_modified, time, user,
};
use sonic_rs::{JsonValueTrait, json};
use std::fs;

#[test]
fn limit_gives_the_newest_matches_oldest_first() {
    let home = Home::new();
    home.sessions(4);
    let found = home.search(&["needle", "-n", "2", "--json"]).texts();
    assert_eq!(found, ["needle in session 2", "needle in session 3"]);
}

#[test]
fn limit_goes_by_the_time_of_messages() {
    let home = Home::new();
    // The session that changed last has the older messages.
    for (name, days, modified) in [("a", [1, 2], 1_770_000_000), ("b", [3, 4], 1_767_600_000)] {
        let records = days.map(|day| user(&format!("needle {day}"), &time(day, 0)));
        let name = format!(".claude/projects/-code-demo/{name}.jsonl");
        set_modified(&home.records(&name, &records), modified);
    }
    assert_eq!(home.search(&["needle", "-n", "2", "--json"]).texts(), ["needle 3", "needle 4"]);
    assert_eq!(home.search(&["--after", "needle", "--json"]).texts(), ["needle 4"]);
}

#[test]
fn messages_without_a_time_go_by_their_session() {
    let home = Home::new();
    for (name, changed) in [("a", 3), ("b", 2), ("c", 1)] {
        let message = json!({"type": "user", "message": {"role": "user", "content": name}});
        let path = home.records(&format!(".claude/projects/-code-demo/{name}.jsonl"), &[message]);
        set_modified(&path, 1_767_225_600 + changed);
    }
    assert_eq!(home.search(&["a|b|c", "-n", "2", "--json"]).texts(), ["b", "a"]);
}

/// The last one counts, except for those that can be given several times.
#[test]
fn options_can_be_repeated() {
    let home = Home::new();
    home.sessions(3);
    let arguments =
        ["needle", "-n", "3", "-n", "2", "--no-color", "--no-color", "--agent", "claude"];
    home.search(&[&arguments[..], &["--agent", "claude"]].concat()).count(2);
    home.search(&["needle", "-P", "demo", "-P", "other"]).count(0);
}

#[test]
fn a_session_with_very_many_matches_keeps_the_newest() {
    let home = Home::new();
    let records: Vec<_> =
        (0..500).map(|n| user(&format!("needle {n}"), &time(1, n / 10))).collect();
    home.records(CLAUDE_SESSION, &records);
    let found = home.search(&["needle", "-n", "3", "-B", "1", "--json"]);
    assert_eq!(found.texts(), ["needle 497", "needle 498", "needle 499"]);
    assert_eq!(found.json()[0]["before"][0]["text"].as_str(), Some("needle 496"));
}

#[test]
fn patterns_match_only_the_text_of_messages() {
    let texts = [
        "she said \"hello there\"",
        "first line\ndeploy it",
        "a tab\there and C:\\temp\\x",
        "one\ntwo three",
        "plain message",
        "the 100% Straße (sic",
        "ends here\n",
    ];
    let command = format!("echo {} \"past the cut\"", "x".repeat(200));
    let call =
        json!({"type": "tool_use", "name": "Bash", "input": {"command": command, "timeout": 5}});
    let home = Home::new();
    let mut records: Vec<_> = texts.iter().map(|text| user(text, &time(2, 0))).collect();
    records.push(json!({"type": "assistant", "cwd": "/code/quux", "message":
        {"role": "assistant", "model": "quux-1", "content": [{"type": "text", "text": "running it"}, call]}}));
    home.records(CLAUDE_SESSION, &records);

    for (pattern, expected) in [
        ("said \"hello", &[0][..]),
        ("\"hello.{0,7}\"", &[0]),
        (r"\bdeploy\b", &[1]),
        (r"line\s+deploy", &[1]),
        (r"line\n+deploy", &[1]),
        ("line.deploy", &[1]),
        ("first line[^~]*", &[1]),
        (r"one\n?two", &[3]),
        (r"tab\there", &[2]),
        (r"C:\\temp", &[2]),
        ("^plain", &[4]),
        ("message$", &[4]),
        ("here$", &[6]), // also before a line break at the end
        ("MESSAGE", &[4]),
        ("STRASSE|straße", &[5]),
        (r"plain(?= mess)", &[4]), // only a backtracking engine can match this
        (r"(e)\1", &[3]),          // and this
        ("(sic", &[5]),            // not a valid pattern, so it is searched as text
        ("quux", &[]),
        ("timeout", &[]),
        ("past the cut", &[]),
    ] {
        let expected: Vec<_> = expected.iter().map(|&i| texts[i]).collect();
        assert_eq!(home.search(&[pattern, "--json"]).texts(), expected, "{pattern}");
    }
    home.search(&["quux", "--tools"]).count(0);
    home.search(&["\"past the cut\"", "--tools"]).has(&["running it [Bash: echo xxx"]).count(1);
}

#[test]
fn context_is_the_messages_that_are_shown() {
    let home = Home::new();
    let call =
        || assistant(json!([{"type": "tool_use", "name": "Bash", "input": {}}]), &time(2, 1));
    let answer = assistant(json!([{"type": "text", "text": "the answer"}]), &time(2, 3));
    home.records(
        CLAUDE_SESSION,
        &[
            user("a question", &time(2, 0)),
            call(),
            call(),
            user("a needle", &time(2, 2)),
            call(),
            answer,
        ],
    );
    home.search(&["needle", "-B", "1", "-A", "1"])
        .has(&["──\n  [user] a question\n> [user] a needle\n  [assistant] the answer\n"]);
    home.search(&["needle", "-A", "1", "--tools"])
        .has(&["> [user] a needle\n  [assistant] [Bash: ]\n"]);
    home.search(&["needle", "-A", "9"]).has(&["> [user] a needle\n  [assistant] the answer\n"]);
    home.search(&["needle"]).has(&["──\n  [user] a needle\n"]);
    // Each match has its own, also when they are next to each other.
    let found = home.search(&["needle|answer", "-B", "1", "-A", "1", "--json"]).json();
    assert_eq!(found[0]["after"][0]["text"].as_str(), Some("the answer"));
    assert_eq!(found[1]["before"][0]["text"].as_str(), Some("a needle"));
}

#[test]
fn a_long_message_is_cut_around_the_match() {
    let home = Home::new();
    let text = format!("{} the Deadline is\nFriday {}", "é".repeat(5000), "y".repeat(5000));
    home.records(CLAUDE_SESSION, &[user(&text, &time(2, 0))]);
    let shown = "[user] ...ééééé the Deadline is Friday...\n";
    home.search(&["deadline|due by", "-C", "10"]).has(&[shown]).count(1);
    home.search(&["deadline", "-C", "0"]).has(&[&text.replace('\n', " ")]);
}

#[test]
fn sessions_are_chosen_by_id_project_and_time() {
    let home = Home::new();
    home.sessions(3);
    let scratch = ".claude/projects/-tmp-scratch-run/99999999-0000.jsonl";
    home.records(scratch, &[user("needle in scratch", &time(1, 1))]);
    let one = "0123ABCD-0000-0000-0000-000000000001";
    home.search(&["needle", "-s", one]).has(&["needle in session 1"]).count(1);
    home.search(&["needle", "--session", "0123abcd"]).count(3);
    home.search(&["needle", "-p", "Scratch"]).has(&["needle in scratch"]).count(1);
    home.search(&["needle", "-P", "TMP-"]).lacks(&["scratch"]).count(3);
    home.search(&["needle", "-p", "code", "-P", "demo", "-P", "x"]).count(0);
    home.search(&["session", "--since", "2026-01-01T12:00:00Z"]).lacks(&["session 0"]).count(2);
    home.search(&["session", "--until", "2026-01-02"]).has(&["session 0"]).count(1);
    home.search(&["session", "--since", "1d"]).count(0);
    home.search(&["session", "--since", "yesterday"]).says(2, "use ISO 8601");
}

#[test]
fn times_are_local() {
    let home = Home::new();
    home.sessions(2);
    let eastern = [("TZ", "EST5")];
    home.search_with(&["session 1"], &eastern).has(&["── 2026-01-01 19:00 | claude |"]);
    home.search_with(&["needle", "--since", "2026-01-01T19:00"], &eastern).count(1);
}

#[test]
fn after_starts_at_the_newest_message_that_matches() {
    let home = Home::new();
    home.sessions(3);
    home.search(&["--after", "needle in session [01]"])
        .has(&["needle in session 1", "reply 1", "needle in session 2", "reply 2"])
        .lacks(&["session 0", "filler 1"])
        .count(5);
    // The role holds for the messages shown, and not for the one to start at.
    home.search(&["reply", "--after", "needle in session 0", "-t", "assistant"]).count(3);
    home.search(&["--after", "no such words"])
        .says(1, "no message matches --after 'no such words'");
}

#[test]
fn json_has_whole_messages() {
    let home = Home::new();
    home.sessions(1);
    let found = home.search(&["filler", "--json", "-A", "1"]);
    let (text, after) = (format!("filler 0 {}", "x".repeat(200_000)), "needle in session 0");
    let expected = format!(
        "{{\"time\":\"2026-01-01T00:00:00+00:00\",\"agent\":\"claude\",\"project\":\"-code-demo\",\
         \"session\":\"0123abcd-0000-0000-0000-000000000000\",\"kind\":\"user\",\"role\":\"user\",\
         \"text\":\"{text}\",\"before\":[],\
         \"after\":[{{\"kind\":\"user\",\"role\":\"user\",\"text\":\"{after}\"}}]}}\n"
    );
    assert_eq!(found.out, expected);
    assert_eq!(home.search(&["no such words", "--json"]).out, "");
}

#[test]
fn chat_logs() {
    let messages = [
        ("2026-03-01T09:00:00-05:00", "Ann Lee", "lunch at noon?"),
        ("2026-03-01T09:05:00-05:00", "Bot", "noon works.\nSee you there"),
        ("2026-03-02T10:00:00-05:00", "Ann Lee", "the deadline moved to Friday"),
        ("2026-03-03T11:00:00-05:00", "Bot", "Ann Lee: noted, Friday it is"),
    ];
    let home = Home::new();
    let text = messages.map(|(sent, sender, text)| {
        format!("{} {} {sender}: {}\n", &sent[..10], &sent[11..16], text.replace('\n', "⏎"))
    });
    home.write("chat.txt", text.concat());
    home.write("continued.txt", text.concat().replace('⏎', "\n"));
    let records =
        messages.map(|(sent, sender, text)| json!({"sent": sent, "sender": sender, "text": text}));
    home.write("chat.jsonl", lines(&records));
    let log = |name: &str| home.path(name).to_string_lossy().into_owned();
    for name in ["chat.txt", "continued.txt", "chat.jsonl"] {
        let path = log(name);
        let search = |arguments: &[&str]| {
            let arguments = [arguments, &["--file", &path]].concat();
            home.search_with(&arguments, &[("TZ", "EST5")])
        };
        search(&["^Ann Lee:"])
            .has(&[&format!("── 2026-03-01 09:00 | {name}:1 ──\n  Ann Lee: lunch at noon?\n")])
            .lacks(&["noted"])
            .count(2);
        search(&["deadline", "-B", "1", "-A", "1"]).has(&[
            "  Bot: noon works. See you there\n",
            "> Ann Lee: the deadline moved to Friday\n",
            "  Bot: Ann Lee: noted, Friday it is\n",
        ]);
        search(&["noon|friday", "-n", "1", "--since", "2026-03-02"]).has(&["noted"]).count(1);
        search(&["noon", "--file", &path]).count(2); // each file once
    }
    home.search(&["noon", "--file", &log("chat.txt"), "--agent", "claude"]).says(2, "--agent");
    home.search(&["noon", "--file", &log("chat.txt"), "--tools"]).says(2, "agent history");
    home.search(&["noon", "--file", &log("nope.txt")]).says(1, "no such file");
}

#[cfg(unix)]
#[test]
fn a_session_that_cannot_be_read_is_reported() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    home.sessions(2);
    let path = home.path(CLAUDE_SESSION);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&path).is_ok() {
        return; // the superuser can read every file
    }
    home.search(&["needle"]).says(0, "cannot read 1 session(s), such as").count(1);
}

/// Agents may write anything into their history, and a tool can cut its output anywhere.
#[test]
fn unusual_text_is_searched() {
    let home = Home::new();
    let mut session = lines(
        &["\u{feff}starts with a mark", "zero\0byte needle", "x\r\nneedle"]
            .map(|text| user(text, &time(2, 0))),
    );
    session +=
        &session.lines().next().unwrap().replace("starts with a mark", r"half \ud83d needle");
    session += "\nnot JSON needle\n\n";
    home.write(CLAUDE_SESSION, session);
    let found = home.search(&["needle", "--json"]).texts();
    assert_eq!(found, ["zero\0byte needle", "x\r\nneedle", "\u{feff}half \u{fffd} needle"]);
    assert_eq!(home.search(&["starts", "--json"]).texts(), ["\u{feff}starts with a mark"]);
}

/// Without an index, a record is only parsed if it contains a word of the pattern as it is written.
#[test]
fn text_is_found_however_it_is_written() {
    let home = Home::new();
    let texts = [
        r#"say \"hi\" to C:\\new\\table"#,
        r"first\nsecond",
        r"\u003cb\u003e h\u00e9llo",
        r"loo\u017f and \u212aelvin",
        "Stra\u{17f}\u{17f}e",
    ];
    let record =
        |text| format!(r#"{{"type":"user","message":{{"role":"user","content":"{text}"}}}}"#);
    home.write(CLAUDE_SESSION, texts.map(|text| record(text) + "\n").concat());
    for pattern in [
        r#"say "hi""#,
        r"c:\\new",
        "\\",
        "first.second",
        r"first\nsecond",
        "^first.second$",
        "<b>",
        "<B> H",
        "HÉLLO",
        "h.llo",
        "loos",
        "kelvin",
        "(and|or) k",
        "strasse",
        r"\bhi\b",
        "(hi|none)+",
        "hi(?=\")",
        "hi|<b>",
        "(ne|xy)w?.table",
        r"\x73ay",
        "[S]ay",
        "s{1}ay",
    ] {
        assert!(home.search(&[pattern]).out.ends_with(" match(es)\n"), "{pattern}");
    }
    let call = r#"{"type":"function_call","name":"plot","arguments":{"n":1e+16,"m":0.10}}"#;
    let call = format!(r#"{{"type":"response_item","payload":{call}}}"#);
    home.write(CODEX_SESSION, "{}\n".to_owned() + &call + "\n");
    for pattern in [r"1e\+16", "0.10", "plot: ."] {
        home.search(&[pattern, "--tools"]).has(&[r#"[plot: {"n":1e+16,"m":0.10}]"#]).count(1);
    }
}
