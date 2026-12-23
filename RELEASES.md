# Packages and releases

One program is published as three packages on [PyPI](https://pypi.org/): `search-clanker-history`, `search-claude-history` and `search-codex-history`. Each package has one command, which is named after it. The commands differ only in the agents they search by default: every agent, Claude Code, or Codex. They are `src/main.rs` and the two files in `src/bin/`, which start the same library with another default. A choice saved with `--default-agents`, kept in `~/.config/search-history/config.json`, overrides the default of all three, and `--agent` overrides both for one search.

No package installs the short command `sch`. Every command name is unique to its package, so any mix of the packages can be installed together, as separate tools or in one environment, and removing one package never removes a file another package owns. Users who want `sch` make it an alias.

[maturin](https://www.maturin.rs/) builds the packages, from the root `pyproject.toml` and those in `packages/`:

```bash
uvx maturin build --release --locked                                              # search-clanker-history
(cd packages/search-codex-history && uvx maturin build --release --locked)
```

To add a package for another agent, add its command to `src/bin/`, a folder to `packages/`, and its name to `.github/workflows/packages.yml`, and set up trusted publishing for it on PyPI.

## Version

The version is in `Cargo.toml`, and the packages in `packages/` take it from there. The root `pyproject.toml` has it too, for tools that look for a Python package's version, and a test fails if the two differ.

## Licenses of the libraries

The program contains the libraries that `Cargo.lock` lists, and `THIRD_PARTY_LICENSES.txt`, which is in every package, has their licenses. [cargo-about](https://github.com/EmbarkStudios/cargo-about) writes that file. Run it before a release and when a dependency is added, for which a test checks:

```bash
cargo about generate --locked -o THIRD_PARTY_LICENSES.txt about.hbs
```

## Publishing

A version tag publishes all three packages through `publish.yml`:

1. It checks that the tag is the version in `Cargo.toml` and that the release has notes.
2. It runs the tests, and builds a wheel of each package for each platform and a source archive of each. Every wheel for a platform that GitHub has machines for is installed there and searched with.
3. It uploads all files with [trusted publishing](https://docs.pypi.org/trusted-publishers/). The three PyPI projects trust the `wakamex/search-clanker-history` repository, `publish.yml`, and the `pypi` environment.
4. It makes the GitHub release.

If the upload stops halfway, run the failed job again. It has the files that the first attempt had, and leaves out those that PyPI already has.

To yank a release, yank it in all three projects, since they hold the same program.
