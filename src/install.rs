use std::{
    env,
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use tempfile::TempDir;

use crate::{
    RUN_INSTALLED,
    bundle::{self, BundleCommand, is_bundle_name, lock_operation, open_lock},
    source::Source,
};

pub struct Installation {
    root: PathBuf,
    _lock: File,
}

struct Registration {
    source: Source,
    launcher: PathBuf,
    alias: Option<PathBuf>,
}

impl Installation {
    pub fn open(data: &Path, name: &str) -> Result<Self> {
        let root = data.join("installed").join(name);
        fs::create_dir_all(&root).context("create installation directory")?;
        let lock = open_lock(&root.join("lock")).context("open installation lock")?;
        Self::lock(root, lock)
    }

    fn open_existing(root: PathBuf) -> Result<Option<Self>> {
        match fs::symlink_metadata(&root) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Ok(None),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("inspect installation directory"),
        }
        let lock = match OpenOptions::new()
            .read(true)
            .write(true)
            .open(root.join("lock"))
        {
            Ok(lock) => lock,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("open installation lock"),
        };
        Self::lock(root, lock).map(Some)
    }

    fn lock(root: PathBuf, lock: File) -> Result<Self> {
        lock_operation(&lock, "installation")?;
        Ok(Self { root, _lock: lock })
    }

    pub fn install(
        &self,
        config: &Path,
        name: &str,
        source: Source,
        alias: PathBuf,
        bin_dir: Option<&Path>,
    ) -> Result<PathBuf> {
        self.finish_uninstall()?;
        ensure!(
            self.current()?.is_none(),
            "'{name}' is already installed; use dp update {name}"
        );
        let launcher = find_launcher_path(name, bin_dir)?;
        let registration = Registration {
            source,
            launcher,
            alias: Some(alias),
        };
        self.deploy(config, registration, None, "install")
    }

    pub fn update(&self, config: &Path, name: &str, refresh: bool) -> Result<PathBuf> {
        let current = self
            .current()?
            .with_context(|| format!("'{name}' is not installed; use dp install first"))?;
        let registration = Registration::read(&current)?;
        let basis = (!refresh).then_some(current.as_path());
        self.deploy(config, registration, basis, "update")
    }

    pub fn uninstall_named(data: &Path, name: &str) -> Result<()> {
        let installation = Self::open_existing(data.join("installed").join(name))?
            .with_context(|| format!("'{name}' is not installed by Devplay"))?;
        ensure!(
            installation.uninstall(None)?,
            "'{name}' is not installed by Devplay"
        );
        Ok(())
    }

    pub fn uninstall_alias(data: &Path, alias: &Path) -> Result<()> {
        let entries = match fs::read_dir(data.join("installed")) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error).context("list installations"),
        };
        for entry in entries {
            let entry = entry.context("read installation directory entry")?;
            let Some(installation) = Self::open_existing(entry.path())? else {
                continue;
            };
            installation
                .uninstall(Some(alias))
                .with_context(|| format!("uninstall '{}'", entry.file_name().display()))?;
        }
        Ok(())
    }

    fn uninstall(&self, alias: Option<&Path>) -> Result<bool> {
        if self.finish_uninstall()? {
            return Ok(true);
        }
        let Some(current) = self.current()? else {
            return Ok(false);
        };
        if let Some(alias) = alias
            && Registration::read_alias(&current)?.as_deref() != Some(alias)
        {
            return Ok(false);
        }
        let registration = Registration::read(&current)?;
        let launcher = &registration.launcher;
        ensure!(
            launcher.file_name() == self.root.file_name(),
            "invalid installed launcher path"
        );
        match fs::read_link(launcher) {
            Ok(link) if link == self.root.join("current/launch") => {
                fs::remove_file(launcher)
                    .with_context(|| format!("remove launcher at {}", launcher.display()))?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            _ => anyhow::bail!(
                "refusing to remove {} because it is not this Devplay installation's launcher",
                launcher.display()
            ),
        }
        fs::rename(self.root.join("current"), self.root.join("uninstalling"))
            .context("deactivate installed build")?;
        self.finish_uninstall()
    }

    fn finish_uninstall(&self) -> Result<bool> {
        // Keep the marker until cleanup succeeds so an interrupted uninstall can resume.
        let marker = self.root.join("uninstalling");
        if self.build_pointer("uninstalling")?.is_none() {
            return Ok(false);
        }
        ensure!(
            self.build_pointer("current")?.is_none(),
            "pending uninstall conflicts with an active installation"
        );
        match fs::remove_dir_all(self.root.join("builds")) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("remove installed builds"),
        }
        fs::remove_file(marker).context("finish uninstall")?;
        Ok(true)
    }

    fn current(&self) -> Result<Option<PathBuf>> {
        let Some(build) = self.build_pointer("current")? else {
            return Ok(None);
        };
        let metadata = fs::symlink_metadata(&build).context("inspect installed build")?;
        ensure!(metadata.is_dir(), "installed build is not a directory");
        Ok(Some(build))
    }

    fn build_pointer(&self, name: &str) -> Result<Option<PathBuf>> {
        match fs::read_link(self.root.join(name)) {
            Ok(target) => {
                ensure!(
                    target.parent() == Some(Path::new("builds"))
                        && target
                            .file_name()
                            .and_then(OsStr::to_str)
                            .is_some_and(is_bundle_name),
                    "invalid installation pointer"
                );
                Ok(Some(self.root.join(target)))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("read '{name}' installation pointer")),
        }
    }

    fn deploy(
        &self,
        config: &Path,
        registration: Registration,
        basis: Option<&Path>,
        action: &str,
    ) -> Result<PathBuf> {
        let Registration {
            source, launcher, ..
        } = &registration;
        let target = self.root.join("current/launch");
        launcher_exists(launcher, &target)?;

        let builds = self.root.join("builds");
        fs::create_dir_all(&builds).context("create installed builds directory")?;
        let (stage, command) = bundle::stage(&builds, config, source, basis, action)?;
        registration.write(stage.path())?;
        let alias = registration
            .alias
            .as_deref()
            .and_then(Path::file_name)
            // Installations that predate alias tracking retain their command name.
            .or_else(|| self.root.file_name())
            .context("name installed command")?;
        write_launcher(stage.path(), &command, alias)?;

        let switch = TempDir::new_in(&self.root).context("stage installation pointer")?;
        let next = switch.path().join("next");
        let build_name = stage.path().file_name().context("name installed build")?;
        symlink(Path::new("builds").join(build_name), &next)
            .context("prepare installation pointer")?;

        let create_launcher = !launcher_exists(launcher, &target)?;
        if create_launcher {
            symlink(&target, launcher)
                .with_context(|| format!("put command on PATH at {}", launcher.display()))?;
        }
        if let Err(error) = fs::rename(next, self.root.join("current")) {
            if create_launcher && fs::read_link(launcher).is_ok_and(|link| link == target) {
                let _ = fs::remove_file(launcher);
            }
            return Err(error).context("activate installed build");
        }
        let _ = stage.keep();
        // Older builds can still be in use by processes started through the PATH launcher.
        Ok(registration.launcher)
    }
}

