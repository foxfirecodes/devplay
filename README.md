# Devplay

`dp` syncs a tool from a remote project's build outputs and runs it locally. Build as usual on the remote machine, then type `dp <alias>` locally.

## Install

Build and install the CLI from this checkout.

```sh
cargo install --path . --locked
```

Devplay requires a Unix client, Rust 1.89+ to build, OpenSSH on the client, and rsync 3.2+ on both machines. The dev server needs ordinary SSH access to the project and its build outputs.

## Set up a project

Check in a `devplay.toml` at the project root.

```toml
files = ["dist/MyDAW", "dist/default-plugins/"]
command = ["dist/MyDAW"]
```

List files or directories by their paths relative to the project root. Directories are synced recursively. The local bundle preserves the paths, executable bits, and relative symlinks that stay within the bundle. Include symlink targets in the paths you sync. The first element of `command` is the path to the bundled executable. Any remaining elements are literal default arguments, followed by the arguments from your invocation.

On your local machine, save an alias using the dev server's SSH hostname or a host from your SSH config. You can use an absolute path or start the path with `~/` for the SSH user's home directory.

```sh
dp add daw 'studio-box:~/src/my-daw'
DAW_LOG=debug dp daw --help
dp daw ./session.daw
```

To try a project directly, use `dp run` and put any tool arguments after `--`.

```sh
dp run 'studio-box:~/src/my-daw' -- --help
```

The tool runs in your local working directory with your exported environment, input, output, and exit status. Treat bundled files as read-only. Store user settings and generated data outside the bundle.

## Review and sync

The first time you run a recipe, Devplay shows the full file on your terminal and requires explicit approval. Approval is local and applies to the exact recipe at that SSH project reference. If a recipe changes, Devplay asks again. Previously approved recipes stay approved if restored. Approval trusts that project to supply future builds running with your local permissions and environment.

Each online invocation fetches the recipe and syncs the listed outputs. Rsync reuses unchanged files by size and modification time. Added and removed plugins are reflected in the next successful pull. A failed transfer leaves the previous bundle available. A build that rewrites outputs during the pull may produce a bundle containing files from different builds.

```sh
dp --refresh daw ./session.daw  # pull into a fresh cache, preserving recipe approval
dp --offline daw ./session.daw  # use the last successfully synced, approved bundle
```

Use `--refresh` when files may have changed without changing their size or modification time. Use `--offline` when you explicitly want the cached build.

## Put a tool on PATH

```sh
dp install daw --as my-daw
my-daw ./session.daw
dp update my-daw
```

`dp install` uses the alias as the command name by default. It puts a launcher in
`~/.local/bin` if that directory is on `PATH`. Choose another directory on
`PATH` with `--bin-dir`. Devplay refuses to overwrite an existing command or
install one that an earlier entry on `PATH` would shadow.

The launcher runs locally, even when SSH or `dp` is unavailable. Each installed
bundle lives under `$XDG_DATA_HOME/devplay/installed` (default
`~/.local/share/devplay/installed`), separate from the run cache. Bundled assets
stay next to the executable, and the launcher passes through your working
directory, environment, and arguments.

`dp update` takes the installed command name and uses the same recipe approval
and incremental sync as `dp run`. It switches builds only after the pull
succeeds. Use `dp --refresh update my-daw` for a clean pull. Superseded
installed bundles are retained so a running process can still load its files.
