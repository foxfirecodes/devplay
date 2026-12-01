use std::{
    ffi::OsString,
    fmt,
    io::Write,
    net::Ipv6Addr,
    path::Path,
    process::{Command, Stdio},
    str::FromStr,
};

use anyhow::{Context, Result, ensure};
use tempfile::NamedTempFile;

#[derive(Clone, Debug)]
pub struct Source {
    host: String,
    port: Option<u16>,
    directory: String,
}

impl FromStr for Source {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        let (host, port, directory) = if let Some(url) = value.strip_prefix("ssh://") {
            let path_start = url
                .find('/')
                .context("expected ssh://HOST:PORT/project/path")?;
            let (authority, directory) = url.split_at(path_start);
            let (host, port) = authority.rsplit_once(':').context("expected an SSH port")?;
            let port = port
                .parse::<u16>()
                .ok()
                .filter(|&port| port != 0)
                .context("invalid SSH port")?;
            (host, Some(port), directory)
        } else {
            let (host, directory) = value
                .split_once(':')
                .context("expected HOST:/absolute/project/path or HOST:~/project/path")?;
            (host, None, directory)
        };
        let valid_ssh_name = |name: &str| {
            !name.is_empty()
                && !name.starts_with('-')
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        };
        let (user, address) = host
            .split_once('@')
            .map_or((None, host), |(user, address)| (Some(user), address));
        let ipv6 = port.is_some()
            && address
                .strip_prefix('[')
                .and_then(|address| address.strip_suffix(']'))
                .is_some_and(|address| address.parse::<Ipv6Addr>().is_ok());
        ensure!(
            user.is_none_or(valid_ssh_name) && (valid_ssh_name(address) || ipv6),
            "invalid SSH host; use a hostname, SSH config alias, or bracketed IPv6 address in an SSH URL"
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
            port,
            directory,
        })
    }
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.port {
            Some(port) => write!(f, "ssh://{}:{port}{}", self.host, self.directory),
            None => write!(f, "{}:{}", self.host, self.directory),
        }
    }
}

impl Source {
    fn rsync_target(&self) -> String {
        // SSH starts the remote rsync in the login user's home. With -s, the
        // remote shell does not see the path, so pass a relative path directly.
        if let Some(path) = self.directory.strip_prefix("~/") {
            format!("{}:./{path}", self.host)
        } else {
            format!("{}:{}", self.host, self.directory)
        }
    }

    pub fn pull(&self, paths: &[String], destination: &Path, basis: Option<&Path>) -> Result<()> {
        let mut list = NamedTempFile::new().context("create rsync file list")?;
        for path in paths {
            // The ./ prefix also keeps rsync from interpreting leading # or ; as comments.
            write!(list, "./{path}\0")?;
        }

        let mut command = Command::new("rsync");
        command.arg("-s");
        match self.port {
            Some(port) => command.arg(format!("--rsh=ssh -p {port}")),
            None => command.arg("--rsh=ssh"),
        };
        command.args([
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
    fn accepts_explicit_ports_and_bracketed_ipv6_addresses() {
        for (source, target) in [
            ("me@127.0.0.1:2222/a project", "me@127.0.0.1:/a project/"),
            (
                "me@[2001:db8::1]:2222/a project",
                "me@[2001:db8::1]:/a project/",
            ),
        ] {
            let source = format!("ssh://{source}/");
            let parsed: Source = source.parse().unwrap();
            assert_eq!(parsed.port, Some(2222));
            assert_eq!(parsed.to_string(), source);
            assert_eq!(parsed.rsync_target(), target);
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
            "ssh://box:/project",
            "ssh://box:0/project",
            "ssh://box:65536/project",
            "ssh://-box:2222/project",
            "ssh://[not-an-ip]:2222/project",
        ] {
            assert!(source.parse::<Source>().is_err(), "{source}");
        }
    }
}
