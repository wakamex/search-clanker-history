# search-claude-history

Search your Claude Code session history from the command line: find the conversation where you solved something, a command you ran, or an error you hit, with regular expressions, time filters, and surrounding context. It searches Claude Code by default and can search your other coding agents too, without installing anything else (see below).

```bash
uv tool install search-claude-history
search-claude-history "pattern"
```

`search-claude-history` is the same program as [search-clanker-history](https://github.com/wakamex/search-clanker-history), which searches every coding agent it knows by default. The documentation is there.

To search other agents as well, change the default once:

```bash
search-claude-history --default-agents claude codex     # for example, add another agent
search-claude-history --default-agents all              # every agent that has history
search-claude-history --default-agents reset            # back to Claude Code only
```

`search-claude-history --agent AGENT` overrides the default for a single search. The choice is saved in `~/.config/search-history/config.json` (under `$XDG_CONFIG_HOME` when that is set, and in `%APPDATA%\search-history\config.json` on Windows), and `search-claude-history --default-agents` prints the exact path. All three packages share that file, so a default you save applies to each of them.

An older `search-claude-history` installed the short command `sch`. It is no longer installed: use `search-claude-history`, or make `sch` an alias for it.
