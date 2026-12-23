//! Checks of the readers as a whole.

use crate::agents::AGENTS;
use crate::index::FORMAT;
use crate::pattern::Pattern;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use toml::Table;

/// `harnesses.toml` from <https://github.com/wakamex/agent-spec-sheet> at commit 035f89e. To pick
/// up a change, copy the new file and update the commit.
const SHEET: &str = include_str!("../tests/harnesses.toml");

/// Places in the sheet that are not read: subagents repeat their parent's work, and the others are
/// copies of what is read, or hold no messages.
const SKIPPED: [&str; 6] = [
    "projects/<project>/<session>/subagents/agent-*.jsonl",
    "brain/<id>/.system_generated/logs/transcript.jsonl",
    "conversations/<id>.db",
    "session_locks/<name>.lock",
    "sessions/YYYY/MM/DD/<session id>/subagent/<id>/session.jsonl",
    "session-index.db",
];

/// The agents, and where each keeps its history, are those that the sheet has for this program.
#[test]
fn histories_are_where_the_spec_sheet_says() {
    let sheet: Table = SHEET.parse().unwrap();
    let texts = |entry: &Table, key: &str| -> Vec<String> {
        let list = entry.get(key).and_then(|list| list.as_array());
        list.into_iter().flatten().filter_map(|text| text.as_str().map(str::to_owned)).collect()
    };
    let entries = sheet.iter().filter_map(|(name, entry)| Some((name.as_str(), entry.as_table()?)));
    let read: BTreeSet<_> = entries
        .filter(|(_, entry)| texts(entry, "readers").iter().any(|reader| reader == "sch"))
        .map(|(name, _)| if name == "agy" { "antigravity" } else { name })
        .collect();
    assert_eq!(read, AGENTS.iter().map(|agent| agent.name).collect());

    let gone: Vec<_> = SKIPPED.iter().filter(|place| !SHEET.contains(*place)).collect();
    assert!(gone.is_empty(), "the sheet no longer has {gone:?}");

    let user = Path::new("/home/user");
    // SAFETY: no other test in this program reads the environment.
    unsafe { std::env::set_var("HOME", user) };
    for moved in [false, true] {
        for agent in AGENTS {
            let name = if agent.name == "antigravity" { "agy" } else { agent.name };
            let entry = sheet[name].as_table().unwrap();
            // Such as ${CODEX_HOME:-~/.codex}, or ${GEMINI_CLI_HOME:-~}/.gemini.
            let home = entry["home"].as_str().unwrap();
            let home = match home.strip_prefix("${").and_then(|home| home.split_once(":-")) {
                Some((variable, rest)) => {
                    let (default, rest) = rest.split_once('}').unwrap();
                    let elsewhere = format!("/moved/{variable}");
                    if moved {
                        // SAFETY: as above.
                        unsafe { std::env::set_var(variable, &elsewhere) };
                    }
                    format!("{}{rest}", if moved { &elsewhere } else { default })
                }
                None => home.to_owned(),
            };
            let home = home.replacen('~', user.to_str().unwrap(), 1);
            let (places, mut unread) = (texts(entry, "sessions"), texts(entry, "sessions"));
            unread.retain(|place| !SKIPPED.contains(&place.as_str()));
            for root in (agent.roots)() {
                let root = root.strip_prefix(&home).map(PathBuf::from);
                let root = root.unwrap_or_else(|_| panic!("{} is not in {home}", agent.name));
                assert!(places.iter().any(|place| Path::new(place).starts_with(&root)), "{root:?}");
                unread.retain(|place| !Path::new(place).starts_with(&root));
            }
            assert!(unread.is_empty(), "{} has history in {unread:?} too", agent.name);
        }
    }
}

/// The version is in pyproject.toml too, where tools for Python packages look for it.
#[test]
fn both_manifests_have_the_same_version() {
    let manifest: Table = include_str!("../pyproject.toml").parse().unwrap();
    // The other packages' manifests, which their source archives have here, leave it to Cargo.toml.
    if let Some(version) = manifest["project"].get("version") {
        assert_eq!(version.as_str(), Some(env!("CARGO_PKG_VERSION")));
    }
}

/// RELEASES.md says how to write the licenses again.
#[test]
fn licenses_are_those_of_the_libraries() {
    let lock: Table = include_str!("../Cargo.lock").parse().unwrap();
    let locked: BTreeSet<_> = lock["package"]
        .as_array()
        .unwrap()
        .iter()
        .map(|library| (library["name"].as_str().unwrap(), library["version"].as_str().unwrap()))
        .collect();
    let lines: Vec<_> = include_str!("../THIRD_PARTY_LICENSES.txt").lines().collect();
    let headings = lines.windows(2).filter(|pair| pair[0].starts_with("=====")).map(|pair| pair[1]);
    let mut libraries = headings.flat_map(|heading| heading.rsplit(", for ").next()).peekable();
    assert!(libraries.peek().is_some());
    for library in libraries.flat_map(|libraries| libraries.split(", ")) {
        assert!(locked.contains(&library.split_once(' ').unwrap()), "{library} is another version");
    }
}

/// These are the words that a record has to contain, one of them, to be parsed.
#[test]
fn a_pattern_has_words() {
    for (pattern, words) in [
        ("two words_here", Some("words_here")),
        (r"(ab|c-d)f?\s", Some("ab|c-d")),
        ("(foo", Some("foo")),
        (r"error: .*(timed|time) out", Some("error")),
        ("a?b*", None),
        (r"\w+|x", None),
        (r"(x)\1", None),
    ] {
        let found = Pattern::new(pattern).words;
        let found = found.as_ref().map(|found| found.as_str().split(r"|\\u").next().unwrap());
        assert_eq!(found, words.map(|words| format!("(?i){words}")).as_deref(), "{pattern}");
    }
}

/// An index keeps the entries that the readers gave when it was made, until the format is raised.
#[test]
fn a_change_to_the_readers_raises_the_index_format() {
    let readers = [
        include_str!("agents/mod.rs"),
        include_str!("agents/antigravity.rs"),
        include_str!("agents/claude.rs"),
        include_str!("agents/codex.rs"),
        include_str!("agents/cursor.rs"),
        include_str!("agents/devin.rs"),
        include_str!("agents/dsh.rs"),
        include_str!("agents/gemini.rs"),
        include_str!("agents/grok.rs"),
        include_str!("agents/hermes.rs"),
        include_str!("agents/muse.rs"),
        include_str!("agents/opencode.rs"),
    ];
    let hash = Sha256::digest(readers.concat());
    assert_eq!(
        (FORMAT, format!("{:02x}{:02x}{:02x}{:02x}", hash[0], hash[1], hash[2], hash[3])),
        (2, "a97cf324".into()),
        "if this change alters which entries a session has, raise FORMAT; then update both values"
    );
}
