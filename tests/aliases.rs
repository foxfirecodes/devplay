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
fn replacing_an_alias_requires_force_and_removing_it_frees_the_name() {
    let config = tempfile::tempdir().unwrap();
    let entry = config.path().join("devplay/aliases/daw");
    let dp = |args: &[&str]| run_dp(config.path(), args);

    assert!(dp(&["add", "daw", "old-box:~/project"]).status.success());
    let duplicate = dp(&["add", "daw", "new-box:~/project"]);
    assert!(!duplicate.status.success());
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("dp add --force"));
    assert_eq!(fs::read_to_string(&entry).unwrap(), "old-box:~/project/");

    let replaced = dp(&["add", "--force", "daw", "new-box:~/project"]);
    assert!(replaced.status.success());
    assert_eq!(fs::read_to_string(&entry).unwrap(), "new-box:~/project/");

    assert!(dp(&["remove", "daw"]).status.success());
    let missing = dp(&["run", "daw"]);
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("unknown alias 'daw'"));
    assert!(!dp(&["remove", "daw"]).status.success());
    assert!(
        dp(&["add", "--force", "daw", "old-box:~/project"])
            .status
            .success()
    );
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
