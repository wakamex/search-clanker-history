# Faster searches, and an optional index

Searching a large history had become slow: with 20 GB of history from 12 coding agents, `sch deadline` took 5.5 minutes. This document explains where the time went and how a search works now. It also explains the index, which makes searches of a large history fast: how it stores 20 GB of history in less than one, why nothing is deleted from it, and why it stays off until you turn it on.

## Result

`sch` was a Python program that ran [ripgrep](https://github.com/BurntSushi/ripgrep), a fast search program, over the agents' own files. It is now one compiled program that does all of the work itself:

1. A search still reads the agents' own files, but is faster where it was slowest, with nothing to turn on.
2. `sch --index on` makes an index, a compressed copy of the history that is quick to search. For those 20 GB it takes 0.95 GB. Every search first adds to it what is new, and then reads it instead of the history. What the history later loses stays in the index.

| Search | Before | Now | With the index |
| --- | --- | --- | --- |
| `deadline`, a word with about 1,600 matches | 330 s | 6.1 s | 0.15 s |
| The same, most memory in use | 7.3 GB | 0.8 GB | 0.1 GB |
| `deadline -n 20`, its 20 newest matches | 6.1 s | 1.5 s | 0.07 s |
| `deadline --since 1d` | 7.7 s | 1.4 s | 0.06 s |
| `frobnicate`, a word that is almost nowhere | 11 s | 7.0 s | 0.15 s |
| `deadline --tools -n 20`, in tool calls and their output too | 7.1 s | 0.5 s | 0.14 s |
| `frobnicate --tools` | 12 s | 5.9 s | 0.93 s |
| `deadline` in 1.4 GB of Claude Code history | 0.30 s | 0.14 s | 0.02 s |
| `frobnicate` in 1.4 GB of Claude Code history | 0.27 s | 0.14 s | 0.02 s |

"Before" is version 0.3.3 with the reading of compressed Codex sessions that was added after it. The times are medians, except for the first number, which is one run. They come from a machine with 16 cores that was busy with other work, at load averages of 21 to 83, so a quiet machine is faster.

The same was done with 22 searches that coding agents had really run there, picked at random. For the 17 without `--tools`, the median went from 14.2 seconds to 0.92 and to 0.08 with the index, and the slowest from 148 seconds to 6.6 and 0.15. For the five with `--tools`, the median went from 8.5 seconds to 0.81 and 0.15.

## Tool output is 98% of what a search reads

An agent's history records everything that passes through it. The history on the test machine takes 20.4 GB, or about 30 GB with the compressed files unpacked. The messages that people and agents wrote, with the reasoning that is stored as text, are 0.53 GB of that. Most of the rest is the input and output of tools, which a search leaves out unless `--tools` is given, but still has to read past.

Four things made that slow:

- Codex compresses a session that has been idle for 7 days with [Zstandard](https://facebook.github.io/zstd/). Those files were unpacked and parsed whole, one at a time, in Python. That was about 90% of the time of `sch deadline`, and nearly all of its memory.
- The agents that keep sessions in a database had every row checked by a Python regular expression, which took up to 24 seconds for a list of alternatives.
- A single file that ripgrep could not read made `sch` read that whole batch of files again in Python.
- Python itself. In a trial with an index of the messages, starting Python, listing the sessions and reading the matches took 0.4 seconds, and ripgrep less than 0.1.

## One matcher reads every history

Each agent has a reader that turns its files or its database into the same entries, with a time, a role, a kind (message, reasoning or tool) and a text. One matcher looks for the pattern in these texts. It gets them from the readers, or from the index, which the same readers filled, so a search finds the same with and without it.

Without the index, a reader does not parse every record. It takes the longest word that every match must have, such as `deadline` in `deadline\s+(was|is)`, or one for each alternative, and parses only the records with such a word in their raw text. Only letters, digits, `-` and `_` count as parts of a word, because every program writes these in JSON as they are. On 1.4 GB of Claude Code history that made searches three times as fast, because the largest file no longer keeps one core busy after the others are done. A session is still parsed whole if it has a match and the messages around it are asked for, and always for agents whose records depend on each other.

Sessions are searched on all cores at once. With `-n`, those that changed last come first, and sessions that ended before the oldest match that would be shown are not read.

## The index is one compressed database

The index is `sessions.db`, a [SQLite](https://www.sqlite.org/) database in `~/.local/share/search-history` (under `$XDG_DATA_HOME` when that is set, and in `%LOCALAPPDATA%\search-history` on Windows), a folder that only its owner can open. It records which sessions there are and how far each has been read, and has their entries, without images, in packs.

A pack is about 2 MB of entries, from as many sessions as that takes, compressed together with Zstandard. Much of what agents and tools write is repeated, in a session and from one session to the next, so sessions that are compressed together take less space than each of them alone. In each pack, messages and reasoning are compressed apart from tool calls and their output, because a search without `--tools` needs only the first: 0.13 GB of the 0.95.

Sessions are packed in the order in which they last changed. A search for the newest matches, or in the last day, therefore needs few packs, and the sessions that share a pack are searched by the same thread, which unpacks it once.

Larger packs save some space, but every core unpacks one at a time, and together they no longer fit in the processor's cache. A search that has to unpack everything, such as `frobnicate --tools`, is then slower. These are medians of 17 runs with each size, which took turns:

| Size of a pack | Size of the index | `deadline` | `frobnicate --tools` |
| --- | --- | --- | --- |
| 2 MB (chosen) | 0.95 GB | 0.15 s | 0.75 s |
| 4 MB | 0.88 GB | 0.15 s | 1.01 s |
| 8 MB | 0.84 GB | 0.16 s | 1.15 s |

The pages of the database have 32 KB. With the 4 KB that SQLite uses by default, a search whose index is no longer in memory waits for the disk more often: `deadline` takes 0.25 seconds instead of 0.21, and `deadline -n 20` 0.14 instead of 0.11. Larger pages cost 1.5% more space.

## Every search first adds what is new

A search first lists the history and compares the size and modification time of each session with what the index recorded, which takes less than 0.1 seconds for 9,919 sessions, and longer when the machine is short of memory and has to read the folders from disk again. Then it reads what is new. Nothing runs between searches.

A session that has grown is read on from where the last search stopped, if it is still the same file and the 1,024 bytes before that point have not changed. Otherwise it is read again from the start. One kept in a database is read again when the agent has added to it or recorded a change to it.

What was added to a session gets a small pack of its own, so that a search only has to unpack what it needs. Once the small packs have 64 MB together, the next update that adds something puts them together in full ones, which takes about half a second.

While one search updates the index, others can still read it, and one that has something to add waits for up to 20 seconds. A search that cannot update the index, because the wait was too long or a sandbox keeps `sch` from writing to the folder, still reads from it what has not changed and takes the rest from the history, with a warning that says why.

## Nothing is deleted from the index

A history loses things. Claude Code [deletes sessions after 30 days](https://code.claude.com/docs/en/claude-directory.md) by default, people clear out old folders, and agents and people edit logs. The index keeps all of it, because what was said can matter long after its log is gone:

- A deleted session is still searched, as are the sessions of an agent whose whole history was removed.
- When a session is read again from the start, it is compared with what the index has. A text that the session no longer has stays at its place, beside the text that replaced it.
- A result that is no longer in the history says `only in the index`, and has `"only_in_index": true` with `--json`.

Not every change is a loss. A log that was moved or compressed is recognized by the id of its session. A message that an agent was still writing to its database at the last search is replaced once there is more of it.

So the index has things that are nowhere else, and cannot simply be made again. That has these consequences:

- It is in the folder for data. The one for caches is for [data that is not essential](https://specifications.freedesktop.org/basedir-spec/latest/), which cleaning programs may delete.
- `sch --index off` stops using the index and leaves it where it is.
- A new version of `sch` that reads the agents' logs in another way reads those sessions again that the history still has, and keeps the others as they are. One that stores the index in another way has to convert it.
- If the file is damaged, `sch` says so and leaves it to you to restore it from a backup, or to move it away and make a new one.

The folder therefore belongs in backups. A password that was masked in a session, or a session that was deleted to get rid of it, is still in the index. Deleting the folder removes it, and with it everything else that only the index has. The next search then makes a new index from what the history has.

Older versions of Hermes do not record changes in their database. Their sessions are not in the index: every search reads them from the history, so they are not kept either.

## A plain scan of the text beats a word index here

A full-text index usually looks words up instead of reading the text. Two measurements argue against one here.

First, most searches are not plain words. Of 2,929 searches that agents ran on the test machine, 34% were a plain word or phrase of three or more characters, 18% were alternatives such as `deadline|timeout`, 36% were other regular expressions, and 11% were shorter than three characters. An index of three-character sequences, the kind that supports searching for any part of a word, [cannot narrow a search](https://swtch.com/~rsc/regexp/regexp4.html) for fewer than three characters, and the one built into SQLite, FTS5, [finds nothing](https://www.sqlite.org/fts5.html#the_trigram_tokenizer) for them.

Second, there is little time left to save. Unpacking and reading all 0.55 GB of messages takes about 0.1 seconds, and a search for the newest matches reads only a part of them.

| Design | Patterns it answers | Size for the messages | Time to build |
| --- | --- | --- | --- |
| Compressed text in SQLite, read on all cores (chosen) | all | 0.13 GB | 20 to 40 seconds with all tool output, by the load of the machine |
| SQLite FTS5 with three-character sequences | plain text of 3 or more characters | about 1.3 GB | about 170 seconds on one core, after reading the history |
| The same without positions, to pick sessions to scan | those with 3 fixed characters in a row | about 0.2 GB, and the text | about 100 seconds on one core, after writing the text |
| [DuckDB](https://duckdb.org/) column scan | regular expressions without lookarounds | about 0.8 GB | not measured |

The sizes and times of the last three rows are scaled up from samples of 100 to 124 MB.

[GitHub](https://github.blog/engineering/architecture-optimization/the-technology-behind-githubs-new-code-search/) and [Cursor](https://cursor.com/blog/fast-regex-search) built indexes of character sequences because reading all the text took too long: GitHub had 115 TB of code, and Cursor saw ripgrep take more than 15 seconds in very large repositories.

A search with `--tools` for a word that is almost nowhere is the slowest there is with the index, because it unpacks all 0.95 GB. The history has grown by about 5 GB a month since October, counted unpacked. If these searches become too slow, an index of character sequences could pick the packs to unpack.

## The index is off by default

A setting that is on by default has to suit people who never read about it. This one would cost them something for little gain:

- An ordinary history is fast to read. With the 30 days that Claude Code keeps by default it stays small, and a search of 1.4 GB of its history takes 0.14 seconds without the index.
- History holds whatever people, agents and tools wrote, including secrets that a command printed. A second copy that also keeps what they delete, in a place they may not know about, should be their decision.
- Indexers that start by themselves have surprised people. [ctx](https://github.com/ctxrs/ctx), another search tool for agent history, indexes automatically, and has had reports of [an indexer left running after one search of an empty folder](https://github.com/ctxrs/ctx/issues/1124) and of [two 58 GB copies of an index of 26 GB of history](https://github.com/ctxrs/ctx/issues/1192). Both are closed.

People find it in three ways: the README, `--help`, and a one-line tip after a search that took more than 3 seconds. The tip is printed only in a terminal, so that an agent running `sch` is not prompted to make a copy of someone's history, and never again once `--index on` or `--index off` has been used.

## Results agree with and without the index

Every search in the tests runs without and with an index and has to print the same. On the test machine, three more comparisons found no differences:

- All 3,240,104 entries of 9,902 sessions of the 12 agents, in this index and in the one of version 0.4.0, which was compared with what the Python version reads.
- 3,698 searches in 113 MB of real sessions, without and with the index: 1,849 patterns that agents had searched for, each twice with random options.
- 9,958 searches between random additions, edits, moves and deletions in a small history. Each had to find everything that the history had at any earlier search, and to say which of it is only in the index.

The patterns mean the same as in Python. Of 2,194 that agents had used, one found something else in 4 MB of text, because Python also takes the Turkish letter `İ` for an `i`. Only patterns with `[[`, `&&` in a character class, or `\N{...}` are read in another way.

A test fails when the code that reads the agents' logs is changed, as a reminder to raise the number that makes the index read them again.

## Limits

- The index needs free cores to be this fast. At a load average of 82 on the test machine, `frobnicate --tools` took 2.2 seconds. When the memory is short, so that the index has to be read from disk again, that adds up to 0.1 seconds.
- If older text in a session is edited in place and the session then grows before the next search, the edit is not noticed as long as the last 1,024 bytes read before are unchanged. The index then has only the older text.
- A search for a pattern without a word in it, such as `\d+ms`, or with a lookaround or backreference parses every record when there is no index, which takes two to three times as long.
