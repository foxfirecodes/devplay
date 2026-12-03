use std::{
    env,
    ffi::OsString,
    fmt,
    io::{self, BufRead, BufReader, IsTerminal, Seek, Write},
    net::Ipv6Addr,
    path::{self, Path},
    process::{Command, ExitStatus, Stdio},
    str::FromStr,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use tempfile::NamedTempFile;

#[derive(Clone, Debug)]
pub enum Source {
    Local(String),
    Ssh {
        host: String,
        port: Option<u16>,
        directory: String,
    },
}

impl FromStr for Source {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        // A colon before the first slash denotes a host, as in rsync. Use ./
        // to disambiguate a local directory whose name contains a colon.
        let first = value.split('/').next().unwrap_or_default();
        if first.contains(':') {
            return Self::ssh(value);
        }
        ensure!(!value.is_empty(), "expected a local project path");
        let directory = match value.strip_prefix("~/") {
            Some(path) => crate::home_dir()?.join(path.trim_start_matches('/')),
            None if value == "~" => crate::home_dir()?,
            None => value.into(),
        };
        let directory = path::absolute(directory).context("resolve local project path")?;
        let is_root = directory.parent().is_none();
        let directory = directory
            .to_str()
            .context("local project path must be UTF-8")?;
        ensure!(
            !directory.chars().any(char::is_control),
            "local project path cannot contain control characters"
        );
        let directory = if is_root {
            directory
        } else {
            directory.trim_end_matches('/')
        };
        Ok(Self::Local(directory.into()))
    }
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local(directory) => f.write_str(directory),
            Self::Ssh {
                host,
                port: Some(port),
                directory,
            } => {
                write!(f, "ssh://{host}:{port}{directory}")
            }
            Self::Ssh {
                host,
                port: None,
                directory,
            } => write!(f, "{host}:{directory}"),
        }
    }
}

impl Source {
    pub fn ssh(value: &str) -> Result<Self> {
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
        Ok(Self::Ssh {
            host: host.into(),
            port,
            directory,
        })
    }

    fn rsync_target(&self) -> String {
        // SSH starts the remote rsync in the login user's home. With -s, the
        // remote shell does not see the path, so pass a relative path directly.
        match self {
            Self::Local(directory) => directory.clone(),
            Self::Ssh {
                host, directory, ..
            } => match directory.strip_prefix("~/") {
                Some(path) => format!("{host}:./{path}"),
                None => format!("{host}:{directory}"),
            },
        }
    }

    pub fn pull(
        &self,
        paths: &[String],
        destination: &Path,
        basis: Option<&Path>,
        show_progress: bool,
    ) -> Result<()> {
        let mut list = NamedTempFile::new().context("create rsync file list")?;
        for path in paths {
            // The ./ prefix also keeps rsync from interpreting leading # or ; as comments.
            write!(list, "./{path}\0")?;
        }

        let mut command = Command::new("rsync");
        let progress_label = match self {
            Self::Local(_) => {
                // Local builds can replace same-size files within the same second.
                command.arg("--modify-window=-1");
                "Copying"
            }
            Self::Ssh { port, .. } => {
                command.arg("-s");
                match port {
                    Some(port) => command.arg(format!("--rsh=ssh -p {port}")),
                    None => command.arg("--rsh=ssh"),
                };
                "Downloading"
            }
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
        let interactive = show_progress
            && io::stderr().is_terminal()
            && env::var_os("TERM").as_deref() != Some("dumb".as_ref());
        if interactive {
            command.args(["--info=progress2", "--outbuf=N"]);
        }
        command
            .arg("--")
            .arg(self.rsync_target())
            .arg(destination)
            .stdin(list.reopen().context("reopen rsync file list")?);
        let status = if interactive {
            pull_with_progress(&mut command, progress_label)?
        } else {
            command
                .stdout(Stdio::null())
                .status()
                .context("launch rsync")?
        };
        ensure!(status.success(), "rsync from {self} failed ({status})");
        Ok(())
    }
}

fn pull_with_progress(command: &mut Command, label: &str) -> Result<ExitStatus> {
    // Keep diagnostics off the progress line, then replay them as normal.
    let mut diagnostics = tempfile::tempfile().context("capture rsync diagnostics")?;
    let started = Instant::now();
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(diagnostics.try_clone()?)
        .spawn()
        .context("launch rsync")?;
    let stdout = child.stdout.take().context("read rsync progress")?;
    let mut terminal = io::stderr().lock();
    let mut reader = BufReader::new(stdout);
    let mut frame = Vec::new();
    let mut shown = None;
    let read_result = loop {
        frame.clear();
        match reader.read_until(b'\r', &mut frame) {
            Ok(0) => break Ok(()),
            Err(error) => break Err(error),
            Ok(_) => {}
        }
        if let Some(percent) = progress_percent(&frame)
            && shown != Some(percent)
            && (shown.is_some()
                || (percent < 100 && started.elapsed() >= Duration::from_millis(150)))
        {
            let _ = write!(terminal, "\r\x1b[2K{label} {percent}%");
            let _ = terminal.flush();
            shown = Some(percent);
        }
    };
    if shown.is_some() {
        let _ = write!(terminal, "\r\x1b[2K");
        let _ = terminal.flush();
    }
    drop(reader);
    let status = child.wait().context("wait for rsync")?;
    diagnostics.rewind()?;
    io::copy(&mut diagnostics, &mut terminal)?;
    read_result.context("read rsync progress")?;
    Ok(status)
}

fn progress_percent(frame: &[u8]) -> Option<u8> {
    let frame = str::from_utf8(frame.strip_suffix(b"\r").unwrap_or(frame)).ok()?;
    let percent: u8 = frame
        .split_ascii_whitespace()
        .nth(1)?
        .strip_suffix('%')?
        .parse()
        .ok()?;
    (percent <= 100).then_some(percent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rsync_progress_without_printing_raw_output() {
        assert_eq!(
            progress_percent(b" 1,081,344 34% 1024.00kB/s 0:00:02  \r"),
            Some(34)
        );
        assert_eq!(
            progress_percent(b" 8,192 100% 45.50MB/s 0:00:00 (xfr#1, to-chk=0/1)\n"),
            Some(100)
        );
        assert_eq!(progress_percent(b"skipping unsafe symlink"), None);
    }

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
            assert!(matches!(
                parsed,
                Source::Ssh {
                    port: Some(2222),
                    ..
                }
            ));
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
