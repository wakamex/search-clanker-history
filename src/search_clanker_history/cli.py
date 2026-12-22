"""Search the session history of coding agents for keywords or patterns in messages.

Which agents a plain search covers depends on the installed wrapper packages and the saved default; see RELEASES.md.
Matching uses rg when available, falling back to pure Python otherwise.

Usage:
    sch "git-log-list"
    sch "git-log-list" --project scripts
    sch "git-log-list" --type user
    sch "git-log-list" -B 2 -A 2
    sch "make_key" --tools
    sch "harness behavior" --thinking
"""

import argparse
import concurrent.futures
import contextlib
import functools
import glob
import hashlib
import itertools
import json
import mmap
import multiprocessing
import os
import re
import shutil
import signal
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
from datetime import datetime, timedelta, timezone
from pathlib import Path


def _env_path(name, default):
    """A path from an environment variable; an unset or empty variable means the default."""
    return Path(os.environ.get(name) or default)


def _claude_roots():
    return [_env_path("CLAUDE_CONFIG_DIR", Path.home() / ".claude") / "projects"]


def _codex_roots():
    home = _env_path("CODEX_HOME", Path.home() / ".codex")
    return [home / "sessions", home / "archived_sessions"]


def _opencode_db():
    return _env_path("XDG_DATA_HOME", Path.home() / ".local" / "share") / "opencode" / "opencode.db"


def _hermes_db():
    return _env_path("HERMES_HOME", Path.home() / ".hermes") / "state.db"


def _zcode_db():
    return Path.home() / ".zcode" / "cli" / "db" / "db.sqlite"


def _gemini_dir():
    return _env_path("GEMINI_CLI_HOME", Path.home()) / ".gemini"


def _grok_dir():
    return _env_path("GROK_HOME", Path.home() / ".grok")


def _dsh_dir():
    return _env_path("DSH_HOME", Path.home() / ".dsh")


def _devin_db():
    # DEVIN_SESSIONS_DIR moves only the session database; XDG_DATA_HOME moves all of Devin's data.
    root = os.environ.get("DEVIN_SESSIONS_DIR") or _env_path("XDG_DATA_HOME", Path.home() / ".local" / "share") / "devin"
    return Path(root) / "cli" / "sessions.db"


def _cursor_dir():
    return Path.home() / ".cursor"


def _muse_dir():
    return _env_path("XDG_DATA_HOME", Path.home() / ".local" / "share") / "muse"


def _antigravity_dir():
    return Path.home() / ".gemini" / "antigravity-cli"


# Message kinds hidden unless asked for: --tools shows "tool", --thinking shows "thinking".
_OPTIONAL_KINDS = frozenset({"tool", "thinking"})


def _visible(kind, extra):
    return kind not in _OPTIONAL_KINDS or kind in extra


def _project_filter(include, exclude):
    """A test of a project name: it contains include and none of exclude, ignoring case; None if both are empty."""
    if not include and not exclude:
        return None
    include, exclude = (include or "").lower(), [e.lower() for e in exclude or []]
    return lambda project: include in project.lower() and not any(e in project.lower() for e in exclude)


def _in_session(sid, session):
    """Whether session id sid is the one --session names, by any prefix such as the 8 characters headers show."""
    return session is None or (sid or "").lower().startswith(session.lower())


_DIST_NAME = "search-clanker-history"


def _get_version():
    try:
        from importlib.metadata import version
        return version(_DIST_NAME)
    except Exception:
        pass
    # Fallback: read version from pyproject.toml + git hash
    base = "0.0.0"
    try:
        import tomllib
    except ImportError:
        try:
            import tomli as tomllib
        except ImportError:
            tomllib = None
    if tomllib:
        toml_path = Path(__file__).resolve().parent.parent.parent / "pyproject.toml"
        try:
            with open(toml_path, "rb") as f:
                base = tomllib.load(f).get("project", {}).get("version", base)
        except OSError:
            pass
    try:
        out = subprocess.run(
            ["git", "describe", "--tags", "--always"],
            capture_output=True, text=True, timeout=5,
            cwd=Path(__file__).parent,
        )
        if out.returncode == 0:
            desc = out.stdout.strip()
            # On a release tag (v0.1.0 or 0.1.0) → clean version
            if desc in (base, f"v{base}"):
                return base
            # Ahead of tag or no tags → append short hash
            short = desc.rsplit("-", 1)[-1].lstrip("g") if "-" in desc else desc
            return f"{base}+{short}"
    except Exception:
        pass
    return base


# Whether to emit ANSI escapes — resolved at startup
_use_color = True


def _init_color(force_no_color=False):
    """Set up color support. Call once at startup."""
    global _use_color

    if force_no_color or os.environ.get("NO_COLOR"):
        _use_color = False
        return

    if not sys.stdout.isatty():
        _use_color = False
        return

    # Enable ANSI/VT processing on Windows 10+
    if sys.platform == "win32":
        try:
            import ctypes
            kernel32 = ctypes.windll.kernel32
            # STD_OUTPUT_HANDLE = -11, ENABLE_VIRTUAL_TERMINAL_PROCESSING = 0x4
            handle = kernel32.GetStdHandle(-11)
            mode = ctypes.c_ulong()
            kernel32.GetConsoleMode(handle, ctypes.byref(mode))
            kernel32.SetConsoleMode(handle, mode.value | 0x4)
        except Exception:
            _use_color = False


def _sgr(code):
    """Return an ANSI SGR sequence if color is enabled, else empty string."""
    return f"\033[{code}m" if _use_color else ""


def DIM():
    return _sgr("2")


def BOLD_RED():
    return _sgr("1;31")


def CYAN():
    return _sgr("36")


def GREEN():
    return _sgr("32")


def YELLOW():
    return _sgr("33")


def RESET():
    return _sgr("0")


def extract_text(message_obj):
    """Extract readable text from a JSONL line's message content."""
    content = message_obj.get("content", "")
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        parts = []
        for block in content:
            btype = block.get("type", "")
            if btype == "text":
                parts.append(block.get("text", ""))
            elif btype == "tool_use":
                name = block.get("name", "")
                inp = block.get("input", {})
                if name in ("Bash", "Read", "Write", "Edit", "Glob", "Grep"):
                    detail = inp.get("command") or inp.get("file_path") or inp.get("pattern") or ""
                    if len(detail) > 120:
                        detail = detail[:120] + "..."
                    parts.append(f"[{name}: {detail}]")
                else:
                    parts.append(f"[{name}]")
            elif btype == "tool_result":
                result = block.get("content", "")
                if isinstance(result, str):
                    parts.append(result)
                elif isinstance(result, list):
                    for r in result:
                        if r.get("type") == "text":
                            parts.append(r.get("text", ""))
        return "\n".join(parts)
    return ""


# Claude Code user records that start no model turn: interrupt notices and slash-command records with
# their output. Lines marked isMeta (command caveats, expanded skill text, image notes) are the same.
_CLAUDE_HARNESS_PREFIXES = (
    "[Request interrupted by user", "<command-name>", "<command-message>",
    "<local-command-stdout>", "<local-command-stderr>", "<local-command-caveat>",
)


def classify_line(obj):
    """Return (type, role, text) for a parsed JSONL line, or None to skip.

    Records written by the harness rather than sent by the user or the agent are tool entries, so -t user
    keeps only the messages a user, another agent or a finished task sent.
    """
    entry = _classify_claude(obj)
    if entry and obj.get("type") == "api-request-blob":  # an API request's messages: injected context, and the conversation again
        return ("tool", *entry[1:])
    if entry and entry[1] == "user" and entry[0] == "user":
        content = (obj.get("message") or {}).get("content")
        carries_result = isinstance(content, list) and any(
            isinstance(b, dict) and b.get("type") == "tool_result" for b in content
        )  # a tool result with a reminder or note attached as text
        is_meta = obj.get("isMeta") or (obj.get("attachment") or {}).get("isMeta")
        if carries_result or is_meta or entry[2].lstrip().startswith(_CLAUDE_HARNESS_PREFIXES):
            return ("tool", "user", entry[2])
    return entry


def _classify_claude(obj):
    ltype = obj.get("type")
    if ltype in ("file-history-snapshot", "progress"):
        return None

    msg, attachment = obj.get("message", {}), obj.get("attachment") or {}
    if ltype == "attachment" and attachment.get("type") == "queued_command":  # a message sent while the agent was working
        ltype, msg = "user", {"role": "user", "content": attachment.get("prompt")}
    role = msg.get("role") or ltype

    # User lines with plain string content
    content = msg.get("content", "")
    if isinstance(content, str) and content and ltype == "user":
        return ("user", "user", content)

    if isinstance(content, list):
        if all(b.get("type") == "thinking" for b in content):
            text = "\n".join(b.get("thinking") or "" for b in content).strip()
            return ("thinking", role, text) if text else None

        content_types = {b.get("type") for b in content}
        is_tool = bool(content_types & {"tool_use", "tool_result"})
        has_text = "text" in content_types
        if is_tool and not has_text:
            return ("tool", role, extract_text(msg))
        elif has_text or is_tool:
            text = extract_text(msg)
            return (role if role in ("user", "assistant") else ltype, role, text)

    return None


def _valid_regex(pattern):
    """The pattern, or its text escaped when it is not a regex, so that an unbalanced bracket is searched as text."""
    try:
        re.compile(pattern)
        return pattern
    except re.error:
        return re.escape(pattern)


def _compile_ci(pattern, flags=0):
    return re.compile(_valid_regex(pattern), re.IGNORECASE | flags)


@functools.lru_cache(maxsize=None)
def _message_regex(pattern):
    """The pattern as every search applies it to a message's text: ignoring case, with `.` also matching line breaks."""
    return _compile_ci(pattern, re.DOTALL)


# The parts of a pattern that stand for one character or for a position: an escape, a character class, a quote,
# an anchor, or a dot (but not .* or .+, which match an escaped character as it is).
_PATTERN_ELEMENTS = re.compile(r'\\.|\[\^?\]?(?:\\.|[^\]\\])*\]|\.(?![*+])|["^$]', re.DOTALL)


def _json_form(element):
    """What a pattern element becomes in raw JSON, which writes a message's quotes, backslashes and line breaks as escapes.

    The result matches wherever the element can match the message, so a scan of raw lines finds every line whose
    text can match, and the text is checked afterwards. Positions go: a message starts and ends inside its line,
    and the n of an escaped line break touches the word after it.
    """
    if element in (r"\b", r"\B", r"\A", r"\Z", "^", "$"):
        return ""
    if element == r"\n":
        return r"(?:\\n)"  # rg refuses a pattern with a real line break
    try:
        escaped = any(re.fullmatch(element, char, re.DOTALL) for char in '"\\\n\r\t')
    except re.error:  # part of a longer escape, such as \x22 or a group reference
        return element
    return rf"(?:{element}|\\[!-~])" if escaped else element


def _rewrite_pattern(pattern, form):
    """The pattern as a valid regex, with form(element) in place of each of its _PATTERN_ELEMENTS."""
    pattern = _valid_regex(pattern)
    if "(?!" in pattern or "(?<!" in pattern:
        return pattern  # loosening what must not match would lose matches
    rewritten = _PATTERN_ELEMENTS.sub(lambda m: form(m[0]), pattern)
    try:
        re.compile(rewritten)
        return rewritten
    except re.error:
        return pattern


def _json_pattern(pattern):
    """A regex that matches a raw JSON line wherever the pattern can match the message in it."""
    return _rewrite_pattern(pattern, _json_form)


def highlight_pattern(text, regex):
    """Highlight the regex's matches in text with bold red."""
    return regex.sub(lambda m: f"{BOLD_RED()}{m.group(0)}{RESET()}" if m.group(0) else "", text)


def truncate_around_match(text, regex, context_chars):
    """Truncate text to show context_chars around the regex's first match."""
    if context_chars <= 0:
        return text
    m = regex.search(text)
    if not m:
        return text[:context_chars * 2] + ("..." if len(text) > context_chars * 2 else "")
    start = max(0, m.start() - context_chars)
    end = min(len(text), m.end() + context_chars)
    result = ""
    if start > 0:
        result += "..."
    result += text[start:end]
    if end < len(text):
        result += "..."
    return result


def parse_session_info(filepath):
    """Extract project name and session ID from filepath."""
    parts = Path(filepath).parts
    project = ""
    session_id = ""
    for i, p in enumerate(parts):
        if p == "projects" and i + 1 < len(parts):
            project = parts[i + 1]
            if i + 2 < len(parts):
                session_id = Path(parts[i + 2]).stem
            break
    return project, session_id


_REL_TIME_RE = re.compile(r"^(\d+)\s*([mhdw])$")


def _parse_time_arg(s):
    """Parse --since/--until value: relative (30m/2h/1d/1w) or ISO 8601. Returns aware UTC datetime."""
    s = s.strip()
    m = _REL_TIME_RE.match(s)
    if m:
        n, unit = int(m.group(1)), m.group(2)
        delta = {
            "m": timedelta(minutes=n),
            "h": timedelta(hours=n),
            "d": timedelta(days=n),
            "w": timedelta(weeks=n),
        }[unit]
        return datetime.now(timezone.utc) - delta
    iso = s[:-1] + "+00:00" if s.endswith("Z") else s
    try:
        dt = datetime.fromisoformat(iso)
    except ValueError as e:
        raise argparse.ArgumentTypeError(
            f"invalid time {s!r}: use ISO 8601 (e.g. 2026-04-01) or relative (30m, 2h, 1d, 1w)"
        ) from e
    if dt.tzinfo is None:
        dt = dt.astimezone()  # interpret naive input as local time
    return dt.astimezone(timezone.utc)


def _parse_iso_ts(ts):
    """Parse a JSONL timestamp string to aware UTC datetime, or None."""
    if not ts:
        return None
    iso = ts[:-1] + "+00:00" if ts.endswith("Z") else ts
    try:
        return datetime.fromisoformat(iso).astimezone(timezone.utc)
    except ValueError:
        return None


