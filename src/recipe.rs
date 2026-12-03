use std::{
    collections::BTreeMap,
    env,
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Write},
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::{recipe_env::RecipeEnv, remote::Source};

pub const RECIPE: &str = "devplay.toml";

const EXAMPLE: &str = r#"# devplay.toml at the project root
files = ["dist/my-tool", "dist/default-plugins/"]
command = ["dist/my-tool"]

[env]
PLUGINS_DIR = "{{install_dir}}/dist/default-plugins"
STATE_DIR = "$HOME/.local/state/{{alias_name}}"
"#;

const TARGET_EXAMPLE: &str = r#"[targets.linux-x86_64]
files = ["dist/linux-x86_64/my-tool"]
command = ["dist/linux-x86_64/my-tool"]

[targets.linux-x86_64.env]
TOOL_DIR = "{{install_dir}}/dist/linux-x86_64"

[targets.macos-aarch64]
files = ["dist/macos-aarch64/my-tool"]
command = ["dist/macos-aarch64/my-tool"]
"#;

pub fn print_help() {
    print!(
        r"Put {RECIPE} at the project root on the build machine.

{EXAMPLE}
files    List existing build outputs relative to the project root.
         Directories are copied recursively and paths keep their layout.
         Use literal paths without '..'. Include any runtime assets.

command  List the executable path followed by any default arguments.
         Include the executable in files directly or inside a listed directory.
         Arguments are literal. Devplay appends the caller's arguments.

env      Set variables for the launched tool. Entries run in order, starting
         from the caller's environment, then the selected target can override them.
         Use $VAR or ${{VAR}} to expand a variable. An unset variable expands to empty.
         Use {{{{install_dir}}}} for the synced files directory and {{{{alias_name}}}}
         for the saved alias. In double quotes, use \\$ and \\{{{{ for literal $ and {{{{.

For platform-specific builds, put files and command inside targets.<os>-<arch>
tables. Devplay selects the exact match for the machine running dp.

{TARGET_EXAMPLE}
Replace the example paths with this project's actual build outputs.
The recipe describes what to copy and run. Keep building as usual.
"
    );
}

pub fn local_target() -> String {
    format!("{}-{}", env::consts::OS, env::consts::ARCH)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecipeFile {
    files: Option<Vec<String>>,
    command: Option<Vec<String>>,
    #[serde(default)]
    env: RecipeEnv,
    targets: Option<BTreeMap<String, Recipe>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recipe {
    pub files: Vec<String>,
    pub command: Vec<String>,
    #[serde(default)]
    pub env: RecipeEnv,
}

impl Recipe {
    pub fn read(path: &Path) -> Result<Vec<u8>> {
        ensure!(
            fs::symlink_metadata(path)
                .with_context(|| format!("find {RECIPE}"))?
                .is_file(),
            "{RECIPE} must be a regular file"
        );
        fs::read(path).with_context(|| format!("read {RECIPE}"))
    }

    pub fn parse(bytes: &[u8]) -> Result<Self> {
        Self::parse_for(bytes, &local_target())
    }

    fn parse_for(bytes: &[u8], target: &str) -> Result<Self> {
        let text = std::str::from_utf8(bytes).context("recipe must be UTF-8")?;
        let RecipeFile {
            files,
            command,
            env,
            targets,
        } = toml::from_str(text).with_context(|| format!("parse {RECIPE}"))?;
        let mut recipe = match (files, command, targets) {
            (Some(files), Some(command), None) => Self {
                files,
                command,
                env,
            },
            (None, None, Some(mut targets)) => {
                ensure!(
                    !targets.is_empty(),
                    "recipe targets must contain at least one platform"
                );
                let mut selected = targets.remove(target).with_context(|| {
                    let available = targets.keys().cloned().collect::<Vec<_>>().join(", ");
                    format!("{RECIPE} has no target for {target}; available targets: {available}")
                })?;
                let mut env = env;
                env.extend(selected.env);
                selected.env = env;
                selected
            }
            _ => {
                anyhow::bail!("{RECIPE} must define either top-level files and command or targets")
            }
        };
        ensure!(
            !recipe.files.is_empty(),
            "recipe files must contain at least one path"
        );
        for path in &mut recipe.files {
            *path = relative_path(path)?;
        }
        recipe.files.sort_unstable();
        recipe.files.dedup();
        let entry = recipe
            .command
            .first_mut()
            .context("recipe command must contain an executable path")?;
        *entry = relative_path(entry)?;
        ensure!(
            recipe.command.iter().all(|arg| !arg.contains('\0')),
            "recipe command arguments cannot contain NUL bytes"
        );
        Ok(recipe)
    }
}

fn relative_path(value: &str) -> Result<String> {
    ensure!(
        !value.chars().any(char::is_control),
        "recipe paths cannot contain control characters"
    );
    let mut path = PathBuf::new();
    for component in Path::new(value).components() {
        match component {
            Component::Normal(part) => path.push(part),
            Component::CurDir => {}
            _ => anyhow::bail!("expected a project-relative path without '..', got {value:?}"),
        }
    }
    ensure!(
        !path.as_os_str().is_empty(),
        "recipe path cannot be empty or '.'"
    );
    Ok(path
        .into_os_string()
        .into_string()
        .expect("the input is UTF-8"))
}

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn review(source: &Source, bytes: &[u8], action: &str) -> Result<()> {
    let mut terminal = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .context("recipe review required; rerun dp from an interactive terminal")?;
    writeln!(terminal, "Review {RECIPE} from {source}:")?;
    writeln!(terminal, "----------------------------------------")?;
    // Render control and invisible characters as text, even when supplied by the remote.
    for ch in std::str::from_utf8(bytes)?.chars() {
        if ch.is_ascii_graphic() || matches!(ch, ' ' | '\t' | '\n') {
            write!(terminal, "{ch}")?;
        } else {
            write!(terminal, "{}", ch.escape_unicode())?;
        }
    }
    if !bytes.ends_with(b"\n") {
        writeln!(terminal)?;
    }
    writeln!(terminal, "----------------------------------------")?;
    writeln!(
        terminal,
        "Future builds from this source can run with your local permissions and environment."
    )?;
    write!(terminal, "Approve this recipe and {action}? [y/N] ")?;
    terminal.flush()?;
    let mut answer = String::new();
    BufReader::new(terminal).read_line(&mut answer)?;
    ensure!(
        matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"),
        "recipe was not approved"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_help_example_is_a_valid_recipe() {
        let recipe = Recipe::parse(EXAMPLE.as_bytes()).unwrap();
        assert_eq!(recipe.files, ["dist/default-plugins", "dist/my-tool"]);
        assert_eq!(recipe.command, ["dist/my-tool"]);
    }

    #[test]
    fn selects_platform_files_and_command() {
        let bytes = TARGET_EXAMPLE.as_bytes();
        let linux = Recipe::parse_for(bytes, "linux-x86_64").unwrap();
        assert_eq!(linux.files, ["dist/linux-x86_64/my-tool"]);
        assert_eq!(linux.command, ["dist/linux-x86_64/my-tool"]);
        let macos = Recipe::parse_for(bytes, "macos-aarch64").unwrap();
        assert_eq!(macos.files, ["dist/macos-aarch64/my-tool"]);
        assert_eq!(macos.command, ["dist/macos-aarch64/my-tool"]);
        let error = Recipe::parse_for(bytes, "macos-x86_64").err().unwrap();
        assert!(error.to_string().contains(
            "no target for macos-x86_64; available targets: linux-x86_64, macos-aarch64"
        ));
    }

    #[test]
    fn rejects_mixing_flat_and_platform_recipes() {
        let mixed = format!("{EXAMPLE}\n{TARGET_EXAMPLE}");
        assert!(Recipe::parse_for(mixed.as_bytes(), "linux-x86_64").is_err());
    }

    #[test]
    fn retains_bundled_layout_and_literal_default_arguments() {
        let recipe = Recipe::parse(
            br#"
            files = ["dist/app", "./dist/default plugins/"]
            command = ["./dist/app", "--label", "a b", "$LITERAL"]
        "#,
        )
        .unwrap();
        assert_eq!(recipe.files, ["dist/app", "dist/default plugins"]);
        assert_eq!(recipe.command, ["dist/app", "--label", "a b", "$LITERAL"]);
    }

    #[test]
    fn reports_invalid_environment_entries() {
        for (entry, message) in [
            ("KEY = 3", "expected a string"),
            ("'A=B' = 'value'", "invalid env variable name"),
            (r#"KEY = "\u0000""#, "value cannot contain NUL bytes"),
            ("KEY = '{{typo}}'", "unknown placeholder {{typo}}"),
        ] {
            let recipe = format!("files = ['tool']\ncommand = ['tool']\n[env]\n{entry}");
            let error = Recipe::parse(recipe.as_bytes()).err().unwrap();
            assert!(format!("{error:#}").contains(message), "{error:#}");
        }
    }

    #[test]
    fn rejects_unsafe_paths_and_unknown_recipe_fields() {
        for bytes in [
            r#"files = ["dist/../app"]
command = ["app"]"#,
            r#"files = ["dist"]
command = ["/bin/sh"]"#,
            r#"files = ["dist"]
command = ["dist/app"]
init = "something""#,
        ] {
            assert!(Recipe::parse(bytes.as_bytes()).is_err(), "{bytes}");
        }
    }
}
