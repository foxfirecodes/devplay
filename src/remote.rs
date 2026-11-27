use std::{
    ffi::OsString,
    fmt,
    io::Write,
    path::Path,
    process::{Command, Stdio},
    str::FromStr,
};

use anyhow::{Context, Result, ensure};
use tempfile::NamedTempFile;

#[derive(Clone, Debug)]
pub struct Source {
    host: String,
    directory: String,
}

impl FromStr for Source {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        let (host, directory) = value
            .split_once(':')
            .context("expected HOST:/absolute/project/path or HOST:~/project/path")?;
        ensure!(
            host.split('@').count() <= 2
                && host.split('@').all(|part| {
                    !part.is_empty()
                        && !part.starts_with('-')
                        && part.bytes().all(|byte| {
                            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
                        })
                }),
            "invalid SSH host; use a hostname or SSH config alias, optionally prefixed with user@"
        );
        ensure!(
            (directory.starts_with('/') || directory.starts_with("~/") || directory == "~")
                && !directory
                    .chars()
                    .any(|ch| { ch.is_control() || matches!(ch, '*' | '?' | '[' | ']' | '\\') }),
            "expected a remote project path starting with / or ~, without control or glob characters"
        );
        let directory = format!("{}/", directory.trim_end_matches('/'));
        Ok(Self {
            host: host.into(),
            directory,
        })
    }
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.host, self.directory)
    }
}

impl Source {
    fn rsync_target(&self) -> String {
        // SSH starts the remote rsync in the login user's home. With -s, the
        // remote shell does not see the path, so pass a relative path directly.
        if let Some(path) = self.directory.strip_prefix("~/") {
            format!("{}:./{path}", self.host)
        } else {
            self.to_string()
        }
    }

    pub fn pull(&self, paths: &[String], destination: &Path, basis: Option<&Path>) -> Result<()> {
        let mut list = NamedTempFile::new().context("create rsync file list")?;
        for path in paths {
            // The ./ prefix also keeps rsync from interpreting leading # or ; as comments.
            write!(list, "./{path}\0")?;
        }

        let mut command = Command::new("rsync");
        command.args([
            "-s",
            "--rsh=ssh",
            "--recursive",
            "--times",
            "--perms",
            "--chmod=Du+rwx",
            "--links",
            "--safe-links",
            "--from0",
            "--files-from=-",
        ]);
        if let Some(basis) = basis {
            let mut option = OsString::from("--link-dest=");
            option.push(basis);
            command.arg(option);
        }
        let status = command
            .arg("--")
            .arg(self.rsync_target())
            .arg(destination)
            .stdin(list.reopen().context("reopen rsync file list")?)
            .stdout(Stdio::null())
            .status()
            .context("launch rsync")?;
        ensure!(status.success(), "rsync from {self} failed ({status})");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_ssh_aliases_and_literal_spaces_in_the_remote_path() {
        let source: Source = "me@dev-box:/home/me/a project///".parse().unwrap();
        assert_eq!(source.to_string(), "me@dev-box:/home/me/a project/");
        assert_eq!(source.rsync_target(), source.to_string());
    }

    #[test]
    fn resolves_tilde_paths_from_the_ssh_users_home() {
        let source: Source = "me@dev-box:~/a project".parse().unwrap();
        assert_eq!(source.to_string(), "me@dev-box:~/a project/");
        assert_eq!(source.rsync_target(), "me@dev-box:./a project/");
        for input in ["dev-box:~", "dev-box:~/"] {
            assert_eq!(
                input.parse::<Source>().unwrap().rsync_target(),
                "dev-box:./"
            );
        }
    }

    #[test]
    fn rejects_ssh_options_and_non_project_paths() {
        for source in [
            "-oProxyCommand:/project",
            "box:relative",
            "box:/p/*",
            "box::module",
            "box:~someone/project",
            "box:~/p/*",
        ] {
            assert!(source.parse::<Source>().is_err(), "{source}");
        }
    }
}