def _list_files(roots, since=None, suffix=".jsonl"):
    """[(mtime, path, size)] of the session files under the roots, oldest first, leaving out subagents/ folders.

    With `since` (aware UTC datetime), files last modified before it are left out: every line in them is older.
    """
    since_ts = since.timestamp() if since else float("-inf")
    files, folders = [], [str(root) for root in roots]
    while folders:
        try:
            with os.scandir(folders.pop()) as entries:
                for entry in entries:
                    if entry.is_dir(follow_symlinks=False):
                        if entry.name != "subagents":
                            folders.append(entry.path)
                    elif entry.name.endswith(suffix):
                        files.append(entry)
        except OSError:
            continue
    return _stat_files(files, since_ts)


def _stat_files(files, since_ts=float("-inf")):
    """[(mtime, path, size)], oldest first, for directory entries or Paths; one that has just been removed is left out."""
    found = []
    for f in files:
        try:
            stat = f.stat()
        except OSError:
            continue
        if stat.st_mtime >= since_ts:
            found.append((stat.st_mtime, os.fspath(f), stat.st_size))
    return sorted(found)


@contextlib.contextmanager
def _open_session(path):
    """A session file's bytes as a stream, decompressed for .zst and .zstd files."""
    path = os.fspath(path)
    if not path.endswith((".zst", ".zstd")):
        with open(path, "rb") as f:
            yield f
        return
    try:
        from compression import zstd  # Python 3.14
    except ImportError:
        if not shutil.which("zstd"):
            raise OSError("reading Zstandard-compressed sessions needs Python 3.14 or the zstd command")
        cmd = ["zstd", "-dcq", "--", path]
        with subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, bufsize=1 << 20) as proc:
            yield proc.stdout  # a reader that stops early closes the pipe, which ends zstd
        return
    with zstd.open(path, "rb") as f:
        yield f


@contextlib.contextmanager
def _file_buffer(path):
    """A session file's bytes in one searchable buffer: mapped, or decompressed into memory."""
    with _open_session(path) as f:
        if path.endswith((".zst", ".zstd")) or not os.path.getsize(path):
            yield f.read()
        else:
            with mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as mapped:
                yield mapped


def _mmap_extract_lines(mm, size, match_positions):
    """(line_offset, line_bytes) for each line that one of the ascending (start, end) positions touches, once."""
    results, at = [], 0
    for start, end in match_positions:
        at = max(at, mm.rfind(b"\n", 0, start) + 1)
        while at < max(end, start + 1):  # [^x] and \s also match the line break between two records
            line_end = mm.find(b"\n", at)
            if line_end == -1:
                line_end = size
            results.append((at, bytes(mm[at:line_end])))
            at = line_end + 1
    return results


def _hyperscan_db(pattern_str):
    """A compiled hyperscan database for the pattern, or None when hyperscan is missing or rejects it."""
    try:
        import hyperscan as hs
    except ImportError:
        return None
    db = hs.Database()
    try:
        db.compile(
            expressions=[pattern_str.encode("utf-8", errors="replace")],
            flags=[hs.HS_FLAG_CASELESS | hs.HS_FLAG_SOM_LEFTMOST | hs.HS_FLAG_MULTILINE],
        )
    except hs.error:
        return None  # for example a lookahead, which hyperscan does not support
    return db


def _search_file_hs(args):
    """Search a single file using hyperscan. Runs in a worker process."""
    fpath, pattern_str = args
    db = _hyperscan_db(pattern_str)

    positions = []

    def on_match(id, start, end, flags, context):
        positions.append((start, end))

    try:
        with _file_buffer(fpath) as buffer:
            db.scan(bytes(buffer), match_event_handler=on_match)
            return [(fpath, *line) for line in _mmap_extract_lines(buffer, len(buffer), positions)]
    except OSError:
        return []


def _search_file_re(args):
    """Search a single file using re. Runs in a worker process."""
    fpath, pattern_str = args
    regex_b = re.compile(pattern_str.encode("utf-8", errors="replace"), re.IGNORECASE | re.MULTILINE)
    try:
        with _file_buffer(fpath) as buffer:
            positions, pos = [], 0
            while (m := regex_b.search(buffer, pos)) is not None:
                positions.append((m.start(), m.end()))
                line_end = buffer.find(b"\n", max(m.start(), m.end() - 1))  # the match may end with the line break
                if line_end == -1:
                    break
                pos = line_end + 1  # one match per line is enough to keep it
            return [(fpath, *line) for line in _mmap_extract_lines(buffer, len(buffer), positions)]
    except OSError:
        return []


def _has_hyperscan():
    try:
        import hyperscan  # noqa: F401
        return True
    except ImportError:
        return False


def _scan_python(pattern, paths):
    """Python fallback: hyperscan if installed and it accepts the pattern, else mmap+re. Both multiprocessed."""
    use_hs = _hyperscan_db(pattern) is not None
    worker_fn = _search_file_hs if use_hs else _search_file_re
    if not _has_hyperscan():
        print(
            f"{DIM()}(tip: pip install hyperscan for ~4x faster searches){RESET()}",
            file=sys.stderr,
        )

    work = [(p, pattern) for p in paths]
    workers = min(os.cpu_count() or 1, len(paths))
    # Workers must unpickle worker_fn by module name; only forked workers inherit the entry point's
    # path-loaded module, so other start methods search serially.
    if workers <= 1 or multiprocessing.get_start_method() != "fork":
        for w in work:
            yield from worker_fn(w)
    else:
        # A caller that stops early, such as -n or --after, closes this generator; the files not yet
        # searched are then dropped instead of searched for nobody.
        pool = concurrent.futures.ProcessPoolExecutor(max_workers=workers)
        try:
            for file_matches in pool.map(worker_fn, work, chunksize=4):
                yield from file_matches
        finally:
            pool.shutdown(wait=True, cancel_futures=True)


def _find_rg():
    """Path to rg: PATH first, then the binary the optional `ripgrep` package installs beside Python."""
    found = shutil.which("rg")
    if found:
        return found
    bundled = Path(sys.executable).parent / ("rg.exe" if sys.platform == "win32" else "rg")
    return str(bundled) if bundled.is_file() else None


# rg output with -H -b: path:byte_offset:line. Paths never contain ':' in practice.
_RG_LINE_RE = re.compile(rb"^(.+?):(\d+):")


@functools.lru_cache(maxsize=None)
def _rg_accepts(pattern):
    """Whether ripgrep is here and takes the pattern; it has no lookarounds or backreferences, which Python's re has."""
    if not _find_rg():
        return False
    try:
        tried = subprocess.run([*_rg_command(), "-q", "-e", pattern, "-"], input=b"", capture_output=True)
    except OSError:
        return False
    return tried.returncode != 2


def _rg_command():
    """rg, ignoring case and its configuration file, whose settings could hide or cut lines."""
    return [_find_rg(), "--no-config", "-i"]


def _scan_rg(pattern, paths, keep=None, line_prefix=None):
    """Stream (path, line_offset, line_bytes) from rg without buffering its output.

    `line_prefix` is a regex for the start of the lines worth reading; rg then skips every
    other line itself instead of shipping it to Python. `keep(raw_output_line)` drops
    further lines before any other work.
    """
    cmd = [*_rg_command(), "--no-heading", "-H", "-b"]
    if any(path.endswith(".zst") for path in paths):
        cmd.append("-z")  # rg decompresses with the zstd command
    if line_prefix:
        pattern = f"{line_prefix}.*(?:{pattern})"
    cmd += ["-e", pattern, "--", *paths]
    proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    try:
        for raw in proc.stdout:
            if keep is not None and not keep(raw):
                continue
            m = _RG_LINE_RE.match(raw, 0, 4096)
            if m:
                yield os.fsdecode(m.group(1)), int(m.group(2)), raw[m.end():].removesuffix(b"\n")
    finally:
        proc.kill()
        proc.stdout.close()
        proc.wait()


def _scan(pattern, paths, keep=None, line_prefix=None):
    """Yield (path, line_offset, line_bytes) for lines matching a valid regex. Prefers rg, then hyperscan, then mmap+re."""
    unread = paths
    if _rg_accepts(pattern):
        zstd = shutil.which("zstd")  # rg reads .zst files through this command
        by_rg = [path for path in paths if zstd or not path.endswith(".zst")]
        try:
            if by_rg:
                yield from _scan_rg(pattern, by_rg, keep, line_prefix)
            unread = [path for path in paths if not zstd and path.endswith(".zst")]
        except OSError:  # such as a command line too long for the system
            pass
    if unread:
        yield from _scan_python(pattern, unread)


# --- Codex rollout files --------------------------------------------------

_CODEX_INJECTED_PREFIXES = ("# AGENTS.md instructions", "<environment_context>")


def _codex_content_text(content):
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return "\n".join(
            b.get("text", "") for b in content if isinstance(b, dict) and b.get("text")
        )
    return ""


def classify_codex_line(obj):
    """Return (type, role, text) for a parsed Codex rollout line, or None to skip."""
    if obj.get("type") != "response_item":
        return None
    p = obj.get("payload", {})
    ptype = p.get("type")
    if ptype == "message":
        role = p.get("role")
        if role not in ("user", "assistant"):
            return None
        text = _codex_content_text(p.get("content"))
        if not text or (role == "user" and text.startswith(_CODEX_INJECTED_PREFIXES)):
            return None
        return (role, role, text)
    if ptype == "reasoning":
        parts = [*(p.get("summary") or []), *(p.get("content") or [])]
        text = "\n".join(b.get("text", "") for b in parts if isinstance(b, dict)).strip()
        return ("thinking", "assistant", text) if text else None
    if ptype in ("function_call", "custom_tool_call"):
        detail = p.get("arguments") or p.get("input") or ""
        if not isinstance(detail, str):
            detail = json.dumps(detail)
        if len(detail) > 120:
            detail = detail[:120] + "..."
        return ("tool", "assistant", f"[{p.get('name', '')}: {detail}]")
    if ptype in ("function_call_output", "custom_tool_call_output"):
        out = p.get("output", "")
        return ("tool", "tool", out if isinstance(out, str) else _codex_content_text(out) or json.dumps(out))
    return None


_codex_cwd_cache = {}
_CODEX_CWD_RE = re.compile(rb'"cwd"\s*:\s*("(?:[^"\\]|\\.)*")')


def _codex_session_info(filepath):
    """Project (cwd with / replaced by -, like Claude's directory names) and session id."""
    project = _codex_cwd_cache.get(filepath)
    if project is None:
        project = ""
        try:
            with _open_session(filepath) as f:
                meta = json.loads(f.readline())
            project = (meta.get("payload", {}).get("cwd") or "").replace("/", "-")
        except (OSError, ValueError):
            pass
        _codex_cwd_cache[filepath] = project
    return project, Path(filepath.removesuffix(".zst")).stem[-36:]


def _read_codex_projects(paths):
    """Read the projects of many compressed rollouts at once: one rg run takes a tenth of the time of one zstd per file."""
    paths = [path for path in paths if path.endswith(".zst") and path not in _codex_cwd_cache]
    if not (paths and _find_rg() and shutil.which("zstd")):
        return
    cmd = [*_rg_command(), "-z", "-m1", "-o", "--no-heading", "-H", "--no-messages", "-e", _CODEX_CWD_RE.pattern.decode(), "--"]
    for i in range(0, len(paths), 1000):  # stay under the argument length limit
        for line in subprocess.run(cmd + paths[i:i + 1000], capture_output=True).stdout.splitlines():
            path, _, member = line.partition(b".jsonl.zst:")
            if found := _CODEX_CWD_RE.match(member):
                _codex_cwd_cache[os.fsdecode(path) + ".jsonl.zst"] = json.loads(found[1]).replace("/", "-")


# --- Hits -------------------------------------------------------------------


_EPOCH = datetime.fromtimestamp(0, timezone.utc)


class Hit:
    """One matching message, normalized across agents.

    context(before, after, extra) returns (before_entries, after_entries), each a list of
    (type, role, text) tuples. Tool and thinking entries count toward before and after only
    when their kind is in the set extra.
    """

    def __init__(self, source, project, session, dt, kind, role, text, context):
        self.source = source
        self.project = project
        self.session = session
        self.dt = dt
        self.kind = kind
        self.role = role
        self.text = text
        self.context = context

    @property
    def timestamp(self):
        return self.dt.astimezone().strftime("%Y-%m-%d %H:%M") if self.dt else ""  # local time, as --since reads it


# Lines read on each side of a match while looking for context messages, so a long run of
# tool traffic cannot turn one -A or -B into a read of the whole session.
_CONTEXT_SCAN_LINES = 1000


def _lines_after(f, offset):
    """The lines following the line that starts at `offset`, in file order."""
    f.seek(offset)
    f.readline()
    return iter(f.readline, b"")


def _lines_before(f, offset):
    """The lines preceding `offset`, nearest first, read backward in chunks."""
    pos, head = offset, b""
    while pos > 0:
        step = min(1 << 16, pos)
        pos -= step
        f.seek(pos)
        lines = (f.read(step) + head).split(b"\n")
        head = lines[0]  # may be the tail of a line that starts earlier
        yield from reversed(lines[1:])
    yield head


def _context_entries(beside, lines, n, classify, keep, extra, backward=False):
    """The n messages nearest to a match that the search would show: from `beside`, on the match's own line, then from `lines`."""
    def nearest_first():
        yield from reversed(beside) if backward else beside
        for raw in itertools.islice(lines, _CONTEXT_SCAN_LINES):
            if keep(raw, extra):
                messages = _line_messages(raw, classify)[1]
                yield from reversed(messages) if backward else messages

    return [m[1:] for m in itertools.islice((m for m in nearest_first() if _visible(m[1], extra)), max(n, 0))]


