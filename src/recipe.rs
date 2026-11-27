use std::{
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Write},
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::remote::Source;

pub const RECIPE: &str = "devplay.toml";

const EXAMPLE: &str = r#"# devplay.toml at the project root
files = ["dist/my-tool", "dist/default-plugins/"]
command = ["dist/my-tool"]
"#;

pub fn print_help() {
    print!(
        "Put {RECIPE} at the project root on the build machine.

{EXAMPLE}
files    List existing build outputs relative to the project root.
         Directories are copied recursively and paths keep their layout.
         Use literal paths without '..'. Include any runtime assets.

command  List the executable path followed by any default arguments.
         Include the executable in files directly or inside a listed directory.
         Arguments are literal. Devplay appends the caller's arguments.

Replace the example paths with this project's actual build outputs.
The recipe describes what to copy and run. Keep building as usual.
"
    );
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recipe {
    pub files: Vec<String>,
    pub command: Vec<String>,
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
        let text = std::str::from_utf8(bytes).context("recipe must be UTF-8")?;
        let mut recipe: Self = toml::from_str(text).with_context(|| format!("parse {RECIPE}"))?;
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
