//! The window: menus when idle, the other computer's screen while playing.

use crate::{
    connect::{self, Connected, Plan, Post},
    gpu::{Gpu, Scene},
    grab::Grab,
    pads::Pads,
    store::{Computer, Mouse, Store},
    theme,
    ui::{self, Action, Overlay, Screens, ThisComputer, View},
};
use anyhow::{Context, Result};
use riffle_client::{Event, Stream};
use riffle_host::{autostart, local};
use riffle_proto::{
    discovery::Found,
    input::{InputEvent, MouseButton},
    keys,
};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{DeviceEvent, DeviceId, ElementState, KeyEvent, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::{KeyCode, ModifiersState, PhysicalKey},
    window::{CursorGrabMode, Fullscreen, Window, WindowId},
};

/// From background threads to the window.
pub enum Message {
    /// The stream has a new picture or event.
    Stream,
    Progress(u64, &'static str),
    Connected(u64, Result<Box<Connected>, String>),
    Paired(Result<Computer, String>),
    Found(Vec<Found>),
    This(ThisComputer),
    Say(String),
    /// A key that this computer would have kept for itself.
    SystemKey(u16, bool),
}

/// What to do right after opening.
#[derive(Default)]
pub struct Start {
    pub play: Option<String>,
    pub windowed: bool,
    /// Opens on this page; used for screenshots of the app.
    pub page: Option<String>,
}

struct Connecting {
    number: u64,
    id: String,
    what: &'static str,
    since: Instant,
    plan: Plan,
}

struct Playing {
    stream: Arc<Stream>,
    plan: Plan,
    /// Mouse and keyboard belong to the other computer.
    captured: bool,
    hint: Option<(String, Instant)>,
    /// Pointer motion too small to send yet.
    rest: Rest,
}

/// Collects fractions of a pixel until there is a whole one.
#[derive(Default)]
struct Rest(f64, f64);

impl Rest {
    fn add(&mut self, dx: f64, dy: f64) -> Option<InputEvent> {
        self.0 += dx;
        self.1 += dy;
        let (x, y) = (self.0.trunc(), self.1.trunc());
        self.0 -= x;
        self.1 -= y;
        (x != 0.0 || y != 0.0).then_some(InputEvent::Move { dx: x as i32, dy: y as i32 })
    }
}

/// Who gets motion from the thread that reads the mouse on X11.
#[derive(Default)]
struct RawMouse {
    on: Arc<AtomicBool>,
    stream: Arc<Mutex<Weak<Stream>>>,
    works: bool,
}

const HINT: Duration = Duration::from_secs(5);
const RECONNECT: Duration = Duration::from_secs(30);

struct Win {
    window: Arc<Window>,
    gpu: Gpu,
    egui: egui_winit::State,
    grab: Grab,
}

struct App {
    win: Option<Win>,
    failed: Option<anyhow::Error>,
    ctx: egui::Context,
    post: Post,
    start: Start,
    store: Store,
    screens: Screens,
    this: ThisComputer,
    found: Vec<Found>,
    searched: bool,
    idle: Arc<AtomicBool>,
    addresses: Arc<Mutex<Vec<SocketAddr>>>,
    job: Arc<AtomicU64>,
    connecting: Option<Connecting>,
    playing: Option<Playing>,
    modifiers: ModifiersState,
    key_codes: HashMap<KeyCode, Option<u16>>,
    can_decode: bool,
    repaint_at: Option<Instant>,
    raw_mouse: RawMouse,
}

pub fn run(start: Start) -> Result<()> {
    let events = EventLoop::<Message>::with_user_event().build().context("no desktop to open a window on")?;
    let proxy = events.create_proxy();
    let proxy = Mutex::new(proxy);
    let post: Post = Arc::new(move |m| {
        let _ = proxy.lock().unwrap_or_else(|e| e.into_inner()).send_event(m);
    });
    let (store, problem) = match Store::load() {
        Ok(s) => (s, None),
        Err(e) => (Store::default(), Some(format!("{e:#}. Using the defaults."))),
    };
    let ctx = egui::Context::default();
    theme::apply(&ctx);
    let mut screens = Screens::default();
    match start.page.as_deref() {
        Some("host") => screens.open_host_tab(),
        Some("settings") => screens.open_settings_tab(),
        _ => {}
    }
    if let Some(p) = problem {
        screens.say(p);
    }
    let mut app = App {
        win: None,
        failed: None,
        ctx,
        post,
        start,
        store,
        screens,
        this: ThisComputer::default(),
        found: vec![],
        searched: false,
        idle: Arc::new(AtomicBool::new(true)),
        addresses: Arc::default(),
        job: Arc::default(),
        connecting: None,
        playing: None,
        modifiers: ModifiersState::empty(),
        key_codes: HashMap::new(),
        can_decode: riffle_media::decode::has_hardware(),
        repaint_at: None,
        raw_mouse: RawMouse::default(),
    };
    app.addresses_changed();
    connect::watch(app.idle.clone(), app.addresses.clone(), app.post.clone());
    events.run_app(&mut app)?;
    match app.failed {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

impl App {
    fn open_window(&mut self, events: &ActiveEventLoop) -> Result<()> {
        let attributes = Window::default_attributes()
            .with_title("Riffle")
            .with_inner_size(LogicalSize::new(1000.0, 660.0))
            .with_min_inner_size(LogicalSize::new(560.0, 420.0))
            .with_window_icon(crate::icon::window_icon());
        #[cfg(target_os = "linux")]
        let attributes = {
            use winit::platform::{wayland::WindowAttributesExtWayland, x11::WindowAttributesExtX11};
            let a = WindowAttributesExtWayland::with_name(attributes, "riffle", "riffle");
            WindowAttributesExtX11::with_name(a, "riffle", "riffle")
        };
        let window = Arc::new(events.create_window(attributes)?);
        let gpu = Gpu::new(window.clone())?;
        let egui = egui_winit::State::new(
            self.ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            None,
            Some(gpu.max_texture_side()),
        );
        #[cfg(target_os = "linux")]
        if winit::platform::x11::ActiveEventLoopExtX11::is_x11(events) {
            let (on, stream) = (self.raw_mouse.on.clone(), self.raw_mouse.stream.clone());
            let rest = Mutex::new(Rest::default());
            let started = crate::raw_mouse::start(on, move |dx, dy| {
                let event = rest.lock().unwrap_or_else(|e| e.into_inner()).add(dx, dy);
                let stream = stream.lock().unwrap_or_else(|e| e.into_inner()).upgrade();
                if let (Some(e), Some(s)) = (event, stream) {
                    s.input(e);
                }
            });
            match started {
                Ok(()) => self.raw_mouse.works = true,
                Err(e) => log::warn!("reading the mouse directly: {e:#}"),
            }
        }
        let post = self.post.clone();
        let grab = Grab::new(&window, Box::new(move |hid, down| post(Message::SystemKey(hid, down))));
        self.win = Some(Win { window, gpu, egui, grab });
        Ok(())
    }

    fn window(&self) -> Option<&Window> {
        self.win.as_ref().map(|w| &*w.window)
    }

    fn redraw(&self) {
        if let Some(w) = self.window() {
            w.request_redraw();
        }
    }

    /// Size of the monitor the window is on.
    fn screen(&self) -> (u32, u32) {
        self.window()
            .and_then(|w| w.current_monitor().or_else(|| w.primary_monitor()))
            .map(|m| (m.size().width, m.size().height))
            .filter(|s| s.0 > 0 && s.1 > 0)
            .unwrap_or((1920, 1080))
    }

    fn addresses_changed(&self) {
        let list = self.store.computers.iter().filter_map(|c| c.address.parse().ok()).collect();
        *self.addresses.lock().unwrap_or_else(|e| e.into_inner()) = list;
    }

    fn save(&mut self) {
        if let Err(e) = self.store.save() {
            self.screens.say(format!("Your changes can't be saved: {e:#}"));
        }
        self.addresses_changed();
    }

    // ---- connecting --------------------------------------------------------

    fn play(&mut self, id: &str, app: Option<u32>) {
        let Some(computer) = self.store.by_id(id).cloned() else { return };
        let seen = self.found.iter().find(|f| f.beacon.id == id).map(|f| f.addr);
        let request = self.store.settings.request(self.screen(), self.can_decode, app);
        let wake = seen.is_none() && !computer.macs.is_empty();
        let patience = Duration::from_secs(if wake { 90 } else { 3 });
        self.connect(Plan { computer, seen, request, hardware: self.store.settings.hardware_decoding, wake, patience });
    }

    fn connect(&mut self, plan: Plan) {
        let number = self.job.fetch_add(1, Relaxed) + 1;
        let id = plan.computer.key.id();
        self.connecting = Some(Connecting { number, id, what: "Connecting", since: Instant::now(), plan: plan.clone() });
        connect::start(plan, number, self.job.clone(), self.post.clone());
        self.redraw();
    }

    fn cancel(&mut self) {
        self.job.fetch_add(1, Relaxed);
        self.connecting = None;
    }

    fn connected(&mut self, number: u64, result: Result<Box<Connected>, String>) {
        let Some(c) = self.connecting.take_if(|c| c.number == number) else { return };
        let connected = match result {
            Ok(c) => c,
            Err(e) => {
                self.stop(Some(format!("{}: {e}", c.plan.computer.name)));
                return;
            }
        };
        if let Some(k) = self.store.by_id_mut(&c.id) {
            connect::remember(k, &connected.welcome, connected.addr);
        }
        self.save();
        self.idle.store(false, Relaxed);
        let stream = Arc::new(connected.stream);
        follow_pads(Arc::downgrade(&stream));
        *self.raw_mouse.stream.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(&stream);
        let again = self.playing.is_some();
        let mut plan = c.plan;
        // Used if the connection breaks: don't open the game a second time.
        plan.request.app = None;
        plan.seen = Some(connected.addr);
        (plan.wake, plan.patience) = (false, RECONNECT);
        let captured = self.playing.as_ref().is_some_and(|p| p.captured);
        if stream.info.width == 0 {
            log::warn!("the host reports no picture size");
        }
        let input = stream.info.input;
        self.playing = Some(Playing { stream, plan, captured, hint: None, rest: Rest::default() });
        let (vsync, fullscreen) = (self.store.settings.vsync, self.store.settings.fullscreen && !self.start.windowed);
        if let Some(w) = &mut self.win {
            w.gpu.set_vsync(vsync);
            if !again && fullscreen {
                w.window.set_fullscreen(Some(Fullscreen::Borderless(None)));
            }
            w.window.set_title(&format!("{} - Riffle", connected.welcome.name));
        }
        if !again {
            self.capture(true);
            self.hint(if input.keyboard_mouse {
                "Ctrl+Alt+Shift+Q stops playing, Ctrl+Alt+Shift+Z frees the mouse"
            } else {
                "The other computer doesn't accept input yet. Open Riffle there, page This computer, to allow it."
            });
        }
        self.redraw();
    }

    /// Back to the menus.
    fn stop(&mut self, message: Option<String>) {
        self.capture(false);
        self.playing = None;
        self.cancel();
        self.idle.store(true, Relaxed);
        if let Some(w) = &mut self.win {
            w.gpu.video.clear();
            w.gpu.set_vsync(true);
            w.window.set_fullscreen(None);
            w.window.set_title("Riffle");
        }
        if let Some(m) = message {
            self.screens.say(m);
        }
        self.redraw();
    }

    fn stream_events(&mut self) {
        let mut events = vec![];
        if let Some(p) = &self.playing {
            while let Some(e) = p.stream.event() {
                events.push(e);
            }
        }
        for e in events {
            match e {
                Event::Notice(n) => self.hint(&n),
                Event::Ended(why) => {
                    let name = self.playing.as_ref().map_or(String::new(), |p| p.plan.computer.name.clone());
                    return self.stop(Some(why.unwrap_or_else(|| format!("{name} ended the stream"))));
                }
                Event::Lost(why) => {
                    log::info!("{why}");
                    if let Some(p) = &self.playing
                        && self.connecting.is_none()
                    {
                        self.connect(p.plan.clone());
                    }
                }
            }
        }
    }

    fn hint(&mut self, text: &str) {
        if let Some(p) = &mut self.playing {
            p.hint = Some((text.into(), Instant::now() + HINT));
            self.redraw();
        }
    }

    // ---- input while playing -----------------------------------------------

    fn capture(&mut self, on: bool) {
        let mouse = self.store.settings.mouse;
        let Some(p) = &mut self.playing else { return };
        if p.captured && !on {
            p.stream.input(InputEvent::ReleaseAll);
        }
        p.captured = on;
        self.raw_mouse.on.store(on && mouse == Mouse::Game, Relaxed);
        if let Some(w) = &mut self.win {
            w.grab.set(on && self.store.settings.system_keys);
        }
        let Some(w) = self.window() else { return };
        // The other computer draws the pointer.
        w.set_cursor_visible(!on);
        let grab = if on && mouse == Mouse::Game {
            w.set_cursor_grab(CursorGrabMode::Locked).or_else(|_| w.set_cursor_grab(CursorGrabMode::Confined))
        } else {
            w.set_cursor_grab(CursorGrabMode::None)
        };
        if let Err(e) = grab {
            log::debug!("holding the mouse: {e}");
        }
    }

    fn send(&self, e: InputEvent) {
        if let Some(p) = &self.playing
            && p.captured
        {
            p.stream.input(e);
        }
    }

    fn key(&mut self, e: &KeyEvent) {
        let PhysicalKey::Code(code) = e.physical_key else { return };
        let down = e.state == ElementState::Pressed;
        let combo = self.modifiers.control_key() && self.modifiers.alt_key() && self.modifiers.shift_key();
        if combo && down && !e.repeat && self.shortcut(code) {
            return;
        }
        if e.repeat {
            return;
        }
        // winit names its keys after the same standard as our table.
        let hid = *self.key_codes.entry(code).or_insert_with(|| keys::by_code(&format!("{code:?}")).map(|k| k.hid));
        if let Some(hid) = hid {
            self.send(InputEvent::Key { hid, down });
        }
    }

    fn shortcut(&mut self, code: KeyCode) -> bool {
        match code {
            KeyCode::KeyQ => self.stop(None),
            KeyCode::KeyZ => {
                let on = !self.playing.as_ref().is_some_and(|p| p.captured);
                self.capture(on);
                self.hint(if on { "Mouse and keyboard control the other computer" } else { "Mouse and keyboard are yours again. Click to go back." });
            }
            KeyCode::KeyX => {
                if let Some(w) = self.window() {
                    let next = if w.fullscreen().is_some() { None } else { Some(Fullscreen::Borderless(None)) };
                    w.set_fullscreen(next);
                }
            }
            KeyCode::KeyS => {
                self.store.settings.stats ^= true;
                self.save();
            }
            KeyCode::KeyM => {
                let desktop = self.store.settings.mouse == Mouse::Game;
                self.store.settings.mouse = if desktop { Mouse::Desktop } else { Mouse::Game };
                self.save();
                self.capture(true);
                self.hint(if desktop { "Desktop mouse" } else { "Game mouse" });
            }
            _ => return false,
        }
        self.redraw();
        true
    }

    fn pointer_to(&self, x: f64, y: f64) {
        let Some(w) = &self.win else { return };
        let Some(picture) = w.gpu.video.size() else { return };
        let size = w.window.inner_size();
        let (sx, sy) = crate::video::fit(picture, size.into());
        let unit = |v: f64, total: u32, share: f32| {
            let centered = v / total.max(1) as f64 - 0.5;
            ((centered / share as f64 + 0.5).clamp(0.0, 1.0) * 65_535.0).round() as u16
        };
        self.send(InputEvent::MoveTo { x: unit(x, size.width, sx), y: unit(y, size.height, sy) });
    }

    fn playing_event(&mut self, e: &WindowEvent) {
        match e {
            WindowEvent::KeyboardInput { event, .. } => self.key(event),
            WindowEvent::MouseInput { state, button, .. } => {
                let captured = self.playing.as_ref().is_some_and(|p| p.captured);
                if !captured {
                    // The click that takes the mouse isn't meant for the game.
                    if *state == ElementState::Pressed {
                        self.capture(true);
                    }
                    return;
                }
                let button = match button {
                    winit::event::MouseButton::Left => MouseButton::Left,
                    winit::event::MouseButton::Right => MouseButton::Right,
                    winit::event::MouseButton::Middle => MouseButton::Middle,
                    winit::event::MouseButton::Back => MouseButton::Back,
                    winit::event::MouseButton::Forward => MouseButton::Forward,
                    winit::event::MouseButton::Other(_) => return,
                };
                self.send(InputEvent::Button { button, down: *state == ElementState::Pressed });
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (x, y) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (*x as f64 * 120.0, *y as f64 * 120.0),
                    MouseScrollDelta::PixelDelta(p) => (p.x * 1.2, p.y * 1.2),
                };
                self.send(InputEvent::Wheel { dx: -x.round() as i32, dy: y.round() as i32 });
            }
            WindowEvent::CursorMoved { position, .. } if self.store.settings.mouse == Mouse::Desktop => {
                self.pointer_to(position.x, position.y);
            }
            WindowEvent::Focused(false) => self.capture(false),
            _ => {}
        }
    }

    // ---- menus -------------------------------------------------------------

    fn act(&mut self, a: Action) {
        match a {
            Action::Play { id, app } => self.play(&id, app),
            Action::Cancel => self.cancel(),
            Action::Pair { address, code } => connect::pair(address, code, self.post.clone()),
            Action::Sleep(id) => {
                if let Some(c) = self.store.by_id(&id).cloned() {
                    let seen = self.found.iter().find(|f| f.beacon.id == id).map(|f| f.addr);
                    connect::sleep_host(c, seen, self.post.clone());
                }
            }
            Action::Forget(id) => {
                self.store.computers.retain(|c| c.key.id() != id);
                self.save();
            }
            Action::Save => self.save(),
            Action::StartHost => {
                let post = self.post.clone();
                thread::spawn(move || {
                    if let Err(e) = connect::start_host() {
                        post(Message::Say(format!("{e:#}")));
                    }
                });
            }
            Action::Host(command) => {
                if let Err(e) = local::send(command) {
                    self.screens.say(format!("{e:#}"));
                }
                self.this = connect::look_at_this_computer(&self.this.id);
            }
            Action::Autostart(item, on) => {
                if let Err(e) = autostart::set(item, on) {
                    self.screens.say(format!("{e:#}"));
                }
                self.this = connect::look_at_this_computer(&self.this.id);
            }
            Action::AllowInput => {
                let post = self.post.clone();
                thread::spawn(move || {
                    post(Message::Say(match crate::setup::allow_input() {
                        Ok(()) => "Controllers and mouse will work from the next stream on".into(),
                        Err(e) => format!("{e:#}"),
                    }));
                });
            }
        }
        self.redraw();
    }

    // ---- drawing -----------------------------------------------------------

    fn draw(&mut self) -> Result<()> {
        if self.playing.is_some() { self.draw_stream() } else { self.draw_menus() }
    }

    fn draw_menus(&mut self) -> Result<()> {
        let screen = self.screen();
        let Some(w) = &mut self.win else { return Ok(()) };
        let input = w.egui.take_egui_input(&w.window);
        let mut actions = vec![];
        let out = self.ctx.run_ui(input, |ui| {
            let view = View {
                store: &mut self.store,
                found: &self.found,
                searched: self.searched,
                this: &self.this,
                connecting: self.connecting.as_ref().map(|c| (c.id.as_str(), c.what, c.since)),
                screen,
            };
            actions.extend(self.screens.show(ui, view));
        });
        w.egui.handle_platform_output(&w.window, out.platform_output.clone());
        let delay = out.viewport_output.get(&egui::ViewportId::ROOT).map_or(Duration::MAX, |v| v.repaint_delay);
        self.repaint_at = Instant::now().checked_add(delay);
        w.gpu.draw(&w.window, Scene { background: theme::DEEP, video: None, ui: Some((&self.ctx, out)) })?;
        for a in actions {
            self.act(a);
        }
        Ok(())
    }

    fn draw_stream(&mut self) -> Result<()> {
        let (Some(w), Some(p)) = (&mut self.win, &mut self.playing) else { return Ok(()) };
        if let Some(picture) = p.stream.take_picture() {
            w.gpu.upload(&picture.frame)?;
        }
        let now = Instant::now();
        p.hint = p.hint.take().filter(|(_, until)| *until > now);
        let stats = p.stream.stats();
        let first = w.gpu.video.size().is_none();
        let message = if self.connecting.is_some() {
            Some("Connection lost, trying again")
        } else if first {
            Some("Waiting for the first picture")
        } else {
            None
        };
        let show_stats = self.store.settings.stats && !first;
        let overlay = Overlay {
            stats: show_stats.then_some((&stats, &p.stream.info)),
            hint: p.hint.as_ref().map(|h| h.0.as_str()),
            message,
        };
        self.repaint_at = p.hint.as_ref().map(|h| h.1);
        // Nothing to say means nothing between the picture and the screen.
        let ui = if show_stats || overlay.hint.is_some() || message.is_some() {
            let input = w.egui.take_egui_input(&w.window);
            Some((&self.ctx, self.ctx.run_ui(input, |ui| ui::overlay(ui, &overlay))))
        } else {
            None
        };
        let light = if message.is_some() { 0.35 } else { 1.0 };
        w.gpu.draw(&w.window, Scene { background: egui::Color32::BLACK, video: Some(light), ui })
    }
}

/// Sends controller input until the stream is gone.
fn follow_pads(stream: Weak<Stream>) {
    let spawned = thread::Builder::new().name("pads".into()).spawn(move || {
        let mut pads = Pads::new();
        while let Some(s) = stream.upgrade() {
            pads.poll(|e| s.input(e));
            pads.shake(|pad| s.rumble(pad));
            drop(s);
            thread::sleep(Duration::from_millis(2));
        }
    });
    if let Err(e) = spawned {
        log::warn!("no controllers: {e}");
    }
}

impl ApplicationHandler<Message> for App {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.win.is_some() {
            return;
        }
        if let Err(e) = self.open_window(events) {
            self.failed = Some(e);
            return events.exit();
        }
        let wanted = match self.start.play.take() {
            Some(text) => {
                let id = self.store.find(&text).map(|c| c.key.id());
                if id.is_none() {
                    self.screens.say(format!("\"{text}\" isn't paired with this computer"));
                }
                id
            }
            None => self.store.computers.iter().find(|c| c.connect_on_start).map(|c| c.key.id()),
        };
        if let Some(id) = wanted {
            self.play(&id, None);
        }
        self.redraw();
    }

    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match &event {
            WindowEvent::CloseRequested => {
                // Dropping the stream says goodbye to the host.
                self.stop(None);
                return events.exit();
            }
            WindowEvent::Resized(size) => {
                if let Some(w) = &mut self.win {
                    w.gpu.resize(*size);
                }
                self.redraw();
            }
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::RedrawRequested => {
                if let Err(e) = self.draw() {
                    log::error!("{e:#}");
                    if self.playing.is_some() {
                        self.stop(Some(format!("{e:#}")));
                    } else {
                        self.failed = Some(e);
                        events.exit();
                    }
                }
                return;
            }
            _ => {}
        }
        if self.playing.is_some() {
            self.playing_event(&event);
        }
        // egui follows along even while playing, or it would miss changes of
        // the window's size and scale.
        let input = matches!(event, WindowEvent::KeyboardInput { .. } | WindowEvent::Ime(_));
        if (self.playing.is_none() || !input)
            && let Some(w) = &mut self.win
            && w.egui.on_window_event(&w.window, &event).repaint
            && self.playing.is_none()
        {
            w.window.request_redraw();
        }
    }