@functools.lru_cache(maxsize=2)
def _unpacked(path):
    """A temporary file with a compressed session's content, for reading around an offset."""
    f = tempfile.TemporaryFile()
    with _open_session(path) as packed:
        shutil.copyfileobj(packed, f, 1 << 20)
    return f


def _jsonl_context(filepath, offset, messages, i, before, after, classify, keep, extra):
    """The messages around the i-th of the messages on the line at `offset`."""
    try:
        with contextlib.nullcontext(_unpacked(filepath)) if filepath.endswith(".zst") else open(filepath, "rb") as f:
            earlier = _context_entries(messages[:i], _lines_before(f, offset), before, classify, keep, extra, backward=True)
            later = _context_entries(messages[i + 1:], _lines_after(f, offset), after, classify, keep, extra)
    except OSError:
        return [], []
    return earlier[::-1], later


def _line_messages(line, classify):
    """(the parsed line, [(dt, type, role, text)]): one line can hold several messages, such as an agy reply with its thinking."""
    try:
        obj = json.loads(line)
        info = classify(obj)
    except (ValueError, TypeError, AttributeError):
        return {}, []
    if not info:
        return obj, []
    dt = _parse_iso_ts(obj.get("timestamp") or obj.get("created_at") or "")
    return obj, [(dt, *entry) for entry in (info if isinstance(info, list) else [info])]


# Cheap byte-level checks that drop lines classify would discard as tool traffic, so the
# (often huge) tool results are never decoded or parsed unless --tools asks for them.
# `extra` is the set of optional kinds the search shows.
def _type_markers(*names):
    """Byte forms of `"type":"name"` members, compact and spaced, for each name."""
    return tuple(f'"type":{sp}"{n}"'.encode() for n in names for sp in ("", " "))


_TEXT, _TOOL = _type_markers("text"), _type_markers("tool_result", "tool_use")
_MESSAGE, _REASONING = _type_markers("message"), _type_markers("reasoning")


def _has_any(line, markers):
    return any(m in line for m in markers)


_CLAUDE_REQUEST = _type_markers("api-request-blob")


def _keep_claude(line, extra):
    if "tool" in extra:
        return True
    # The type of these comes first, but rg's output has the file's path before it.
    return not _has_any(line[:4096], _CLAUDE_REQUEST) and (_has_any(line, _TEXT) or not _has_any(line, _TOOL))


# Codex message lines start `{"timestamp":...,("ordinal":N,)"type":"response_item","payload":{"type":"message"`;
# unlike a lookahead, this anchored regex keeps rg on its fast path. It matches a superset of the lines
# classify_codex_line accepts (it also matches developer messages).
_CODEX_MESSAGE_PREFIX = (
    r'^\{\s*"timestamp"\s*:\s*"[^"]*"\s*,\s*(?:"ordinal"\s*:\s*[0-9]+\s*,\s*)?'
    r'"type"\s*:\s*"response_item"\s*,\s*"payload"\s*:\s*\{\s*"type"\s*:\s*"message"'
)
_CODEX_MESSAGE_OR_REASONING_PREFIX = _CODEX_MESSAGE_PREFIX[:-len('"message"')] + '"(?:message|reasoning)"'


def _keep_codex(line, extra):
    if "tool" in extra:
        return True
    return _has_any(line, _MESSAGE) or ("thinking" in extra and _has_any(line, _REASONING))


# Bytes of history per scan, counting a compressed file as what it unpacks to. The first is small, so that a plain
# search prints its first results soon and one for the newest matches can stop early. Each scan has to wait for its
# largest file, so the next takes in twice as much, or eight times as much after one that matched nothing. They stop
# growing when the lines that matched, which are held in memory, come to _BATCH_MATCHES.
_BATCH_FIRST, _BATCH_NEWEST_FIRST = 512 << 20, 64 << 20
_BATCH_MATCHES = 32 << 20
_BATCH_FILES = 4096  # paths passed to one rg run
_ZST_RATIO = 4


def _scan_hits(files, pattern, read, newest_first, keep=None, line_prefix=None):
    """Hits from files that hold one record per line: file by file in the order given, or the newest message first.

    files is [(mtime, path, size)], oldest first, and read(path, offset, line) gives the hits on a matching line.
    """
    files = files[::-1] if newest_first else files

    def batches():
        limit, i = _BATCH_NEWEST_FIRST if newest_first else _BATCH_FIRST, 0
        while i < len(files):
            rank, taken = {}, 0
            while i < len(files) and len(rank) < _BATCH_FILES and taken < limit:
                _, path, size = files[i]
                rank[path] = len(rank)
                taken += size * (_ZST_RATIO if path.endswith(".zst") else 1)
                i += 1
            lines = sorted((rank[path], offset, path, line) for path, offset, line in _scan(pattern, list(rank), keep, line_prefix))
            if sum(len(line) for *_, line in lines) < _BATCH_MATCHES:
                limit *= 2 if lines else 8
            yield (hit for _, offset, path, line in lines for hit in read(path, offset, line)), files[i][0] if i < len(files) else None

    if newest_first:
        yield from _newest_first(batches())
    else:
        for hits, _ in batches():
            yield from hits


def _newest_first(batches, key=lambda hit: (_hit_time(hit).timestamp(),)):
    """The hits of files read newest first, ordered by message time, newest first.

    batches gives (hits, mtime of the newest file not yet read, or None). A recently modified file can hold old
    messages, so a hit waits until every unread file was last modified before it. key(hit) starts with its time.
    """
    waiting = []
    for hits, unread in batches:
        waiting = sorted([*waiting, *hits], key=key)
        while waiting and (unread is None or key(waiting[-1])[0] >= unread):
            yield waiting.pop()


def _hit_time(hit):
    return hit.dt or _EPOCH


def _tool_inputs(obj):
    """The full inputs of the tool calls in one parsed Claude, Codex or agy line; the messages made from them shorten them."""
    blocks, payload = (obj.get("message") or {}).get("content"), obj.get("payload") or {}
    inputs = [b.get("input") for b in blocks if isinstance(b, dict)] if isinstance(blocks, list) else []
    try:
        inputs.append(json.loads(payload.get("arguments") or "null"))  # Codex keeps these as JSON text
    except (TypeError, ValueError):
        inputs.append(payload.get("arguments"))
    return [*inputs, payload.get("input"), *(c.get("args") for c in obj.get("tool_calls") or [] if isinstance(c, dict))]


def _strings(value):
    """Every string inside a parsed JSON value."""
    if isinstance(value, str):
        yield value
    elif isinstance(value, (dict, list)):
        for item in value.values() if isinstance(value, dict) else value:
            yield from _strings(item)


def _jsonl_hits(
    source, files, pattern, classify, session_info, project_filter, keep, newest_first, extra, line_prefix=None, session=None,
):
    """Hits from JSON Lines session files, given as [(mtime, path, size)], oldest first."""
    if project_filter:
        files = [f for f in files if project_filter(session_info(f[1])[0])]
    if session:
        files = [f for f in files if _in_session(session_info(f[1])[1], session)]
    regex = _message_regex(pattern)

    def read(path, offset, line):
        if not keep(line, extra):
            return
        obj, messages = _line_messages(line, classify)
        in_tool_input = "tool" in extra and any(regex.search(s) for s in _strings(_tool_inputs(obj)))
        for i, (dt, kind, role, text) in enumerate(messages):
            if regex.search(text) or (in_tool_input and (kind == "tool" or len(messages) == 1)):
                yield Hit(
                    source, *session_info(path), dt, kind, role, text,
                    lambda b, a, x, i=i: _jsonl_context(path, offset, messages, i, b, a, classify, keep, x),
                )

    yield from _scan_hits(
        files, _json_pattern(pattern), read, newest_first, lambda raw: keep(raw, extra),
        None if "tool" in extra else line_prefix,
    )


def _claude_files(since=None, session=None):
    if session:  # find its file by name instead of listing the whole history
        return _stat_files(
            (path for root in _claude_roots() for path in root.glob(f"*/{glob.escape(session.lower())}*.jsonl")),
            since.timestamp() if since else float("-inf"),
        )
    return _list_files(_claude_roots(), since)


def claude_hits(pattern, project_filter, since, newest_first=False, extra=frozenset(), session=None):
    yield from _jsonl_hits(
        "claude", _claude_files(since, session), pattern, classify_line, parse_session_info,
        project_filter, _keep_claude, newest_first, extra, session=session,
    )


def _codex_files(since=None):
    """The rollouts. Codex compresses one untouched for 7 days to .jsonl.zst with the same records, and writes a
    plain .jsonl again when its session resumes, so a compressed file with a plain twin is left out."""
    files = _list_files(_codex_roots(), since, (".jsonl", ".jsonl.zst"))
    plain = {path for _, path, _ in files if path.endswith(".jsonl")}
    return [f for f in files if f[1] in plain or f[1].removesuffix(".zst") not in plain]


def _unpackable(source, files):
    """The [(mtime, path, size)] files without the compressed ones, and a warning, where nothing here can decompress them."""
    if shutil.which("zstd") or sys.version_info >= (3, 14):
        return files
    readable = [f for f in files if not f[1].endswith((".zst", ".zstd"))]
    if len(readable) < len(files):
        _warn(f"{len(files) - len(readable):,} compressed {SOURCES[source][2]} sessions were not searched; install the zstd command to read them")
    return readable


def codex_hits(pattern, project_filter, since, newest_first=False, extra=frozenset(), session=None):
    files = _unpackable("codex", _codex_files(since))
    if project_filter:
        _read_codex_projects([path for _, path, _ in files])
    yield from _jsonl_hits(
        "codex", files, pattern, classify_codex_line, _codex_session_info, project_filter, _keep_codex, newest_first, extra,
        line_prefix=_CODEX_MESSAGE_OR_REASONING_PREFIX if "thinking" in extra else _CODEX_MESSAGE_PREFIX, session=session,
    )


# --- Chat log files ----------------------------------------------------------

# A text chat log line: `YYYY-MM-DD HH:MM SENDER: TEXT`, with line breaks inside a message written as ⏎.
_CHAT_LINE_RE = re.compile(r"^(\d{4}-\d{2}-\d{2} \d{2}:\d{2}) ([^:\n]+): ?(.*)$")


def _chat_time(value):
    """Aware datetime in the file's own offset; times without one are local time."""
    try:
        dt = datetime.fromisoformat(value[:-1] + "+00:00" if value.endswith("Z") else value)
    except (TypeError, ValueError):
        return None
    return dt if dt.tzinfo else dt.astimezone()


def _chat_messages(path):
    """[(line, dt, sender, text)] for a chat log.

    `.jsonl` files hold one object per line with `sent`, `sender` and `text`. Other files hold
    one message per line as `YYYY-MM-DD HH:MM SENDER: TEXT`; a line without that prefix
    continues the message before it.
    """
    messages = []
    with open(path, encoding="utf-8", errors="replace") as f:
        for n, line in enumerate(f, 1):
            line = line.rstrip("\r\n")
            if path.suffix == ".jsonl":
                try:
                    obj = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if isinstance(obj, dict) and isinstance(obj.get("text"), str):
                    messages.append((n, _chat_time(obj.get("sent")), str(obj.get("sender") or "?"), obj["text"]))
                continue
            m = _CHAT_LINE_RE.match(line)
            if m:
                messages.append((n, _chat_time(m.group(1)), m.group(2), m.group(3).replace("\u23ce", "\n")))
            elif messages and line:
                n0, dt, sender, text = messages[-1]
                messages[-1] = (n0, dt, sender, f"{text}\n{line}")
    return messages


def file_hits(path, pattern, project_filter, newest_first=False):
    """Hits from one chat log. The sender is part of the searched text, as `SENDER: TEXT`."""
    if project_filter and not project_filter(path.name):
        return
    regex = _compile_ci(pattern)
    entries = [(n, dt, f"{sender}: {text}") for n, dt, sender, text in _chat_messages(path)]
    hits = []
    for i, (n, dt, text) in enumerate(entries):
        if regex.search(text):

            def context(b, a, extra, i=i):
                earlier = [("chat", None, e[2]) for e in entries[max(0, i - b):i]] if b > 0 else []
                return earlier, [("chat", None, e[2]) for e in entries[i + 1:i + 1 + max(a, 0)]]

            hits.append(Hit("file", path.name, str(n), dt, "chat", None, text, context))
    if newest_first:
        hits.reverse()
    yield from hits


# --- SQLite-backed agents (OpenCode, Hermes) ----------------------------------


def _open_db(path):
    return sqlite3.connect(f"file:{path}?mode=ro", uri=True)


def _mentioning(rows, pattern):
    """The keys of the rows whose text the pattern can match; rows gives (key, JSON or plain text as bytes)."""
    rows = ((key, text.replace(b"\n", b"\\n")) for key, text in rows if text)  # each on one line, as JSON writes it
    if not _rg_accepts(_json_pattern(pattern)):
        mentions = _mentions(pattern)
        return {key for key, text in rows if mentions(text)}
    keys = []
    cmd = [*_rg_command(), "-a", "-n", "-M", "1", "-e", _json_pattern(pattern), "-"]  # -M 1 leaves a line's text out
    with (
        concurrent.futures.ThreadPoolExecutor(1) as thread,  # rg would wait for its output to be read before reading more
        subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as rg,
    ):
        found = thread.submit(rg.stdout.readlines)
        try:
            for key, text in rows:
                keys.append(key)
                rg.stdin.write(text + b"\n")
        finally:
            rg.stdin.close()
        return {keys[int(line.split(b":", 1)[0]) - 1] for line in found.result()}


