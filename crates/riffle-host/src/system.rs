//! Small jobs the operating system does for the host.

use crate::config::App;
use anyhow::{Context, Result};
use std::process::{Child, Command, Stdio};

pub fn computer_name() -> String {
    #[cfg(windows)]
    let name = std::env::var("COMPUTERNAME").ok();
    #[cfg(not(windows))]
    let name = std::fs::read_to_string("/proc/sys/kernel/hostname").ok().map(|s| s.trim().to_string());
    name.filter(|n| !n.is_empty()).unwrap_or_else(|| "Gaming PC".into())
}

pub fn os_name() -> String {
    #[cfg(windows)]
    return "Windows".into();
    #[cfg(not(windows))]
    std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|t| t.lines().find_map(|l| l.strip_prefix("NAME=").map(|n| n.trim_matches('"').to_string())))
        .unwrap_or_else(|| "Linux".into())
}

/// Hardware addresses of real network cards that are in use.
#[cfg(target_os = "linux")]
pub fn macs() -> Vec<[u8; 6]> {
    let mut all = vec![];
    for e in std::fs::read_dir("/sys/class/net").into_iter().flatten().flatten() {
        // Only physical cards have a device behind them.
        if !e.path().join("device").exists() {
            continue;
        }
        let up = std::fs::read_to_string(e.path().join("operstate")).is_ok_and(|s| s.trim() == "up");
        let mac = std::fs::read_to_string(e.path().join("address")).ok().and_then(|s| riffle_proto::wol::parse_mac(&s));
        if let (true, Some(m)) = (up, mac) {
            all.push(m);
        }
    }
    all.sort();
    all.dedup();
    all.truncate(4);
    all
}

#[cfg(windows)]
pub fn macs() -> Vec<[u8; 6]> {
    // `getmac` prints one quoted CSV line per card; cards without a connection
    // have no transport name, whatever the language of Windows is.
    let Ok(out) = quiet("getmac").args(["/FO", "CSV", "/NH"]).output() else { return vec![] };
    let mut all: Vec<_> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.contains(r"\Device\"))
        .filter_map(|l| riffle_proto::wol::parse_mac(l.split(',').next()?.trim_matches('"')))
        .collect();
    all.sort();
    all.dedup();
    all.truncate(4);
    all
}

/// A command that doesn't flash a console window.
#[cfg(windows)]
fn quiet(program: &str) -> Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut c = Command::new(program);
    c.creation_flags(CREATE_NO_WINDOW);
    c
}

/// Entries every host offers without being told.
pub fn known_apps() -> Vec<App> {
    let mut all = vec![];
    if let Some(command) = steam() {
        all.push(App { name: "Steam Big Picture".into(), command });
    }
    all
}

#[cfg(windows)]
fn steam() -> Option<String> {
    let key = windows_registry::CURRENT_USER.open(r"Software\Valve\Steam").ok()?;
    let exe = key.get_string("SteamExe").ok()?;
    std::path::Path::new(&exe).exists().then(|| "start steam://open/bigpicture".into())
}

#[cfg(not(windows))]
fn steam() -> Option<String> {
    let path = std::env::var_os("PATH")?;
    if std::env::split_paths(&path).any(|d| d.join("steam").exists()) {
        return Some("steam steam://open/bigpicture".into());
    }
    let flatpak = std::path::Path::new("/var/lib/flatpak/app/com.valvesoftware.Steam").exists()
        || std::env::home_dir().is_some_and(|h| h.join(".local/share/flatpak/app/com.valvesoftware.Steam").exists());
    flatpak.then(|| "flatpak run com.valvesoftware.Steam steam://open/bigpicture".into())
}

/// Starts an app and lets it live on its own.
pub fn launch(app: &App) -> Result<()> {
    #[cfg(windows)]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        let mut c = quiet("cmd");
        // `raw_arg`: cmd has its own idea of quoting.
        c.arg("/C").raw_arg(&app.command);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        use std::os::unix::process::CommandExt;
        let mut c = Command::new("sh");
        c.arg("-c").arg(&app.command).process_group(0);
        c
    };
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("starting {}", app.name))?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

pub fn sleep() -> Result<()> {
    #[cfg(windows)]
    {
        use windows::Win32::System::Power::SetSuspendState;
        // SAFETY: no pointers involved.
        let ok = unsafe { SetSuspendState(false, false, false) };
        anyhow::ensure!(ok, "Windows refused to sleep: {}", std::io::Error::last_os_error());
    }
    #[cfg(not(windows))]
    {
        let out = Command::new("systemctl").arg("suspend").output().context("running systemctl")?;
        anyhow::ensure!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// Keeps screen and computer awake while it exists, and asks the system for
/// timely scheduling.
pub struct Awake {
    _child: Option<Child>,
}

impl Awake {
    #[cfg(windows)]
    pub fn new() -> Self {
        use windows::Win32::{
            Media::timeBeginPeriod,
            System::{
                Power::{ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState},
                Threading::{GetCurrentProcess, HIGH_PRIORITY_CLASS, SetPriorityClass},
            },
        };
        // SAFETY: no pointers involved. The short timer period matters: by
        // default Windows sleeps in steps of 15 ms, a whole frame.
        unsafe {
            timeBeginPeriod(1);
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED);
            let _ = SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS);
        }
        Self { _child: None }
    }

    #[cfg(not(windows))]
    pub fn new() -> Self {
        // The lock ends when `cat` does, and `cat` ends when our pipe closes,
        // so nothing is left behind even if the host crashes.
        let child = Command::new("systemd-inhibit")
            .args(["--what=idle:sleep", "--who=Riffle", "--why=Streaming to another computer", "cat"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok();
        Self { _child: child }
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        #[cfg(windows)]
        // SAFETY: undoes new().
        unsafe {
            use windows::Win32::{
                Media::timeEndPeriod,
                System::{
                    Power::{ES_CONTINUOUS, SetThreadExecutionState},
                    Threading::{GetCurrentProcess, NORMAL_PRIORITY_CLASS, SetPriorityClass},
                },
            };
            timeEndPeriod(1);
            SetThreadExecutionState(ES_CONTINUOUS);
            let _ = SetPriorityClass(GetCurrentProcess(), NORMAL_PRIORITY_CLASS);
        }
        if let Some(mut c) = self._child.take() {
            drop(c.stdin.take());
            std::thread::spawn(move || c.wait());
        }
    }
}
