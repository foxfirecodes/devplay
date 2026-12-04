use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use rustix::io::{FdFlags, fcntl_getfd, fcntl_setfd};
use tempfile::NamedTempFile;

use crate::{
    bundle::{self, BundleCommand, is_bundle_name, lock_operation, open_lock},
    recipe::{self, RECIPE, Recipe},
    source::Source,
};

pub struct Cache {
    project: PathBuf,
    // Serialize syncs and pointer changes for this project. Executions hold their own lease.
    _lock: File,
}

pub struct CachedTool {
    pub command: BundleCommand,
    lease: File,
}

impl Cache {
    pub fn open(cache: &Path, source: &Source) -> Result<Self> {
        let key = recipe::digest(source.to_string().as_bytes());
        let project = cache.join(key.as_str());
        fs::create_dir_all(&project).context("create project cache")?;
        let lock = open_lock(&project.join("lock")).context("open project cache lock")?;
        lock_operation(&lock, "project cache")?;
        Ok(Self {
            project,
            _lock: lock,
        })
    }

    pub fn prepare(
        self,
        config: &Path,
        source: &Source,
        offline: bool,
        refresh: bool,
    ) -> Result<CachedTool> {
        let target = recipe::local_target();
        let root = self.project.join(&target);
        let current = if refresh { None } else { Self::current(&root)? };
        if offline {
            let current = match current {
                Some(current) => Some(current),
                // Older versions stored one bundle directly in the project cache.
                None => Self::current(&self.project)?,
            }
            .with_context(|| format!("no cached bundle for {target}; run dp online first"))?;
            let bytes = Recipe::read(&current.join(RECIPE))?;
            let approval = bundle::approval_dir(config, source).join(recipe::digest(&bytes));
            ensure!(
                approval.try_exists()?,
                "cached recipe requires approval; run dp online"
            );
            let command = BundleCommand::open(&current, Recipe::parse(&bytes)?)?;
            return CachedTool::open(&current, command);
        }

        fs::create_dir_all(&root).context("create platform cache")?;
        let (stage, command) = bundle::stage(&root, config, source, current.as_deref(), "run")?;
        let tool = CachedTool::open(stage.path(), command)?;
        let bundle_name = stage
            .path()
            .file_name()
            .context("name staged bundle")?
            .to_owned();

        let mut pointer = NamedTempFile::new_in(&root).context("stage cache pointer")?;
        pointer.write_all(bundle_name.as_encoded_bytes())?;
        let bundle = stage.keep();
        pointer
            .persist(root.join("current"))
            .context("activate synced bundle")?;
        Self::collect_retired(&root, &bundle);
        Ok(tool)
    }

    fn current(root: &Path) -> Result<Option<PathBuf>> {
        match fs::read_to_string(root.join("current")) {
            Ok(name) => {
                ensure!(
                    is_bundle_name(&name),
                    "invalid cache pointer; retry with --refresh"
                );
                let bundle = root.join(name);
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

    fn collect_retired(root: &Path, current: &Path) {
        let Ok(entries) = fs::read_dir(root) else {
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
    fn open(bundle: &Path, command: BundleCommand) -> Result<Self> {
        let lease = open_lock(&bundle.join("lease")).context("open bundle lease")?;
        lease.lock_shared().context("lease cached bundle")?;
        Ok(Self { command, lease })
    }

    pub fn inherit_lease(&self) -> Result<()> {
        let flags = fcntl_getfd(&self.lease).context("read bundle lease flags")?;
        fcntl_setfd(&self.lease, flags - FdFlags::CLOEXEC).context("pass bundle lease to tool")?;
        Ok(())
    }
}