def _db_hits(source, db_path, pattern, project_filter, since, text_sql, load_session, newest_first, session=None):
    """Shared driver: find candidate sessions, normalize each, yield matching entries.

    text_sql selects the session id and stored text of every row, or is a function of the connection
    that returns that SQL. load_session(conn, sid) returns (project, [(dt, type, role, text)]).
    """
    if not _stat_files([db_path, Path(f"{db_path}-wal")], since.timestamp() if since else float("-inf")):
        return  # not there, or last written before `since`
    try:
        conn = _open_db(db_path)
        rows = conn.execute(text_sql(conn) if callable(text_sql) else text_sql)
        sessions = sorted(_mentioning((row for row in rows if _in_session(row[0], session)), pattern))
    except sqlite3.Error as e:
        print(f"warning: cannot read {source} history at {db_path}: {e}", file=sys.stderr)
        return
    regex = _message_regex(pattern)
    hits = []
    with conn:
        for sid in sessions:
            project, entries = load_session(conn, sid)
            if project_filter and not project_filter(project):
                continue
            hits.extend(_entry_hits(source, project, sid, entries, regex))
    hits.sort(key=lambda h: h.dt or _EPOCH, reverse=newest_first)
    yield from hits


def _entry_hits(source, project, sid, entries, regex):
    """Hits for the entries [(dt, type, role, text)] of one loaded session that match regex."""
    for i, (dt, kind, role, text) in enumerate(entries):
        if not regex.search(text):
            continue

        def context(b, a, extra, i=i):
            earlier = [e[1:] for e in entries[:i] if _visible(e[1], extra)]
            later = [e[1:] for e in entries[i + 1:] if _visible(e[1], extra)]
            return earlier[-b:] if b > 0 else [], later[:max(a, 0)]

        yield Hit(source, project, sid, dt, kind, role, text, context)


def _from_epoch(value, divisor=1):
    try:
        return datetime.fromtimestamp(float(value) / divisor, timezone.utc)
    except (TypeError, ValueError, OverflowError, OSError):
        return None


def _tool_text(name, detail, output=""):
    if not isinstance(detail, str):
        detail = json.dumps(detail)
    if len(detail) > 120:
        detail = detail[:120] + "..."
    text = f"[{name}: {detail}]"
    return f"{text}\n{output}" if output else text


def _opencode_load(conn, sid):
    row = conn.execute("SELECT directory FROM session WHERE id = ?", (sid,)).fetchone()
    project = (row[0] if row else "").replace("/", "-")
    entries = []
    rows = conn.execute(
        "SELECT m.data, p.data, p.time_created FROM part p JOIN message m ON m.id = p.message_id "
        "WHERE p.session_id = ? ORDER BY p.time_created, p.id",
        (sid,),
    )
    for mdata, pdata, created in rows:
        try:
            role = json.loads(mdata).get("role")
            part = json.loads(pdata)
        except json.JSONDecodeError:
            continue
        dt = _from_epoch(created, 1000)
        if part.get("type") == "text" and role in ("user", "assistant") and part.get("text"):
            entries.append((dt, role, role, part["text"]))
        elif part.get("type") == "reasoning" and part.get("text"):
            entries.append((dt, "thinking", "assistant", part["text"]))
        elif part.get("type") == "tool":
            state = part.get("state", {})
            output = state.get("output") or ""
            entries.append((dt, "tool", "assistant", _tool_text(
                part.get("tool", ""), state.get("input", ""), output if isinstance(output, str) else json.dumps(output),
            )))
    return project, entries


def opencode_hits(pattern, project_filter, since, newest_first=False, extra=frozenset(), session=None):
    yield from _db_hits(
        "opencode", _opencode_db(), pattern, project_filter, since,
        "SELECT session_id, CAST(data AS BLOB) FROM part", _opencode_load, newest_first, session,
    )


def zcode_hits(pattern, project_filter, since, newest_first=False, extra=frozenset(), session=None):
    # Zcode keeps its sessions in OpenCode's schema.
    yield from _db_hits(
        "zcode", _zcode_db(), pattern, project_filter, since,
        "SELECT session_id, CAST(data AS BLOB) FROM part", _opencode_load, newest_first, session,
    )


def _hermes_reasoning_sql(conn):
    """SQL for a message's reasoning text; older databases have no reasoning column."""
    columns = {r[1] for r in conn.execute("PRAGMA table_info(messages)")}
    return "reasoning" if "reasoning" in columns else "NULL"


def _hermes_load(conn, sid):
    row = conn.execute("SELECT cwd, source FROM sessions WHERE id = ?", (sid,)).fetchone()
    project = ((row[0] or "").replace("/", "-") or row[1] or "") if row else ""
    entries = []
    rows = conn.execute(
        f"SELECT role, content, tool_calls, tool_name, timestamp, {_hermes_reasoning_sql(conn)} FROM messages "
        "WHERE session_id = ? ORDER BY timestamp, id",
        (sid,),
    )
    for role, content, tool_calls, tool_name, ts, reasoning in rows:
        dt = _from_epoch(ts)
        if role == "tool":
            entries.append((dt, "tool", "tool", f"[{tool_name or 'tool'}]\n{content or ''}"))
            continue
        if role not in ("user", "assistant"):
            continue
        if reasoning:
            entries.append((dt, "thinking", role, reasoning))
        if content:
            entries.append((dt, role, role, content))
        if tool_calls:
            try:
                for call in json.loads(tool_calls):
                    fn = call.get("function", {})
                    entries.append((dt, "tool", "assistant", _tool_text(fn.get("name", ""), fn.get("arguments", ""))))
            except (json.JSONDecodeError, AttributeError):
                pass
    return project, entries


def hermes_hits(pattern, project_filter, since, newest_first=False, extra=frozenset(), session=None):
    yield from _db_hits(
        "hermes", _hermes_db(), pattern, project_filter, since,
        lambda conn: " UNION ALL ".join(
            f"SELECT session_id, CAST({column} AS BLOB) FROM messages" for column in ("content", "tool_calls", _hermes_reasoning_sql(conn))
        ),
        _hermes_load, newest_first, session,
    )


# --- Gemini CLI --------------------------------------------------------------

# Gemini CLI writes each chat to tmp/<project>/chats/: older chats as one JSON document with a
# messages list, newer ones as JSON Lines that start with the chat's metadata, then append each
# message and rewrite a message by appending it again with the same id. <project> is the name
# projects.json gives a project's path, or, in older homes, the SHA-256 of that path.
_REGEX_SPECIAL = frozenset(".^$*+?{}[]\\|()")


@functools.lru_cache(maxsize=None)
def _mentions(pattern):
    """A check of raw history that is true wherever the pattern can match a message in it, for use without rg."""
    raw_pattern = _json_pattern(pattern)
    if raw_pattern.isascii() and not _REGEX_SPECIAL & set(raw_pattern):  # several times faster than a case-insensitive regex
        literal = raw_pattern.lower().encode()
        return lambda raw: literal in raw.lower()
    regex = _message_regex(raw_pattern)
    return lambda raw: regex.search(raw.decode("utf-8", "ignore")) is not None


@functools.lru_cache(maxsize=None)
def _gemini_projects():
    """Chat directory name -> project path."""
    try:
        projects = json.loads((_gemini_dir() / "projects.json").read_text())["projects"]
    except (OSError, ValueError, KeyError, TypeError):
        return {}
    found = {}
    for path, name in projects.items() if isinstance(projects, dict) else ():
        found[hashlib.sha256(path.encode()).hexdigest()] = path
        if isinstance(name, str):
            found[name] = path
    return found


def _gemini_time(value):
    if isinstance(value, (int, float)):
        return _from_epoch(value, 1000)
    return _parse_iso_ts(value) if isinstance(value, str) else None


def _gemini_text(content):
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return "\n".join(p.get("text", "") for p in content if isinstance(p, dict) and p.get("text"))
    return ""


def _gemini_chat(raw, json_lines):
    """(session id, messages) of one chat file, keeping the last version of each message."""
    if not json_lines:
        data = json.loads(raw)
        return data.get("sessionId"), [m for m in data.get("messages") or [] if isinstance(m, dict)]
    sid, messages = None, {}
    for line in raw.splitlines():
        try:
            obj = json.loads(line)
        except ValueError:
            continue
        if not isinstance(obj, dict) or "$set" in obj:
            continue
        if "type" not in obj:
            sid = obj.get("sessionId", sid)
        else:
            messages[obj.get("id") or len(messages)] = obj  # a rewrite keeps the first position
    return sid, list(messages.values())


def _gemini_entries(messages):
    """[(dt, type, role, text)] for a chat's messages."""
    entries = []
    for m in messages:
        dt, mtype = _gemini_time(m.get("timestamp")), m.get("type")
        text = _gemini_text(m.get("content"))
        if mtype == "user":
            if text:
                entries.append((dt, "user", "user", text))
        elif mtype == "gemini":
            thoughts = [t for t in m.get("thoughts") or [] if isinstance(t, dict)]
            if thoughts:
                thought = "\n".join(": ".join(filter(None, (t.get("subject"), t.get("description")))) for t in thoughts)
                entries.append((dt, "thinking", "assistant", thought))
            if text:
                entries.append((dt, "assistant", "assistant", text))
            for call in m.get("toolCalls") or []:
                if isinstance(call, dict):
                    output = call.get("resultDisplay")
                    entries.append((dt, "tool", "assistant", _tool_text(
                        call.get("name", ""), call.get("args", ""), output if isinstance(output, str) else "",
                    )))
        elif text:  # info, warning and error notices
            entries.append((dt, "tool", "tool", text))
    return entries


def _gemini_project(path):
    return _gemini_projects().get(path.parent.parent.name, "").replace("/", "-")


def _files_mentioning(pattern, paths, zipped=False):
    """The paths whose raw bytes the pattern can match: rg's file list, or a scan in Python without rg.

    `zipped` files are compressed; rg searches them decompressed, and without rg every one is kept.
    """
    found = set()
    if _rg_accepts(_json_pattern(pattern)) and (not zipped or shutil.which("zstd")):  # rg -z decompresses with the zstd command
        cmd = [*_rg_command(), "-l", "--no-messages", *(["-z"] if zipped else []), "-e", _json_pattern(pattern), "--"]
        for i in range(0, len(paths), 1000):  # stay under the argument length limit
            out = subprocess.run([*cmd, *map(str, paths[i:i + 1000])], capture_output=True).stdout
            found.update(Path(os.fsdecode(line)) for line in out.splitlines())
        return found
    if zipped:
        return set(paths)
    mentions = _mentions(pattern)
    for path in paths:
        with contextlib.suppress(OSError):
            if mentions(path.read_bytes()):
                found.add(path)
    return found


def _gemini_files():
    return [p for p in (_gemini_dir() / "tmp").glob("*/chats/*.json*") if p.suffix in (".json", ".jsonl")]


def _gemini_load(path):
    sid, messages = _gemini_chat(path.read_text(encoding="utf-8", errors="replace"), path.suffix == ".jsonl")
    return (sid if isinstance(sid, str) and sid else path.stem), _gemini_entries(messages)


def gemini_hits(pattern, project_filter, since, newest_first=False, extra=frozenset(), session=None):
    yield from _session_file_hits(
        "gemini", _gemini_files(), pattern, project_filter, since, newest_first, session, _gemini_project, _gemini_load,
        lambda p: p.stem.rsplit("-", 1)[-1],  # session-<time>-<first 8 characters of the id>
    )


# --- Agents that keep one file per session (Gemini CLI, Grok Build, DeepSeek Harness, Cursor) ----------


def _session_file_hits(
    source, paths, pattern, project_filter, since, newest_first, session, project_of, load,
    session_of, mentioning=_files_mentioning,
):
    """Hits from session files: load(path) returns (session id, [(dt, type, role, text)]).

    Files modified before `since` are skipped, and only those that `mentioning(pattern, paths)` returns, whose
    stored text the pattern can match, are loaded. `session_of(path)` gives the session id a path names, or a
    prefix of it, so other sessions' files are never read.
    """
    if session:
        wanted = session.lower()
        paths = [p for p in paths if (sid := session_of(p).lower()).startswith(wanted) or wanted.startswith(sid)]
    files = _unpackable(source, _stat_files(paths, since.timestamp() if since else float("-inf")))
    files = [(mtime, Path(path)) for mtime, path, _ in files]
    if newest_first:
        files.reverse()
    if project_filter:
        files = [f for f in files if project_filter(project_of(f[1]))]
    regex = _message_regex(pattern)
    candidates = mentioning(pattern, [p for _, p in files])
    files = [f for f in files if f[1] in candidates]

    def hits_in(path):
        try:
            sid, entries = load(path)
        except (OSError, ValueError, AttributeError, sqlite3.Error):
            return []
        return _entry_hits(source, project_of(path), sid, entries, regex) if _in_session(sid, session) else []

    if newest_first:
        unread = [mtime for mtime, _ in files[1:]] + [None]
        yield from _newest_first((hits_in(path), mtime) for (_, path), mtime in zip(files, unread))
    else:
        for _, path in files:
            yield from hits_in(path)


# --- Grok Build ----------------------------------------------------------------

# Grok writes sessions/<URL-encoded working directory>/<id>/chat_history.jsonl, one message per line
# with no time; summary.json beside it has the session's created_at, which every message takes.


def _grok_project(path):
    return urllib.parse.unquote(path.parent.parent.name).replace("/", "-")


def _grok_files():
    return list((_grok_dir() / "sessions").glob("*/*/chat_history.jsonl"))


