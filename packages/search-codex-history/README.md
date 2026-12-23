# search-codex-history

Search your Codex session history from the command line: find the conversation where you solved something, a command you ran, or an error you hit, with regular expressions, time filters, and surrounding context. It searches Codex by default and can search your other coding agents too, without installing anything else (see below).

```bash
uv tool install search-codex-history
search-codex-history "pattern"
```

`search-codex-history` is the same program as [search-clanker-history](https://github.com/wakamex/search-clanker-history), which searches every coding agent it knows by default. The documentation is there.

To search other agents as well, change the default once:

```bash
search-codex-history --default-agents codex claude     # for example, add another agent
search-codex-history --default-agents all              # every agent that has history
search-codex-history --default-agents reset            # back to Codex only
```

`search-codex-history --agent AGENT` overrides the default for a single search. The choice is saved in `~/.config/search-history/config.json` (under `$XDG_CONFIG_HOME` when that is set, and in `%APPDATA%\search-history\config.json` on Windows), and `search-codex-history --default-agents` prints the exact path. All three packages share that file, so a default you save applies to each of them.
