//! How the app on the same computer talks to the host in the background.
//!
//! A loopback port plus a random token in a file only this user can read.

use crate::config::{Settings, dir};
use anyhow::{Context, Result, bail};
use riffle_proto::identity::write_private;
use serde::{Deserialize, Serialize};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Command {
    Status,
    /// Replaces the pairing code and lifts a pairing pause.
    NewCode,
    /// Forgets a paired device, by key id.
    Unpair(String),
    /// Ends the running stream.
    Disconnect,
    Settings(Settings),
    Quit,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Streaming {
    pub client: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec: String,
    pub encoder: String,
    pub kbps: u32,
    pub seconds: u64,
}

/// What is missing before clients can use everything they have.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Missing {
    /// Linux: no permission to create virtual input devices.
    Uinput,
    /// Windows: the virtual controller driver isn't installed.
    ControllerDriver,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub version: String,
    pub settings: Settings,
    /// `None` while pairing is paused after too many wrong codes.
    pub code: Option<String>,
    pub paired: Vec<Device>,
    pub streaming: Option<Streaming>,
    pub missing: Option<Missing>,
    /// Things the user should fix, in plain words.
    pub problems: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Door {
    port: u16,
    token: String,
}

#[derive(Serialize, Deserialize)]
struct Request {
    token: String,
    command: Command,
}

fn door_file(dir: &Path) -> PathBuf {
    dir.join("host-running.json")
}

/// Same length of work for every wrong token.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

/// Serves commands on a background thread.
pub(crate) fn serve(dir: &Path, handle: impl Fn(Command) -> Result<Status> + Send + 'static) -> Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let token = riffle_proto::identity::hex(&rand::random::<[u8; 32]>());
    let door = Door { port: listener.local_addr()?.port(), token: token.clone() };
    write_private(&door_file(dir), serde_json::to_string(&door)?.as_bytes())?;
    std::thread::Builder::new().name("local".into()).spawn(move || {
        for s in listener.incoming().flatten() {
            if let Err(e) = answer(s, &token, &handle) {
                log::debug!("local command: {e:#}");
            }
        }
    })?;
    Ok(())
}

fn answer(s: TcpStream, token: &str, handle: &impl Fn(Command) -> Result<Status>) -> Result<()> {
    s.set_read_timeout(Some(Duration::from_secs(1)))?;
    s.set_write_timeout(Some(Duration::from_secs(1)))?;
    let mut line = String::new();
    BufReader::new(&s).take(256 * 1024).read_line(&mut line)?;
    let req: Request = serde_json::from_str(&line)?;
    if !same(&req.token, token) {
        bail!("wrong token");
    }
    let reply = handle(req.command).map_err(|e| format!("{e:#}"));
    (&s).write_all(serde_json::to_string(&reply)?.as_bytes())?;
    Ok(())
}

pub(crate) fn clean_up(dir: &Path) {
    let _ = std::fs::remove_file(door_file(dir));
}

/// Sends a command to the host. `Ok(None)` means it isn't running.
pub fn send(command: Command) -> Result<Option<Status>> {
    let Ok(text) = std::fs::read_to_string(door_file(&dir())) else { return Ok(None) };
    let door: Door = serde_json::from_str(&text).context("host-running.json is damaged")?;
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, door.port));
    // A crashed host leaves its file behind.
    let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_millis(300)) else { return Ok(None) };
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut line = serde_json::to_string(&Request { token: door.token, command })?;
    line.push('\n');
    s.write_all(line.as_bytes())?;
    let mut reply = String::new();
    s.read_to_string(&mut reply)?;
    if reply.is_empty() {
        return Ok(None);
    }
    serde_json::from_str::<Result<Status, String>>(&reply)?.map(Some).map_err(anyhow::Error::msg)
}

#[cfg(test)]
mod tests {
    #[test]
    fn token_compare() {
        assert!(super::same("abc", "abc"));
        assert!(!super::same("abc", "abd") && !super::same("abc", "ab"));
    }
}
