# Devplay

`dp` pulls build outputs over SSH and runs them locally with your working
directory, environment, and arguments.

## Quick start

```sh
cargo install --path . --locked
```

Requires a Unix client, Rust 1.89+ to build, an SSH connection, and rsync 3.2+
on both machines.

Check in `devplay.toml` at the project root on the dev box.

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

Devplay shows the full recipe and asks for approval the first time it sees
each version. Approval trusts that project to supply builds that run with
your local permissions. Rsync reuses unchanged files by size and mtime.

## Keep a copy on PATH

```sh
dp install daw --as my-daw
my-daw ./session.daw
dp update my-daw
```

The installed command runs offline with its bundled files. Devplay puts its
launcher in `~/.local/bin` or another directory on `PATH` selected with
`--bin-dir`.

## Reference

| Command | What it does |
| --- | --- |
| `dp --help-config` | Show the recipe format and a copyable example. |
| `dp --refresh daw` | Pull a fresh copy and reuse recipe approval. |
| `dp --offline daw` | Run the last successful pull. |