def _grok_load(path):
    try:
        started = _parse_iso_ts(json.loads((path.parent / "summary.json").read_text()).get("created_at") or "")
    except (OSError, ValueError, AttributeError):
        started = None
    dt = started or _from_epoch(path.stat().st_mtime)
    entries = []
    for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
        try:
            m = json.loads(line)
        except ValueError:
            continue
        if not isinstance(m, dict):
            continue
        mtype, content = m.get("type"), m.get("content")
        if mtype == "user" and not m.get("synthetic_reason"):  # synthetic messages are injected reminders
            text = _gemini_text(content)
            if text:
                entries.append((dt, "user", "user", text))
        elif mtype == "assistant":
            if isinstance(content, str) and content:
                entries.append((dt, "assistant", "assistant", content))
            for call in m.get("tool_calls") or []:
                if isinstance(call, dict):
                    entries.append((dt, "tool", "assistant", _tool_text(call.get("name", ""), call.get("arguments", ""))))
        elif mtype == "reasoning":
            text = _gemini_text(m.get("summary"))
            if text:
                entries.append((dt, "thinking", "assistant", text))
        elif mtype == "tool_result" and isinstance(content, str) and content:
            entries.append((dt, "tool", "tool", content))
    return path.parent.name, entries


def grok_hits(pattern, project_filter, since, newest_first=False, extra=frozenset(), session=None):
    yield from _session_file_hits(
        "grok", _grok_files(), pattern, project_filter,
        since, newest_first, session, _grok_project, _grok_load, lambda p: p.parent.name,
    )


# --- DeepSeek Harness ------------------------------------------------------------

# dsh writes sessions/<project>/session-<id>/session.v<N>.jsonl.zstd: Zstandard-compressed JSON Lines of
# events with a type, a time in milliseconds and data. user/message, assistant/message and tool/result
# hold the conversation; assistant/chunk events are the raw stream the assembled messages came from.


def _dsh_project(path):
    # The directory is the working directory with / replaced by -, padded with - on both sides.
    return "-" + path.parent.parent.name.strip("-")


def _dsh_blocks(message, kind):
    return [b for b in message.get("content") or [] if isinstance(b, dict) and b.get("type") == kind]


def _dsh_files():
    return list((_dsh_dir() / "sessions").glob("*/session-*/session.v*.jsonl.zstd"))


def _dsh_load(path):
    with _open_session(path) as f:
        raw = f.read()
    sid, entries = path.parent.name.removeprefix("session-"), []
    for line in raw.decode("utf-8", "replace").splitlines():
        try:
            event = json.loads(line)
        except ValueError:
            continue
        if not isinstance(event, dict):
            continue
        etype, data, dt = event.get("type"), event.get("data") or {}, _from_epoch(event.get("time"), 1000)
        if etype == "session":
            sid = str(event.get("id") or sid).removeprefix("session-")
        elif etype == "user/message" and (data.get("source") or {}).get("kind") == "user":  # other kinds are injected context
            text = "\n".join(b.get("text", "") for b in _dsh_blocks(data, "text"))
            if text:
                entries.append((dt, "user", "user", text))
        elif etype == "assistant/message":
            message = data.get("message") or {}
            for kind, block_type in (("thinking", "reasoning"), ("assistant", "text")):
                text = "\n".join(b.get("text", "") for b in _dsh_blocks(message, block_type))
                if text:
                    entries.append((dt, kind, "assistant", text))
            for call in _dsh_blocks(message, "tool-call"):
                entries.append((dt, "tool", "assistant", _tool_text(call.get("name", ""), call.get("arguments", ""))))
        elif etype == "tool/result":
            # dsh 0.2.1 writes the output as text blocks; its repository's snapshot nests them in tool-result blocks.
            message = data.get("message") or {}
            texts = [b.get("text", "") for b in _dsh_blocks(message, "text")]
            for result in _dsh_blocks(message, "tool-result"):
                output = result.get("content")
                texts.append(_gemini_text(output) if isinstance(output, list) else json.dumps(output))
            text = "\n".join(t for t in texts if t)
            if text:
                entries.append((dt, "tool", "tool", text))
    return sid, entries


def dsh_hits(pattern, project_filter, since, newest_first=False, extra=frozenset(), session=None):
    yield from _session_file_hits(
        "dsh", _dsh_files(), pattern,
        project_filter, since, newest_first, session, _dsh_project, _dsh_load,
        lambda p: p.parent.name.removeprefix("session-"), functools.partial(_files_mentioning, zipped=True),
    )


# --- Cursor Agent ----------------------------------------------------------------

# Cursor keeps each chat in chats/<MD5 of the workspace path>/<id>/store.db. Its blobs table holds
# the messages as JSON objects with a role and content, in insertion order, beside binary tree records;
# meta row 0 is hex-encoded JSON with the chat's createdAt, which every message takes. The first
# message names the workspace in a <user_info> block. Cursor stores reasoning redacted.
_CURSOR_WORKSPACE = re.compile(r"^Workspace Path: (.+)$", re.M)
# Message blobs are JSON objects; the binary tree records, most of the bytes, are skipped by SQLite
# without being read into Python.
_CURSOR_JSON = "substr(data, 1, 1) = X'7B'"


def _cursor_files():
    return list((_cursor_dir() / "chats").glob("*/*/store.db"))


def _cursor_messages(path):
    conn = _open_db(path)
    with conn:
        meta = conn.execute("SELECT value FROM meta WHERE key = '0'").fetchone()
        rows = conn.execute(f"SELECT data FROM blobs WHERE {_CURSOR_JSON} ORDER BY rowid").fetchall()
    conn.close()
    try:
        created = json.loads(bytes.fromhex(meta[0])).get("createdAt") if meta else None
    except (ValueError, TypeError, AttributeError):
        created = None
    messages = []
    for (data,) in rows:
        try:
            m = json.loads(data)
        except (ValueError, TypeError):
            continue  # binary tree records
        if isinstance(m, dict) and "role" in m:
            messages.append(m)
    return _from_epoch(created, 1000), messages


@functools.lru_cache(maxsize=None)
def _cursor_project(path):
    try:
        _, messages = _cursor_messages(path)
    except sqlite3.Error:
        return ""
    for m in messages:
        found = _CURSOR_WORKSPACE.search(m["content"]) if isinstance(m.get("content"), str) else None
        if found:
            return found.group(1).strip().replace("/", "-")
    return ""


def _cursor_load(path):
    dt, messages = _cursor_messages(path)
    entries = []
    for m in messages:
        role, content = m.get("role"), m.get("content")
        if role == "user" and isinstance(content, list):  # a string user message is the injected <user_info>
            text = _gemini_text(content)
            if text:
                entries.append((dt, "user", "user", text))
        elif role == "assistant" and isinstance(content, list):
            for part in content:
                if not isinstance(part, dict):
                    continue
                if part.get("type") == "text" and part.get("text"):
                    entries.append((dt, "assistant", "assistant", part["text"]))
                elif part.get("type") == "tool-call":
                    entries.append((dt, "tool", "assistant", _tool_text(part.get("toolName", ""), part.get("args", ""))))
        elif role == "tool" and isinstance(content, list):
            for part in content:
                if isinstance(part, dict) and part.get("type") == "tool-result":
                    result = part.get("result")
                    entries.append((dt, "tool", "tool", result if isinstance(result, str) else json.dumps(result)))
    return path.parent.name, entries


def _cursor_mentioning(pattern, paths):
    """The chats with a message the pattern can match; a database page splits long blobs, so rg cannot search the files."""
    def blobs():
        for path in paths:
            with contextlib.suppress(sqlite3.Error), contextlib.closing(_open_db(path)) as conn:
                for data, in conn.execute(f"SELECT CAST(data AS BLOB) FROM blobs WHERE {_CURSOR_JSON}"):
                    yield path, data

    return _mentioning(blobs(), pattern)


def cursor_hits(pattern, project_filter, since, newest_first=False, extra=frozenset(), session=None):
    yield from _session_file_hits(
        "cursor", _cursor_files(), pattern, project_filter, since,
        newest_first, session, _cursor_project, _cursor_load,
        lambda p: p.parent.name, _cursor_mentioning,
    )


# --- Muse Code -------------------------------------------------------------------

# Muse writes sessions/YYYY/MM/DD/<session id>/session.jsonl, records with a payload_type, recorded_at in
# microseconds, and a payload. The prompt is runtime.user_intent.accepted (semantic kind chat); the rest
# of the conversation is runtime.session run events named by payload.event.kind. The workspace is in
# runtime.session.metadata. Subagent sessions under <session id>/subagent/ are not read.
_MUSE_THINKING = ("reasoning_committed", "reasoning_summary_committed")


def _muse_files():
    return list((_muse_dir() / "sessions").glob("*/*/*/*/session.jsonl"))


def _muse_records(path):
    for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
        try:
            record = json.loads(line)
        except ValueError:
            continue
        if isinstance(record, dict) and isinstance(record.get("payload"), dict):
            yield record


@functools.lru_cache(maxsize=None)
def _muse_project(path):
    try:
        for record in _muse_records(path):
            if record.get("payload_type") == "runtime.session.metadata":
                root = (record["payload"].get("record") or {}).get("workspace_root")
                if isinstance(root, str):
                    return root.replace("/", "-")
    except OSError:
        pass
    return ""


def _muse_load(path):
    entries = []
    for record in _muse_records(path):
        payload, dt = record["payload"], _from_epoch(record.get("recorded_at"), 1_000_000)
        if record.get("payload_type") == "runtime.user_intent.accepted":
            if (payload.get("semantic_kind") or {}).get("kind") == "chat":
                parts = [c for m in payload.get("model_messages") or [] for c in m.get("content") or []]
                text = "\n".join(c.get("text", "") for c in parts if isinstance(c, dict) and c.get("kind") == "text")
                if text:
                    entries.append((dt, "user", "user", text))
            continue
        event = payload.get("event") if record.get("payload_type") == "runtime.session" else None
        kind = event.get("kind") if isinstance(event, dict) else None
        if kind == "assistant_message_committed" and event.get("text"):
            entries.append((dt, "assistant", "assistant", event["text"]))
        elif kind in _MUSE_THINKING and event.get("text"):
            entries.append((dt, "thinking", "assistant", event["text"]))
        elif kind == "assistant_tool_calls_committed":
            for call in event.get("tool_calls") or []:
                if isinstance(call, dict):
                    entries.append((dt, "tool", "assistant", _tool_text(call.get("name", ""), call.get("args", ""))))
        elif kind == "tool_result_batch_committed":
            for result in event.get("results") or []:
                if isinstance(result, dict) and result.get("text"):
                    entries.append((dt, "tool", "tool", result["text"]))
    return path.parent.name, entries


def muse_hits(pattern, project_filter, since, newest_first=False, extra=frozenset(), session=None):
    yield from _session_file_hits(
        "muse", _muse_files(), pattern, project_filter,
        since, newest_first, session, _muse_project, _muse_load, lambda p: p.parent.name,
    )


# --- Devin CLI -------------------------------------------------------------------

# Devin keeps sessions.db with a sessions table and message_nodes, a tree of every version of the
# conversation: a retried or resumed turn copies earlier messages into new nodes with the same
# message_id, so each message is read once.


def _devin_load(conn, sid):
    row = conn.execute("SELECT working_directory FROM sessions WHERE id = ?", (sid,)).fetchone()
    project = (row[0] or "").replace("/", "-") if row else ""
    entries, seen = [], set()
    rows = conn.execute(
        "SELECT chat_message, created_at FROM message_nodes WHERE session_id = ? ORDER BY created_at, node_id", (sid,),
    )
    for raw, created in rows:
        try:
            m = json.loads(raw)
        except (ValueError, TypeError):
            continue
        if not isinstance(m, dict) or m.get("message_id") in seen:
            continue
        seen.add(m.get("message_id"))
        dt, role, content = _from_epoch(created), m.get("role"), m.get("content")
        is_input = (m.get("metadata") or {}).get("is_user_input")
        if role == "user" and is_input and content:  # other user messages are injected context
            entries.append((dt, "user", "user", content))
        elif role == "assistant":
            thinking = (m.get("thinking") or {}).get("thinking") if isinstance(m.get("thinking"), dict) else None
            if thinking:
                entries.append((dt, "thinking", "assistant", thinking))
            if content:
                entries.append((dt, "assistant", "assistant", content))
            for call in m.get("tool_calls") or []:
                if isinstance(call, dict):
                    entries.append((dt, "tool", "assistant", _tool_text(call.get("name", ""), call.get("arguments", ""))))
        elif role == "tool" and content:
            entries.append((dt, "tool", "tool", content))
    return project, entries


def devin_hits(pattern, project_filter, since, newest_first=False, extra=frozenset(), session=None):
    yield from _db_hits(
        "devin", _devin_db(), pattern, project_filter, since,
        "SELECT session_id, CAST(chat_message AS BLOB) FROM message_nodes", _devin_load, newest_first, session,
    )


# --- Antigravity CLI ---------------------------------------------------------

# agy writes each conversation as brain/<id>/.system_generated/logs/transcript_full.jsonl, one step
# per line with its type, created_at and content; replies also carry thinking and tool_calls.
# The workspace is in conversation_summaries.db.
_AGY_TRANSCRIPT = "transcript_full.jsonl"
_AGY_TOOL_STEPS = _type_markers("GENERIC", "SYSTEM_MESSAGE", "CHECKPOINT")


def classify_agy_line(obj):
    """[(type, role, text)] for one agy transcript step; tool output, notices and summaries are tool entries."""
    stype, content = obj.get("type"), obj.get("content") or ""
    if stype == "USER_INPUT":
        text = content.removeprefix("<USER_REQUEST>").removesuffix("</USER_REQUEST>").strip()
        return [("user", "user", text)] if text else []
    if stype == "PLANNER_RESPONSE":
        entries = [("thinking", "assistant", obj["thinking"])] if obj.get("thinking") else []
        if content:
            entries.append(("assistant", "assistant", content))
        for call in obj.get("tool_calls") or []:
            if isinstance(call, dict):
                entries.append(("tool", "assistant", _tool_text(call.get("name", ""), call.get("args", ""))))
        return entries
    return [("tool", "tool", content)] if content else []


def _keep_agy(line, extra):
    return "tool" in extra or not _has_any(line, _AGY_TOOL_STEPS)