impl Registration {
    fn read(build: &Path) -> Result<Self> {
        let source = fs::read_to_string(build.join("source")).context("read installed source")?;
        let launcher =
            fs::read(build.join("launcher-path")).context("read installed launcher path")?;
        let launcher = PathBuf::from(OsStr::from_bytes(&launcher));
        ensure!(launcher.is_absolute(), "invalid installed launcher path");
        Ok(Self {
            source: source.parse().context("parse installed source")?,
            launcher,
            alias: Self::read_alias(build)?,
        })
    }

    fn read_alias(build: &Path) -> Result<Option<PathBuf>> {
        let bytes = match fs::read(build.join("alias-path")) {
            Ok(bytes) => bytes,
            // Existing builds may predate alias tracking.
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("read installed alias path"),
        };
        let alias = PathBuf::from(OsStr::from_bytes(&bytes));
        ensure!(alias.is_absolute(), "invalid installed alias path");
        Ok(Some(alias))
    }

    fn write(&self, build: &Path) -> Result<()> {
        fs::write(build.join("source"), self.source.to_string())
            .context("record installed source")?;
        fs::write(
            build.join("launcher-path"),
            self.launcher.as_os_str().as_bytes(),
        )
        .context("record installed launcher path")?;
        if let Some(alias) = &self.alias {
            fs::write(build.join("alias-path"), alias.as_os_str().as_bytes())
                .context("record installed alias path")?;
        }
        Ok(())
    }
}

