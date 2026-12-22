//! The app's screens.

use crate::{
    store::{Computer, Mouse, Resolution, Settings, Store, suggested_mbps},
    theme::{self, DEEP, FOAM, INK, LINE, MIST, STONE, TROUT, WET_STONE, bold, medium, regular},
};
use egui::{Align, Layout, Rect, RichText, Sense, Stroke, StrokeKind, Ui, UiBuilder, pos2, vec2};
use riffle_host::{autostart::Item, local::{Command, Missing, Status}};
use riffle_media::displays::Display;
use riffle_proto::{discovery::Found, msg::Codec};
use std::time::{Duration, Instant};

pub enum Action {
    Play { id: String, app: Option<u32> },
    Pair { address: String, code: String },
    Sleep(String),
    Forget(String),
    StartHost,
    Host(Command),
    Autostart(Item, bool),
    AllowInput,
    Save,
    Cancel,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Play,
    Host,
    Settings,
}

struct PairDialog {
    name: String,
    address: String,
    /// The address came from the user, not from the network.
    typed: bool,
    code: String,
    error: Option<String>,
    working: bool,
    fresh: bool,
}

/// What the app knows about the host on this very computer.
#[derive(Default)]
pub struct ThisComputer {
    pub status: Option<Status>,
    pub host_autostart: bool,
    pub app_autostart: bool,
    pub displays: Vec<Display>,
    pub id: String,
}

pub struct View<'a> {
    pub store: &'a mut Store,
    pub found: &'a [Found],
    pub searched: bool,
    pub this: &'a ThisComputer,
    /// Id of the computer being connected to, and what is happening.
    pub connecting: Option<(&'a str, &'a str, Instant)>,
    pub screen: (u32, u32),
}

pub struct Screens {
    tab: Tab,
    pair: Option<PairDialog>,
    toast: Option<(String, Instant)>,
    host_name: Option<String>,
}

const TILE: egui::Vec2 = vec2(252.0, 158.0);
const SIDE: f32 = 36.0;

impl Default for Screens {
    fn default() -> Self {
        Self { tab: Tab::Play, pair: None, toast: None, host_name: None }
    }
}

