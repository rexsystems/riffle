//! Settings and paired devices of the host, one JSON file.

use anyhow::{Context, Result};
use riffle_media::capture::Method;
use riffle_proto::{
    DEFAULT_PORT,
    identity::{PublicKey, write_private},
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Folder for everything Riffle stores. `RIFFLE_HOME` replaces it, which also
/// allows several independent copies on one computer.
pub fn dir() -> PathBuf {
    if let Some(d) = std::env::var_os("RIFFLE_HOME") {
        return d.into();
    }
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::home_dir().map(|h| h.join(".config")));
    base.unwrap_or_else(|| PathBuf::from(".")).join("riffle")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct App {
    pub name: String,
    /// Run by the system shell.
    pub command: String,
}

/// What the person at the host can choose.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub name: String,
    pub port: u16,
    pub capture: Method,
    pub display: u32,
    /// Extra entries for the client's list, besides the desktop and Steam.
    pub apps: Vec<App>,
}

impl Default for Settings {
    fn default() -> Self {
        Self { name: crate::system::computer_name(), port: DEFAULT_PORT, capture: Method::Auto, display: 0, apps: vec![] }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Paired {
    pub name: String,
    pub key: PublicKey,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    #[serde(flatten)]
    pub settings: Settings,
    pub paired: Vec<Paired>,
}

impl Config {
    pub fn path(dir: &Path) -> PathBuf {
        dir.join("host.json")
    }

    pub fn load(dir: &Path) -> Result<Self> {
        let path = Self::path(dir);
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).with_context(|| format!("{} has a mistake in it", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        write_private(&Self::path(dir), serde_json::to_string_pretty(self)?.as_bytes())
    }

    pub fn find(&self, key: &PublicKey) -> Option<&Paired> {
        self.paired.iter().find(|p| p.key == *key)
    }

    pub fn add(&mut self, name: String, key: PublicKey) {
        self.paired.retain(|p| p.key != key);
        self.paired.push(Paired { name, key });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hand_written_files_work() {
        let c: Config = serde_json::from_str(r#"{ "display": 1, "apps": [{ "name": "Doom", "command": "doom" }] }"#).unwrap();
        assert_eq!((c.settings.display, c.settings.port, c.settings.apps.len()), (1, DEFAULT_PORT, 1));
        let again: Config = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(again, c);
    }
}
