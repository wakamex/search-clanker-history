# Faster searches, and an optional index

Searching a large history had become slow: with 20 GB of history from 12 coding agents, `sch deadline` took 5.5 minutes. This document explains where the time went, how a search works now, and why the index, which makes searches of a large history fast, stays off until you turn it on.

## Result

`sch` was a Python program that ran [ripgrep](https://github.com/BurntSushi/ripgrep), a fast search program, over the agents' own files. It is now one compiled program that does all of the work itself:

1. A search still reads the agents' own files, but is faster where it was slowest, with nothing to turn on.
2. `sch --index on` makes an index, a second copy of the history that is quick to search. For those 20 GB it takes 2 GB. Every search first adds to it what is new, and then reads it instead of the history.

| Search | Before | Now | With the index |
| --- | --- | --- | --- |
| `deadline`, a word with 1,579 matches | 330 s | 9.2 s | 0.43 s |
| The same, most memory in use | 7.3 GB | 0.9 GB | 0.08 GB |
| `deadline -n 20`, its 20 newest matches | 6.1 s | 2.3 s | 0.09 s |
| `deadline --since 1d` | 7.7 s | 1.5 s | 0.08 s |
| `frobnicate`, a word that is almost nowhere | 11 s | 8.6 s | 0.16 s |
| `deadline --tools -n 20`, in tool calls and their output too | 7.1 s | 1.0 s | 0.17 s |
| `frobnicate --tools` | 12 s | 9.2 s | 0.93 s |
| `deadline` in 1.4 GB of Claude Code history | 0.30 s | 0.14 s | 0.02 s |
| `frobnicate` in 1.4 GB of Claude Code history | 0.27 s | 0.14 s | 0.02 s |

"Before" is version 0.3.3 with the reading of compressed Codex sessions that was added after it. The times are medians, except for the first number, which is one run. They come from a machine with 16 cores that was busy with other work, at load averages of 21 to 83, so a quiet machine is faster.

The same was done with 22 searches that coding agents had really run there, picked at random. For the 17 without `--tools`, the median went from 14.2 seconds to 1.8 and to 0.16 with the index, and the slowest from 148 seconds to 13 and 0.39. For the five with `--tools`, the median went from 8.5 seconds to 1.5 and 0.42.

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

## The index is one database file

The index is `index.db`, a [SQLite](https://www.sqlite.org/) database in `~/.cache/search-history` (under `$XDG_CACHE_HOME` when that is set, and in `%LOCALAPPDATA%\search-history` on Windows), a folder that only its owner can open. It records which sessions there are and how far each has been read, and has their entries twice, in pieces of about 1 MB:

- Messages and reasoning, as plain text. These 0.55 GB are all that a search without `--tools` reads. Compressing them too would save 0.4 GB, but `deadline` would take 0.18 seconds instead of 0.13 with the index in memory, and gain nothing when it has to come from disk.
- Everything, with tool calls and their output, compressed to 1.3 GB. A search with `--tools` reads this. Images are left out.

The pages of the database have 32 KB. With the 4 KB that SQLite uses by default, a search whose index is no longer in memory waits for the disk more often: `deadline` takes 0.29 seconds instead of 0.21, and `deadline -n 20` 0.14 instead of 0.07. Larger pages cost 3% more space, and an update writes about 0.5 MB instead of 0.2.

A search first lists the history and compares the size and modification time of each session with what the index recorded, which takes less than 0.1 seconds for 9,916 sessions, and longer when the machine is short of memory and has to read the folders from disk again. Then it reads what is new. Nothing runs between searches.

A session that has grown is read on from where the last search stopped, if it is still the same file and the 1,024 bytes before that point have not changed. Otherwise it is read again from the start, so a message that was edited out, or a password that was masked, leaves the index too. A session that was deleted leaves the index at the next search of that agent. One kept in a database is read again when the agent has added to it or recorded a change to it.

While one search updates the index, others can still read it, and one that has something to add waits for up to 20 seconds. A search that cannot update the index, because the wait was too long or a sandbox keeps `sch` from writing to the folder, still reads from it what has not changed and takes the rest from the history, with a warning that says why.

## A plain scan of the text beats a word index here

A full-text index usually looks words up instead of reading the text. Two measurements argue against one here.

First, most searches are not plain words. Of 2,929 searches that agents ran on the test machine, 34% were a plain word or phrase of three or more characters, 18% were alternatives such as `deadline|timeout`, 36% were other regular expressions, and 11% were shorter than three characters. An index of three-character sequences, the kind that supports searching for any part of a word, [cannot narrow a search](https://swtch.com/~rsc/regexp/regexp4.html) for fewer than three characters, and the one built into SQLite, FTS5, [finds nothing](https://www.sqlite.org/fts5.html#the_trigram_tokenizer) for them.

Second, there is little time left to save. Reading all 0.55 GB of messages takes about 0.1 seconds, and a search for the newest matches reads only a part of them.

| Design | Patterns it answers | Size for the messages | Time to build |
| --- | --- | --- | --- |
| Plain text in SQLite, read on all cores (chosen) | all | 0.55 GB | 20 to 90 seconds with all tool output, by the load of the machine |
| SQLite FTS5 with three-character sequences | plain text of 3 or more characters | about 1.3 GB | about 170 seconds on one core, after reading the history |
| The same without positions, to pick sessions to scan | those with 3 fixed characters in a row | about 0.2 GB, and the text | about 100 seconds on one core, after writing the text |
| [DuckDB](https://duckdb.org/) column scan | regular expressions without lookarounds | about 0.8 GB | not measured |

The sizes and times of the last three rows are scaled up from samples of 100 to 124 MB.

[GitHub](https://github.blog/engineering/architecture-optimization/the-technology-behind-githubs-new-code-search/) and [Cursor](https://cursor.com/blog/fast-regex-search) built indexes of character sequences because reading all the text took too long: GitHub had 115 TB of code, and Cursor saw ripgrep take more than 15 seconds in very large repositories.

A search with `--tools` for a word that is almost nowhere is the slowest there is with the index, because it unpacks all 1.3 GB. The history has grown by about 5 GB a month since October, counted unpacked. If these searches become too slow, an index of character sequences could pick the pieces to unpack.

## The index is off by default

A setting that is on by default has to suit people who never read about it. This one would cost them something for little gain:

- An ordinary history is fast to read. Claude Code [deletes sessions after 30 days](https://code.claude.com/docs/en/claude-directory.md) by default, and a search of 1.4 GB of its history takes 0.14 seconds without the index.
- History holds whatever people, agents and tools wrote, including secrets that a command printed. A second copy, in a place they may not know about, should be their decision.
- Indexers that start by themselves have surprised people. [ctx](https://github.com/ctxrs/ctx), another search tool for agent history, indexes automatically, and has had reports of [an indexer left running after one search of an empty folder](https://github.com/ctxrs/ctx/issues/1124) and of [two 58 GB copies of an index of 26 GB of history](https://github.com/ctxrs/ctx/issues/1192). Both are closed.

People find it in three ways: the README, `--help`, and a one-line tip after a search that took more than 3 seconds. The tip is printed only in a terminal, so that an agent running `sch` is not prompted to make a copy of someone's history, and never again once `--index on` or `--index off` has been used.

## Results agree with and without the index

Every search in the tests runs without and with an index and has to print the same. On the test machine, three more comparisons found no differences:

- All 3,237,047 entries of the 12 agents' real history, as the readers of the Python version give them and as the index has them.
- 1,214 patterns that agents had searched for, with different options, in 100 MB of real sessions, without and with the index.
- 9,540 searches between random additions, edits and deletions in a small history, without and with the index.

The patterns mean the same as in Python. Of 2,194 that agents had used, one found something else in 4 MB of text, because Python also takes the Turkish letter `İ` for an `i`. Only patterns with `[[`, `&&` in a character class, or `\N{...}` are read in another way.

A test fails when code that decides what the index stores is changed, as a reminder to raise the index's version number. An index with a lower number is made again at the next search.

## Limits

- The index needs free cores to be this fast. At load averages of 66 to 108 on the test machine, before the larger pages, `deadline` took 0.8 to 4 seconds with it, and a rare word with `--tools`, for which everything is unpacked, 4 to 12. When only the memory is short, so that the index is read from disk again, that adds 0.1 to 0.2 seconds.
- If older text in a session is edited in place and the session then grows before the next search, the edit is not noticed as long as the last 1,024 bytes read before are unchanged. `sch --index on` makes the index again.
- A search for a pattern without a word in it, such as `\d+ms`, or with a lookaround or backreference parses every record when there is no index, which takes two to three times as long.
