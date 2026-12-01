use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output},
};

use sha2::{Digest, Sha256};
use tempfile::TempDir;

const SOURCE: &str = "build-box:~/project/";
const RECIPE: &[u8] = b"files = ['tool']\ncommand = ['tool']\n";

struct Fixture {
    root: TempDir,
    bin: PathBuf,
    project: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        let project = root.path().join("project");
        fs::create_dir(&bin).unwrap();
        fs::create_dir(&project).unwrap();
        fs::write(project.join("devplay.toml"), RECIPE).unwrap();
        Self::executable(&project.join("tool"), b"#!/bin/sh\nprintf 'pinned\n'\n");
        Self::executable(
            &bin.join("rsync"),
            b"#!/bin/sh\nfor destination do :; done\nexec /bin/cp -Rp \"$TEST_PROJECT\"/. \"$destination\"\n",
        );
        let fixture = Self { root, bin, project };
        let approvals = fixture
            .config()
            .join("devplay/approvals")
            .join(format!("{:x}", Sha256::digest(SOURCE.as_bytes())));
        fs::create_dir_all(&approvals).unwrap();
        fs::write(approvals.join(format!("{:x}", Sha256::digest(RECIPE))), []).unwrap();
        fixture
    }

    fn executable(path: &Path, bytes: &[u8]) {
        fs::write(path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn config(&self) -> PathBuf {
        self.root.path().join("config")
    }

    fn data(&self) -> PathBuf {
        self.root.path().join("data")
    }

    fn installation(&self, name: &str) -> PathBuf {
        self.data().join("devplay/installed").join(name)
    }

    fn alias(&self, name: &str) -> PathBuf {
        self.config().join("devplay/aliases").join(name)
    }

    fn dp(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_dp"))
            .current_dir(self.root.path())
            .env("XDG_CONFIG_HOME", self.config())
            .env("XDG_DATA_HOME", self.data())
            .env("PATH", &self.bin)
            .env("TEST_PROJECT", &self.project)
            .args(args)
            .output()
            .unwrap()
    }

    fn succeeds(&self, args: &[&str]) {
        let output = self.dp(args);
        assert!(
            output.status.success(),
            "dp {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn fails(&self, args: &[&str], message: &str) {
        let output = self.dp(args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "dp {args:?} succeeded");
        assert!(stderr.contains(message), "dp {args:?}: {stderr}");
    }

    fn assert_uninstalled(&self, name: &str) {
        assert!(self.bin.join(name).symlink_metadata().is_err());
        assert!(
            self.installation(name)
                .join("current")
                .symlink_metadata()
                .is_err()
        );
        assert!(!self.installation(name).join("builds").exists());
    }
}

#[test]
fn uninstall_removes_all_builds_and_keeps_the_saved_alias() {
    let fixture = Fixture::new();
    fixture.succeeds(&["add", "daw", SOURCE]);
    fixture.succeeds(&["install", "daw", "--as", "my-daw", "--bin-dir", "bin"]);
    fixture.succeeds(&["update", "my-daw"]);
    let output = Command::new(fixture.bin.join("my-daw")).output().unwrap();
    assert_eq!(output.stdout, b"pinned\n");

    fixture.succeeds(&["uninstall", "my-daw"]);
    fixture.assert_uninstalled("my-daw");
    assert!(fixture.alias("daw").is_file());
    fixture.fails(&["uninstall", "my-daw"], "is not installed by Devplay");
    fixture.succeeds(&["install", "daw", "--as", "my-daw", "--bin-dir", "bin"]);
}

#[test]
fn remove_follows_the_originating_alias_through_renames_and_source_changes() {
    let fixture = Fixture::new();
    fixture.succeeds(&["add", "daw", SOURCE]);
    fixture.succeeds(&["add", "other", SOURCE]);
    fixture.succeeds(&["install", "daw", "--bin-dir", "bin"]);
    fixture.succeeds(&["install", "daw", "--as", "my-daw", "--bin-dir", "bin"]);
    fixture.succeeds(&["install", "other", "--bin-dir", "bin"]);
    fixture.succeeds(&["update", "my-daw"]);
    fixture.succeeds(&["add", "--force", "daw", "other-box:~/new-project"]);

    fixture.succeeds(&["remove", "daw"]);
    fixture.assert_uninstalled("daw");
    fixture.assert_uninstalled("my-daw");
    assert!(!fixture.alias("daw").exists());
    assert!(fixture.alias("other").is_file());
    assert!(fixture.bin.join("other").is_file());
}

#[test]
fn uninstall_and_remove_refuse_replaced_launchers() {
    let fixture = Fixture::new();
    let launcher = fixture.bin.join("daw");
    Fixture::executable(&launcher, b"unrelated command");
    fixture.fails(&["uninstall", "daw"], "is not installed by Devplay");
    assert_eq!(fs::read(&launcher).unwrap(), b"unrelated command");
    fs::remove_file(&launcher).unwrap();
    fixture.succeeds(&["add", "daw", SOURCE]);
    fixture.succeeds(&["install", "daw", "--bin-dir", "bin"]);
    fs::remove_file(&launcher).unwrap();

    Fixture::executable(&launcher, b"replacement command");
    fixture.fails(&["uninstall", "daw"], "refusing to remove");
    assert_eq!(fs::read(&launcher).unwrap(), b"replacement command");
    fs::remove_file(&launcher).unwrap();

    let other = fixture.project.join("tool");
    symlink(&other, &launcher).unwrap();
    fixture.fails(&["remove", "daw"], "refusing to remove");
    assert_eq!(fs::read_link(&launcher).unwrap(), other);
    assert!(fixture.alias("daw").is_file());
    assert!(fixture.installation("daw").join("current").is_dir());

    fs::remove_file(launcher).unwrap();
    fixture.succeeds(&["remove", "daw"]);
    fixture.assert_uninstalled("daw");
}

#[test]
fn legacy_install_can_be_uninstalled_by_command_name() {
    let fixture = Fixture::new();
    fixture.succeeds(&["add", "daw", SOURCE]);
    fixture.succeeds(&["install", "daw", "--as", "my-daw", "--bin-dir", "bin"]);
    fs::remove_file(fixture.installation("my-daw").join("current/alias-path")).unwrap();
    fixture.succeeds(&["remove", "daw"]);
    assert!(fixture.bin.join("my-daw").is_file());
    fixture.succeeds(&["uninstall", "my-daw"]);
    fixture.assert_uninstalled("my-daw");
}

#[test]
fn uninstall_finishes_interrupted_build_cleanup() {
    let fixture = Fixture::new();
    fixture.succeeds(&["add", "daw", SOURCE]);
    fixture.succeeds(&["install", "daw", "--bin-dir", "bin"]);
    let installation = fixture.installation("daw");
    let marker = installation.join("uninstalling");
    fs::remove_file(fixture.bin.join("daw")).unwrap();
    fs::rename(installation.join("current"), &marker).unwrap();

    fixture.succeeds(&["uninstall", "daw"]);
    fixture.assert_uninstalled("daw");
    assert!(marker.symlink_metadata().is_err());
}
