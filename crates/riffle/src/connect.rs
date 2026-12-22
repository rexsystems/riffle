//! Background work of the app: finding, waking, pairing and connecting.

use crate::{
    app::Message,
    store::{self, Computer},
    ui::ThisComputer,
};
use anyhow::{Context, Result, bail};
use riffle_client::{Connection, NotPaired, Stream};
use riffle_host::{autostart, local};
use riffle_proto::{discovery, msg::StreamRequest, msg::Welcome, wol};
use std::{
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};

pub type Post = Arc<dyn Fn(Message) + Send + Sync>;

/// Everything needed to connect, and to connect again.
#[derive(Clone)]
pub struct Plan {
    pub computer: Computer,
    /// Where discovery saw it last.
    pub seen: Option<SocketAddr>,
    pub request: StreamRequest,
    pub hardware: bool,
    /// Send wake-up packets, and wait for the computer to start.
    pub wake: bool,
    pub patience: Duration,
}

pub struct Connected {
    pub stream: Stream,
    pub welcome: Welcome,
    pub addr: SocketAddr,
}

/// Connects on a thread. `job` stops counting as current when the user cancels.
pub fn start(plan: Plan, number: u64, job: Arc<AtomicU64>, post: Post) {
    thread::spawn(move || {
        let result = run(&plan, &|| job.load(Relaxed) == number, &|text| post(Message::Progress(number, text)), &post);
        if job.load(Relaxed) == number {
            post(Message::Connected(number, result.map(Box::new).map_err(|e| format!("{e:#}"))));
        }
    });
}