impl Screens {
    pub fn say(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), Instant::now()));
    }

    pub fn paired(&mut self, result: Result<String, String>) {
        match result {
            Ok(name) => {
                self.pair = None;
                self.say(format!("Paired with {name}"));
            }
            Err(e) => {
                if let Some(p) = &mut self.pair {
                    (p.error, p.working, p.fresh) = (Some(e), false, true);
                    p.code.clear();
                }
            }
        }
    }

    pub fn open_host_tab(&mut self) {
        self.tab = Tab::Host;
    }

    pub fn open_settings_tab(&mut self) {
        self.tab = Tab::Settings;
    }

    pub fn show(&mut self, ui: &mut Ui, mut view: View) -> Vec<Action> {
        let mut actions = vec![];
        let full = ui.max_rect();
        ui.painter().rect_filled(full, 0, DEEP);
        let bar = Rect::from_min_max(full.min + vec2(SIDE, 14.0), pos2(full.right() - SIDE, full.top() + 66.0));
        let body = Rect::from_min_max(pos2(full.left(), bar.bottom() + 8.0), full.max);

        ui.scope_builder(UiBuilder::new().max_rect(bar).layout(Layout::left_to_right(Align::Center)), |ui| {
            ui.label(RichText::new("Riffle").font(bold(34.0)).color(FOAM));
            ui.add_space(26.0);
            for (tab, name) in [(Tab::Play, "Play"), (Tab::Host, "This computer"), (Tab::Settings, "Settings")] {
                if theme::tab(ui, name, self.tab == tab) {
                    self.tab = tab;
                }
            }
        });

        match self.tab {
            Tab::Play => self.play(ui, body, &mut view, &mut actions),
            Tab::Host => scroll(ui, body, |ui| self.host(ui, &view, &mut actions)),
            Tab::Settings => scroll(ui, body, |ui| settings(ui, &mut view, &mut actions)),
        }
        self.pair_dialog(ui, &mut actions);
        self.show_toast(ui, full);
        actions
    }

    fn play(&mut self, ui: &mut Ui, area: Rect, view: &mut View, actions: &mut Vec<Action>) {
        let known: Vec<Computer> = view.store.computers.clone();
        let new: Vec<&Found> = view
            .found
            .iter()
            .filter(|f| f.beacon.id != view.this.id && known.iter().all(|c| c.key.id() != f.beacon.id))
            .collect();
        let count = known.len() + new.len() + 1;
        let columns = (((area.width() - 2.0 * SIDE + 44.0) / (TILE.x + 44.0)) as usize).max(1);
        // Every other row is shifted, like stones that nobody arranged.
        let place = |i: usize| {
            let (row, column) = (i / columns, i % columns);
            let roomy = columns as f32 * (TILE.x + 44.0) - 44.0 + 30.0 <= area.width() - 2.0 * SIDE;
            let shift = if roomy { [0.0, 26.0, 10.0][(row + column) % 3] } else { 0.0 };
            let at = pos2(
                area.left() + SIDE + column as f32 * (TILE.x + 44.0),
                area.top() + 34.0 + row as f32 * (TILE.y + 52.0) + shift,
            );
            Rect::from_min_size(at, TILE)
        };
        let nothing = count == 1;
        // The words of the empty page are a stone as well, just not a visible one.
        let words = Rect::from_min_size(area.min + vec2(SIDE, 40.0), vec2(510.0, 236.0));
        let stones: Vec<Rect> = if nothing { vec![words] } else { (0..count - 1).map(place).collect() };
        let flow = view.connecting.map(|c| c.2.elapsed().as_secs_f32());
        let water = ui.painter().with_clip_rect(area);
        theme::water(&water, area, &stones, flow);
        if flow.is_some() {
            ui.ctx().request_repaint();
        }

        for (i, c) in known.iter().enumerate() {
            let id = c.key.id();
            let online = view.found.iter().find(|f| f.beacon.id == id);
            self.known_computer(ui, place(i), i, c, online, view, actions);
        }
        for (i, f) in new.iter().enumerate() {
            let i = known.len() + i;
            let r = stone(ui, place(i), i, STONE);
            tile(ui, r, |ui| {
                theme::clipped(ui, ui.min_rect().min, r.width() - 56.0, &f.beacon.name, bold(25.0), INK);
                ui.add_space(30.0);
                ui.label(RichText::new("New on your network").color(INK));
                ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                    if theme::on_stone(ui, "Pair").clicked() {
                        self.pair = Some(PairDialog {
                            name: f.beacon.name.clone(),
                            address: f.addr.to_string(),
                            typed: false,
                            code: String::new(),
                            error: None,
                            working: false,
                            fresh: true,
                        });
                    }
                });
            });
        }
        if nothing {
            self.nobody_there(ui, words, view.searched);
        } else {
            let r = place(count - 1);
            let r = Rect::from_min_size(r.min + vec2(8.0, 50.0), vec2(210.0, 40.0));
            ui.scope_builder(UiBuilder::new().max_rect(r), |ui| {
                if ui.button("Add by address").clicked() {
                    self.open_typed();
                }
            });
        }
    }

    fn open_typed(&mut self) {
        self.pair = Some(PairDialog {
            name: "another computer".into(),
            address: String::new(),
            typed: true,
            code: String::new(),
            error: None,
            working: false,
            fresh: true,
        });
    }

    fn nobody_there(&mut self, ui: &mut Ui, r: Rect, searched: bool) {
        ui.painter().rect_filled(r.expand2(vec2(22.0, 14.0)), 34, DEEP);
        ui.scope_builder(UiBuilder::new().max_rect(r), |ui| {
            ui.heading(if searched { "No gaming PC on this network yet" } else { "Looking around your network" });
            ui.add_space(4.0);
            ui.label("On the PC that has your games:");
            for (n, s) in [
                "Install Riffle and open it.",
                "Go to This computer and turn on \u{201C}Let my other computers play here\u{201D}.",
                "It shows up here. Pair it once with the code it shows.",
            ]
            .iter()
            .enumerate()
            {
                ui.horizontal_top(|ui| {
                    ui.label(RichText::new(format!("{}.", n + 1)).font(bold(18.0)).color(TROUT));
                    ui.add(egui::Label::new(*s).wrap());
                });
            }
            ui.add_space(8.0);
            if ui.button("Add by address").clicked() {
                self.open_typed();
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn known_computer(
        &mut self,
        ui: &mut Ui,
        place: Rect,
        n: usize,
        c: &Computer,
        online: Option<&Found>,
        view: &mut View,
        actions: &mut Vec<Action>,
    ) {
        let id = c.key.id();
        let working = view.connecting.filter(|(i, ..)| *i == id);
        let awake = online.is_some();
        let r = stone(ui, place, n, if awake || working.is_some() { STONE } else { WET_STONE });
        let busy = online.is_some_and(|f| f.beacon.busy);
        let can_wake = !c.macs.is_empty();
        tile(ui, r, |ui| {
            let top = ui.min_rect().min;
            theme::clipped(ui, top, r.width() - 92.0, &c.name, bold(25.0), INK);
            let menu = Rect::from_min_size(pos2(r.right() - 58.0, r.top() + 16.0), vec2(34.0, 30.0));
            self.more(&mut ui.new_child(UiBuilder::new().max_rect(menu)), c, awake, view, actions);
            ui.add_space(30.0);
            let state = match (working, awake, busy) {
                (Some((_, what, _)), ..) => what,
                (None, true, true) => "Somebody is playing",
                (None, true, false) => "Ready",
                (None, false, _) if can_wake => "Asleep or off",
                (None, false, _) => "Not on this network",
            };
            ui.add(egui::Label::new(RichText::new(state).color(INK)).truncate());
            ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                if working.is_some() {
                    if theme::on_stone(ui, "Cancel").clicked() {
                        actions.push(Action::Cancel);
                    }
                } else {
                    let label = if awake || !can_wake { "Play" } else { "Wake and play" };
                    let enabled = view.connecting.is_none() && (awake || can_wake || !c.address.is_empty());
                    if ui.add_enabled_ui(enabled, |ui| theme::primary(ui, label)).inner.clicked() {
                        actions.push(Action::Play { id: id.clone(), app: None });
                    }
                }
            });
        });
    }

    fn more(&mut self, ui: &mut Ui, c: &Computer, awake: bool, view: &mut View, actions: &mut Vec<Action>) {
        let id = c.key.id();
        ui.visuals_mut().widgets.inactive.fg_stroke.color = INK;
        ui.visuals_mut().widgets.inactive.weak_bg_fill = egui::Color32::TRANSPARENT;
        ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::NONE;
        ui.spacing_mut().button_padding = vec2(6.0, 2.0);
        let dots = egui::Button::new(RichText::new("\u{2022}\u{2022}\u{2022}").font(bold(17.0)));
        let (button, _) = egui::containers::menu::MenuButton::from_button(dots).ui(ui, |ui| {
            ui.set_min_width(240.0);
            for (i, app) in c.apps.iter().enumerate() {
                if ui.button(format!("Play and open {app}")).clicked() {
                    actions.push(Action::Play { id: id.clone(), app: Some(i as u32) });
                }
            }
            let mut on_start = c.connect_on_start;
            if ui.checkbox(&mut on_start, "Play as soon as Riffle opens").changed() {
                for other in &mut view.store.computers {
                    other.connect_on_start = on_start && other.key == c.key;
                }
                actions.push(Action::Save);
            }
            if awake && ui.button("Put to sleep").clicked() {
                actions.push(Action::Sleep(id.clone()));
            }
            if ui.button("Forget this computer").clicked() {
                actions.push(Action::Forget(id.clone()));
            }
        });
        button.on_hover_text("More");
    }

    fn pair_dialog(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let Some(p) = &mut self.pair else { return };
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("pair")).frame(egui::Frame::popup(ui.style()).inner_margin(24).corner_radius(14)).show(ui.ctx(), |ui| {
            ui.set_width(400.0);
            ui.heading(format!("Pair with {}", p.name));
            ui.label("On that computer, open Riffle and go to This computer. Type the code it shows.");
            if p.typed {
                ui.add_space(4.0);
                ui.label(RichText::new("Its name or IP address").color(MIST));
                let r = ui.add(egui::TextEdit::singleline(&mut p.address).hint_text("192.168.1.20").desired_width(260.0));
                if std::mem::take(&mut p.fresh) {
                    r.request_focus();
                }
                ui.label(RichText::new("Code").color(MIST));
            }
            let r = ui.add(
                egui::TextEdit::singleline(&mut p.code)
                    .font(bold(40.0))
                    .hint_text(RichText::new("000 000").font(bold(40.0)))
                    .desired_width(190.0)
                    .char_limit(8),
            );
            if std::mem::take(&mut p.fresh) {
                r.request_focus();
            }
            if let Some(e) = &p.error {
                ui.label(RichText::new(e).color(TROUT));
            }
            let ready = riffle_proto::secure::normalize_code(&p.code).is_some() && !p.address.trim().is_empty() && !p.working;
            let enter = ready && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let label = if p.working { "Pairing\u{2026}" } else { "Pair" };
                if ui.add_enabled_ui(ready, |ui| theme::primary(ui, label)).inner.clicked() || enter {
                    (p.working, p.error) = (true, None);
                    actions.push(Action::Pair { address: p.address.trim().into(), code: p.code.clone() });
                }
                close = ui.button("Cancel").clicked();
            });
        });
        if close || modal.should_close() {
            self.pair = None;
        }
    }

    fn show_toast(&mut self, ui: &Ui, full: Rect) {
        let Some((text, since)) = &self.toast else { return };
        let stay = Duration::from_secs_f32(3.0 + text.len() as f32 * 0.05);
        let Some(left) = stay.checked_sub(since.elapsed()) else {
            self.toast = None;
            return;
        };
        ui.ctx().request_repaint_after(left);
        let p = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("toast")));
        let g = p.layout(text.clone(), medium(18.0), INK, 560.0);
        let r = Rect::from_min_size(pos2(full.left() + SIDE, full.bottom() - 30.0 - g.size().y - 20.0), g.size() + vec2(36.0, 20.0));
        p.rect_filled(r, theme::stone_corners(1), STONE);
        p.galley(r.min + vec2(18.0, 10.0), g, INK);
    }

    fn host(&mut self, ui: &mut Ui, view: &View, actions: &mut Vec<Action>) {
        let this = view.this;
        let on = this.status.is_some();
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(470.0);
                let mut want = on;
                if theme::switch(ui, &mut want, "Let my other computers play here", "They see this screen and control mouse, keyboard and controllers.")
                    .changed()
                {
                    actions.push(if want { Action::StartHost } else { Action::Host(Command::Quit) });
                    if want && !this.host_autostart {
                        actions.push(Action::Autostart(Item::Host, true));
                    }
                }
                ui.add_space(8.0);
                let mut auto = this.host_autostart;
                if theme::switch(ui, &mut auto, "Start with this computer", "Ready in the background as soon as you sign in, no window.").changed() {
                    actions.push(Action::Autostart(Item::Host, auto));
                }
                if let Some(s) = &this.status {
                    self.host_details(ui, s, view, actions);
                }
            });
            ui.add_space(30.0);
            if let Some(s) = &this.status {
                ui.vertical(|ui| code_stone(ui, s, actions));
            }
        });
    }

    fn host_details(&mut self, ui: &mut Ui, s: &Status, view: &View, actions: &mut Vec<Action>) {
        for p in &s.problems {
            ui.label(RichText::new(p).color(TROUT));
        }
        match s.missing {
            Some(Missing::Uinput) => {
                ui.add_space(8.0);
                ui.label("Controllers, and any input on Wayland, need your permission once.");
                if ui.button("Allow input").clicked() {
                    actions.push(Action::AllowInput);
                }
            }
            Some(Missing::ControllerDriver) => {
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label("Controllers need a small driver on this computer:");
                    ui.hyperlink_to("get ViGEmBus", "https://github.com/nefarius/ViGEmBus/releases/latest");
                });
            }
            None => {}
        }
        if let Some(st) = &s.streaming {
            ui.add_space(14.0);
            ui.label(RichText::new(format!("{} is playing", st.client)).font(bold(22.0)));
            ui.label(format!("{} x {} at {} fps, {} at {} Mbps", st.width, st.height, st.fps, st.codec, st.kbps / 1000));
            ui.label(RichText::new(&st.encoder).color(MIST));
            if ui.button("Disconnect").clicked() {
                actions.push(Action::Host(Command::Disconnect));
            }
        }
        ui.add_space(14.0);
        ui.label(RichText::new("Paired computers").font(bold(22.0)));
        if s.paired.is_empty() {
            ui.label(RichText::new("None yet. Open Riffle on the computer you want to play on.").color(MIST));
        }
        for d in &s.paired {
            ui.horizontal(|ui| {
                ui.set_width(440.0);
                ui.add(egui::Label::new(&d.name).truncate());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Forget").clicked() {
                        actions.push(Action::Host(Command::Unpair(d.id.clone())));
                    }
                });
            });
        }
        ui.add_space(14.0);
        row(ui, "Name", |ui| {
            let name = self.host_name.get_or_insert_with(|| s.settings.name.clone());
            let r = ui.add(egui::TextEdit::singleline(name).desired_width(230.0).char_limit(48));
            if r.lost_focus() && !name.trim().is_empty() && *name != s.settings.name {
                let settings = riffle_host::config::Settings { name: name.trim().into(), ..s.settings.clone() };
                actions.push(Action::Host(Command::Settings(settings)));
            }
            if !r.has_focus() {
                self.host_name = None;
            }
        });
        if view.this.displays.len() > 1 {
            row(ui, "Screen", |ui| {
                let label = |i: usize, d: &Display| format!("{}. {} ({} x {})", i + 1, d.name, d.width, d.height);
                let chosen = s.settings.display as usize;
                let now = view.this.displays.get(chosen).map_or("Not connected".into(), |d| label(chosen, d));
                egui::ComboBox::from_id_salt("screen").selected_text(now).show_ui(ui, |ui| {
                    for (i, d) in view.this.displays.iter().enumerate() {
                        if ui.selectable_label(i == chosen, label(i, d)).clicked() {
                            let settings = riffle_host::config::Settings { display: i as u32, ..s.settings.clone() };
                            actions.push(Action::Host(Command::Settings(settings)));
                        }
                    }
                });
            });
        }
    }
}

