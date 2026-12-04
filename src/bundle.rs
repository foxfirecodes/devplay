use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions, TryLockError},
    io,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, ensure};
use tempfile::TempDir;

use crate::{
    recipe::{self, RECIPE, Recipe},
    recipe_env::RecipeEnv,
    source::Source,
};

pub struct BundleCommand {
    pub executable: PathBuf,
    pub default_args: Vec<String>,
    pub env: RecipeEnv,
    install_dir: PathBuf,
}

impl BundleCommand {
    pub fn open(bundle: &Path, recipe: Recipe) -> Result<Self> {
        let files = bundle.join("files");
        let mut command = recipe.command.into_iter();
        let entry = command.next().context("expected a recipe executable")?;
        let executable = files.join(&entry);
        let resolved = executable
            .canonicalize()
            .with_context(|| format!("find executable {entry:?}"))?;
        ensure!(
            resolved.starts_with(files.canonicalize()?),
            "executable {entry:?} resolves outside the bundle"
        );
        let metadata = resolved.metadata()?;
        ensure!(
            metadata.is_file() && metadata.permissions().mode() & 0o111 != 0,
            "{entry:?} must be an executable file"
        );
        Ok(Self {
            executable,
            default_args: command.collect(),
            env: recipe.env,
            install_dir: files,
        })
    }

    pub fn exec(&self, alias: Option<&str>, args: Vec<OsString>) -> Result<()> {
        let mut command = Command::new(&self.executable);
        command.args(&self.default_args).args(args);
        self.env.apply(&mut command, &self.install_dir, alias)?;
        Err(command.exec()).with_context(|| format!("run {}", self.executable.display()))
    }
}

pub fn approval_dir(config: &Path, source: &Source) -> PathBuf {
    config
        .join("approvals")
        .join(recipe::digest(source.to_string().as_bytes()))
}

pub fn stage(
    root: &Path,
    config: &Path,
    source: &Source,
    basis: Option<&Path>,
    action: &str,
) -> Result<(TempDir, BundleCommand)> {
    let recipe_dir = TempDir::new_in(root).context("stage recipe")?;
    source
        .pull(&[RECIPE.into()], recipe_dir.path(), None, false)
        .with_context(|| format!("fetch {RECIPE}"))?;
    let bytes = Recipe::read(&recipe_dir.path().join(RECIPE))?;
    let recipe = Recipe::parse(&bytes)?;
    let approvals = approval_dir(config, source);
    fs::create_dir_all(&approvals).context("create approval directory")?;
    {
        let lock = open_lock(&approvals.join("lock")).context("open recipe approval lock")?;
        lock_operation(&lock, "recipe approval")?;
        let approval = approvals.join(recipe::digest(&bytes));
        if !approval.try_exists()? {
            recipe::review(source, &bytes, action)?;
            fs::write(approval, []).context("save recipe approval")?;
        }
    }

    let stage = tempfile::Builder::new()
        .prefix("bundle-")
        .tempdir_in(root)
        .context("stage build outputs")?;
    let files = stage.path().join("files");
    fs::create_dir(&files)?;
    let basis = basis.map(|path| path.join("files"));
    source
        .pull(&recipe.files, &files, basis.as_deref(), true)
        .context("sync build outputs")?;
    for path in &recipe.files {
        fs::symlink_metadata(files.join(path))
            .with_context(|| format!("missing build output {path:?}"))?;
    }
    fs::write(stage.path().join(RECIPE), bytes).context("save synced recipe")?;
    let command = BundleCommand::open(stage.path(), recipe)?;
    Ok((stage, command))
}

pub fn open_lock(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

pub fn lock_operation(lock: &File, resource: &str) -> Result<()> {
    match lock.try_lock() {
        Ok(()) => Ok(()),
        Err(TryLockError::WouldBlock) => anyhow::bail!(
            "{resource} is busy in another dp command; finish or cancel that command and retry"
        ),
        Err(TryLockError::Error(error)) => Err(error).with_context(|| format!("lock {resource}")),
    }
}

pub fn is_bundle_name(name: &str) -> bool {
    name.strip_prefix("bundle-").is_some_and(|suffix| {
        !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}