@functools.lru_cache(maxsize=None)
def _agy_workspaces():
    """Conversation id -> workspace path, from agy's conversation_summaries.db."""
    path = _antigravity_dir() / "conversation_summaries.db"
    if not path.exists():
        return {}
    try:
        conn = _open_db(path)
        with conn:
            rows = conn.execute("SELECT conversation_id, workspace_uris FROM conversation_summaries").fetchall()
    except sqlite3.Error as e:
        print(f"warning: cannot read Antigravity workspaces at {path}: {e}", file=sys.stderr)
        return {}
    found = {}
    for sid, uris in rows:
        try:
            first = (json.loads(uris) or [None])[0]
        except (TypeError, ValueError, IndexError):
            continue
        if isinstance(first, str):
            found[sid] = first.removeprefix("file://")
    return found


def _agy_session_info(filepath):
    """Project (the workspace with / replaced by -, as Claude names projects) and conversation id."""
    sid = Path(filepath).parts[-4]  # brain/<id>/.system_generated/logs/transcript_full.jsonl
    return _agy_workspaces().get(sid, "").replace("/", "-"), sid


def _agy_files(since=None, session=None):
    """The transcripts, found by glob since walking every folder under brain/ takes ten times as long."""
    conversation = glob.escape(session.lower()) + "*" if session else "*"
    return _stat_files(
        (_antigravity_dir() / "brain").glob(f"{conversation}/.system_generated/logs/{_AGY_TRANSCRIPT}"),
        since.timestamp() if since else float("-inf"),
    )


def antigravity_hits(pattern, project_filter, since, newest_first=False, extra=frozenset(), session=None):
    yield from _jsonl_hits(
        "antigravity", _agy_files(since, session), pattern, classify_agy_line, _agy_session_info,
        project_filter, _keep_agy, newest_first, extra, session=session,
    )


# Agents this package searches: name -> (hits function, function giving where its history is, label).
SOURCES = {
    "claude": (claude_hits, _claude_roots, "Claude Code"),
    "codex": (codex_hits, _codex_roots, "Codex"),
    "opencode": (opencode_hits, lambda: [_opencode_db()], "OpenCode"),
    "hermes": (hermes_hits, lambda: [_hermes_db()], "Hermes"),
    "antigravity": (antigravity_hits, lambda: [_antigravity_dir() / "brain"], "Antigravity"),
    "gemini": (gemini_hits, lambda: [_gemini_dir() / "tmp"], "Gemini CLI"),
    "zcode": (zcode_hits, lambda: [_zcode_db()], "Zcode"),
    "grok": (grok_hits, lambda: [_grok_dir() / "sessions"], "Grok Build"),
    "devin": (devin_hits, lambda: [_devin_db()], "Devin CLI"),
    "dsh": (dsh_hits, lambda: [_dsh_dir() / "sessions"], "DeepSeek Harness"),
    "cursor": (cursor_hits, lambda: [_cursor_dir() / "chats"], "Cursor Agent"),
    "muse": (muse_hits, lambda: [_muse_dir() / "sessions"], "Muse Code"),
}


def _has_history(agent):
    return any(root.exists() for root in SOURCES[agent][1]())


# --- Message index -------------------------------------------------------------

# An optional copy of every session's messages and reasoning, without tool traffic, that a search reads instead of
# the raw history; index-design.md has the reasons and measurements. text/<id>.txt holds one session, one message
# per line, so the scanners above search it as it is, and index.db holds what each file and each line is. Every
# search first brings the index up to date, which also removes the sessions the history no longer has.

# Raise this when a change alters which messages a session has or how they are stored; indexes are then rebuilt.
_INDEX_FORMAT = 1
_INDEX_TABLES = (
    "CREATE TABLE sessions(id INTEGER PRIMARY KEY, agent TEXT, root TEXT, key TEXT, stamp TEXT, mtime REAL, project TEXT, "
    "session TEXT, size INTEGER, read_to INTEGER, tail BLOB, UNIQUE(agent, root, key))",
    "CREATE TABLE messages(session INTEGER, start INTEGER, time REAL, kind TEXT, role TEXT, "
    "PRIMARY KEY(session, start)) WITHOUT ROWID",
)

# How each agent's sessions are listed and read. The kinds are
#   lines: files that grow by one JSON line per record: list them, classify a line, keep a line, name one's session;
#   files: files read whole: list them, name one's project, load one;
#   rows: sessions in a database: find it, SQL for each session's id and what changes when it does, load one.
_PART_STAMPS = "SELECT session_id, COUNT(*), MAX(time_updated) FROM part GROUP BY session_id"
# Hermes counts the edits made to a session's messages. An older database, without the count, is scanned instead.
_HERMES_STAMPS = (
    "SELECT session_id, COUNT(*), MAX(id), (SELECT transcript_revision FROM sessions WHERE id = session_id) "
    "FROM messages GROUP BY session_id"
)
_DEVIN_STAMPS = (
    "SELECT session_id, COUNT(*), MAX(row_id), (SELECT last_activity_at FROM sessions WHERE id = session_id) "
    "FROM message_nodes GROUP BY session_id"
)
_INDEX_READERS = {
    "claude": ("lines", _claude_files, classify_line, _keep_claude, parse_session_info),
    "codex": ("lines", _codex_files, classify_codex_line, _keep_codex, _codex_session_info),
    "antigravity": ("lines", _agy_files, classify_agy_line, _keep_agy, _agy_session_info),
    "gemini": ("files", _gemini_files, _gemini_project, _gemini_load),
    "grok": ("files", _grok_files, _grok_project, _grok_load),
    "dsh": ("files", _dsh_files, _dsh_project, _dsh_load),
    "cursor": ("files", _cursor_files, _cursor_project, _cursor_load),
    "muse": ("files", _muse_files, _muse_project, _muse_load),
    "opencode": ("rows", _opencode_db, _PART_STAMPS, _opencode_load),
    "zcode": ("rows", _zcode_db, _PART_STAMPS, _opencode_load),
    "hermes": ("rows", _hermes_db, _HERMES_STAMPS, _hermes_load),
    "devin": ("rows", _devin_db, _DEVIN_STAMPS, _devin_load),
}
# What can change a session without changing its file: the place that names its project, or a write-ahead log.
_INDEX_OUTSIDE = {
    "antigravity": lambda path: _agy_session_info(path)[0],
    "gemini": lambda path: _gemini_project(Path(path)),
    "cursor": lambda path: _stat_files([Path(f"{path}-wal")]),
}


def _index_dir():
    if sys.platform == "win32":
        base = _env_path("LOCALAPPDATA", Path.home() / "AppData" / "Local")
    else:
        base = _env_path("XDG_CACHE_HOME", Path.home() / ".cache")
    return base / "search-history"


def _index_root(agent):
    """The path that tells one history of an agent from another, such as that of a second CLAUDE_CONFIG_DIR."""
    return str(SOURCES[agent][1]()[0])


def _index_sources(agent, path=None):
    """{key: (stamp, mtime, size)} of the agent's sessions now, or of the one in this file.

    The stamp changes when a session's messages may have.
    """
    kind, where, *how = _INDEX_READERS[agent]
    if kind == "rows":  # taken as 1 MB each, which only decides how they are read
        with contextlib.closing(_open_db(where())) as conn:
            return {str(sid): (repr(stamp), None, 1 << 20) for sid, *stamp in conn.execute(how[0])}
    files = _stat_files([Path(path)]) if path else where() if kind == "lines" else _stat_files(where())
    outside = _INDEX_OUTSIDE.get(agent, lambda path: "")
    return {path: (f"{mtime} {size} {outside(path)}", mtime, size) for mtime, path, size in files}


# A file that grew is read on from where the last read stopped if it is the same file, with the same bytes before that
# point. One that was replaced, as editors do, or changed without growing is read whole, so removed text leaves the index.
_INDEX_TAIL = 1024
# A search for the newest messages looks at this many sessions, and only if they are too few at all the others.
_INDEX_NEWEST = 300
_INDEX_LINE = re.compile(rb"^(?:\./)?(\d+)\.txt:(\d+):", re.MULTILINE)


def _tail_hash(f, end):
    f.seek(max(0, end - _INDEX_TAIL))
    return hashlib.sha1(b"%d " % os.fstat(f.fileno()).st_ino + f.read(end - f.tell())).digest()


def _grew(f, read_to, tail):
    """Whether the file still holds what was read before, and more."""
    return os.fstat(f.fileno()).st_size > read_to and _tail_hash(f, read_to) == tail


def _unread(path, size, read_to, tail):
    """About how many bytes of a session have to be read: all of them, unless it only grew."""
    if read_to:
        with contextlib.suppress(OSError), open(path, "rb") as f:
            if _grew(f, read_to, tail):
                return size - read_to
    return size * (_ZST_RATIO if path.endswith(".zst") else 1)


def _read_lines_from(path, read_to, tail, classify, keep):
    """(where reading started, [(dt, type, role, text)], where it stopped, hash of the bytes before that point)."""
    with _open_session(path) as f:
        packed = path.endswith(".zst")  # written once, and read as a stream that cannot seek
        start = read_to if read_to and _grew(f, read_to, tail) else 0
        if not packed:
            f.seek(start)
        messages, end = [], start
        for line in f:
            if not line.endswith(b"\n") and not _line_messages(line, classify)[0]:
                break  # still being written
            end += len(line)
            if keep(line, _OPTIONAL_KINDS - {"tool"}):
                messages += _line_messages(line, classify)[1]
        return (0, messages, 0, b"") if packed else (start, messages, end, _tail_hash(f, end))


def _index_session(job):
    """Write one session's text file, reading only what was added where its history only grew.

    Returns (project, session id, size of the text, read_to, tail, whether the messages replace the ones it had,
    [(start in the text, time, type, role)]), or None for a session that cannot be read now.
    """
    agent, key, path, size, read_to, tail = job
    kind, where, *how = _INDEX_READERS[agent]
    start, text = 0, b""
    if read_to and size:
        with contextlib.suppress(OSError), open(path, "rb") as f:
            text = f.read(size)
        if len(text) < size:
            read_to = 0
    try:
        if kind == "lines":
            classify, keep, info = how
            start, messages, read_to, tail = _read_lines_from(key, read_to, tail, classify, keep)
            project, sid = info(key)
        elif kind == "files":
            project_of, load = how
            (sid, messages), project = load(Path(key)), project_of(Path(key))
        else:
            with contextlib.closing(_open_db(where())) as conn:
                project, messages = how[1](conn, key)
            sid = key
    except (OSError, ValueError, TypeError, AttributeError, sqlite3.Error):
        return None
    lines = [text] if start else []
    rows, at = [], sum(map(len, lines))
    for dt, kind, role, message in messages:
        if kind != "tool":
            rows.append((at, dt.timestamp() if dt else None, kind, role))
            # A message is one line; rg takes a zero byte for a binary file and does not count a byte order mark.
            message = message.replace("\n", "\v").replace("\0", "").replace("\ufeff", "")
            lines.append(message.encode("utf-8", "replace") + b"\n")
            at += len(lines[-1])
    if rows:
        with open(f"{path}.new", "wb") as f:
            f.writelines(lines)
        os.replace(f"{path}.new", path)  # a search in another process reads the old file or the new one
    return project, sid, at, read_to, tail, not start, rows


def _in_processes(function, jobs):
    """function(job) for each job, in worker processes where they can be forked; others could not import this module by name."""
    workers = min(16, os.cpu_count() or 1, len(jobs))
    if workers < 2 or sys.platform in ("darwin", "win32"):
        yield from map(function, jobs)
        return
    pool = concurrent.futures.ProcessPoolExecutor(
        workers, multiprocessing.get_context("fork"), signal.signal, (signal.SIGINT, signal.SIG_IGN),
    )
    try:
        yield from pool.map(function, jobs)
    finally:
        pool.shutdown(wait=True, cancel_futures=True)


def _index_form(element):
    """What a pattern element becomes in the index's text, where a message's line breaks are vertical tabs."""
    anchors = {"^": r"(?:^|\x0b)", "$": r"(?:\x0b|$)", r"\A": "^", r"\Z": "$"}  # ^ and $ can also be at a line break
    return anchors.get(element) or re.sub(r"\\(.)", lambda m: r"\x0b" if m[1] == "n" else m[0], element, flags=re.DOTALL)


def _message_text(line):
    return line.decode("utf-8", "replace").rstrip("\n").replace("\v", "\n")


