use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn run_dp(config: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dp"))
        .env("XDG_CONFIG_HOME", config)
        .env("XDG_DATA_HOME", config)
        .env("PATH", "")
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn list_shows_saved_aliases_and_sources_in_name_order() {
    let config = tempfile::tempdir().unwrap();
    let dp = |args: &[&str]| run_dp(config.path(), args);

    let empty = dp(&["list"]);
    assert!(empty.status.success());
    assert!(empty.stdout.is_empty());

    assert!(dp(&["add", "zeta", "build-box:~/zeta"]).status.success());
    assert!(
        dp(&["add", "alpha", "build-box:~/a project"])
            .status
            .success()
    );
    let inspect = dp(&["add", "inspect", "build-box:~/inspect"]);
    assert!(inspect.status.success());
    let aliases = config.path().join("devplay/aliases");
    fs::write(aliases.join(".tmp123"), b"staged entry").unwrap();
    fs::create_dir(aliases.join("directory")).unwrap();

    let listed = dp(&["list"]);
    assert!(listed.status.success());
    assert_eq!(
        listed.stdout,
        b"alpha\tbuild-box:~/a project/\ninspect\tbuild-box:~/inspect/\nzeta\tbuild-box:~/zeta/\n"
    );
}
