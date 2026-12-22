"""Every search in test_cli again, with the index and without ripgrep, which must print the same."""

import concurrent.futures
import contextlib
import re
import shutil
import sqlite3
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
import test_cli  # noqa: E402


class SameResultsTests(test_cli.CliTests):
    def run_cli(self, *args, home=None, env=None, **kwargs):
        if home is None:
            return super().run_cli(*args, home=home, env=env, **kwargs)
        with tempfile.TemporaryDirectory() as folder:
            settings, commands = Path(folder) / "search-history", Path(folder) / "bin"
            settings.mkdir()
            (settings / "config.json").write_text('{"index": true}')
            commands.mkdir()
            if shutil.which("zstd"):
                (commands / "zstd").symlink_to(shutil.which("zstd"))
            beside_python = str(Path(sys.executable).with_name(args[0]))
            index_on = {"XDG_CONFIG_HOME": folder, "XDG_CACHE_HOME": folder}
            env, run = env or {}, super().run_cli
            with concurrent.futures.ThreadPoolExecutor() as pool:
                plain = pool.submit(run, *args, home=home, env=env, **kwargs)
                indexed = pool.submit(run, *args, home=home, env={**env, **index_on}, **kwargs)
                without_rg = pool.submit(run, beside_python, *args[1:], home=home, env={**env, "PATH": str(commands)}, **kwargs)
            plain, indexed, without_rg = plain.result(), indexed.result(), without_rg.result()
            self.assertNotIn("index cannot be used", indexed.stderr)
            if indexed.returncode == 0 and not {"--tools", "--file"} & set(args):
                with contextlib.closing(sqlite3.connect(settings / "index.db")) as conn:
                    held = {agent for agent, in conn.execute("SELECT agent FROM sessions")}
                self.assertLessEqual(set(re.findall(r"^── \S+ \S+ \| (\w+) \|", indexed.stdout, re.M)), held, "found by a scan")
        for name, other in (("with the index", indexed), ("without ripgrep", without_rg)):
            self.assertEqual((other.returncode, other.stdout), (plain.returncode, plain.stdout), f"{name}: {args}")
        return plain
