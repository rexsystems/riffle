#![cfg_attr(windows, windows_subsystem = "windows")]
//! Riffle: play the games of one computer on another one in the house.

mod app;
mod connect;
mod gpu;
mod grab;
mod icon;
mod pads;
#[cfg(target_os = "linux")]
mod raw_mouse;
mod setup;
mod store;
mod theme;
mod ui;
mod video;

use anyhow::{Context, Result, bail};
use riffle_host::{Host, Options, autostart, config, local};
use riffle_media::capture::Method;
use std::{collections::VecDeque, time::Duration};

const HELP: &str = "Riffle, low-latency game streaming for your LAN

  riffle                          Open the app
  riffle play NAME [--windowed]   Open the app and connect to a paired computer

  riffle host                     Let paired computers play on this one
         --background             No output; log to a file instead
         --port N                 Use another port for this run (default 48710)
         --capture METHOD         auto, duplication, gdi, portal, x11 or test
  riffle status                   Pairing code and state of the running host
  riffle stop                     Stop the running host
  riffle autostart on|off         Start the host when you sign in

  riffle list                     Computers on this network
  riffle pair ADDRESS CODE        Pair with one of them
  riffle setup-input              Linux: allow virtual controllers and mice

Set RUST_LOG=debug for details.";

fn main() {
    attach_console();
    let args: VecDeque<String> = std::env::args().skip(1).collect();
    // Without a terminal, the log file is the only place to say it.
    let background = args.iter().any(|a| a == "--background");
    if let Err(e) = run(args) {
        if background {
            log::error!("{e:#}");
        }
        eprintln!("riffle: {e:#}");
        std::process::exit(1);
    }
}

