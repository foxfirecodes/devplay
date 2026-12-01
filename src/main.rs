mod bundle;
mod cache;
mod install;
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
use clap::{CommandFactory, Parser, Subcommand, error::ErrorKind};
use tempfile::NamedTempFile;

use crate::{cache::Cache, install::Installation, remote::Source};

#[derive(Parser)]
#[command(
    version,
    about,
    arg_required_else_help = true,
    after_help = "Run a saved tool with dp <alias> [tool arguments...]."
)]
struct Cli {
    /// Print the devplay.toml recipe format and an example.
    #[arg(long)]
    help_config: bool,
    /// Pull every file again, reusing existing recipe approvals.
    #[arg(long, conflicts_with = "offline")]
    refresh: bool,
    /// Run the last successfully synced bundle without connecting.
    #[arg(long)]
    offline: bool,
    #[command(subcommand)]
    command: Option<Action>,
}

#[derive(Subcommand)]
enum Action {
    /// Save a short name for an SSH project.
    Add { name: String, source: Source },
    /// List saved aliases and their SSH sources.
    List,
    /// Install a saved tool as a persistent command on PATH.
    Install {
        alias: String,
        /// Name of the installed command. Defaults to the alias.
        #[arg(long = "as", value_name = "NAME")]
        name: Option<String>,
        /// Directory on PATH that will hold the launcher.
        #[arg(long, value_name = "DIR")]
        bin_dir: Option<PathBuf>,
    },
    /// Pull a newer build of an installed command.
    Update { name: String },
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
    if cli.help_config {
        recipe::print_help();
        return Ok(());
    }
    let action = cli.command.unwrap_or_else(|| {
        Cli::command()
            .error(ErrorKind::MissingSubcommand, "dp requires a subcommand")
            .exit()
    });
    let config = state_dir("XDG_CONFIG_HOME", ".config")?;
    let aliases = config.join("aliases");
    if matches!(action, Action::Add { .. } | Action::List) {
        ensure!(
            !cli.refresh && !cli.offline,
            "--refresh and --offline apply to runs"
        );
    }
    let (source, args) = match action {
        Action::Add { name, source } => {
            check_alias(&name)?;
            ensure!(
                !matches!(
                    name.as_str(),
                    "add" | "list" | "run" | "install" | "update" | "help"
                ),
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
        Action::List => return list_aliases(&aliases),
        Action::Install {
            alias,
            name,
            bin_dir,
        } => {
            ensure!(!cli.offline, "--offline applies to runs");
            let source = load_alias(&aliases, &alias)?;
            let name = name.as_deref().unwrap_or(&alias);
            check_name(name, "command name")?;
            let data = state_dir("XDG_DATA_HOME", ".local/share")?;
            let launcher = Installation::open(&data, name)?.install(
                &config,
                name,
                source,
                bin_dir.as_deref(),
            )?;
            println!("Installed {name} at {}", launcher.display());
            return Ok(());
        }
        Action::Update { name } => {
            ensure!(!cli.offline, "--offline applies to runs");
            check_name(&name, "command name")?;
            let data = state_dir("XDG_DATA_HOME", ".local/share")?;
            let launcher = Installation::open(&data, &name)?.update(&config, &name, cli.refresh)?;
            println!("Updated {name} at {}", launcher.display());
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
        Cache::open(&cache_root, &source)?.prepare(&config, &source, cli.offline, cli.refresh)?;
    let mut command = Command::new(&cached.command.executable);
    command.args(&cached.command.default_args).args(args);
    cached.inherit_lease()?;
    Err(command.exec()).with_context(|| format!("run {}", cached.command.executable.display()))
}

fn resolve(aliases: &Path, tool: &str) -> Result<Source> {
    if tool.contains(':') {
        tool.parse()
    } else {
        load_alias(aliases, tool)
    }
}

fn list_aliases(aliases: &Path) -> Result<()> {
    let entries = match fs::read_dir(aliases) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("list aliases"),
    };
    let mut saved = Vec::new();
    for entry in entries {
        let entry = entry.context("read alias directory entry")?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if check_alias(&name).is_ok()
            && entry.file_type().context("read alias file type")?.is_file()
            && let Some(source) = read_alias(aliases, &name)?
        {
            saved.push((name, source));
        }
    }
    saved.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
    for (name, source) in saved {
        println!("{name}\t{source}");
    }
    Ok(())
}

fn load_alias(aliases: &Path, name: &str) -> Result<Source> {
    check_alias(name)?;
    read_alias(aliases, name)?
        .with_context(|| format!("unknown alias '{name}'; use dp add {name} 'HOST:~/project/path'"))
}

fn read_alias(aliases: &Path, name: &str) -> Result<Option<Source>> {
    let entry = match fs::read_to_string(aliases.join(name)) {
        Ok(entry) => entry,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("read alias '{name}'")),
    };
    entry
        .parse()
        .map(Some)
        .with_context(|| format!("parse alias '{name}'"))
}

fn check_alias(name: &str) -> Result<()> {
    check_name(name, "alias")
}

fn check_name(name: &str, kind: &str) -> Result<()> {
    ensure!(
        !name.starts_with('-')
            && !name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
        "invalid {kind} '{name}'; use letters, digits, hyphens or underscores"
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
    let home = home_dir().with_context(|| format!("set {variable} or HOME to an absolute path"))?;
    Ok(home.join(fallback).join("devplay"))
}

fn home_dir() -> Result<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .context("HOME must be an absolute path")
}