fn scroll(ui: &mut Ui, area: Rect, add: impl FnOnce(&mut Ui)) {
    let area = Rect::from_min_max(area.min + vec2(SIDE, 14.0), area.max - vec2(10.0, 0.0));
    ui.scope_builder(UiBuilder::new().max_rect(area), |ui| {
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            add(ui);
            ui.add_space(30.0);
        });
    });
}

fn stone(ui: &Ui, r: Rect, n: usize, color: egui::Color32) -> Rect {
    ui.painter().rect_filled(r, theme::stone_corners(n), color);
    r
}

fn tile(ui: &mut Ui, r: Rect, add: impl FnOnce(&mut Ui)) {
    let inner = Rect::from_min_max(r.min + vec2(26.0, 18.0), r.max - vec2(24.0, 20.0));
    ui.scope_builder(UiBuilder::new().id_salt(r.min.x as i32 * 10_000 + r.min.y as i32).max_rect(inner), add);
}

fn code_stone(ui: &mut Ui, s: &Status, actions: &mut Vec<Action>) {
    let (r, _) = ui.allocate_exact_size(vec2(290.0, 190.0), Sense::hover());
    stone(ui, r, 2, STONE);
    tile(ui, r, |ui| match &s.code {
        Some(code) => {
            ui.label(RichText::new("Pairing code").color(INK));
            let spaced = format!("{} {}", &code[..3.min(code.len())], &code[3.min(code.len())..]);
            ui.add(egui::Label::new(RichText::new(spaced).font(bold(56.0)).color(INK)).extend());
            ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                ui.label(RichText::new("Works once, then it changes").font(regular(16.0)).color(INK));
            });
        }
        None => {
            ui.label(RichText::new("Pairing is paused").font(bold(25.0)).color(INK));
            ui.label(RichText::new("Too many wrong codes in a row.").color(INK));
            ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                if theme::on_stone(ui, "Show a new code").clicked() {
                    actions.push(Action::Host(Command::NewCode));
                }
            });
        }
    });
}

