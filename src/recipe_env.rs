use std::{collections::HashMap, env, ffi::OsString, path::Path, process::Command};

use anyhow::{Context, Result, ensure};
use indexmap::IndexMap;
use serde::Deserialize;

#[derive(Default, Deserialize)]
#[serde(try_from = "IndexMap<String, String>")]
pub struct RecipeEnv(Vec<(String, Vec<Part>)>);

enum Part {
    Literal(String),
    Variable(String),
    InstallDir,
    AliasName,
}

impl RecipeEnv {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn extend(&mut self, other: Self) {
        self.0.extend(other.0);
    }

    pub fn apply(
        &self,
        command: &mut Command,
        install_dir: &Path,
        alias: Option<&str>,
    ) -> Result<()> {
        let mut values = HashMap::<&str, OsString>::new();
        for (key, parts) in &self.0 {
            let mut value = OsString::new();
            for part in parts {
                match part {
                    Part::Literal(text) => value.push(text),
                    Part::Variable(name) => {
                        if let Some(previous) = values.get(name.as_str()) {
                            value.push(previous);
                        } else if let Some(inherited) = env::var_os(name) {
                            value.push(inherited);
                        }
                    }
                    Part::InstallDir => value.push(install_dir),
                    Part::AliasName => value.push(alias.with_context(|| {
                        format!("env variable {key:?} uses {{{{alias_name}}}}; run a saved alias")
                    })?),
                }
            }
            values.insert(key, value);
        }
        command.envs(values);
        Ok(())
    }
}

impl TryFrom<IndexMap<String, String>> for RecipeEnv {
    type Error = String;

    fn try_from(entries: IndexMap<String, String>) -> Result<Self, Self::Error> {
        let mut env = Vec::with_capacity(entries.len());
        for (key, value) in entries {
            if !valid_key(&key) {
                return Err(format!("invalid env variable name {key:?}"));
            }
            let parts =
                parse_value(&value).map_err(|error| format!("env variable {key:?}: {error:#}"))?;
            env.push((key, parts));
        }
        Ok(Self(env))
    }
}

fn valid_key(name: &str) -> bool {
    !name.is_empty() && !name.contains(['=', '\0'])
}

fn parse_value(mut rest: &str) -> Result<Vec<Part>> {
    ensure!(!rest.contains('\0'), "value cannot contain NUL bytes");
    let mut parts = Vec::new();
    while !rest.is_empty() {
        let end = rest.find(['\\', '$', '{']).unwrap_or(rest.len());
        if end > 0 {
            let (literal, suffix) = rest.split_at(end);
            parts.push(Part::Literal(literal.into()));
            rest = suffix;
        } else if let Some(suffix) = rest.strip_prefix("{{") {
            let (name, suffix) = suffix
                .split_once("}}")
                .context("unclosed {{placeholder}}")?;
            parts.push(match name.trim() {
                "install_dir" => Part::InstallDir,
                "alias_name" => Part::AliasName,
                name => anyhow::bail!("unknown placeholder {{{{{name}}}}}"),
            });
            rest = suffix;
        } else if let Some(suffix) = rest.strip_prefix("${") {
            let (name, suffix) = suffix.split_once('}').context("unclosed ${variable}")?;
            ensure!(valid_key(name), "invalid variable reference {name:?}");
            parts.push(Part::Variable(name.into()));
            rest = suffix;
        } else if let Some(suffix) = rest.strip_prefix('$')
            && suffix.starts_with(|ch: char| ch.is_ascii_alphabetic() || ch == '_')
        {
            let end = suffix
                .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                .unwrap_or(suffix.len());
            let (name, suffix) = suffix.split_at(end);
            parts.push(Part::Variable(name.into()));
            rest = suffix;
        } else if let Some((literal, suffix)) =
            ["\\\\", "\\$", "\\{{"].into_iter().find_map(|escape| {
                rest.strip_prefix(escape)
                    .map(|suffix| (&escape[1..], suffix))
            })
        {
            parts.push(Part::Literal(literal.into()));
            rest = suffix;
        } else {
            parts.push(Part::Literal(rest[..1].into()));
            rest = &rest[1..];
        }
    }
    Ok(parts)
}