class _Index:
    """The message index, brought up to date when it is opened, for each of the given agents that it can read."""

    def __init__(self, agents):
        sources = {}
        for agent in agents:
            with contextlib.suppress(sqlite3.Error):  # its scan can read a database with other columns, or says what is wrong
                sources[agent] = _index_sources(agent)
        folder = _index_dir()
        folder.mkdir(mode=0o700, parents=True, exist_ok=True)
        self._text = folder / "text"
        self._text.mkdir(exist_ok=True)
        self._lock = threading.Lock()
        # While another search brings it up to date this one waits, but no longer than a scan of a large history takes.
        self._db = sqlite3.connect(folder / "index.db", timeout=20, isolation_level=None, check_same_thread=False)
        try:
            self._db.execute("PRAGMA cache_spill = OFF")  # other searches can read until the changes are saved
            self._db.execute("BEGIN IMMEDIATE")  # one process at a time brings it up to date
            self._create_tables()
            self._refresh(sources)
            self.sessions = {  # as this search left them, before another one can change them
                agent: self._query(
                    "SELECT mtime, id, project, session FROM sessions WHERE agent = ? AND root = ? AND size > 0 ORDER BY mtime, key",
                    agent, _index_root(agent),
                )
                for agent in sources
            }
            self._db.execute("COMMIT")
        except BaseException:
            self._db.close()  # which undoes the transaction
            raise

    def _query(self, sql, *values):
        with self._lock:  # agents are searched in threads that share the connection
            return self._db.execute(sql, values).fetchall()

    def _path(self, id):
        return str(self._text / f"{id}.txt")

    def _create_tables(self):
        version = self._db.execute("PRAGMA user_version").fetchone()[0]
        if version > _INDEX_FORMAT:
            raise sqlite3.DatabaseError("a newer version of this program made it")
        if version < _INDEX_FORMAT:
            for table in ("sessions", "messages"):
                self._db.execute(f"DROP TABLE IF EXISTS {table}")
            for sql in _INDEX_TABLES:
                self._db.execute(sql)
            self._db.execute(f"PRAGMA user_version = {_INDEX_FORMAT}")

    def _refresh(self, sources):
        """Read the sessions that changed and forget those that are gone; sources is {agent: its _index_sources}."""
        with os.scandir(self._text) as entries:
            present = {entry.name: entry.stat().st_size for entry in entries}
        roots, exists = {agent: _index_root(agent) for agent in sources}, functools.lru_cache(maxsize=None)(os.path.exists)
        known, sizes, gone, stale = {agent: {} for agent in sources}, {}, [], []
        for agent, root, key, id, *row in self._db.execute("SELECT agent, root, key, id, size, read_to, tail, stamp FROM sessions"):
            sizes[id] = row[0]
            if roots.get(agent) == root:
                known[agent][key] = id, *row
            elif not exists(root):
                gone.append(id)
        new_id = itertools.count(max(sizes, default=0) + 1)
        for agent, found in sources.items():
            if known[agent].keys() - found.keys():  # deleted, or added by another search after this one listed them
                found = _index_sources(agent)
            gone += [known[agent][key][0] for key in known[agent].keys() - found.keys()]
            changed = []
            for key, (stamp, mtime, size) in found.items():
                id, *read, old_stamp = known[agent].get(key) or (next(new_id), 0, 0, b"", None)
                if old_stamp and stamp != old_stamp and mtime is not None:  # another search may have read it since it was listed
                    stamp, mtime, size = _index_sources(agent, key).get(key, (stamp, mtime, size))
                held = present.get(f"{id}.txt", 0)
                if stamp != old_stamp or held != read[0]:
                    changed.append((mtime, key, size, stamp, id, read if held >= read[0] else (0, 0, b"")))
            for mtime, key, size, stamp, id, read in _unpackable(agent, changed):  # of the others, what was read before stays
                job = agent, key, self._path(id), *read
                stale.append((_unread(key, size, *read[1:]), (id, agent, roots[agent], key, stamp), mtime, job))

        for id in gone:
            self._db.execute("DELETE FROM messages WHERE session = ?", (id,))
            self._db.execute("DELETE FROM sessions WHERE id = ?", (id,))
            del sizes[id]
        stale.sort(key=lambda s: -s[0])  # the largest first, so that none is left running alone at the end
        jobs, unread = [job for *_, job in stale], sum(s[0] for s in stale)
        if unread > 256 << 20:
            print(f"indexing {len(jobs):,} sessions...", file=sys.stderr, flush=True)
        run = _in_processes if unread > 64 << 20 else map  # starting processes takes longer than reading a little
        for (_, names, mtime, _), result in zip(stale, run(_index_session, jobs)):
            if result is None:
                continue  # unreadable now, such as a file being written; the next search tries again
            project, sid, size, read_to, tail, replaces, rows = result
            id, agent, root, key, stamp = names
            if read_to:  # if it grew before it was read, and that was read too, it has not changed for the next search
                now = _index_sources(agent, key).get(key)
                if now and now[2] == read_to:
                    stamp, mtime, _ = now
            if replaces:
                self._db.execute("DELETE FROM messages WHERE session = ?", (id,))
            self._db.executemany("INSERT INTO messages VALUES (?, ?, ?, ?, ?)", ((id, *row) for row in rows))
            if mtime is None:
                mtime = max((row[1] for row in rows if row[1]), default=0)
            self._db.execute(
                "REPLACE INTO sessions VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                (id, agent, root, key, stamp, mtime, project, sid, size, read_to, tail),
            )
            sizes[id] = size
        for name in present.keys() - {f"{id}.txt" for id, size in sizes.items() if size}:  # or left by an interrupted run
            os.unlink(self._text / name)

    def hits(self, agents, pattern, project_filter, since, newest_first=False, session=None):
        """The same hits as the agents' own functions give without tool messages: agent by agent, or the newest first."""
        since_ts, regex, in_text = since.timestamp() if since else float("-inf"), _message_regex(pattern), _rewrite_pattern(pattern, _index_form)
        sessions = [
            (mtime, id, agent, project, sid) for agent in agents for mtime, id, project, sid in self.sessions[agent]
            if mtime >= since_ts and (not project_filter or project_filter(project)) and _in_session(sid, session)
        ]

        def read(f, id, agent, project, sid, start, when, kind, role):
            f.seek(start)
            text = _message_text(f.readline())
            if regex.search(text):
                yield Hit(agent, project, sid, _from_epoch(when), kind, role, text, lambda b, a, x: self._context(id, start, b, a, x))

        def newest():
            """Batches for _newest_first, from more and more sessions: what the database has on each matching message."""
            by_time = sorted(sessions, key=lambda s: s[0])[::-1]
            newer, older = by_time[:_INDEX_NEWEST], by_time[_INDEX_NEWEST:]
            for part, later in (newer, older), (older, []):
                found, n = self._matching(in_text, part), 1
                while found:
                    batch, found, n = found[:n], found[n:], n * 2
                    yield ((*s, *m) for _, *s, starts in batch for m in self._messages(s[0], starts)), (found or later or [(None,)])[0][0]
            yield (), None

        if newest_first:
            order = {agent: i for i, agent in enumerate(agents)}
            for id, *message in _newest_first(newest(), lambda m: (m[5] or 0, order[m[1]])):
                with contextlib.suppress(OSError), open(self._path(id), "rb") as f:  # or its session was deleted just now
                    yield from read(f, id, *message)
            return
        for agent, found in itertools.groupby(self._matching(in_text, sessions), key=lambda s: s[2]):
            def in_order(found=found):
                for _, id, *session, starts in found:
                    with contextlib.suppress(OSError), open(self._path(id), "rb") as f:
                        for message in self._messages(id, starts):
                            yield from read(f, id, *session, *message)

            yield from sorted(in_order(), key=_hit_time) if _INDEX_READERS[agent][0] == "rows" else in_order()  # as _db_hits orders them

    def _messages(self, id, starts):
        """(start, time, type, role) of a session's messages at these places; none for a file another process has just rewritten."""
        if len(starts) < 50:
            return [m for start in starts for m in self._query("SELECT start, time, kind, role FROM messages WHERE session = ? AND start = ?", id, start)]
        starts = set(starts)
        return [m for m in self._query("SELECT start, time, kind, role FROM messages WHERE session = ? ORDER BY start", id) if m[0] in starts]

    def _matching(self, pattern, sessions):
        """Those of the sessions with a matching line, each with the list of where such lines start added to it.

        One ripgrep run searches them all, since starting it takes longer than reading a part of the text. It leaves
        out the lines themselves: a common word is in thousands, of which a search for the newest reads a few.
        """
        starts = {}
        if not sessions:
            return []
        names = [f"{s[1]}.txt" for s in sessions] if len(sessions) <= _INDEX_NEWEST else ["."]
        searched = _find_rg() and subprocess.run(
            [*_rg_command(), "--no-ignore", "--no-heading", "-H", "-b", "-M", "1", "-e", pattern, "--", *names],
            cwd=self._text, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        )
        if searched and (searched.returncode != 2 or _rg_accepts(pattern)):  # it also returns 2 for a file that is gone
            for id, start in _INDEX_LINE.findall(searched.stdout):
                starts.setdefault(int(id), []).append(int(start))
        else:
            for path, start, _ in _scan_python(pattern, [self._path(s[1]) for s in sessions]):
                starts.setdefault(int(Path(path).stem), []).append(start)
        return [(*s, starts[s[1]]) for s in sessions if s[1] in starts]

    def _context(self, id, offset, before, after, extra):
        """The (type, role, text) of the messages the search would show around the one at `offset`."""
        def nearest(side, order, n):
            return self._query(
                f"SELECT start, kind, role FROM messages WHERE session = ? AND start {side} ? AND (kind != 'thinking' OR ?) "
                f"ORDER BY start {order} LIMIT ?", id, offset, "thinking" in extra, max(n, 0),
            )

        def entry(start, kind, role):
            f.seek(start)
            return kind, role, _message_text(f.readline())

        try:
            with open(self._path(id), "rb") as f:
                return [entry(*m) for m in nearest("<", "DESC", before)[::-1]], [entry(*m) for m in nearest(">", "ASC", after)]
        except OSError:
            return [], []


def _delete_index():
    folder = _index_dir()
    if (folder / "text").exists():
        shutil.rmtree(folder / "text")
    for path in folder.glob("index.db*"):
        path.unlink()
    with contextlib.suppress(OSError):  # not made yet, or holding something else
        folder.rmdir()


def _build_index(agents):
    """Make the index anew, or leave nothing of it behind."""
    _delete_index()
    try:
        _Index(agents)
    except BaseException:
        _delete_index()
        raise


# --- Settings --------------------------------------------------------------------


def _config_path():
    if sys.platform == "win32":
        base = _env_path("APPDATA", Path.home() / "AppData" / "Roaming")
    else:
        base = _env_path("XDG_CONFIG_HOME", Path.home() / ".config")
    return base / "search-history" / "config.json"


def _warn(message):
    print(f"warning: {message}", file=sys.stderr)


@functools.lru_cache(maxsize=None)
def _read_config():
    """The saved settings as a dict; a missing, unreadable, or malformed file reads as empty, with a warning."""
    path = _config_path()
    try:
        data = json.loads(path.read_text())
    except FileNotFoundError:
        return {}
    except (OSError, ValueError) as e:
        _warn(f"ignoring {path}: {e}")
        return {}
    if not isinstance(data, dict):
        _warn(f"ignoring {path}: expected a JSON object")
        return {}
    return data


@functools.lru_cache(maxsize=None)
def _read_config_agents():
    """The agents the user chose with --default-agents (["all"] for every agent), or None."""
    agents = _read_config().get("agents")
    if agents is None:
        return None
    path = _config_path()
    if not (isinstance(agents, list) and agents and all(isinstance(a, str) for a in agents)):
        _warn(f"ignoring the agents setting in {path}: expected a non-empty list of agent names")
        return None
    unknown = [a for a in agents if a != "all" and a not in SOURCES]
    if unknown:
        _warn(f"ignoring unknown agents in {path}: {', '.join(unknown)} (known: {', '.join(sorted(SOURCES))})")
        agents = [a for a in agents if a not in unknown]
    return agents or None


def _write_config(key, value):
    """Save one setting (None removes it), keeping any others."""
    path = _config_path()
    data = {k: v for k, v in _read_config().items() if k != key}
    if value is not None:
        data[key] = value
    try:
        if data:
            path.parent.mkdir(parents=True, exist_ok=True)
            temporary = path.with_name(path.name + ".tmp")
            temporary.write_text(json.dumps(data, indent=2) + "\n")
            os.replace(temporary, path)
        else:
            path.unlink(missing_ok=True)
    except OSError as e:
        print(f"error: cannot save settings in {path}: {e}", file=sys.stderr)
        sys.exit(1)
    _read_config.cache_clear()
    _read_config_agents.cache_clear()


# Wrapper packages (see build_wrappers.py) contain no code. Each declares the agent it defaults to as an
# entry point in this group, so which agents a plain `sch` searches comes from the installed metadata,
# whichever script of theirs or ours runs. Nothing is imported from the entry point.
_DEFAULT_AGENTS_GROUP = "search_clanker_history.default_agents"


@functools.lru_cache(maxsize=None)
def _wrapper_packages():
    """[(distribution name, agent)] for every installed package that declares a default agent."""
    from importlib.metadata import distributions
    found = []
    for dist in distributions():
        for entry in dist.entry_points:
            if entry.group == _DEFAULT_AGENTS_GROUP:
                found.append((dist.metadata["Name"], entry.name))
    return sorted(found)


def _default_agents():
    """The agents searched when --agent is not given, and where that choice comes from.

    Returns (agent names, or None for every agent with history, source description).
    """
    configured = _read_config_agents()
    if configured is not None:
        return (None if configured == ["all"] else configured), "config file"
    package_default = [agent for _, agent in _wrapper_packages() if agent in SOURCES]
    if package_default:
        return package_default, "package default"
    return None, "built-in default"


def _describe_default_agents():
    names, source = _default_agents()
    return f"{', '.join(SOURCES[n][2] for n in names) if names else 'every agent with history'} ({source})"


def _show_default_agents():
    names, source = _default_agents()
    print(f"default agents: {', '.join(names) if names else 'every agent with history'} ({source})")
    print(f"settings file: {_config_path()}")


def _set_default_agents(values):
    """Handle `--default-agents VALUES`: show, set, or reset (remove) the saved default."""
    values = list(dict.fromkeys(values))
    if not values:
        _show_default_agents()
    elif values == ["reset"]:
        _write_config("agents", None)
        _show_default_agents()
    elif values == ["all"] or "all" not in values and "reset" not in values:
        _write_config("agents", values)
        _show_default_agents()
    else:
        print("error: use 'all' or 'reset' alone, or a list of agents", file=sys.stderr)
        sys.exit(2)


def _agents_with_history(names=None):
    """The named agents, or every agent, whose history is on this machine."""
    return [name for name in names or SOURCES if name in SOURCES and _has_history(name)]