fn row(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(170.0, 34.0), Sense::hover());
        ui.painter().text(r.left_center(), egui::Align2::LEFT_CENTER, label, regular(18.0), FOAM);
        add(ui);
    });
}

fn choose<T: PartialEq + Copy>(ui: &mut Ui, id: &str, value: &mut T, all: &[(T, String)]) {
    let now = all.iter().find(|(v, _)| v == value).map_or(String::new(), |(_, l)| l.clone());
    egui::ComboBox::from_id_salt(id).selected_text(now).show_ui(ui, |ui| {
        for (v, l) in all {
            ui.selectable_value(value, *v, l);
        }
    });
}

fn settings(ui: &mut Ui, view: &mut View, actions: &mut Vec<Action>) {
    let before = view.store.settings.clone();
    let s = &mut view.store.settings;
    ui.columns(2, |c| {
        picture(&mut c[0], s, view.screen);
        behavior(&mut c[1], s, view.this, actions);
    });
    if *s != before {
        actions.push(Action::Save);
    }
}

fn picture(ui: &mut Ui, s: &mut Settings, screen: (u32, u32)) {
    ui.label(RichText::new("Picture").font(bold(24.0)));
    row(ui, "Resolution", |ui| choose(ui, "resolution", &mut s.resolution, &Resolution::CHOICES.map(|r| (r, r.label()))));
    row(ui, "Frame rate", |ui| choose(ui, "fps", &mut s.fps, &[30, 60, 90, 120, 144, 165, 240].map(|f| (f, format!("{f} fps")))));
    let size = match s.resolution {
        Resolution::Fixed(w, h) => (w, h),
        _ => screen,
    };
    let suggested = suggested_mbps(size.0, size.1, s.fps);
    row(ui, "Data rate", |ui| {
        let mut auto = s.mbps.is_none();
        if ui.checkbox(&mut auto, format!("Automatic ({suggested} Mbps)")).changed() {
            s.mbps = if auto { None } else { Some(suggested) };
        }
    });
    if let Some(m) = &mut s.mbps {
        row(ui, "", |ui| {
            ui.add(egui::Slider::new(m, 5..=300).logarithmic(true).suffix(" Mbps"));
        });
    }
    let mut codecs = vec![(None, "Automatic".to_string())];
    codecs.extend(Codec::ALL.map(|c| (Some(c), c.label().to_string())));
    row(ui, "Video format", |ui| choose(ui, "codec", &mut s.codec, &codecs));
    ui.add_space(10.0);
    theme::switch(ui, &mut s.hardware_decoding, "Decode on the graphics card", "Turn off if the picture is broken or green.");
    ui.add_space(4.0);
    theme::switch(ui, &mut s.vsync, "Wait for the screen", "No tearing, but up to a frame more delay.");
}