/// Windows programs with a window have no console of their own; use the one we
/// were started from, if any.
fn attach_console() {
    #[cfg(windows)]
    // SAFETY: no pointers involved.
    unsafe {
        use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn start_log(file: bool) -> Result<()> {
    let mut b = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn,riffle=info,riffle_host=info,riffle_client=info,riffle_media=info"));
    if file {
        let dir = config::dir();
        std::fs::create_dir_all(&dir)?;
        let f = std::fs::File::create(dir.join("host.log")).context("opening the log file")?;
        b.target(env_logger::Target::Pipe(Box::new(f)));
    }
    b.init();
    Ok(())
}

fn run(mut args: VecDeque<String>) -> Result<()> {
    let command = args.pop_front().unwrap_or_default();
    if command != "host" {
        start_log(false)?;
    }
    match command.as_str() {
        "" => app::run(app::Start::default()),
        "play" => {
            let windowed = take(&mut args, "--windowed");
            let name = args.pop_front().context("which computer? `riffle play NAME`")?;
            app::run(app::Start { play: Some(name), windowed, page: None })
        }
        "page" => app::run(app::Start { page: args.pop_front(), ..Default::default() }),
        "host" => host(args),
        "status" => match local::send(local::Command::Status)? {
            Some(s) => {
                show_status(&s);
                Ok(())
            }
            None => bail!("the host isn't running; start it with `riffle host`"),
        },
        "stop" => {
            println!("{}", if local::send(local::Command::Quit)?.is_some() { "Stopped." } else { "It wasn't running." });
            Ok(())
        }
        "autostart" => {
            let on = match args.pop_front().as_deref() {
                Some("on") => true,
                Some("off") => false,
                _ => bail!("`riffle autostart on` or `riffle autostart off`"),
            };
            autostart::set(autostart::Item::Host, on)?;
            println!("{}", if on { "The host will start when you sign in." } else { "The host won't start by itself any more." });
            Ok(())
        }
        "list" => {
            let known: Vec<_> = store::Store::load()?.computers.iter().filter_map(|c| c.address.parse().ok()).collect();
            let all = riffle_proto::discovery::scan(&known, Duration::from_millis(1500))?;
            if all.is_empty() {
                println!("No computers found. Is `riffle host` running on the other one?");
            }
            for f in all {
                println!("{:<24} {:<22} {}", f.beacon.name, f.addr, if f.beacon.busy { "in use" } else { "ready" });
            }
            Ok(())
        }
        "pair" => {
            let (address, code) = args.pop_front().zip(args.pop_front()).context("`riffle pair ADDRESS CODE`")?;
            let addr = riffle_client::resolve(&address)?;
            let me = store::identity()?;
            let (key, name) = riffle_client::pair(addr, &me, &code, &config::Settings::default().name)?;
            let mut c = store::Computer { name, key, address: addr.to_string(), macs: vec![], connect_on_start: false, apps: vec![] };
            if let Ok(open) = riffle_client::Connection::open(addr, &me, &key) {
                connect::remember(&mut c, &open.welcome, addr);
            }
            println!("Paired with {}.", c.name);
            let mut store = store::Store::load()?;
            store.add(c);
            store.save()
        }
        "setup-input" => {
            setup::allow_input()?;
            println!("Done. Controllers, mouse and keyboard work from the next stream on.");
            Ok(())
        }
        "--version" | "-V" | "version" => {
            println!("riffle {} (FFmpeg {})", env!("CARGO_PKG_VERSION"), riffle_media::ffmpeg_version());
            Ok(())
        }
        "--help" | "-h" | "help" => {
            println!("{HELP}");
            Ok(())
        }
        "icon" => {
            // For packaging: raw RGBA of the icon, to be wrapped by a script.
            let size: u32 = args.pop_front().context("size")?.parse()?;
            let path = args.pop_front().context("file")?;
            Ok(std::fs::write(path, icon::pixels(size))?)
        }
        other => bail!("there is no command \"{other}\"; see `riffle help`"),
    }
}

fn take(args: &mut VecDeque<String>, flag: &str) -> bool {
    let before = args.len();
    args.retain(|a| a != flag);
    args.len() != before
}

fn value(args: &mut VecDeque<String>, flag: &str) -> Result<Option<String>> {
    let Some(i) = args.iter().position(|a| a == flag) else { return Ok(None) };
    args.remove(i);
    args.remove(i).with_context(|| format!("{flag} needs a value")).map(Some)
}

fn host(mut args: VecDeque<String>) -> Result<()> {
    let background = take(&mut args, "--background");
    start_log(background)?;
    let port = value(&mut args, "--port")?.map(|p| p.parse()).transpose().context("--port needs a number")?;
    let capture = value(&mut args, "--capture")?
        .map(|m| serde_json::from_value::<Method>(m.clone().into()).with_context(|| format!("there is no capture method \"{m}\"")))
        .transpose()?;
    if let Some(a) = args.front() {
        bail!("there is no option \"{a}\"; see `riffle help`");
    }
    // Started twice, e.g. by hand and at sign-in: the first one stays.
    if port.is_none() && local::send(local::Command::Status).is_ok_and(|s| s.is_some()) {
        if background {
            return Ok(());
        }
        bail!("the host is already running; `riffle status` shows its pairing code");
    }
    let host = Host::start(Options { dir: config::dir(), port, capture })?;
    if !background {
        show_status(&host.status());
        println!("\nPress Ctrl+C to stop.");
    }
    host.wait();
    Ok(())
}

fn show_status(s: &local::Status) {
    println!("{} is ready to be played on.", s.settings.name);
    match &s.code {
        Some(c) => println!("Pairing code: {} {}", &c[..3], &c[3..]),
        None => println!("Pairing is paused after too many wrong codes. Get a new code in the app."),
    }
    for d in &s.paired {
        println!("Paired: {}", d.name);
    }
    if let Some(st) = &s.streaming {
        println!("Playing: {} ({} x {}, {} fps, {}, {})", st.client, st.width, st.height, st.fps, st.codec, st.encoder);
    }
    match s.missing {
        Some(local::Missing::Uinput) => println!("Controllers need permission: run `riffle setup-input`."),
        Some(local::Missing::ControllerDriver) => println!("Controllers need ViGEmBus: https://github.com/nefarius/ViGEmBus/releases/latest"),
        None => {}
    }
    for p in &s.problems {
        println!("{p}");
    }
}
