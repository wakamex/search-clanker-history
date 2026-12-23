//! What the user has saved, in config.json, and which agents that makes a search cover.

use crate::agents::{AGENTS, Agent, home, variable};
use crate::warn;
use anyhow::{Context, Result};
use sonic_rs::{JsonContainerTrait, JsonValueMutTrait, JsonValueTrait, Value};
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;

pub fn path() -> PathBuf {
    let base = if cfg!(windows) {
        variable("APPDATA", || home().join("AppData/Roaming"))
    } else {
        variable("XDG_CONFIG_HOME", || home().join(".config"))
    };
    base.join("search-history").join("config.json")
}

pub struct Settings(Value);

impl Settings {
    /// The saved settings. A file that cannot be read or is malformed gets a warning and counts as
    /// empty.
    pub fn read() -> Settings {
        let empty = || Settings(Value::new_object());
        let json = match fs::read(path()) {
            Ok(json) => json,
            Err(error) => {
                if error.kind() != ErrorKind::NotFound {
                    warn(format!("ignoring {}: {error}", path().display()));
                }
                return empty();
            }
        };
        match sonic_rs::from_slice::<Value>(&json) {
            Ok(settings) if settings.is_object() => Settings(settings),
            Ok(_) => {
                warn(format!("ignoring {}: expected a JSON object", path().display()));
                empty()
            }
            Err(error) => {
                warn(format!(
                    "ignoring {}: {}",
                    path().display(),
                    error.to_string().lines().next().unwrap_or_default()
                ));
                empty()
            }
        }
    }

    /// Whether the index is on, or None if that was never chosen.
    pub fn index(&self) -> Option<bool> {
        self.0["index"].as_bool()
    }

    /// The names of the agents to search, or `all`, or None if they were never chosen.
    fn agents(&self) -> Option<Vec<&str>> {
        let saved = self.0.get("agents").filter(|agents| !agents.is_null())?;
        let names: Option<Vec<&str>> =
            saved.as_array().and_then(|names| names.iter().map(|name| name.as_str()).collect());
        let Some(names) = names.filter(|names| !names.is_empty()) else {
            warn(format!(
                "ignoring the agents setting in {}: expected a non-empty list of agent names",
                path().display()
            ));
            return None;
        };
        let (known, unknown): (Vec<_>, Vec<_>) =
            names.into_iter().partition(|name| *name == "all" || agent(name).is_some());
        if !unknown.is_empty() {
            let (unknown, path) = (unknown.join(", "), path());
            warn(format!(
                "ignoring unknown agents in {}: {unknown} (known: {})",
                path.display(),
                agent_names().join(", ")
            ));
        }
        Some(known).filter(|known| !known.is_empty())
    }

    /// The agents to search, or None for every agent with history, and where that choice comes
    /// from.
    pub fn default_agents(
        &self,
        package: Option<&str>,
    ) -> (Option<Vec<&'static Agent>>, &'static str) {
        match (self.agents(), package) {
            (Some(names), _) if names == ["all"] => (None, "config file"),
            (Some(names), _) => {
                (Some(names.into_iter().filter_map(agent).collect()), "config file")
            }
            (None, Some(name)) => (Some(agent(name).into_iter().collect()), "package default"),
            (None, None) => (None, "built-in default"),
        }
    }

    /// Saves one setting, or removes it if the value is null, and keeps the others.
    pub fn save(&mut self, name: &str, value: Value) -> Result<()> {
        let settings = self.0.as_object_mut().context("the settings are an object")?;
        settings.remove(&name);
        if !value.is_null() {
            settings.insert(&name, value);
        }
        let path = path();
        let write = || match self.0.as_object().is_some_and(|settings| settings.is_empty()) {
            true if path.exists() => fs::remove_file(&path),
            true => Ok(()),
            false => {
                path.parent().map_or(Ok(()), fs::create_dir_all)?;
                let new = path.with_extension("json.tmp");
                fs::write(&new, sonic_rs::to_string_pretty(&self.0).unwrap_or_default() + "\n")?;
                fs::rename(&new, &path)
            }
        };
        write().with_context(|| format!("cannot save settings in {}", path.display()))
    }
}

pub fn agent(name: &str) -> Option<&'static Agent> {
    AGENTS.into_iter().find(|agent| agent.name == name)
}

/// The agents' names in alphabetical order.
pub fn agent_names() -> Vec<&'static str> {
    let mut names: Vec<_> = AGENTS.iter().map(|agent| agent.name).collect();
    names.sort_unstable();
    names
}