fn behavior(ui: &mut Ui, s: &mut Settings, this: &ThisComputer, actions: &mut Vec<Action>) {
    ui.label(RichText::new("While playing").font(bold(24.0)));
    theme::switch(ui, &mut s.fullscreen, "Fill the whole screen", "");
    ui.add_space(4.0);
    theme::switch(ui, &mut s.audio, "Play the sound here", "");
    ui.add_space(4.0);
    let mut desktop = s.mouse == Mouse::Desktop;
    if theme::switch(ui, &mut desktop, "Desktop mouse", "For working instead of playing: the pointer isn't locked in.").changed() {
        s.mouse = if desktop { Mouse::Desktop } else { Mouse::Game };
    }
    ui.add_space(4.0);
    theme::switch(ui, &mut s.system_keys, "Send Alt+Tab and the Windows key", "They act on the other computer while it has your keyboard.");
    ui.add_space(4.0);
    theme::switch(ui, &mut s.stats, "Show numbers", "Frame rate, delay and data rate in a corner.");
    ui.add_space(16.0);
    ui.label(RichText::new("This app").font(bold(24.0)));
    let mut auto = this.app_autostart;
    if theme::switch(ui, &mut auto, "Open Riffle when I sign in", "For a computer by the TV. Pick the PC to connect to in its menu.").changed() {
        actions.push(Action::Autostart(Item::App, auto));
    }
    ui.add_space(16.0);
    ui.label(RichText::new("Keys while playing").font(bold(24.0)));
    for (key, what) in SHORTCUTS {
        ui.horizontal(|ui| {
            let g = ui.painter().layout_no_wrap(key.to_string(), medium(16.0), FOAM);
            let (r, _) = ui.allocate_exact_size(vec2(30.0, 26.0), Sense::hover());
            ui.painter().rect_stroke(r, 5, Stroke::new(1.0, LINE), StrokeKind::Inside);
            ui.painter().galley(r.center() - g.size() / 2.0, g, FOAM);
            ui.label(what);
        });
    }
    ui.label(RichText::new("Each together with Ctrl, Alt and Shift.").color(MIST));
}

