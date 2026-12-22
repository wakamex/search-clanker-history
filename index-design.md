# Faster searches, and an optional index of messages

Searching a large history had become slow: with 20 GB of history from 12 coding agents, `sch deadline` took 5.5 minutes. This document explains where the time went, what every search now does differently, and why the rest of the speed-up is an index that stays off until you turn it on.

## Result

A search normally scans the history: it runs [ripgrep](https://github.com/BurntSushi/ripgrep), a fast search program, over the agents' own files. Two things are different now:

1. Scanning is faster where it was slowest, with nothing to turn on.
2. `sch --index on` makes `sch` keep a copy of the messages alone, 0.53 GB for those 20 GB. Every search first brings the copy up to date and then scans that instead of the history.

The table compares the version before these changes, the new version scanning the history, and the new version with the index on.

| Search | Before | Scanning now | With the index |
| --- | --- | --- | --- |
| `deadline`, a word with 1,569 matches | 330 s | 16 s | 0.57 s |
| The same, most memory in use | 7.3 GB | 0.7 GB | 0.1 GB |
| `deadline -n 20`, its 20 newest matches | 6.1 s | 5.7 s | 0.48 s |
| `deadline --since 1d` | 7.7 s | 6.1 s | 0.38 s |
| `frobnicate`, a word that is almost nowhere | 11 s | 12 s | 0.39 s |
| `deadline` in 1.3 GB of Claude Code history | 0.35 s | 0.33 s | 0.15 s |
| `frobnicate` in 1.3 GB of Claude Code history | 0.33 s | 0.32 s | 0.14 s |

"Before" is version 0.3.3 with the reading of compressed Codex sessions that was added after it. The times are medians, except for the first number, which is one run. They come from a 32-core machine that was busy with other work, so a quiet machine is faster. On the full history the first two versions took turns at load averages of 21 to 78, and the index was timed on the same day at 38 to 52.

The same was done with 22 searches that coding agents had really run there, picked at random. For the 17 without `--tools`, the median went from 14.2 seconds to 5.1 by scanning and 0.76 with the index, and the slowest from 148 seconds to 25 and 1.4. The five with `--tools`, which the index does not cover, are about as slow as before: they took 44 seconds together, and 41 now.

Agents on that machine ran about 30 searches a day in the month before these changes and waited 7.6 minutes a day for them in total. At the replayed speeds that is 4.3 minutes by scanning, and 1.5 with the index. A time limit stopped six of their 853 commands with `sch`, and no replay of the new version came near that limit.

The index is off by default because a history of ordinary size does not need it, as the last rows of the table show, and because it is a second copy of private conversations.

## Tool output is 98% of what a search reads

An agent's history records everything that passes through it. The history on the test machine takes 20.4 GB, or about 30 GB with the compressed files unpacked. The messages that people and agents wrote, with the reasoning that is stored as text, are 0.53 GB of that: 701,521 messages in 9,672 sessions. Most of the rest is the input and output of tools, which a search leaves out unless `--tools` is given, but still has to read past.

Three things made that slow:

- Codex compresses a session that has been idle for 7 days with [Zstandard](https://facebook.github.io/zstd/). Those files were unpacked and parsed whole, one at a time, in Python. That was about 90% of the time of `sch deadline`, and nearly all of its memory.
- The agents that keep sessions in a database had every row checked by a Python regular expression, which took up to 24 seconds for a list of alternatives.
- A single file that ripgrep could not read made `sch` read that whole batch of files again in Python.

## Changes to every search

- Compressed Codex sessions are unpacked and searched by ripgrep, line by line, and only lines that hold messages reach Python. For `deadline` they give the same 727 matches as before.
- Database rows are passed to ripgrep too. The search that took 24 seconds takes 5, with the same 1,270 matches.
- Files are searched in batches that grow until the matching lines of one reach 32 MB, instead of a fixed number of files. Large batches keep more cores busy, and memory is limited by what matches.

Comparing results between versions also showed matches that were wrong or missing, so these changed with it:

- The pattern has to match the text of a message. Before, it could match the names and metadata around it.
- `-n 20` gives the 20 newest messages by their own time. Before, it went by the time their file was last written, so an old message in a recently used session could push out a newer one.
- Messages typed while Claude Code is working are found. They are stored as a different kind of record, which was skipped.
- Claude Code's `api-request-blob` records, which repeat the messages of each request to the model, are shown only with `--tools`. They were 72% of its message text since October, and their messages are stored as ordinary records as well.

## The index is a text file per session

The index is in `~/.cache/search-history` (under `$XDG_CACHE_HOME` when that is set, and in `%LOCALAPPDATA%\search-history` on Windows), in a folder only its owner can open:

- `text/` has a text file for each session with one message per line, including reasoning and leaving out tool calls and their output.
- `index.db`, a [SQLite](https://www.sqlite.org/) database, records which session each file holds and how far its history has been read, and the time and role of each line.

A search first lists the history and compares each session's size and modification time with what the index recorded, which takes 0.2 to 0.3 seconds for 9,672 sessions, or a second and more when the machine is short of memory and has to read the folders from disk again. It reads what is new. Then ripgrep searches all the text files in one run and names the matching lines, and `sch` reads only the messages it prints. For `-n`, the 300 sessions that changed last are searched first, and the others only if those do not have enough matches. Nothing runs between searches.

A session that has grown is read on from where the last search stopped, if it is still the same file and the 1,024 bytes before that point have not changed. Otherwise it is read again from the start, so a message that was edited out, or a password that was masked, leaves the index too. A session that was deleted leaves the index at the next search of that agent. One kept in a database is read again when the agent has added to it or recorded a change to it.

Up to 16 processes share the work when much has to be read. After a terminal restart that resumed 77 Claude Code sessions, all of them were read again, 2 GB, which took about 2 seconds, and 8 on an overloaded machine. Other searches wait for that, for 20 seconds at most, and then scan the history instead.

`--tools` and `--file` search the history itself, since the index does not have that text. So does any search that cannot use the index, with a warning that says why: when another search needs more than 20 seconds to bring it up to date, when something has changed and a sandbox keeps `sch` from writing to the folder, or when a newer version made the index.

## A plain scan of the text beats a word index here

A full-text index usually looks words up instead of reading the text. Two measurements argue against one here.

First, most searches are not plain words. Of 2,929 searches that agents ran on the test machine, 34% were a plain word or phrase of three or more characters, 18% were alternatives such as `deadline|timeout`, 36% were other regular expressions, and 11% were shorter than three characters. An index of three-character sequences, the kind that supports searching for any part of a word, [cannot narrow a search](https://swtch.com/~rsc/regexp/regexp4.html) for fewer than three characters, and the one built into SQLite, FTS5, [finds nothing](https://www.sqlite.org/fts5.html#the_trigram_tokenizer) for them.

Second, there is almost no time left to save. ripgrep reads the 0.53 GB of text in 0.04 seconds. A whole search takes about half a second, most of it for starting Python, listing the sessions and reading the matches, which any index would need as well.

| Design | Patterns it answers | Size for 0.53 GB of messages | Time to build |
| --- | --- | --- | --- |
| Text files scanned by ripgrep (chosen) | all | 0.57 GB | 15 to 30 seconds on 16 cores, including reading the history, and 95 on an overloaded machine |
| SQLite FTS5 with three-character sequences | plain text of 3 or more characters | about 1.3 GB | about 170 seconds on one core, after reading the history |
| The same without positions, to pick sessions to scan | those with 3 fixed characters in a row | about 0.2 GB, and the text files | about 100 seconds on one core, after writing the text files |
| [DuckDB](https://duckdb.org/) column scan | regular expressions without lookaheads | about 0.8 GB | not measured |

The sizes and times of the last three rows are scaled up from samples of 100 to 124 MB. DuckDB would also be the first package `sch` depends on, at tens of megabytes. Text files need nothing that is not already there, and the same code searches them and the history, which is why the results agree.

[GitHub](https://github.blog/engineering/architecture-optimization/the-technology-behind-githubs-new-code-search/) and [Cursor](https://cursor.com/blog/fast-regex-search) built indexes of character sequences because reading all the text took too long: GitHub had 115 TB of code, and Cursor saw ripgrep take more than 15 seconds in very large repositories. The messages here would have to grow about tenfold before scanning them took as long as the rest of a search does now.

## The index is off by default

A setting that is on by default has to suit people who never read about it. This one would cost them something for little gain:

- An ordinary history is fast to scan. Claude Code [deletes sessions after 30 days](https://code.claude.com/docs/en/claude-directory.md) by default, and a search of 1.3 GB of its history took 0.33 seconds without the index and 0.15 with it.
- History holds whatever people and agents wrote, including secrets. A second copy, in a place they may not know about, should be their decision.
- Indexers that start by themselves have surprised people. [ctx](https://github.com/ctxrs/ctx), another search tool for agent history, indexes automatically, and has had reports of [an indexer left running after one search of an empty folder](https://github.com/ctxrs/ctx/issues/1124) and of [two 58 GB copies of an index of 26 GB of history](https://github.com/ctxrs/ctx/issues/1192). Both are closed.

It is a setting and not a package extra such as `search-clanker-history[ripgrep]`, because an extra can only add packages and the index needs none. A setting also takes effect without reinstalling and holds for every package that installs `sch`.

People find it in three ways: the README, `--help`, and a one-line tip after a scan that took more than 3 seconds. The tip is printed only in a terminal, so that an agent running `sch` is not prompted to make a copy of someone's history, and never again once `--index on` or `--index off` has been used.

## Tool output is not indexed

The index leaves out tool calls and their output, about ten times as much text as the messages. So searches with `--tools` are about as slow as before, and they are where most of the waiting is left: five of the 22 real searches used `--tools`, and they took 41 of the 72 seconds that all 22 took with the index on.

A trial showed that they can be made faster. The text of every entry was packed into 124 Zstandard files, each entry with the place of its line in the history and without embedded images. That took 0.9 GB, and 81 seconds on a busy machine. One run of ripgrep over the packs names the matching lines, which are then read from the history itself, and in seven searches the matches were those of a scan, apart from one inside an image.

| Search with `--tools` | Now | With packs |
| --- | --- | --- |
| Four searches for rare words with `-n` | 9.2, 9.3, 22.1 and 25.7 s | 4.6, 4.0, 4.0 and 4.5 s |
| A rare word, all matches | 18.5 s | 4.2 s |
| Two common words with `-n 10` | 7.5 and 7.1 s | 7.4 and 11.0 s |

Common words with `-n` gain nothing or get slower, because a scan already stops once it has the newest matches. One file for each session does not work: as plain text it comes to almost 5 GB, which takes 4 to 7 seconds to read from disk, and compressed it makes ripgrep start a program for each file.

The packs are not included. There were 8 such searches a day, which took 1.2 minutes in all. That is little to gain for a second copy of everything that tools printed, secrets included, and more code to keep right. That can change: the history has grown by about 5 GB a month since October, to 31 GB unpacked, and a search that reads all of it slows down with it.

## Reading limits a scan, and Python limits an indexed search

Two comparisons on the test machine, with the programs taking turns, show how much time is left to save:

- Without the index, `sch deadline` on the Claude Code and Codex history took 15 and 26 seconds, and ripgrep alone took 13 and 16 on the same files. Most of that is reading the history, so only a search of less text can be much faster.
- With the index, `sch deadline -n 20` takes 0.4 to 0.5 seconds, and ripgrep needs less than 0.1 of that. Listing the same folders, reading the same database table and searching the same text with `find`, the SQLite shell and ripgrep took 0.1 seconds in all. The rest is Python: starting it, and above all comparing 9,900 sessions with the index. Listing the agents' sessions in threads did not shorten that. A compiled program could.

## The results are the same as a scan's

`tests/test_same_results.py` repeats every search in the main tests with the index on and without ripgrep, and all three have to print the same. On the test machine, three more comparisons found no differences:

- For 67 patterns, 60 of them from real searches, parsing every line of 1 GB of Claude Code history gave the same 11,964 matches as the scan and as the index.
- The matches, their order and the messages around them were the same with and without the index for all 12 agents' real history.
- Through 1,267 rounds of random additions, edits and deletions in a small history, searches gave the same 88,000 matches with and without the index.

A test fails when code that decides what the index stores is changed, as a reminder to raise the index's version number. An index with a lower number is rebuilt at the next search.

## Limits

- If older text in a session is edited in place and the session then grows before the next search, the edit is not noticed as long as the last 1,024 bytes read before are unchanged. `sch --index on` rebuilds everything.
- On macOS and Windows one process builds the index instead of up to 16. For 1 GB of Claude Code history that takes about 11 seconds.
- Zero bytes and byte order marks are left out of the stored text.
- With or without the index, a few unusual patterns can miss messages: a negative lookaround such as `(?!...)` together with an anchor or a line break, `$` directly before `\n`, and a line break written as a code such as `\x0a`. None of 2,437 searches that agents ran used one.
