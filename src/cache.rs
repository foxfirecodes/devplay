use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use rustix::io::{FdFlags, fcntl_getfd, fcntl_setfd};
use tempfile::NamedTempFile;

use crate::{
    bundle::{self, BundleCommand, is_bundle_name, open_lock},
    recipe::{self, RECIPE, Recipe},
    remote::Source,
};

pub struct Cache {
    root: PathBuf,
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
        let root = cache.join(key.as_str());
        fs::create_dir_all(&root).context("create project cache")?;
        let lock = open_lock(&root.join("lock")).context("open project cache lock")?;
        lock.lock().context("lock project cache")?;
        Ok(Self { root, _lock: lock })
    }

    pub fn prepare(
        self,
        config: &Path,
        source: &Source,
        offline: bool,
        refresh: bool,
    ) -> Result<CachedTool> {
        let current = if refresh { None } else { self.current()? };
        if offline {
            let current = current.context("no cached bundle; run dp online first")?;
            let bytes = Recipe::read(&current.join(RECIPE))?;
            let approval = bundle::approval_dir(config, source).join(recipe::digest(&bytes));
            ensure!(
                approval.try_exists()?,
                "cached recipe requires approval; run dp online"
            );
            let command = BundleCommand::open(&current, Recipe::parse(&bytes)?)?;
            return CachedTool::open(&current, command);
        }

        let (stage, command) =
            bundle::stage(&self.root, config, source, current.as_deref(), "run")?;
        let tool = CachedTool::open(stage.path(), command)?;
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
