//! Starting with the computer, for the current user, without admin rights.

use anyhow::{Context, Result};
use std::path::PathBuf;

/// What to start when the user signs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    /// The host in the background.
    Host,
    /// The app window.
    App,
}

impl Item {
    fn name(self) -> &'static str {
        match self {
            Item::Host => "Riffle Host",
            Item::App => "Riffle",
        }
    }

    fn args(self) -> &'static str {
        match self {
            Item::Host => "host --background",
            Item::App => "",
        }
    }
}

/// The program as the user started it; inside an AppImage that isn't the
/// running file.
pub fn program() -> Result<PathBuf> {
    match std::env::var_os("APPIMAGE") {
        Some(p) => Ok(p.into()),
        None => std::env::current_exe().context("finding my own program file"),
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use windows_registry::CURRENT_USER;
    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

    pub fn set(item: Item, on: bool) -> Result<()> {
        let key = CURRENT_USER.create(RUN).context("opening the startup list")?;
        if on {
            let line = format!("\"{}\" {}", program()?.display(), item.args());
            key.set_string(item.name(), line.trim_end()).context("adding to the startup list")?;
        } else if key.get_string(item.name()).is_ok() {
            key.remove_value(item.name()).context("removing from the startup list")?;
        }
        Ok(())
    }

    pub fn is_on(item: Item) -> bool {
        CURRENT_USER.open(RUN).and_then(|k| k.get_string(item.name())).is_ok()
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    use std::fs;

    fn file(item: Item) -> Result<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::home_dir().map(|h| h.join(".config")))
            .context("no home folder")?;
        let name = match item {
            Item::Host => "riffle-host.desktop",
            Item::App => "riffle.desktop",
        };
        Ok(base.join("autostart").join(name))
    }

    /// Quoting rules of the Desktop Entry specification.
    pub(super) fn quote(path: &str) -> String {
        let mut out = String::from("\"");
        for c in path.chars() {
            match c {
                '"' | '`' | '$' => out.extend(["\\\\", &c.to_string()]),
                '\\' => out.push_str("\\\\\\\\"),
                '%' => out.push_str("%%"),
                c => out.push(c),
            }
        }
        out + "\""
    }

    pub fn set(item: Item, on: bool) -> Result<()> {
        let path = file(item)?;
        if on {
            let exec = format!("{} {}", quote(&program()?.to_string_lossy()), item.args());
            let text = format!(
                "[Desktop Entry]\nType=Application\nName={}\nExec={}\nIcon=riffle\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
                item.name(),
                exec.trim_end()
            );
            fs::create_dir_all(path.parent().context("no autostart folder")?)?;
            fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
        } else if path.exists() {
            fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        }
        Ok(())
    }

    pub fn is_on(item: Item) -> bool {
        file(item).is_ok_and(|p| p.exists())
    }
}

pub fn set(item: Item, on: bool) -> Result<()> {
    imp::set(item, on)
}

pub fn is_on(item: Item) -> bool {
    imp::is_on(item)
}

#[cfg(all(test, not(windows)))]
mod tests {
    #[test]
    fn quoting() {
        assert_eq!(super::imp::quote("/opt/my games/riffle"), "\"/opt/my games/riffle\"");
        assert_eq!(super::imp::quote("/a$b%c"), "\"/a\\\\$b%%c\"");
    }
}