pub const SHORTCUTS: [(char, &str); 5] = [
    ('Q', "Stop playing"),
    ('Z', "Free the mouse and keyboard, or lock them again"),
    ('X', "Whole screen or window"),
    ('S', "Show or hide numbers"),
    ('M', "Game or desktop mouse"),
];

/// Drawn over the running stream.
pub struct Overlay<'a> {
    pub stats: Option<(&'a riffle_client::Stats, &'a riffle_proto::msg::Started)>,
    /// One line at the bottom, e.g. how to get the mouse back.
    pub hint: Option<&'a str>,
    /// Large message over a dimmed picture.
    pub message: Option<&'a str>,
}

pub fn overlay(ui: &mut Ui, o: &Overlay) {
    let full = ui.max_rect();
    let p = ui.painter();
    let panel = DEEP.gamma_multiply(0.86);
    if let Some((s, info)) = o.stats {
        let lines = [
            format!("{:.0} fps   {} x {}   {}", s.fps, s.width, s.height, info.codec.label()),
            format!("{:.1} ms from the other screen to here", s.latency_ms()),
            format!(
                "encode {:.1}   network {:.1}   receive {:.1}   decode {:.1}",
                s.host_ms,
                s.ping_ms / 2.0,
                s.receive_ms,
                s.decode_ms
            ),
            format!("{:.1} Mbps   {:.1}% lost   {} repaired   {} dropped", s.mbps, s.loss_percent, s.repaired_frames, s.lost_frames),
            format!("{}, decoded by {}", info.encoder, s.decoder),
        ];
        let g = p.layout_no_wrap(lines.join("\n"), regular(16.0), FOAM);
        let r = Rect::from_min_size(full.min + vec2(16.0, 16.0), g.size() + vec2(28.0, 18.0));
        p.rect_filled(r, theme::stone_corners(1), panel);
        p.galley(r.min + vec2(14.0, 9.0), g, FOAM);
    }
    if let Some(h) = o.hint {
        let g = p.layout(h.into(), medium(18.0), FOAM, full.width() - 80.0);
        let r = Rect::from_center_size(pos2(full.center().x, full.bottom() - 46.0), g.size() + vec2(40.0, 18.0));
        p.rect_filled(r, theme::stone_corners(0), panel);
        p.galley(r.min + vec2(20.0, 9.0), g, FOAM);
    }
    if let Some(m) = o.message {
        let g = p.layout(m.into(), bold(30.0), FOAM, full.width() - 80.0);
        p.galley(full.center() - g.size() / 2.0, g, FOAM);
    }
}
