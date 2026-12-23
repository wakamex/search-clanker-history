# search-clanker-history

Search across your coding-agent session history for keywords or patterns. It covers:

- [Claude Code](https://docs.anthropic.com/en/docs/claude-code)
- [Codex](https://github.com/openai/codex)
- [OpenCode](https://github.com/anomalyco/opencode)
- [Hermes](https://github.com/NousResearch/hermes-agent)
- [Antigravity CLI](https://antigravity.google/) (`agy`)
- [Gemini CLI](https://github.com/google-gemini/gemini-cli)
- Zcode
- [Grok Build](https://github.com/xai-org/grok-build)
- [Devin CLI](https://docs.devin.ai/cli/index)
- [DeepSeek Harness](https://github.com/deepseek-ai/deepseek-harness) (`dsh`)
- [Cursor Agent](https://docs.cursor.com/en/cli/overview)
- Muse Code

In the examples, `sch` stands for the command, `search-clanker-history` (see Packages and commands below for a one-line alias).

On a large history, run `sch --index on` once: most searches of 20 GB then take about 0.1 seconds, and sessions stay searchable after they are deleted (see Index below).

```
$ sch "git-log-list"
── 2026-02-17 05:35 | claude | -code-rb | session:720d82ef ──
  [assistant] There it is — 114 commits, numbered and dated. Usage: `./scripts/git-log-list.sh`...

── 2026-02-23 20:15 | codex | -code-scripts | session:379bb145 ──
  [user] do you remember the motivation behind git-log-list.sh? search our session history

2 match(es)
```

## Install

```bash
# Run directly (no install needed)
uvx search-clanker-history "pattern"

# Or install globally
uv tool install search-clanker-history
```

Requires [uv](https://docs.astral.sh/uv/getting-started/installation/), and nothing else on Linux (x86-64 and ARM64 with glibc 2.28 or newer), macOS and Windows (x86-64). On other systems uv compiles the program, which needs [Rust](https://rust-lang.org/tools/install/) 1.89 or newer and a C compiler.

### Packages and commands

`search-clanker-history` is the tool, and its command is `search-clanker-history`. `search-claude-history` and `search-codex-history` are the same program with a different default, each under its own command: `search-claude-history` searches only Claude Code unless you say otherwise, and `search-codex-history` only Codex. Every command name is unique to its package, so any mix of the three can be installed side by side. The examples below write `sch` for the command; make it a shell alias for the one you installed, for example `alias sch=search-clanker-history`.

Change what a plain search covers at any time, with no reinstall:

```bash
sch --default-agents                 # show the current default and where it is saved
sch --default-agents claude codex    # search Claude Code and Codex
sch --default-agents all             # search every agent that has history
sch --default-agents reset           # back to the package's own default
```

The choice is saved in `~/.config/search-history/config.json` (under `$XDG_CONFIG_HOME` when that is set, and in `%APPDATA%\search-history\config.json` on Windows) and shared by every package. `--agent` overrides it for a single search. When the default hides history from other agents, the command says so after a search that finds nothing, and `--version` shows which package is running and where the default comes from.

Already have `search-claude-history` from before? `uv tool upgrade search-claude-history` keeps searching only Claude Code, and `search-claude-history --default-agents all` adds the other agents. The short command `sch` is no longer installed, so use the long name or an alias. None of the packages has a Python module.

## Usage

```
sch <pattern> [options]
```

The pattern is a regular expression, as Python and Perl have them, with lookarounds and backreferences ([fancy-regex](https://docs.rs/fancy-regex/latest/fancy_regex/#syntax) has the details). It always ignores case, and `.` also matches line breaks. One that is not valid, such as `foo(`, is searched as plain text.

| Flag | Description |
|------|-------------|
| `--agent AGENT` | Search one agent's history: `claude`, `codex`, `opencode`, `hermes`, `antigravity`, `gemini`, `zcode`, `grok`, `devin`, `dsh`, `cursor`, or `muse`. Repeat the flag to search several. Overrides the default agents for this search |
| `--file PATH` | Search a chat log instead of agent history (repeatable). See Chat logs below |
| `--default-agents [AGENT ...]` | Show or save the agents searched by default (see Packages) |
| `--index [on\|off]` | Turn the index on or off, or show whether it is on (see Index) |
| `-p`, `--project` | Filter to a project (substring match on dir name) |
| `-P`, `--exclude-project TEXT` | Leave out projects whose name contains TEXT, ignoring case (repeatable), such as `-P nvme-claude-tmp` for scratch directories |
| `-s`, `--session ID` | Only the session whose id starts with ID, such as the 8 characters a result header shows |
| `-t`, `--type` | Filter by role: `user` or `assistant` |
| `-A N` | Show N messages after each match. Tool messages count only with `--tools`, and reasoning only with `--thinking`, and with `-A` or `-B` the matching message is marked `>` |
| `-B N` | Show N messages before each match |
| `-C`, `--context` | Chars of text shown on each side of the match (default 200); `0` shows whole messages |
| `-i`, `--ignore-case` | Accepted for grep users; matching is always case-insensitive |
| `--since TIME` | Only messages at/after TIME (ISO 8601 or relative: `30m`, `2h`, `1d`, `1w`). A time without an offset is local time, the same clock result headers show |
| `--after PATTERN` | Start at the most recent message matching PATTERN and show the messages from it on. PATTERN for the search itself may then be left out to show every message. `-p`, `-s`, `--since`, and `--until` narrow which message it starts at; `-t` applies only to the messages shown |
| `--json` | One JSON object per line for each match: `time`, `agent`, `project`, `session` (full id), `kind`, `role`, the whole `text`, the `before` and `after` context messages, and `only_in_index` if the history no longer has it (see Index) |
| `--until TIME` | Only messages at/before TIME (same formats as `--since`) |
| `-n`, `--limit N` | Only the N most recent matches, by the time of each message (printed oldest first). Reads the newest files first and stops when no older file can hold a newer match |
| `--tools` | Include tool calls and their output (hidden by default). A call is found by anything in its input, of which the result shows the start |
| `--thinking` | Include the agents' reasoning, shown as `[thinking]`, where their history keeps it as text (hidden by default) |
| `--no-color` | Disable colored output |

### Examples

```bash
sch "database migration"                  # search everything
sch "TypeError" --type assistant          # only assistant messages
sch "deployment" -p myproject             # filter to a project
sch "refactor" -B 1 -A 1                 # show surrounding messages
sch "SELECT.*FROM" --tools               # search tool calls too
sch "retry" --thinking                   # search the agents' reasoning too
sch --after "ship it" -p myproject -C 0   # every message since the last "ship it"
sch "deploy" --agent codex                # only Codex sessions
sch "deploy" -n 5 -B 1                    # the 5 most recent matches, fast
sch "deploy" --since 1w                   # only the last week
sch "error" --since 2026-04-01 --until 2026-04-10
```

## Supported agents

| Agent | History location | Override | Project shown |
|-------|------------------|----------|---------------|
| Claude Code | `~/.claude/projects/**/*.jsonl` | `CLAUDE_CONFIG_DIR` | Claude's project directory name |
| Codex | `~/.codex/sessions` and `~/.codex/archived_sessions` rollout files, including the `.jsonl.zst` files Codex compresses rollouts into after 7 days | `CODEX_HOME` | Session working directory, with `/` replaced by `-` |
| OpenCode | `~/.local/share/opencode/opencode.db` (SQLite) | `XDG_DATA_HOME` | Session directory, with `/` replaced by `-` |
| Hermes | `~/.hermes/state.db` (SQLite) | `HERMES_HOME` | Session working directory, or its source such as `cli` |
| Antigravity CLI | `~/.gemini/antigravity-cli/brain/*/.system_generated/logs/transcript_full.jsonl`, one transcript per conversation | none | Workspace from `conversation_summaries.db`, with `/` replaced by `-` |
| Gemini CLI | `~/.gemini/tmp/<project>/chats/*.json` and `*.jsonl`, one file per chat | `GEMINI_CLI_HOME` (replaces `~`) | Project path from `~/.gemini/projects.json`, with `/` replaced by `-` |
| Zcode | `~/.zcode/cli/db/db.sqlite` (SQLite, OpenCode's schema) | none | Session directory, with `/` replaced by `-` |
| Grok Build | `~/.grok/sessions/<working directory>/<id>/chat_history.jsonl` | `GROK_HOME` | Session working directory, with `/` replaced by `-` |
| Devin CLI | `~/.local/share/devin/cli/sessions.db` (SQLite) | `XDG_DATA_HOME`, or `DEVIN_SESSIONS_DIR` for the database alone | Session working directory, with `/` replaced by `-` |
| DeepSeek Harness | `~/.dsh/sessions/<project>/session-<id>/session.v<N>.jsonl.zstd`, compressed with [Zstandard](https://facebook.github.io/zstd/) | `DSH_HOME` | Session working directory, with `/` replaced by `-` |
| Cursor Agent | `~/.cursor/chats/<hash>/<id>/store.db`, one SQLite database per chat | none | Workspace named in the chat's first message, with `/` replaced by `-` |
| Muse Code | `~/.local/share/muse/sessions/YYYY/MM/DD/<id>/session.jsonl` | `XDG_DATA_HOME` | Session workspace root, with `/` replaced by `-` |

Every agent is reduced to user messages, assistant messages, and tool calls and results. Tool entries are hidden unless `--tools` is given, and reasoning unless `--thinking` is given. Records the harness writes into the user's side of the conversation, which start no model turn, also count as tool entries: Claude Code's interrupt notices, slash-command records and their output, lines it marks `isMeta`, tool results with a reminder attached, and its `api-request-blob` records, which repeat each API request's messages together with the injected instructions. So `-t user` lists the messages that start a turn, including task notifications and messages other agents deliver, and the ones sent while the agent was working. `-s SESSION` reads only that session's files for every agent whose file names carry the session id. Codex developer messages and the AGENTS.md and environment context that Codex injects as user messages are not searched.

Databases are opened read-only.

Grok Build and Cursor record no time for each message, so every message takes its session's start time, and `--since`, `--until`, and `--after` work per session for them. Devin keeps every version of a conversation, so a message repeated in a later version is shown once. Cursor stores reasoning redacted, so `--thinking` finds none there. Muse keeps its full reasoning encrypted, so `--thinking` finds its reasoning summaries.

Reasoning is searchable only where the history keeps it as text. Claude Code thinking blocks are text unless the model returned them redacted. Codex stores reasoning encrypted and keeps a readable summary only for some models, so most Codex reasoning cannot be searched. OpenCode and Zcode reasoning parts, the Hermes `reasoning` column, Antigravity thoughts, and Gemini CLI thoughts are text.

Antigravity transcripts hold each step with its type. Tool output (`GENERIC` steps), system messages, and checkpoint summaries are tool entries, shown with `--tools`. A conversation with no workspace in agy's summaries database shows an empty project and is not matched by `-p`.

## Chat logs

`--file PATH` searches a chat log, such as an exported group chat, instead of agent history. Two formats are read:

- A `.jsonl` file with one JSON object per line, holding `sent` (ISO 8601 time), `sender`, and `text`. Other keys are ignored.
- Any other file, with one message per line as `YYYY-MM-DD HH:MM SENDER: TEXT`. Line breaks inside a message may be written as `⏎`, and a line without the date prefix continues the message before it.

Each message is searched and printed as `SENDER: TEXT`, so `^NAME:` matches the messages of one sender. `-C`, `-A`, `-B`, `-n`, `--since`, and `--until` work as for agent history, and the header names the file and the message's line, for example `── 2026-03-01 09:00 | chat.txt:1 ──`. Times without an offset are read as local time.

```sh
sch "^Ann Lee:.*deadline" --file chat.txt -B 1 -A 1
```

## Index

On a large history, `sch --index on` makes searches much faster. It makes a compressed copy of the history that is quick to search, and from then on searches read this copy. Every search first adds what is new, so it finds everything that it would find without the index. Nothing runs in the background.

The index also keeps what is later deleted from the history. Sessions that you or an agent deleted are still found, and so is text that was edited or removed in a session. Such results say `only in the index`, and have `"only_in_index": true` with `--json`.

```bash
sch --index on     # make the index and search it from now on
sch --index        # show whether it is on, how large it is, and where
sch --index off    # search the history itself again, and leave the index where it is
```

It is off by default because it is a second copy of your conversations, with everything that tools printed, and because a history of a gigabyte or so is fast to search without it. For 20 GB of history from 12 agents it takes 1 GB, and 20 to 40 seconds to make, depending on how busy the machine is. The folder is `~/.local/share/search-history` (under `$XDG_DATA_HOME` when that is set, and `%LOCALAPPDATA%\search-history` on Windows), and only you can open it.

Back the folder up, because in time it has sessions that are nowhere else. If you remove a password from a session, the index still has it. Only deleting the folder removes it, along with everything else that only the index has.

Searches with `--file` do not use the index, because it has no chat logs. See [index-design.md](https://github.com/wakamex/search-clanker-history/blob/main/index-design.md) for how it works, why it is optional, and the measurements.

## Performance

These searches ran on 20 GB of history from 12 agents, on a busy machine with 16 cores:

| Search | Time | With the index |
|--------|------|----------------|
| `sch deadline`, a word with about 1,600 matches | 6.1 s | 0.15 s |
| `sch deadline -n 20`, its 20 newest matches | 1.5 s | 0.07 s |
| `sch deadline --since 1d` | 1.4 s | 0.06 s |
| `sch frobnicate --tools`, a word that is almost nowhere, in tool output too | 5.9 s | 0.93 s |

On 1.4 GB of Claude Code history, `sch deadline` takes 0.14 seconds without the index and 0.02 with it.

Without the index, `--since` and `-n` save the most time, because they leave out files that changed too long ago to matter.

## Claude Code Skill

This tool can also be installed as a [Claude Code skill](https://docs.anthropic.com/en/docs/claude-code/skills) to help Claude automatically search conversation history when you reference past work.

### Install as Skill

```bash
mkdir -p ~/.claude/skills/search-history
curl -o ~/.claude/skills/search-history/SKILL.md https://raw.githubusercontent.com/wakamex/search-clanker-history/main/skill/SKILL.md
```

Or manually download [`SKILL.md`](https://github.com/wakamex/search-clanker-history/blob/main/skill/SKILL.md) into `~/.claude/skills/search-history/`.

**Note:** The skill works with or without installing the tool. If the command is not installed, Claude will use `uvx search-clanker-history` (requires [uv](https://docs.astral.sh/uv/)).

### How It Works

Once installed, Claude will automatically use the skill when you:
- Reference past work ("a few days ago", "last week", "previously")
- Ask about prior conversations or decisions
- Want to find when something was discussed
- Need to recall specific commands or errors from earlier sessions

The skill teaches Claude how to construct effective `sch` queries with appropriate patterns, context flags, and filtering options.
