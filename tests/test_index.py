"""The message index follows the history, and a search works without it. test_same_results.py compares its results."""

import hashlib
import importlib.util
import inspect
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).parent))
import test_cli  # noqa: E402

spec = importlib.util.spec_from_file_location("indexed_cli", Path(__file__).parents[1] / "src" / "search_clanker_history" / "cli.py")
cli = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cli)


class IndexTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.home = Path(temporary.name)
        self.folder = self.home / ".cache" / "search-history"
        self.config = self.home / ".config" / "search-history" / "config.json"

    def sch(self, *args, **env):
        base = {k: v for k, v in os.environ.items() if not k.startswith(("XDG_", "CLAUDE_", "CODEX_"))}
        return subprocess.run([sys.executable, "-m", "search_clanker_history", *args], capture_output=True, text=True,
                              env={**base, "HOME": str(self.home), "NO_COLOR": "1", **env}, check=False)

    def turn_on(self):
        self.config.parent.mkdir(parents=True)
        self.config.write_text('{"index": true}')

    def found(self, *args, warning=None, **env):
        """The texts a search with the index on finds, which gives no other warning than the one named."""
        result = self.sch(*args, "--json", **env)
        if warning is None:
            self.assertEqual(result.stderr, "")
        else:
            self.assertIn(warning, result.stderr)
        return [json.loads(line)["text"] for line in result.stdout.splitlines()]

    def session(self, name, *texts, mode="w", root=".claude"):
        """Write a Claude Code session of user messages, or with mode "a" add to it."""
        path = self.home / root / "projects" / "-code-demo" / f"{name}123abcd-0000-0000-0000-000000000000.jsonl"
        path.parent.mkdir(parents=True, exist_ok=True)
        with open(path, mode) as f:
            f.writelines(json.dumps(test_cli.record("user", text, "2026-01-02T00:00:00Z")) + "\n" for text in texts)
        return path

    def texts(self):
        return sorted(p.name for p in (self.folder / "text").iterdir())

    def test_the_index_command_builds_shows_and_deletes(self):
        self.session("a", "needle one")
        self.config.parent.mkdir(parents=True)
        self.config.write_text('{"agents": ["claude"]}')
        before = self.sch("--index")
        self.assertIn("index: off\n", before.stdout)
        self.assertFalse(self.folder.exists())

        built = self.sch("--index", "on")
        self.assertEqual(built.returncode, 0, built.stderr)
        self.assertIn("index: on\nsessions: 1", built.stdout)
        self.assertIn(str(self.folder), built.stdout)
        self.assertEqual(self.folder.stat().st_mode & 0o777, 0o700)
        self.assertEqual(json.loads(self.config.read_text()), {"agents": ["claude"], "index": True})
        self.assertIn("index: on\nsessions: 1", self.sch("--index", "status").stdout)
        self.assertEqual(self.found("needle"), ["needle one"])
        self.assertEqual(self.sch("needle", "--index", "off").returncode, 2)

        deleted = self.sch("--index", "off")
        self.assertIn("index: off\n", deleted.stdout)
        self.assertFalse(self.folder.exists())
        self.assertEqual(json.loads(self.config.read_text()), {"agents": ["claude"], "index": False})
        self.assertEqual(self.found("needle"), ["needle one"])
        self.assertFalse(self.folder.exists())

    def test_an_index_that_cannot_be_built_is_not_turned_on(self):
        self.session("a", "needle")
        (self.home / "file").write_text("in the way")
        failed = self.sch("--index", "on", XDG_CACHE_HOME=str(self.home / "file"))
        self.assertEqual(failed.returncode, 1)
        self.assertIn("error: cannot build the index", failed.stderr)
        self.assertFalse(self.config.exists())

    def test_every_change_to_the_history_is_found(self):
        self.turn_on()
        path = self.session("a", "needle one")
        self.assertEqual(self.found("needle"), ["needle one"])

        self.session("a", "needle two", mode="a")
        self.session("b", "needle in b")
        self.assertEqual(sorted(self.found("needle")), ["needle in b", "needle one", "needle two"])

        line = json.dumps(test_cli.record("user", "needle three", "2026-01-02T00:00:01Z"))
        with open(path, "a") as f:
            f.write(line[:60])  # the agent is still writing it
        self.assertEqual(len(self.found("needle")), 3)
        with open(path, "a") as f:
            f.write(line[60:])  # complete, with its line break to come
        self.assertIn("needle three", self.found("needle"))
        with open(path, "a") as f:
            f.write("\n")
        self.session("a", "needle four", mode="a")
        self.assertEqual(len(self.found("needle")), 5)

        self.session("a", "rewritten needle")
        self.assertEqual(sorted(self.found("needle")), ["needle in b", "rewritten needle"])
        path.unlink()
        self.assertEqual(self.found("needle"), ["needle in b"])
        self.assertEqual(len(self.texts()), 1)

    def test_only_what_was_added_to_a_session_is_read(self):
        self.turn_on()
        path = self.session("a", "first needle", "x" * 2000)
        self.found("needle")
        path.write_text(path.read_text().replace("first needle", "other needle"))  # which only a full read would notice
        self.session("a", "second needle", mode="a")
        self.assertEqual(self.found("needle"), ["first needle", "second needle"])

    def test_a_session_that_must_be_read_whole_counts_in_full(self):
        """Many of them would otherwise be read by one process, while other searches wait."""
        path = self.session("a", "needle")
        size = path.stat().st_size
        with open(path, "rb") as f:
            tail = cli._tail_hash(f, size)
        self.assertEqual(cli._unread(str(path), size, size, tail), size)  # touched, or edited in place
        self.session("a", "more", mode="a")
        grown = path.stat().st_size
        self.assertEqual(cli._unread(str(path), grown, size, tail), grown - size)
        path.write_text(path.read_text().replace("needle", "noodle"))
        self.assertEqual(cli._unread(str(path), grown, size, tail), grown)

    def test_a_session_that_grows_during_a_search_is_not_read_again_by_the_next(self):
        """An agent's own session does grow then, since the search is one of its commands."""
        listing = cli._index_sources

        def list_and_grow(agent, path=None):
            found = listing(agent, path)
            if not path:
                self.session("a", "needle two", mode="a")
            return found

        def reads(sources):
            """How many sessions a search reads that lists them this way."""
            with mock.patch.object(cli, "_index_sources", sources), mock.patch.object(cli, "_read_lines_from", wraps=cli._read_lines_from) as read:
                cli._Index(["claude"])
            return read.call_count

        env = {k: v for k, v in os.environ.items() if not k.startswith(("XDG_", "CLAUDE_", "CODEX_"))}
        with mock.patch.dict(os.environ, {**env, "HOME": str(self.home)}, clear=True):
            self.session("a", "needle one")
            self.assertEqual(reads(list_and_grow), 1)
            self.assertEqual(reads(listing), 0)
            early = listing("claude")
            self.session("a", "needle three", mode="a")
            self.assertEqual(reads(listing), 1)
            self.assertEqual(reads(lambda agent, path=None: listing(agent, path) if path else early), 0)  # the index is newer than its listing
            hits = cli._Index(["claude"]).hits(["claude"], "needle", None, None)
            self.assertEqual([hit.text for hit in hits], ["needle one", "needle two", "needle three"])

    def test_text_edited_out_of_a_session_leaves_the_index(self):
        self.turn_on()
        path = self.session("a", "the key is s3cret", "x" * 2000)
        self.assertEqual(self.found("s3cret"), ["the key is s3cret"])
        masked = path.read_text().replace("s3cret", "******")
        path.write_text(masked)  # in place, with nothing added
        self.assertEqual(self.found("s3cret"), [])

        path.write_text(masked.replace("******", "s3cret"))
        self.assertEqual(len(self.found("s3cret")), 1)
        copy = path.with_suffix(".new")
        copy.write_text(masked)
        copy.replace(path)  # as editors and sed -i do
        self.session("a", "and a later message", mode="a")
        self.assertEqual(self.found("s3cret|later"), ["and a later message"])

    def test_lost_or_damaged_text_is_written_again(self):
        self.turn_on()
        self.session("a", "needle one", "needle two")
        self.found("needle")
        text = self.folder / "text" / self.texts()[0]
        for damage in (text.unlink, lambda: text.write_text(""), lambda: os.truncate(text, 5)):
            damage()
            self.assertEqual(self.found("needle"), ["needle one", "needle two"])
        (self.folder / "text" / "99.txt").write_text("needle left by an interrupted run\n")
        self.session("a", "needle three", mode="a")
        self.assertEqual(len(self.found("needle")), 3)
        self.assertEqual(self.texts(), [text.name])

    @unittest.skipUnless(shutil.which("zstd"), "needs the zstd command")
    def test_a_rollout_stays_one_session_when_codex_compresses_it(self):
        self.turn_on()
        day = self.home / ".codex" / "sessions" / "2026" / "01" / "02"
        day.mkdir(parents=True)
        rollout = day / "rollout-2026-01-02T00-00-00-01a10334-5465-7210-a943-b674c6eea5b6.jsonl"
        rollout.write_text("".join(json.dumps(x) + "\n" for x in (
            {"timestamp": "2026-01-02T00:00:00Z", "type": "session_meta", "payload": {"cwd": "/code/demo"}},
            {"timestamp": "2026-01-02T00:00:01Z", "type": "response_item", "payload": {
                "type": "message", "role": "user", "content": [{"type": "input_text", "text": "needle"}]}},
        )))
        self.assertEqual(self.found("needle", "-p", "demo"), ["needle"])
        subprocess.run(["zstd", "-q", "--rm", str(rollout)], check=True)
        self.assertEqual(self.found("needle", "-p", "demo"), ["needle"])
        self.assertEqual(len(self.texts()), 1)
        nothing = self.home / "nothing"  # no zstd here, so the rollout cannot be read again, but the index has its text
        self.assertEqual(self.found("needle", PATH=str(nothing), warning=""), ["needle"])
        self.assertEqual(self.found("needle"), ["needle"])

    def test_an_edited_database_row_is_read_again(self):
        self.turn_on()
        (self.home / ".hermes").mkdir()
        with sqlite3.connect(self.home / ".hermes" / "state.db") as conn:
            conn.executescript(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, source TEXT, cwd TEXT, transcript_revision INTEGER DEFAULT 0);"
                "CREATE TABLE messages (id INTEGER PRIMARY KEY, session_id TEXT, role TEXT, content TEXT, tool_calls TEXT,"
                " tool_name TEXT, timestamp REAL);"
                "INSERT INTO sessions (id, source) VALUES ('s', 'cli');"
                "INSERT INTO messages (session_id, role, content, timestamp) VALUES ('s', 'user', 'password needle', 1767312000);"
            )
        self.assertEqual(self.found("password"), ["password needle"])
        with conn:  # Hermes counts such an edit; the number of rows and the highest id stay the same
            conn.execute("UPDATE messages SET content = 'password masked'")
            conn.execute("UPDATE sessions SET transcript_revision = 1")
        conn.close()
        self.assertEqual(self.found("password"), ["password masked"])

    def test_histories_in_different_homes_are_kept_apart(self):
        self.turn_on()
        self.session("a", "needle at home")
        self.session("b", "needle elsewhere", root="other")
        other = {"CLAUDE_CONFIG_DIR": str(self.home / "other")}
        self.assertEqual(self.found("needle"), ["needle at home"])
        self.assertEqual(self.found("needle", **other), ["needle elsewhere"])
        self.assertEqual(self.found("needle"), ["needle at home"])
        self.assertEqual(len(self.texts()), 2)
        shutil.rmtree(self.home / "other")
        self.found("needle")
        self.assertEqual(len(self.texts()), 1)

    def test_a_search_scans_the_history_when_the_index_cannot_be_used(self):
        self.turn_on()
        self.session("a", "needle")
        self.found("needle")
        database = self.folder / "index.db"
        good, warning = database.read_bytes(), "searching the history itself, because the index cannot be used"

        database.write_bytes(b"not a database" * 100)
        self.assertEqual(self.found("needle", warning=warning), ["needle"])
        self.assertEqual(self.sch("--index", "on").returncode, 0)  # makes it anew
        self.assertEqual(self.found("needle"), ["needle"])

        database.write_bytes(good)
        with sqlite3.connect(database) as conn:
            conn.execute("PRAGMA user_version = 99")
        conn.close()
        self.assertEqual(self.found("needle", warning="a newer version"), ["needle"])

        database.write_bytes(good)
        if os.geteuid() != 0:
            for path, mode in ((database, 0o400), (self.folder, 0o500)):
                path.chmod(mode)
            self.addCleanup(self.folder.chmod, 0o700)
            self.assertEqual(self.found("needle"), ["needle"])  # nothing to write
            self.session("a", "needle two", mode="a")
            self.assertEqual(self.found("needle", warning=warning), ["needle", "needle two"])

    def test_a_record_the_index_cannot_store_does_not_stop_searches(self):
        self.turn_on()
        self.session("a", "needle")
        devin = self.home / ".local" / "share" / "devin" / "cli"
        devin.mkdir(parents=True)
        with sqlite3.connect(devin / "sessions.db") as conn:
            conn.executescript(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, working_directory TEXT, last_activity_at INTEGER);"
                "CREATE TABLE message_nodes (row_id INTEGER PRIMARY KEY, session_id TEXT, node_id INTEGER, chat_message TEXT, created_at INTEGER);"
            )
            conn.execute("INSERT INTO message_nodes (session_id, chat_message, created_at) VALUES ('s', ?, 1767312000)",
                         [json.dumps({"role": "assistant", "content": ["not text"]})])
        conn.close()
        self.assertEqual(self.found("needle", warning="searching the history itself, because the index cannot be used"), ["needle"])

    def test_an_index_that_cannot_be_deleted_is_turned_off(self):
        self.turn_on()
        self.session("a", "needle")
        self.found("needle")
        (self.folder / "index.db").unlink()
        (self.folder / "index.db").mkdir()
        self.assertEqual(self.sch("--index", "off").returncode, 1)
        self.assertIs(json.loads(self.config.read_text())["index"], False)

    def test_an_older_index_format_is_rebuilt(self):
        self.turn_on()
        self.session("a", "needle")
        self.found("needle")
        with sqlite3.connect(self.folder / "index.db") as conn:
            conn.execute("DROP TABLE messages")
            conn.execute("PRAGMA user_version = 0")
        conn.close()
        self.assertEqual(self.found("needle"), ["needle"])

    def test_a_change_to_what_is_stored_raises_the_index_format(self):
        # An index keeps the messages these functions gave when it read a session, until the format is raised.
        stored_by = (
            cli.extract_text, cli.classify_line, cli._classify_claude, cli._keep_claude, cli.classify_codex_line,
            cli._codex_content_text, cli.classify_agy_line, cli._gemini_chat, cli._gemini_entries, cli._gemini_text,
            cli._grok_load, cli._dsh_load, cli._cursor_messages, cli._cursor_load, cli._muse_load, cli._opencode_load,
            cli._hermes_load, cli._devin_load, cli._index_session,
        )
        source = "".join(map(inspect.getsource, stored_by))
        self.assertEqual(
            (cli._INDEX_FORMAT, hashlib.sha1(source.encode()).hexdigest()[:10]), (1, "5c164c843b"),
            "if this change alters which messages a session has, or their text, raise _INDEX_FORMAT; then update both values",
        )

    def test_an_unreadable_agent_database_leaves_the_other_agents_searchable(self):
        self.turn_on()
        self.session("a", "needle")
        database = self.home / ".local" / "share" / "opencode" / "opencode.db"
        database.parent.mkdir(parents=True)
        database.write_bytes(b"not a database" * 100)
        self.assertEqual(self.found("needle", warning="cannot read opencode history"), ["needle"])

    def test_the_index_is_searched_without_ripgrep(self):
        self.turn_on()
        self.session("a", "a needle\nand thread", "nothing")
        without = {"PATH": str(self.home), "warning": ""}  # there is a tip to install a faster scanner
        self.assertEqual(self.found("needle.and", **without), ["a needle\nand thread"])
        self.assertEqual(self.found("^and|needle$", **without), [])
        self.assertEqual(self.found("thread[^x]*", **without), ["a needle\nand thread"])
        self.assertEqual(self.found(r"thread\s|nothing", **without), ["nothing"])  # the first match ends with the line

    def test_text_that_would_upset_the_scanner_is_searched(self):
        self.turn_on()
        self.session("a", "\ufeffstarts with a mark", "zero\0byte needle", "lone \ud83d surrogate needle", "x\r\nneedle")
        self.assertEqual(len(self.found("needle")), 3)
        self.assertEqual(self.found("starts"), ["starts with a mark"])


if __name__ == "__main__":
    unittest.main()
