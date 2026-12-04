use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::mpsc,
    thread,
    time::Duration,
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
        Self::executable(&project.join("tool"), b"#!/bin/sh\nprintf 'pinned\n'\n");
        Self::executable(
            &bin.join("rsync"),
            br#"#!/bin/sh
while [ "$1" != -- ]; do shift; done
shift
case "$1" in
    /*) source=$1 ;;
    *) source=$TEST_PROJECT ;;
esac
exec /bin/cp -Rp "$source"/. "$2"
"#,
        );
        let fixture = Self { root, bin, project };
        fixture.set_recipe(RECIPE);
        fixture
    }

    fn set_recipe(&self, recipe: &[u8]) {
        fs::write(self.project.join("devplay.toml"), recipe).unwrap();
        self.approve_recipe(SOURCE, recipe);
    }

    fn approve_recipe(&self, source: &str, recipe: &[u8]) {
        let approvals = self.approvals(source);
        fs::create_dir_all(&approvals).unwrap();
        fs::write(approvals.join(format!("{:x}", Sha256::digest(recipe))), []).unwrap();
    }

    fn approvals(&self, source: &str) -> PathBuf {
        self.config()
            .join("devplay/approvals")
            .join(format!("{:x}", Sha256::digest(source.as_bytes())))
    }

    fn executable(path: &Path, bytes: &[u8]) {
        fs::write(path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn config(&self) -> PathBuf {
        self.root.path().join("config")
    }

    fn cache(&self) -> PathBuf {
        self.root.path().join("cache")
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
            .env("XDG_CACHE_HOME", self.cache())
            .env("XDG_DATA_HOME", self.data())
            .env("HOME", self.root.path().join("home"))
            .env("PATH", &self.bin)
            .env("TEST_PROJECT", &self.project)
            .env_remove("DP_TEST_FORWARD")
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
fn local_installs_pin_independent_versions() {
    let fixture = Fixture::new();
    let project = fixture
        .root
        .path()
        .canonicalize()
        .unwrap()
        .join("build: local");
    let assets = project.join("dist/assets");
    fs::create_dir_all(&assets).unwrap();
    let recipe = b"files = ['dist/']\ncommand = ['dist/tool']\n";
    fs::write(project.join("devplay.toml"), recipe).unwrap();
    fixture.approve_recipe(project.to_str().unwrap(), recipe);
    Fixture::executable(
        &project.join("dist/tool"),
        b"#!/bin/sh\nexec /bin/cat \"${0%/*}/assets/version\"\n",
    );
    let version = assets.join("version");
    fs::write(&version, b"one\n").unwrap();
    fixture.succeeds(&["add", "tool", "./build: local/"]);
    assert_eq!(
        fs::read_to_string(fixture.alias("tool")).unwrap(),
        project.to_str().unwrap()
    );
    let cached = fixture.dp(&["tool"]);
    assert!(cached.status.success(), "{cached:?}");
    assert_eq!(cached.stdout, b"one\n");
    fixture.succeeds(&["install", "tool", "--as", "stable", "--bin-dir", "bin"]);

    fs::write(&version, b"second\n").unwrap();
    fixture.succeeds(&["install", "tool", "--as", "latest", "--bin-dir", "bin"]);
    let launch = |name: &str| {
        let output = Command::new(fixture.bin.join(name)).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        output.stdout
    };
    assert_eq!(launch("stable"), b"one\n");
    assert_eq!(launch("latest"), b"second\n");

    fs::write(&version, b"third build\n").unwrap();
    fixture.succeeds(&["update", "latest"]);
    fs::remove_dir_all(&project).unwrap();
    fixture.fails(&["update", "latest"], "fetch devplay.toml");
    assert_eq!(launch("stable"), b"one\n");
    assert_eq!(launch("latest"), b"third build\n");
    let offline = fixture.dp(&["--offline", "tool"]);
    assert!(offline.status.success(), "{offline:?}");
    assert_eq!(offline.stdout, b"one\n");
}

#[test]
fn launch_environment_uses_ordered_layers_and_the_active_bundle() {
    let fixture = Fixture::new();
    let target = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    let recipe = r#"
[targets.TEST_TARGET]
files = ['tool', 'plugins/']
command = ['tool', '$LITERAL']

[targets.TEST_TARGET.env]
BEFORE_OVERRIDE = "$LAYER"
LAYER = "${LAYER}/target"
AFTER_OVERRIDE = "$LAYER"
PATH = ""

[env]
BEFORE_FORWARD = "$DP_TEST_FORWARD"
DP_TEST_FORWARD = "later"
Z_FIRST = "hello"
A_SECOND = "$Z_FIRST"
LAYER = "$A_SECOND"
PLUGINS_DIR = "{{install_dir}}/plugins"
STATE_DIR = "$HOME/.local/state/{{alias_name}}"
LITERAL = "\\$Z_FIRST\\{{alias_name}}"
REFERENCE = "$LITERAL"
"#
    .replace("TEST_TARGET", &target);
    fixture.set_recipe(recipe.as_bytes());
    fs::create_dir(fixture.project.join("plugins")).unwrap();
    Fixture::executable(
        &fixture.project.join("tool"),
        br#"#!/bin/sh
[ -d "$PLUGINS_DIR" ] || exit 1
printf '[%s]\n' "$BEFORE_FORWARD" "$DP_TEST_FORWARD" "$BEFORE_OVERRIDE" "$AFTER_OVERRIDE" "$PATH" "$PLUGINS_DIR" "$STATE_DIR" "$REFERENCE" "$@"
"#,
    );

    let check = |output: Output, bundle: &Path, home: &Path, alias: &str, layer: &str| {
        assert!(output.status.success(), "{:?}", output);
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!(
                "[]\n[later]\n[hello]\n[hello/{layer}]\n[]\n[{}]\n[{}/.local/state/{alias}]\n[$Z_FIRST{{{{alias_name}}}}]\n[$LITERAL]\n[--tool-arg]\n",
                bundle.join("files/plugins").display(),
                home.display(),
            )
        );
    };
    fixture.succeeds(&["add", "daw", SOURCE]);
    fixture.succeeds(&["add", "other", SOURCE]);
    let online = fixture.dp(&["daw", "--tool-arg"]);
    let cached = fixture
        .cache()
        .join("devplay")
        .join(format!("{:x}", Sha256::digest(SOURCE.as_bytes())))
        .join(target);
    let bundle = cached.join(fs::read_to_string(cached.join("current")).unwrap());
    let home = fixture.root.path().join("home");
    check(online, &bundle, &home, "daw", "target");
    check(
        fixture.dp(&["--offline", "run", "other", "--", "--tool-arg"]),
        &bundle,
        &home,
        "other",
        "target",
    );
    fixture.fails(&["--offline", "run", SOURCE], "run a saved alias");

    fixture.succeeds(&["install", "daw", "--as", "my-daw", "--bin-dir", "bin"]);
    let installation = fixture.installation("my-daw");
    let installed = || installation.join(fs::read_link(installation.join("current")).unwrap());
    let launch_home = fixture.root.path().join("home 'at launch'");
    let launch = || {
        Command::new(fixture.bin.join("my-daw"))
            .env("HOME", &launch_home)
            .env("PATH", "")
            .env_remove("DP_TEST_FORWARD")
            .arg("--tool-arg")
            .output()
            .unwrap()
    };
    check(launch(), &installed(), &launch_home, "daw", "target");

    fixture.set_recipe(recipe.replace("/target\"", "/updated\"").as_bytes());
    fixture.succeeds(&["update", "my-daw"]);
    check(launch(), &installed(), &launch_home, "daw", "updated");
}

#[test]
fn commands_report_busy_when_an_update_holds_the_recipe_and_installation_locks() {
    let fixture = Fixture::new();
    fixture.succeeds(&["add", "daw", SOURCE]);
    fixture.succeeds(&["install", "daw", "--bin-dir", "bin"]);

    let hold_lock = |path| {
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.lock().unwrap();
        file
    };
    let approval = hold_lock(fixture.approvals(SOURCE).join("lock"));
    let installation = hold_lock(fixture.installation("daw").join("lock"));

    thread::scope(|scope| {
        let (done, release) = mpsc::channel::<()>();
        scope.spawn(move || {
            // Release the locks even if a regression makes dp wait for them.
            let _ = release.recv_timeout(Duration::from_secs(5));
            drop((approval, installation));
        });
        fixture.fails(&["daw"], "recipe approval is busy");
        fixture.fails(&["install", "daw"], "installation is busy");
        fixture.fails(&["uninstall", "daw"], "installation is busy");
        drop(done);
    });

    fixture.succeeds(&["daw"]);
    fixture.succeeds(&["uninstall", "daw"]);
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