fn run(plan: &Plan, wanted: &dyn Fn() -> bool, progress: &dyn Fn(&'static str), post: &Post) -> Result<Connected> {
    let me = store::identity()?;
    let id = plan.computer.key.id();
    let stored = riffle_client::resolve(&plan.computer.address).ok();
    let mut addr = plan.seen.or(stored);
    let start = Instant::now();
    let mut woken: Option<Instant> = None;
    loop {
        if !wanted() {
            bail!("cancelled");
        }
        let error = match addr.context("its address isn't known") {
            Ok(a) => match Connection::open(a, &me, &plan.computer.key) {
                Ok(c) => {
                    progress("Starting the picture");
                    let (welcome, addr) = (c.welcome.clone(), c.addr);
                    let wake = post.clone();
                    let stream = c.stream(plan.request.clone(), plan.hardware, move || wake(Message::Stream))?;
                    return Ok(Connected { stream, welcome, addr });
                }
                Err(e) if e.is::<NotPaired>() => return Err(e),
                Err(e) => e,
            },
            Err(e) => e,
        };
        if start.elapsed() > plan.patience {
            return Err(error);
        }
        let macs = plan.computer.mac_bytes();
        if plan.wake && !macs.is_empty() && woken.is_none_or(|t| t.elapsed() > Duration::from_secs(10)) {
            progress("Waking it up");
            wol::wake(&macs, stored.map(|a| a.ip()))?;
            woken = Some(Instant::now());
        }
        // It may have come back with another address.
        let known: Vec<_> = addr.into_iter().chain(stored).collect();
        if let Some(f) = discovery::scan(&known, Duration::from_millis(900))?.into_iter().find(|f| f.beacon.id == id) {
            addr = Some(f.addr);
        } else {
            thread::sleep(Duration::from_millis(300));
        }
    }
}

pub fn pair(address: String, code: String, post: Post) {
    thread::spawn(move || {
        let run = || -> Result<Computer> {
            let addr = riffle_client::resolve(&address)?;
            let me = store::identity()?;
            let (key, name) = riffle_client::pair(addr, &me, &code, &riffle_host::config::Settings::default().name)?;
            let mut c = Computer { name, key, address: addr.to_string(), macs: vec![], connect_on_start: false, apps: vec![] };
            // Learn how to wake it while it is awake.
            if let Ok(open) = Connection::open(addr, &me, &key) {
                remember(&mut c, &open.welcome, addr);
            }
            Ok(c)
        };
        post(Message::Paired(run().map_err(|e| {
            let text = format!("{e:#}");
            if text.starts_with("wrong code") { "That code isn't right. Check it on the other computer, it may have changed.".into() } else { text }
        })));
    });
}

pub fn remember(c: &mut Computer, w: &Welcome, addr: SocketAddr) {
    c.name = w.name.clone();
    c.address = addr.to_string();
    c.apps = w.apps.clone();
    if !w.macs.is_empty() {
        c.macs = w.macs.iter().map(|m| wol::format_mac(*m)).collect();
    }
}

pub fn sleep_host(c: Computer, seen: Option<SocketAddr>, post: Post) {
    thread::spawn(move || {
        let run = || -> Result<()> {
            let addr = seen.map_or_else(|| riffle_client::resolve(&c.address), Ok)?;
            Connection::open(addr, &store::identity()?, &c.key)?.sleep_host()
        };
        post(Message::Say(match run() {
            Ok(()) => format!("{} is going to sleep", c.name),
            Err(e) => format!("{e:#}"),
        }));
    });
}

/// Keeps the list of computers on the network and the state of the local host
/// fresh while the app shows them.
pub fn watch(active: Arc<AtomicBool>, addresses: Arc<Mutex<Vec<SocketAddr>>>, post: Post) {
    let (a, p) = (active.clone(), post.clone());
    thread::spawn(move || {
        // A computer has to be missing for a while before it counts as gone.
        let mut seen: Vec<(discovery::Found, Instant)> = vec![];
        loop {
            if a.load(Relaxed) {
                let known = addresses.lock().unwrap_or_else(|e| e.into_inner()).clone();
                match discovery::scan(&known, Duration::from_millis(900)) {
                    Ok(now) => {
                        seen.retain(|(f, t)| t.elapsed() < Duration::from_secs(7) && now.iter().all(|n| n.beacon.id != f.beacon.id));
                        seen.extend(now.into_iter().map(|f| (f, Instant::now())));
                        seen.sort_by(|a, b| (&a.0.beacon.name, &a.0.beacon.id).cmp(&(&b.0.beacon.name, &b.0.beacon.id)));
                        p(Message::Found(seen.iter().map(|(f, _)| f.clone()).collect()));
                    }
                    Err(e) => log::debug!("searching: {e:#}"),
                }
            }
            thread::sleep(Duration::from_millis(1200));
        }
    });
    thread::spawn(move || {
        let id = store::identity().map(|i| i.public.id()).unwrap_or_default();
        loop {
            if active.load(Relaxed) {
                post(Message::This(look_at_this_computer(&id)));
            }
            thread::sleep(Duration::from_millis(700));
        }
    });
}

pub fn look_at_this_computer(id: &str) -> ThisComputer {
    ThisComputer {
        status: local::send(local::Command::Status).unwrap_or_else(|e| {
            log::debug!("local host: {e:#}");
            None
        }),
        host_autostart: autostart::is_on(autostart::Item::Host),
        app_autostart: autostart::is_on(autostart::Item::App),
        displays: riffle_media::displays::list(),
        id: id.into(),
    }
}

/// Starts the host as its own program, so it outlives the window.
pub fn start_host() -> Result<()> {
    let mut c = std::process::Command::new(autostart::program()?);
    c.args(["host", "--background"]);
    c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 8;
        c.creation_flags(DETACHED_PROCESS);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        c.process_group(0);
    }
    let mut child = c.spawn().context("starting the host")?;
    // A host that can't start says so by ending early.
    thread::sleep(Duration::from_millis(400));
    if let Ok(Some(status)) = child.try_wait()
        && !status.success()
    {
        bail!("the host stopped right away; {} says why", riffle_host::config::dir().join("host.log").display());
    }
    thread::spawn(move || child.wait());
    Ok(())
}
