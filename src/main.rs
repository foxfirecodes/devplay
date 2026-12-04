mod bundle;
mod cache;
mod install;
mod recipe;
mod recipe_env;
mod source;

use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    io,
    io::Write,
    path::{Path, PathBuf},
    process::ExitCode,
};

use anyhow::{Context, Result, ensure};
use clap::{CommandFactory, Parser, Subcommand, error::ErrorKind};
use tempfile::NamedTempFile;

use crate::{
    bundle::BundleCommand,
    cache::Cache,
    install::Installation,
    recipe::{RECIPE, Recipe},
    source::Source,
};

const RUN_INSTALLED: &str = ".run-installed";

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
    /// Run the last successfully synced bundle without pulling files.
    #[arg(long)]
    offline: bool,
    #[command(subcommand)]
    command: Option<Action>,
}

#[derive(Subcommand)]
enum Action {
    /// Save a short name for a local or SSH project.
    Add {
        name: String,
        source: Source,
        /// Replace the source if the alias already exists.
        #[arg(long)]
        force: bool,
    },
    /// Remove a saved alias and uninstall its pinned commands.
    Remove { name: String },
    /// List saved aliases and their sources.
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
    /// Uninstall a pinned command while keeping its saved alias.
    Uninstall { name: String },
    /// Run an alias or a direct SSH project reference.
    Run {
        tool: String,
        /// Arguments for the tool, after --.
        #[arg(last = true)]
        args: Vec<OsString>,
    },
    #[command(name = RUN_INSTALLED, hide = true)]
    RunInstalled {
        bundle: PathBuf,
        alias: String,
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
    if let Action::RunInstalled {
        bundle,
        alias,
        args,
    } = action
    {
        let recipe = Recipe::parse(&Recipe::read(&bundle.join(RECIPE))?)?;
        return BundleCommand::open(&bundle, recipe)?.exec(Some(&alias), args);
    }
    let config = state_dir("XDG_CONFIG_HOME", ".config")?;
    let aliases = config.join("aliases");
    if matches!(
        action,
        Action::Add { .. } | Action::Remove { .. } | Action::List | Action::Uninstall { .. }
    ) {
        ensure!(
            !cli.refresh && !cli.offline,
            "--refresh and --offline apply to runs"
        );
    }
    let (source, alias, args) = match action {
        Action::Add {
            name,
            source,
            force,
        } => {
            check_alias(&name)?;
            ensure!(
                !matches!(
                    name.as_str(),
                    "add" | "remove" | "list" | "run" | "install" | "update" | "uninstall" | "help"
                ),
                "'{name}' is a built-in command"
            );
            let _lock = lock_alias(&config, &name)?;
            fs::create_dir_all(&aliases).context("create alias directory")?;
            let mut entry = NamedTempFile::new_in(&aliases).context("create alias")?;
            entry.write_all(source.to_string().as_bytes())?;
            let path = aliases.join(&name);
            let saved = if force {
                entry.persist(path)
            } else {
                entry.persist_noclobber(path)
            };
            match saved {
                Ok(_) => return Ok(()),
                Err(error) if !force && error.error.kind() == io::ErrorKind::AlreadyExists => {
                    anyhow::bail!("alias '{name}' already exists. Use dp add --force to replace it")
                }
                Err(error) => return Err(error).with_context(|| format!("save alias '{name}'")),
            }
        }
        Action::Remove { name } => {
            check_alias(&name)?;
            let _lock = lock_alias(&config, &name)?;
            let entry = aliases.join(&name);
            match fs::symlink_metadata(&entry) {
                Ok(metadata) => ensure!(!metadata.is_dir(), "alias '{name}' is a directory"),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    anyhow::bail!("unknown alias '{name}'")
                }
                Err(error) => return Err(error).with_context(|| format!("inspect alias '{name}'")),
            }
            let alias = aliases.canonicalize()?.join(&name);
            let data = state_dir("XDG_DATA_HOME", ".local/share")?;
            Installation::uninstall_alias(&data, &alias)?;
            return fs::remove_file(alias).with_context(|| format!("remove alias '{name}'"));
        }
        Action::List => return list_aliases(&aliases),
        Action::Install {
            alias,
            name,
            bin_dir,
        } => {
            ensure!(!cli.offline, "--offline applies to runs");
            check_alias(&alias)?;
            let _lock = lock_alias(&config, &alias)?;
            let source = load_alias(&aliases, &alias)?;
            let name = name.as_deref().unwrap_or(&alias);
            check_name(name, "command name")?;
            let data = state_dir("XDG_DATA_HOME", ".local/share")?;
            let launcher = Installation::open(&data, name)?.install(
                &config,
                name,
                source,
                aliases.canonicalize()?.join(&alias),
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
        Action::Uninstall { name } => {
            check_name(&name, "command name")?;
            let data = state_dir("XDG_DATA_HOME", ".local/share")?;
            Installation::uninstall_named(&data, &name)?;
            println!("Uninstalled {name}");
            return Ok(());
        }
        Action::Run { tool, args } if tool.contains(':') => (Source::ssh(&tool)?, None, args),
        Action::Run { tool, args } => (load_alias(&aliases, &tool)?, Some(tool), args),
        Action::RunInstalled { .. } => unreachable!(),
        Action::Tool(words) => {
            let mut words = words.into_iter();
            let name = words.next().context("expected an alias")?;
            let name = name.to_str().context("alias must be UTF-8")?;
            (
                load_alias(&aliases, name)?,
                Some(name.to_owned()),
                words.collect(),
            )
        }
    };
    let cache_root = state_dir("XDG_CACHE_HOME", ".cache")?;
    let cached =
        Cache::open(&cache_root, &source)?.prepare(&config, &source, cli.offline, cli.refresh)?;
    cached.inherit_lease()?;
    cached.command.exec(alias.as_deref(), args)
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
        .with_context(|| format!("unknown alias '{name}'; use dp add {name} <source>"))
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

fn lock_alias(config: &Path, name: &str) -> Result<File> {
    // Keep the lock separate from the alias file, which add and remove can replace.
    let dir = config.join("alias-locks");
    fs::create_dir_all(&dir).context("create alias lock directory")?;
    let lock = bundle::open_lock(&dir.join(name)).context("open alias lock")?;
    bundle::lock_operation(&lock, "alias")?;
    Ok(lock)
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
