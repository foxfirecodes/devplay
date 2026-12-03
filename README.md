# Devplay

`dp` runs local or SSH build outputs with your working directory, environment,
and arguments.

## Quick start

```sh
cargo install --path . --locked
```

Requires a Unix client, Rust 1.89+ to build, and rsync 3.2+. Remote sources also
require an SSH connection and rsync 3.2+ on the build machine.

Check in `devplay.toml` at the project root.

```toml
files = ["dist/MyDAW", "dist/default-plugins/"]
command = ["dist/MyDAW"]
```

Paths are relative to the project root. Directories are copied recursively.
Build as usual, then run locally.

```sh
dp add daw 'studio-box:~/src/my-daw'
dp daw ./session.daw
```

For a local project, use `dp add daw .` from its root or pass its directory.
Devplay resolves relative paths when you save the alias.

Devplay shows the full recipe and asks for approval the first time it sees
each version. Approval trusts that project to supply builds that run with
your local permissions. Rsync reuses unchanged files by size and mtime.

## Test the same project on Linux and macOS

Put each platform's build outputs in the same SSH project directory. Use
`targets.<os>-<arch>` tables in place of the top-level `files` and `command`.

```toml
[targets.linux-x86_64]
files = ["dist/linux-x86_64/"]
command = ["dist/linux-x86_64/MyDAW"]

[targets.macos-aarch64]
files = ["dist/macos-aarch64/MyDAW.app/"]
command = ["dist/macos-aarch64/MyDAW.app/Contents/MacOS/MyDAW"]
```

Use the same `dp daw` command on both machines. Devplay matches the OS and
architecture of the running `dp` exactly and pulls just that bundle. The same
selection applies to offline runs, installs, and updates. Any builder can
produce the outputs as long as they're available at the paths in the recipe.

## Set the tool's environment

Use `[env]` with either recipe format. For a platform-specific recipe, add
`[targets.<os>-<arch>.env]` to override variables for that target.

```toml
[env]
TOOL_DATA = "{{install_dir}}/dist"
PLUGINS_DIR = "$TOOL_DATA/default-plugins"
STATE_DIR = "$HOME/.local/state/{{alias_name}}"
LITERAL = "\\$HOME \\{{alias_name}}"

[targets.linux-x86_64.env]
PLUGINS_DIR = "${TOOL_DATA}/linux-x86_64/plugins"
```

Devplay starts with the local environment at launch, evaluates `[env]` in
declaration order, then evaluates the selected target's entries in their own
order. `$VAR` and `${VAR}` see inherited values and assignments made so far.
Unset variables expand to an empty string. An assignment such as
`PATH = "{{install_dir}}/bin:$PATH"` can extend the current value of a variable.
The resulting variables are passed to the tool.

`{{install_dir}}` is the absolute directory containing the synced project files,
with the paths listed in `files` relative to it. It points to the active run's
cached or installed bundle. `{{alias_name}}` is the saved alias, including when
the command was installed with `--as`. A direct SSH run that uses
`{{alias_name}}` needs a saved alias. For older installs with no recorded
alias, expansion uses the installed command name.

In TOML double quotes, use `\\$` for a literal dollar sign and `\\{{` for a
literal `{{`. In TOML single quotes, use `\$` and `\{{`.

## Cross-compile Devplay

Use Zig 0.16 and a Rust toolchain with the target libraries installed.

```sh
cargo install cargo-zigbuild --version 0.24.1 --locked
rustup target add x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu \
  x86_64-apple-darwin aarch64-apple-darwin
mise run build
```

The Mise task runs `zig build`, which you can also call directly. It builds
release binaries at `zig-out/<os>-<arch>/dp` for Linux (glibc) and macOS on
x86-64 and ARM64. To build one, use `mise run build -Dplatform=macos-aarch64`.

Point your alias at the checkout root. Its `devplay.toml` selects the matching
build from `zig-out` for the machine running `dp`.

```sh
dp add devplay 'build-box:~/src/devplay'
dp devplay --version
```

## Bootstrap Devplay from a build box

Build `dp` for the receiving machine with `mise run build` on the build box.
Then run this from an interactive terminal on the receiving machine and approve
the recipe when prompted.

```sh
ssh build-box '~/code/devplay/bootstrap.sh' | bash -
```

The script copies the matching binary to a temporary directory. On a fresh
install, it saves the `dp` alias and runs `dp install dp`. Rerun the same
command to update an existing Devplay-managed `dp` from its saved source.

The script uses the build box's SSH address and port from the connection. If
you rely on settings under an SSH config alias, pass that alias to the script.

```sh
ssh build-box '~/code/devplay/bootstrap.sh build-box' | bash -
```

A fresh install puts the launcher in `~/.local/bin`. Add that directory to
your shell's `PATH` if needed.

## Keep a copy on PATH

```sh
dp install daw --as my-daw
my-daw ./session.daw
dp update my-daw
dp uninstall my-daw
```

The installed command runs offline with its bundled files. Devplay puts its
launcher in `~/.local/bin` or another directory on `PATH` selected with
`--bin-dir`.

Install the same alias under several names with `--as` to pin each copy
independently. `dp update <command>` pulls from that command's recorded source.

`dp uninstall` takes the installed command name and keeps the saved alias.
`dp remove daw` deletes the alias and uninstalls every command pinned from it,
including commands installed with `--as`. Both commands refuse to delete a
replacement at the recorded launcher path. For installs made before Devplay
recorded the originating alias, use `dp uninstall <command>` directly.

## Reference

| Command | What it does |
| --- | --- |
| `dp add --force daw 'studio-box:~/src/my-daw'` | Save or replace an alias. |
| `dp add daw 'ssh://studio-box:2222/srv/my-daw'` | Save a remote project on a specific SSH port. |
| `dp remove daw` | Remove a saved alias and its pinned commands. |
| `dp uninstall my-daw` | Uninstall a pinned command and keep its saved alias. |
| `dp list` | List saved aliases and their sources in alphabetical order. |
| `dp --help-config` | Show the recipe format and a copyable example. |
| `dp --refresh daw` | Pull a fresh copy and reuse recipe approval. |
| `dp --offline daw` | Run the last successful pull. |
