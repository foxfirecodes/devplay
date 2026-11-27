use std::{
    env,
    ffi::OsStr,
    fs::{self, File},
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
    bundle::{self, BundleCommand, is_bundle_name, open_lock},
    remote::Source,
};

pub struct Installation {
    root: PathBuf,
    _lock: File,
}

struct Registration {
    source: Source,
    launcher: PathBuf,
}

impl Installation {
    pub fn open(data: &Path, name: &str) -> Result<Self> {
        let root = data.join("installed").join(name);
        fs::create_dir_all(root.join("builds")).context("create installation directory")?;
        let lock = open_lock(&root.join("lock")).context("open installation lock")?;
        lock.lock().context("lock installation")?;
        Ok(Self { root, _lock: lock })
    }

    pub fn install(
        &self,
        config: &Path,
        name: &str,
        source: Source,
        bin_dir: Option<&Path>,
    ) -> Result<PathBuf> {
        ensure!(
            self.current()?.is_none(),
            "'{name}' is already installed; use dp update {name}"
        );
        let launcher = find_launcher_path(name, bin_dir)?;
        self.deploy(config, Registration { source, launcher }, None, "install")
    }

    pub fn update(&self, config: &Path, name: &str, refresh: bool) -> Result<PathBuf> {
        let current = self
            .current()?
            .with_context(|| format!("'{name}' is not installed; use dp install first"))?;
        let registration = Registration::read(&current)?;
        let basis = (!refresh).then_some(current.as_path());
        self.deploy(config, registration, basis, "update")
    }

    fn current(&self) -> Result<Option<PathBuf>> {
        match fs::read_link(self.root.join("current")) {
            Ok(target) => {
                ensure!(
                    target.parent() == Some(Path::new("builds"))
                        && target
                            .file_name()
                            .and_then(OsStr::to_str)
                            .is_some_and(is_bundle_name),
                    "invalid installation pointer"
                );
                let build = self.root.join(target);
                ensure!(build.is_dir(), "installed build is missing");
                Ok(Some(build))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).context("read installation pointer"),
        }
    }

    fn deploy(
        &self,
        config: &Path,
        registration: Registration,
        basis: Option<&Path>,
        action: &str,
    ) -> Result<PathBuf> {
        let Registration { source, launcher } = &registration;
        let target = self.root.join("current/launch");
        launcher_exists(launcher, &target)?;

        let builds = self.root.join("builds");
        let (stage, command) = bundle::stage(&builds, config, source, basis, action)?;
        registration.write(stage.path())?;
        write_launcher(&stage.path().join("launch"), &command)?;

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
        })
    }

    fn write(&self, build: &Path) -> Result<()> {
        fs::write(build.join("source"), self.source.to_string())
            .context("record installed source")?;
        fs::write(
            build.join("launcher-path"),
            self.launcher.as_os_str().as_bytes(),
        )
        .context("record installed launcher path")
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

fn write_launcher(path: &Path, command: &BundleCommand) -> Result<()> {
    let mut script = File::create_new(path).context("create launcher")?;
    script.write_all(b"#!/bin/sh\nexec ")?;
    write_shell_arg(&mut script, command.executable.as_os_str())?;
    for arg in &command.default_args {
        script.write_all(b" ")?;
        write_shell_arg(&mut script, OsStr::new(arg))?;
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

    #[test]
    fn launcher_passes_arguments_literally_through_a_path_with_quotes() {
        let root = TempDir::new().unwrap();
        let executable = root.path().join("tool 'with spaces'");
        fs::write(&executable, b"#!/bin/sh\nprintf '[%s]' \"$@\"\nexit 23\n").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let launcher = root.path().join("launch");
        write_launcher(
            &launcher,
            &BundleCommand {
                executable,
                default_args: vec![
                    "$HOME".into(),
                    "quoted 'arg'".into(),
                    "".into(),
                    "a\nb".into(),
                ],
            },
        )
        .unwrap();
        let output = Command::new(launcher)
            .args(["a b", "--help"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(23));
        assert_eq!(output.stdout, b"[$HOME][quoted 'arg'][][a\nb][a b][--help]");
    }
}
