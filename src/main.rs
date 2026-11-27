mod cache;
mod recipe;
mod remote;

use std::{
    env,
    ffi::OsString,
    fs, io,
    io::Write,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use tempfile::NamedTempFile;

use crate::{cache::Cache, remote::Source};

#[derive(Parser)]
#[command(
    version,
    about,
    after_help = "Run a saved tool with dp <alias> [tool arguments...]."
)]
struct Cli {
    /// Pull every file again, reusing existing recipe approvals.
    #[arg(long, conflicts_with = "offline")]
    refresh: bool,
    /// Run the last successfully synced bundle without connecting.
    #[arg(long)]
    offline: bool,
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Save a short name for an SSH project.
    Add { name: String, source: Source },
    /// Run an alias or a direct SSH project reference.
    Run {
        tool: String,
        /// Arguments for the tool, after --.
        #[arg(last = true)]
        args: Vec<OsString>,
    },
    #[command(external_subcommand)]
    Tool(Vec<OsString>),
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("dp: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    let config = state_dir("XDG_CONFIG_HOME", ".config")?;
    let aliases = config.join("aliases");
    let (source, args) = match cli.command {
        Action::Add { name, source } => {
            ensure!(
                !cli.refresh && !cli.offline,
                "--refresh and --offline apply to runs"
            );
            check_alias(&name)?;
            ensure!(
                !matches!(name.as_str(), "add" | "run" | "help"),
                "'{name}' is a built-in command"
            );
            fs::create_dir_all(&aliases).context("create alias directory")?;
            let mut entry = NamedTempFile::new_in(&aliases).context("create alias")?;
            entry.write_all(source.to_string().as_bytes())?;
            entry
                .persist_noclobber(aliases.join(&name))
                .with_context(|| format!("save alias '{name}' (does it already exist?)"))?;
            return Ok(());
        }
        Action::Run { tool, args } => (resolve(&aliases, &tool)?, args),
        Action::Tool(words) => {
            let mut words = words.into_iter();
            let name = words.next().context("expected an alias")?;
            let name = name.to_str().context("alias must be UTF-8")?;
            (load_alias(&aliases, name)?, words.collect())
        }
    };
    let cache_root = state_dir("XDG_CACHE_HOME", ".cache")?;
    let cached =
        Cache::open(&cache_root, &config, &source)?.prepare(&source, cli.offline, cli.refresh)?;
    let mut command = Command::new(&cached.executable);
    command.args(&cached.default_args).args(args);
    cached.inherit_lease()?;
    Err(command.exec()).with_context(|| format!("run {}", cached.executable.display()))
}

fn resolve(aliases: &Path, tool: &str) -> Result<Source> {
    if tool.contains(':') {
        tool.parse()
    } else {
        load_alias(aliases, tool)
    }
}

fn load_alias(aliases: &Path, name: &str) -> Result<Source> {
    check_alias(name)?;
    let entry = match fs::read_to_string(aliases.join(name)) {
        Ok(entry) => entry,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            anyhow::bail!("unknown alias '{name}'; use dp add {name} 'HOST:~/project/path'");
        }
        Err(error) => return Err(error).with_context(|| format!("read alias '{name}'")),
    };
    entry
        .parse()
        .with_context(|| format!("parse alias '{name}'"))
}

fn check_alias(name: &str) -> Result<()> {
    ensure!(
        !name.starts_with('-')
            && !name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
        "invalid alias '{name}'; use letters, digits, hyphens or underscores"
    );
    Ok(())
}

fn state_dir(variable: &str, fallback: &str) -> Result<PathBuf> {
    if let Some(directory) = env::var_os(variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return Ok(directory.join("devplay"));
    }
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .with_context(|| format!("set {variable} or HOME to an absolute path"))?;
    Ok(home.join(fallback).join("devplay"))
}