fn launcher_exists(path: &Path, target: &Path) -> Result<bool> {
    match fs::read_link(path) {
        Ok(link) if link == target => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        _ => anyhow::bail!(
            "another command already exists at {}; choose a different name or bin directory",
            path.display()
        ),
    }
}

fn find_launcher_path(name: &str, bin_dir: Option<&Path>) -> Result<PathBuf> {
    let cwd = env::current_dir().context("find current directory")?;
    let dir = match bin_dir {
        Some(path) => cwd.join(path),
        None => crate::home_dir()?.join(".local/bin"),
    };
    let resolved_dir = dir.canonicalize().unwrap_or_else(|_| dir.clone());
    let search_path = env::var_os("PATH").context("PATH is unset")?;
    for entry in env::split_paths(&search_path) {
        let entry = cwd.join(entry);
        let entry = entry.canonicalize().unwrap_or(entry);
        if entry == resolved_dir {
            fs::create_dir_all(&dir).context("create bin directory")?;
            return Ok(dir.canonicalize()?.join(name));
        }
        let candidate = entry.join(name);
        ensure!(
            !candidate
                .metadata()
                .is_ok_and(|meta| { meta.is_file() && meta.permissions().mode() & 0o111 != 0 }),
            "existing command {} comes first on PATH; choose another name or --bin-dir",
            candidate.display()
        );
    }
    anyhow::bail!(
        "{} is not on PATH; use --bin-dir to select a directory on PATH",
        dir.display()
    )
}

fn write_launcher(build: &Path, command: &BundleCommand, alias: &OsStr) -> Result<()> {
    let mut script = File::create_new(build.join("launch")).context("create launcher")?;
    script.write_all(b"#!/bin/sh\nexec ")?;
    if command.env.is_empty() {
        write_shell_arg(&mut script, command.executable.as_os_str())?;
        for arg in &command.default_args {
            script.write_all(b" ")?;
            write_shell_arg(&mut script, OsStr::new(arg))?;
        }
    } else {
        // Keep the evaluator with this build so the launcher works on its own.
        let runner = build.join("runner");
        fs::copy(
            env::current_exe().context("find Devplay executable")?,
            &runner,
        )
        .context("copy Devplay runner into installed build")?;
        write_shell_arg(&mut script, runner.as_os_str())?;
        for arg in [
            OsStr::new(RUN_INSTALLED),
            build.as_os_str(),
            alias,
            OsStr::new("--"),
        ] {
            script.write_all(b" ")?;
            write_shell_arg(&mut script, arg)?;
        }
    }
    script.write_all(b" \"$@\"\n")?;
    script.set_permissions(fs::Permissions::from_mode(0o755))?;
    Ok(())
}

fn write_shell_arg(output: &mut impl Write, value: &OsStr) -> io::Result<()> {
    output.write_all(b"'")?;
    for (index, part) in value.as_bytes().split(|&byte| byte == b'\'').enumerate() {
        if index > 0 {
            output.write_all(b"'\\''")?;
        }
        output.write_all(part)?;
    }
    output.write_all(b"'")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    use crate::recipe::Recipe;

    #[test]
    fn launcher_passes_arguments_literally_through_a_path_with_quotes() {
        let root = TempDir::new().unwrap();
        fs::create_dir(root.path().join("files")).unwrap();
        let executable = root.path().join("files/tool 'with spaces'");
        fs::write(&executable, b"#!/bin/sh\nprintf '[%s]' \"$@\"\nexit 23\n").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let launcher = root.path().join("launch");
        let recipe = Recipe::parse(
            br#"files = ["tool 'with spaces'"]
command = ["tool 'with spaces'", "$HOME", "quoted 'arg'", "", "a\nb"]"#,
        )
        .unwrap();
        let command = BundleCommand::open(root.path(), recipe).unwrap();
        write_launcher(root.path(), &command, OsStr::new("tool")).unwrap();
        let output = Command::new(launcher)
            .args(["a b", "--help"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(23));
        assert_eq!(output.stdout, b"[$HOME][quoted 'arg'][][a\nb][a b][--help]");
    }
}