def _set_index(value):
    """Handle `--index VALUE`: build the index and use it from now on, delete it and stop, or show which it is."""
    started = time.monotonic()
    try:
        if value == "on":
            _build_index(_agents_with_history(_default_agents()[0]))
        elif value == "off":
            _write_config("index", False)  # before deleting, or a search that starts meanwhile could build it again
            _delete_index()
    except Exception as e:
        print(f"error: cannot {'build' if value == 'on' else 'delete'} the index in {_index_dir()}: {e}", file=sys.stderr)
        sys.exit(1)
    if value == "on":
        _write_config("index", True)
    print(f"index: {'on' if _read_config().get('index') is True else 'off'}")
    sizes = [size for _, _, size in _stat_files(_index_dir().glob("text/*.txt"))]
    if sizes:
        built = f", read in {time.monotonic() - started:.1f} seconds" if value == "on" else ""
        print(f"sessions: {len(sizes):,}, with {sum(sizes) / 1e6:,.1f} MB of messages{built}")
    print(f"index folder: {_index_dir()}")
    print(f"settings file: {_config_path()}")


class _VersionAction(argparse.Action):
    """--version, built only when asked: the version, the installed package names, and the default scope."""

    def __init__(self, option_strings, dest, **kwargs):
        super().__init__(option_strings, dest, nargs=0, default=argparse.SUPPRESS, help="Show the version and default agents")

    def __call__(self, parser, namespace, values, option_string=None):
        packages = ", ".join(name for name, _ in _wrapper_packages()) or _DIST_NAME
        print(f"{parser.prog} {_get_version()} ({packages}); default agents: {_describe_default_agents()}")
        parser.exit()


def _label(kind, role):
    """The tag shown before a message: its role, or "thinking" for reasoning."""
    return "thinking" if kind == "thinking" else role


def format_role(role):
    """The role tag and its trailing space; chat log messages carry their sender in the text."""
    if role is None:
        return ""
    return f"{_role_tag(role)} "


def _role_tag(role):
    if role == "user":
        return f"{GREEN()}[user]{RESET()}"
    elif role == "assistant":
        return f"{CYAN()}[assistant]{RESET()}"
    else:
        return f"{YELLOW()}[{role}]{RESET()}"


def main():
    try:
        _main()
    except BrokenPipeError:
        # The reader, such as `head`, closed the pipe; stop quietly as other command-line tools do,
        # without waiting for agents still being searched in other threads.
        os.dup2(os.open(os.devnull, os.O_WRONLY), sys.stdout.fileno())
        sys.stderr.flush()
        os._exit(1)


def _main():
    parser = argparse.ArgumentParser(
        description=f"Search {', '.join(v[2] for v in SOURCES.values())} session history",
        allow_abbrev=False,  # --default-agents saves a setting, so it is reachable only by its full name
    )
    parser.add_argument("-V", "--version", action=_VersionAction)
    parser.add_argument("pattern", nargs="?", help="Search pattern (regex, case-insensitive); with --after it defaults to every message")
    parser.add_argument(
        "-i", "--ignore-case", action="store_true",
        help="Accepted for grep users; matching is always case-insensitive",
    )
    parser.add_argument(
        "--file", action="append", type=Path, metavar="PATH",
        help="Search a chat log instead of agent history (repeatable): a .jsonl file of objects with "
        "sent, sender and text, or a text file of 'YYYY-MM-DD HH:MM SENDER: TEXT' lines. "
        "Each message is searched as 'SENDER: TEXT', so ^NAME: matches one sender",
    )
    parser.add_argument(
        "--agent", action="append", choices=sorted(SOURCES), metavar="AGENT",
        help=f"Agent history to search: {', '.join(sorted(SOURCES))} "
        "(repeatable; overrides the default agents for this search)",
    )
    parser.add_argument(
        "--default-agents", nargs="*", choices=[*sorted(SOURCES), "all", "reset"], metavar="AGENT",
        help="Show the agents searched by default, or save a new default: a list of agents, "
        "'all' for every agent with history, or 'reset' for the package's own default",
    )
    parser.add_argument(
        "--index", nargs="?", const="status", choices=["on", "off", "status"],
        help="'on' keeps a copy of every session's messages, without tool output, and searches that instead of the "
        "history itself, which is faster on a large history; each search updates the copy first. 'off' deletes it. "
        "Without a value, show which is set",
    )
    parser.add_argument("-p", "--project", help="Filter to project (substring match on dir name)")
    parser.add_argument(
        "-P", "--exclude-project", action="append", metavar="TEXT",
        help="Leave out projects whose name contains TEXT (repeatable)",
    )
    parser.add_argument(
        "-s", "--session", metavar="ID",
        help="Only the session whose id starts with ID, such as the 8 characters a result header shows",
    )
    parser.add_argument(
        "-t", "--type",
        choices=["user", "assistant"],
        help="Filter by message role",
    )
    parser.add_argument("-A", type=int, default=0, metavar="N", help="Show N messages after match")
    parser.add_argument("-B", type=int, default=0, metavar="N", help="Show N messages before match")
    parser.add_argument(
        "--tools", action="store_true",
        help="Include tool_use/tool_result messages (skipped by default)",
    )
    parser.add_argument(
        "--thinking", action="store_true",
        help="Include the agents' reasoning where their history keeps it as text (skipped by default)",
    )
    parser.add_argument(
        "-C", "--context", type=int, default=200, metavar="CHARS",
        help="Chars of text shown on each side of the match (default 200); 0 shows whole messages",
    )
    parser.add_argument(
        "-n", "--limit", type=int, metavar="N",
        help="Only the N most recent matching messages (still printed oldest first); "
        "stops reading older history as soon as N are found",
    )
    parser.add_argument(
        "--no-color", action="store_true",
        help="Disable colored output",
    )
    parser.add_argument(
        "--since", type=_parse_time_arg, metavar="TIME",
        help="Only messages at/after TIME (ISO 8601 or relative: 30m, 2h, 1d, 1w)",
    )
    parser.add_argument(
        "--after", metavar="PATTERN",
        help="Start at the most recent message matching PATTERN (regex, case-insensitive) "
        "and show the messages from it on; narrow which message with -p, -s, --since and --until",
    )
    parser.add_argument(
        "--json", action="store_true",
        help="Print one JSON object per match, with whole message texts, instead of the text layout",
    )
    parser.add_argument(
        "--until", type=_parse_time_arg, metavar="TIME",
        help="Only messages at/before TIME (ISO 8601 or relative)",
    )
    args, started = parser.parse_args(), time.monotonic()

    if args.index:
        if args.pattern is not None or args.agent or args.default_agents is not None:
            parser.error("--index changes a setting and cannot be combined with a search, --agent or --default-agents")
        _set_index(args.index)
        return
    if args.default_agents is not None:
        if args.pattern is not None or args.agent:
            parser.error("--default-agents changes a setting and cannot be combined with a search or --agent")
        _set_default_agents(args.default_agents)
        return
    if not args.pattern:
        if not args.after:
            parser.error("the following arguments are required: pattern")
        args.pattern = "."

    _init_color(force_no_color=args.no_color)

    if args.file:
        if args.agent:
            parser.error("--file searches only the named files and cannot be combined with --agent")
        if args.type or args.tools or args.thinking or args.session:
            parser.error("-t, -s, --tools and --thinking apply to agent history; match a sender in a chat log with ^NAME:")
        unreadable = [str(f) for f in args.file if not f.is_file()]
        if unreadable:
            print(f"Error: no such file: {', '.join(unreadable)}", file=sys.stderr)
            sys.exit(1)
    projects = _project_filter(args.project, args.exclude_project)
    sources = {
        str(f): lambda pattern, newest_first, f=f: file_hits(f, pattern, projects, newest_first)
        for f in dict.fromkeys(args.file or [])
    }

    scoped, source = (None, None) if args.agent or args.file else _default_agents()
    if args.file:
        names, missing = list(sources), []
    elif args.agent:
        names = list(dict.fromkeys(args.agent))
        missing = [n for n in names if not _has_history(n)]
    else:
        names = _agents_with_history(scoped)
        missing = [] if names else (scoped or ["agent"])
    unsearched = [SOURCES[n][2] for n in _agents_with_history() if scoped is not None and n not in names]
    hint = (f"not searched: {', '.join(unsearched)}; the default agents come from the {source}, "
            f"use --agent or `{parser.prog} --default-agents all`") if unsearched else None
    if missing:
        print(f"Error: no {', '.join(missing)} history found", file=sys.stderr)
        if hint:
            print(hint, file=sys.stderr)
        sys.exit(1)

    extra = frozenset(kind for kind, on in (("tool", args.tools), ("thinking", args.thinking)) if on)
    index, wants_index = None, None if args.file or args.tools else _read_config().get("index", "unset")
    if wants_index is True:
        try:
            index = _Index(names)
        except Exception as e:  # such as a worker process killed for its memory
            _warn(f"searching the history itself, because the index cannot be used: {e}")

    def in_window(hit):
        if args.since or args.until:
            if hit.dt is None:
                return False  # no timestamp — can't confirm it falls in window
            if args.since and hit.dt < args.since:
                return False
            if args.until and hit.dt > args.until:
                return False
        return True

    def accepted(hit):
        return _visible(hit.kind, extra) and (not args.type or hit.role == args.type) and in_window(hit)

    # What is searched at once: all agents in the index together, and any other by itself.
    indexed = [name for name in names if index and name in index.sessions]
    groups = [indexed] * bool(indexed) + [[name] for name in names if name not in indexed]

    def search(group, pattern, newest_first):
        if group is indexed:
            return index.hits(group, pattern, projects, args.since, newest_first, args.session)
        [name] = group
        if name in sources:
            return sources[name](pattern, newest_first)
        return SOURCES[name][0](
            pattern, projects, args.since, newest_first=newest_first, extra=extra, session=args.session,
        )

    def stream(group, newest_first):
        return (h for h in search(group, args.pattern, newest_first) if accepted(h))

    if args.after:
        # The starting message obeys every filter except -t, so a reply can follow a user message.
        starts = []
        for group in groups:
            found = search(group, args.after, True)
            starts.append(next((h for h in found if _visible(h.kind, extra) and in_window(h) and h.dt), None))
            found.close()  # stop its scan now instead of when the generator is collected
        start = max((h for h in starts if h), key=lambda h: h.dt, default=None)
        if start is None:
            print(f"Error: no message matches --after {args.after!r}", file=sys.stderr)
            sys.exit(1)
        args.since = start.dt

    # Agents are searched at once, each in a thread, while the first prints. The scanner used for what rg
    # cannot search forks worker processes, which is unsafe while other threads run, so it keeps them in turn.
    in_threads = len(groups) > 1 and _rg_accepts(_json_pattern(args.pattern))
    pool = concurrent.futures.ThreadPoolExecutor(len(groups)) if in_threads else None
    if args.limit:
        def newest(group):
            return list(itertools.islice(stream(group, True), args.limit))[::-1]  # oldest first, as printed

        found = list(pool.map(newest, groups)) if pool else [newest(group) for group in groups]
        recent = sorted((h for hits in found for h in hits), key=lambda h: h.dt or _EPOCH)
        hits = recent[-args.limit:]
    elif pool:
        later = [pool.submit(lambda group=group: list(stream(group, False))) for group in groups[1:]]
        hits = itertools.chain(stream(groups[0], False), itertools.chain.from_iterable(f.result() for f in later))
    else:
        hits = itertools.chain.from_iterable(stream(group, False) for group in groups)

    printed_count = 0
    regex = _compile_ci(args.pattern)
    # Without color the matching message looks like its context messages, so mark it.
    marker = ">" if args.A > 0 or args.B > 0 else " "

    for hit in hits:
        before_lines, after_lines = [], []
        if args.B > 0 or args.A > 0:
            before_lines, after_lines = hit.context(args.B, args.A, extra)

        if args.json:
            print(json.dumps({
                "time": hit.dt.astimezone().isoformat() if hit.dt else None,
                "agent": hit.source,
                "project": hit.project,
                "session": hit.session,
                "kind": hit.kind,
                "role": hit.role,
                "text": hit.text,
                "before": [{"kind": k, "role": r, "text": t} for k, r, t in before_lines],
                "after": [{"kind": k, "role": r, "text": t} for k, r, t in after_lines],
            }, ensure_ascii=False))
            printed_count += 1
            continue

        short_session = hit.session[:8] if hit.session else "?"
        if hit.source == "file":
            header = f"{DIM()}── {hit.timestamp} | {hit.project}:{hit.session} ──{RESET()}"
        else:
            header = (
                f"{DIM()}── {hit.timestamp} | {hit.source} | {hit.project} "
                f"| session:{short_session} ──{RESET()}"
            )
        if printed_count > 0:
            print()
        print(header)

        for k, r, t in before_lines:
            t_short = truncate_around_match(t, regex, args.context).replace("\n", " ")
            print(f"  {DIM()}{format_role(_label(k, r))}{t_short}{RESET()}")

        text_short = truncate_around_match(hit.text, regex, args.context).replace("\n", " ")
        print(f"{marker} {format_role(_label(hit.kind, hit.role))}{highlight_pattern(text_short, regex)}")

        for k, r, t in after_lines:
            t_short = truncate_around_match(t, regex, args.context).replace("\n", " ")
            print(f"  {DIM()}{format_role(_label(k, r))}{t_short}{RESET()}")

        printed_count += 1

    if args.json:
        if printed_count == 0 and hint:
            print(hint, file=sys.stderr)
    elif printed_count == 0:
        print("No matches found.")
        if hint:
            print(hint, file=sys.stderr)
    else:
        print(f"\n{DIM()}{printed_count} match(es){RESET()}")
    seconds = time.monotonic() - started
    if wants_index == "unset" and seconds > 3 and sys.stdout.isatty() and sys.stderr.isatty():
        print(f"tip: that took {seconds:.0f} seconds; `{parser.prog} --index on` makes searches faster (see --help)", file=sys.stderr)


if __name__ == "__main__":
    main()
