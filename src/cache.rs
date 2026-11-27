use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use rustix::io::{FdFlags, fcntl_getfd, fcntl_setfd};
use tempfile::{NamedTempFile, TempDir};

use crate::{
    recipe::{self, RECIPE, Recipe},
    remote::Source,
};

pub struct Cache {
    root: PathBuf,
    approvals: PathBuf,
    // Serialize syncs and pointer changes for this project. Executions hold their own lease.
    _lock: File,
}

pub struct CachedTool {
    pub executable: PathBuf,
    pub default_args: Vec<String>,
    lease: File,
}

impl Cache {
    pub fn open(cache: &Path, config: &Path, source: &Source) -> Result<Self> {
        let key = recipe::digest(source.to_string().as_bytes());
        let root = cache.join(key.as_str());
        fs::create_dir_all(&root).context("create project cache")?;
        let lock = open_lock(&root.join("lock")).context("open project cache lock")?;
        lock.lock().context("lock project cache")?;
        Ok(Self {
            root,
            approvals: config.join("approvals").join(key),
            _lock: lock,
        })
    }

    pub fn prepare(self, source: &Source, offline: bool, refresh: bool) -> Result<CachedTool> {
        let current = if refresh { None } else { self.current()? };
        if offline {
            let current = current.context("no cached bundle; run dp online first")?;
            let bytes = Recipe::read(&current.join(RECIPE))?;
            let approval = self.approvals.join(recipe::digest(&bytes));
            ensure!(
                approval.try_exists()?,
                "cached recipe requires approval; run dp online"
            );
            return CachedTool::open(&current, Recipe::parse(&bytes)?);
        }

        let recipe_dir = TempDir::new_in(&self.root).context("stage recipe")?;
        source
            .pull(&[RECIPE.into()], recipe_dir.path(), None)
            .with_context(|| format!("fetch {RECIPE}"))?;
        let bytes = Recipe::read(&recipe_dir.path().join(RECIPE))?;
        let recipe = Recipe::parse(&bytes)?;
        let approval = self.approvals.join(recipe::digest(&bytes));
        if !approval.try_exists()? {
            recipe::review(source, &bytes)?;
            fs::create_dir_all(&self.approvals).context("create approval directory")?;
            fs::write(approval, []).context("save recipe approval")?;
        }

        let stage = tempfile::Builder::new()
            .prefix("bundle-")
            .tempdir_in(&self.root)
            .context("stage build outputs")?;
        let files = stage.path().join("files");
        fs::create_dir(&files)?;
        let basis = current.map(|path| path.join("files"));
        source
            .pull(&recipe.files, &files, basis.as_deref())
            .context("sync build outputs")?;
        for path in &recipe.files {
            fs::symlink_metadata(files.join(path))
                .with_context(|| format!("missing build output {path:?}"))?;
        }
        fs::write(stage.path().join(RECIPE), bytes).context("save synced recipe")?;
        let tool = CachedTool::open(stage.path(), recipe)?;
        let bundle_name = stage
            .path()
            .file_name()
            .context("name staged bundle")?
            .to_owned();

        let mut pointer = NamedTempFile::new_in(&self.root).context("stage cache pointer")?;
        pointer.write_all(bundle_name.as_encoded_bytes())?;
        let bundle = stage.keep();
        pointer
            .persist(self.root.join("current"))
            .context("activate synced bundle")?;
        self.collect_retired(&bundle);
        Ok(tool)
    }

    fn current(&self) -> Result<Option<PathBuf>> {
        match fs::read_to_string(self.root.join("current")) {
            Ok(name) => {
                ensure!(
                    is_bundle_name(&name),
                    "invalid cache pointer; retry with --refresh"
                );
                let bundle = self.root.join(name);
                ensure!(
                    bundle.is_dir(),
                    "cached bundle is missing; retry with --refresh"
                );
                Ok(Some(bundle))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).context("read cache pointer"),
        }
    }

    fn collect_retired(&self, current: &Path) {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path == current || !entry.file_name().to_str().is_some_and(is_bundle_name) {
                continue;
            }
            // A process from an older pull can still load plugins relative to its executable.
            if let Ok(lease) = open_lock(&path.join("lease"))
                && lease.try_lock().is_ok()
            {
                let _ = fs::remove_dir_all(path);
            }
        }
    }
}

impl CachedTool {
    fn open(bundle: &Path, recipe: Recipe) -> Result<Self> {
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

        let lease = open_lock(&bundle.join("lease")).context("open bundle lease")?;
        lease.lock_shared().context("lease cached bundle")?;
        Ok(Self {
            executable,
            default_args: command.collect(),
            lease,
        })
    }

    pub fn inherit_lease(&self) -> Result<()> {
        let flags = fcntl_getfd(&self.lease).context("read bundle lease flags")?;
        fcntl_setfd(&self.lease, flags - FdFlags::CLOEXEC).context("pass bundle lease to tool")?;
        Ok(())
    }
}

fn open_lock(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

fn is_bundle_name(name: &str) -> bool {
    name.strip_prefix("bundle-").is_some_and(|suffix| {
        !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}