    fn device_event(&mut self, _: &ActiveEventLoop, _: DeviceId, event: DeviceEvent) {
        let DeviceEvent::MouseMotion { delta } = event else { return };
        if self.raw_mouse.works || self.store.settings.mouse != Mouse::Game {
            return;
        }
        if let Some(p) = self.playing.as_mut().filter(|p| p.captured)
            && let Some(e) = p.rest.add(delta.0, delta.1)
        {
            p.stream.input(e);
        }
    }

    fn user_event(&mut self, _: &ActiveEventLoop, m: Message) {
        match m {
            Message::Stream => self.stream_events(),
            Message::Progress(n, what) => {
                if let Some(c) = self.connecting.as_mut().filter(|c| c.number == n) {
                    c.what = what;
                }
            }
            Message::Connected(n, r) => self.connected(n, r),
            Message::Paired(r) => {
                let name = r.map(|c| {
                    let name = c.name.clone();
                    self.store.add(c);
                    self.save();
                    name
                });
                self.screens.paired(name);
            }
            Message::Found(f) => {
                self.found = f;
                self.searched = true;
            }
            Message::This(t) => self.this = t,
            Message::Say(s) => self.screens.say(s),
            // Nothing to draw, and no time to lose.
            Message::SystemKey(hid, down) => return self.send(InputEvent::Key { hid, down }),
        }
        self.redraw();
    }

    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        match self.repaint_at {
            Some(t) if t <= Instant::now() => {
                self.repaint_at = None;
                self.redraw();
                events.set_control_flow(ControlFlow::Wait);
            }
            Some(t) => events.set_control_flow(ControlFlow::WaitUntil(t)),
            None => events.set_control_flow(ControlFlow::Wait),
        }
    }
}
