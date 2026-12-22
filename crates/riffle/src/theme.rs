//! Colors, type and the few widgets egui doesn't have.
//!
//! The picture behind it: a riffle is the shallow stretch of a stream where the
//! water runs fast over stones. The window is the water, computers are stones in
//! it, and the current bends around them.

use egui::{
    Color32, CornerRadius, FontFamily, FontId, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind, TextStyle, Ui, Vec2,
    pos2, vec2,
};
use std::sync::Arc;

pub const DEEP: Color32 = Color32::from_rgb(0x14, 0x34, 0x3B);
pub const CURRENT: Color32 = Color32::from_rgb(0x1D, 0x47, 0x4F);
pub const LINE: Color32 = Color32::from_rgb(0x2B, 0x5C, 0x63);
pub const FOAM: Color32 = Color32::from_rgb(0xED, 0xF3, 0xEC);
pub const MIST: Color32 = Color32::from_rgb(0xAF, 0xC9, 0xC4);
pub const STONE: Color32 = Color32::from_rgb(0xD9, 0xD2, 0xC3);
pub const WET_STONE: Color32 = Color32::from_rgb(0x8F, 0xA0, 0x9B);
pub const INK: Color32 = Color32::from_rgb(0x17, 0x27, 0x29);
/// The spots on a trout. Marks the one thing to do next.
pub const TROUT: Color32 = Color32::from_rgb(0xF0, 0x7A, 0x4B);

pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

pub fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("medium".into()))
}

pub fn regular(size: f32) -> FontId {
    FontId::proportional(size)
}

pub fn apply(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let fallback = fonts.families[&FontFamily::Proportional].clone();
    for (name, data) in [
        ("regular", &include_bytes!("../fonts/AlegreyaSans-Regular.ttf")[..]),
        ("medium", &include_bytes!("../fonts/AlegreyaSans-Medium.ttf")[..]),
        ("bold", &include_bytes!("../fonts/AlegreyaSans-ExtraBold.ttf")[..]),
    ] {
        fonts.font_data.insert(name.into(), Arc::new(egui::FontData::from_static(data)));
        let family = if name == "regular" { FontFamily::Proportional } else { FontFamily::Name(name.into()) };
        let mut list = vec![name.to_string()];
        list.extend(fallback.iter().cloned());
        fonts.families.insert(family, list);
    }
    ctx.set_fonts(fonts);
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|s| {
        s.text_styles = [
            (TextStyle::Body, regular(18.0)),
            (TextStyle::Button, medium(18.0)),
            (TextStyle::Heading, bold(30.0)),
            (TextStyle::Small, regular(15.0)),
            (TextStyle::Monospace, FontId::monospace(15.0)),
        ]
        .into();
        s.spacing.item_spacing = vec2(10.0, 10.0);
        s.spacing.button_padding = vec2(14.0, 7.0);
        s.spacing.interact_size.y = 34.0;
        s.spacing.combo_width = 230.0;
        s.spacing.slider_width = 200.0;
        let v = &mut s.visuals;
        v.panel_fill = DEEP;
        v.window_fill = CURRENT;
        v.window_stroke = Stroke::new(1.0, LINE);
        v.window_shadow = egui::Shadow::NONE;
        v.popup_shadow = egui::Shadow::NONE;
        v.extreme_bg_color = Color32::from_rgb(0x0F, 0x2A, 0x30);
        v.text_edit_bg_color = Some(v.extreme_bg_color);
        v.selection.bg_fill = Color32::from_rgb(0x3A, 0x7A, 0x80);
        v.selection.stroke = Stroke::new(1.0, FOAM);
        v.hyperlink_color = FOAM;
        v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, FOAM);
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
        for (w, fill, line) in [
            (&mut v.widgets.inactive, CURRENT, LINE),
            (&mut v.widgets.hovered, Color32::from_rgb(0x25, 0x55, 0x5E), MIST),
            (&mut v.widgets.active, LINE, FOAM),
            (&mut v.widgets.open, LINE, MIST),
        ] {
            w.bg_fill = fill;
            w.weak_bg_fill = fill;
            w.bg_stroke = Stroke::new(1.0, line);
            w.fg_stroke = Stroke::new(1.5, FOAM);
            w.corner_radius = CornerRadius::same(5);
            w.expansion = 0.0;
        }
    });
}

/// Stream lines across `area`, bent around the stones. `flow` is the time since
/// the water started to rush, while something is being connected.
pub fn water(painter: &Painter, area: Rect, stones: &[Rect], flow: Option<f32>) {
    let gap = 15.0;
    let step = 10.0;
    let rows = (area.height() / gap) as i32;
    let columns = (area.width() / step) as i32 + 2;
    for row in 0..=rows {
        let y0 = area.top() + gap * (row as f32 + 0.5);
        let line: Vec<Pos2> = (0..columns)
            .map(|c| {
                let x = area.left() + c as f32 * step;
                let mut y = y0 + ((x * 0.011 + row as f32 * 0.55).sin() + (x * 0.023 - row as f32 * 0.31).sin() * 0.5) * 2.0;
                for s in stones {
                    y = around(*s, x, y, y0 < s.center().y);
                }
                pos2(x, y)
            })
            .collect();
        // Lines are stronger near the stones, where the water breaks.
        let near = stones.iter().any(|s| (y0 - s.center().y).abs() < s.height() * 0.75);
        painter.add(Shape::line(line.clone(), Stroke::new(1.0, if near { LINE } else { LINE.gamma_multiply(0.6) })));
        if let Some(t) = flow {
            // Pieces of the line in foam white, moving with the current.
            let speed = 340.0 + (row * 37 % 90) as f32 * 3.0;
            let head = ((t * speed + (row * 211 % 700) as f32) % (area.width() + 260.0) / step) as usize;
            let from = head.saturating_sub(12).min(line.len());
            let piece = &line[from..head.min(line.len())];
            if piece.len() > 1 {
                painter.add(Shape::line(piece.to_vec(), Stroke::new(1.6, MIST)));
            }
        }
    }
}

/// Where a stream line that comes in at height `y` is when it passes a stone:
/// potential flow around a cylinder, stretched to the stone's shape. `above`
/// says on which side the line passes.
fn around(stone: Rect, x: f32, y: f32, above: bool) -> f32 {
    const REACH: f32 = 4.5;
    let half = stone.size() * vec2(0.62, 0.66);
    let side = if above { -1.0 } else { 1.0 };
    let (u, v0) = ((x - stone.center().x) / half.x, side * (y - stone.center().y) / half.y);
    if u.abs() > REACH || v0 > REACH {
        return y;
    }
    // Solve v (1 - 1 / (u² + v²)) = v0 for the point outside the cylinder.
    let start = v0.max(0.02);
    let (mut low, mut high) = ((1.0 - u * u).max(0.0).sqrt(), start + 1.1);
    for _ in 0..14 {
        let v = (low + high) / 2.0;
        if v * (1.0 - 1.0 / (u * u + v * v).max(1e-4)) < start { low = v } else { high = v }
    }
    // Fades out with distance, so that nothing jumps where we stop looking.
    let far = ((u.abs().max(v0) - 1.5) / (REACH - 1.5)).clamp(0.0, 1.0);
    let bent = stone.center().y + side * high * half.y;
    egui::lerp(bent..=y, far * far * (3.0 - 2.0 * far))
}

/// No two stones are rounded the same way.
pub fn stone_corners(n: usize) -> CornerRadius {
    let all = [(46, 30, 52, 34), (32, 50, 36, 48), (52, 38, 30, 44), (36, 46, 48, 30)];
    let (nw, ne, se, sw) = all[n % all.len()];
    CornerRadius { nw, ne, se, sw }
}

/// The one button per place that moves things forward.
pub fn primary(ui: &mut Ui, text: &str) -> Response {
    ui.scope(|ui| {
        let v = ui.visuals_mut();
        for (w, fill) in [
            (&mut v.widgets.inactive, TROUT),
            (&mut v.widgets.hovered, Color32::from_rgb(0xFF, 0x90, 0x62)),
            (&mut v.widgets.active, Color32::from_rgb(0xD9, 0x65, 0x39)),
        ] {
            w.weak_bg_fill = fill;
            w.bg_stroke = Stroke::NONE;
            w.fg_stroke = Stroke::new(1.5, INK);
        }
        ui.button(egui::RichText::new(text).font(bold(18.0)))
    })
    .inner
}

/// A button on a stone.
pub fn on_stone(ui: &mut Ui, text: &str) -> Response {
    ui.scope(|ui| {
        let v = ui.visuals_mut();
        for (w, line) in [(&mut v.widgets.inactive, WET_STONE), (&mut v.widgets.hovered, INK), (&mut v.widgets.active, INK)] {
            w.weak_bg_fill = Color32::TRANSPARENT;
            w.bg_stroke = Stroke::new(1.0, line);
            w.fg_stroke = Stroke::new(1.5, INK);
        }
        ui.button(text)
    })
    .inner
}

/// On/off switch with its label and an explanation, all of it clickable.
pub fn switch(ui: &mut Ui, on: &mut bool, label: &str, help: &str) -> Response {
    let width = ui.available_width().min(460.0);
    let text = width - 70.0;
    let title = ui.painter().layout(label.into(), medium(19.0), FOAM, text);
    let more = ui.painter().layout(help.into(), regular(16.0), MIST, text);
    let height = title.size().y + if help.is_empty() { 0.0 } else { more.size().y + 2.0 };
    let (rect, mut response) = ui.allocate_exact_size(vec2(width, height.max(28.0)), Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Switch, ui.is_enabled(), *on, label));
    let track = Rect::from_min_size(rect.min + vec2(0.0, 1.0), vec2(46.0, 26.0));
    let slide = ui.ctx().animate_bool_with_time(response.id, *on, 0.1);
    let p = ui.painter();
    let line = if response.has_focus() || response.hovered() { FOAM } else { LINE };
    p.rect(track, 13, if *on { TROUT } else { CURRENT }, Stroke::new(1.0, line), StrokeKind::Inside);
    let x = egui::lerp(track.left() + 13.0..=track.right() - 13.0, slide);
    p.circle_filled(pos2(x, track.center().y), 9.0, if *on { INK } else { MIST });
    let left = rect.left() + 62.0;
    let after = rect.top() + title.size().y + 2.0;
    p.galley(pos2(left, rect.top()), title, FOAM);
    if !help.is_empty() {
        p.galley(pos2(left, after), more, MIST);
    }
    response
}

/// A tab in the top bar: plain text, underlined with a ripple when chosen.
pub fn tab(ui: &mut Ui, text: &str, chosen: bool) -> bool {
    let galley = ui.painter().layout_no_wrap(text.into(), medium(20.0), FOAM);
    let (rect, response) = ui.allocate_exact_size(galley.size() + vec2(20.0, 16.0), Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, chosen, text));
    let color = if chosen || response.hovered() || response.has_focus() { FOAM } else { MIST };
    let p = ui.painter();
    p.galley_with_override_text_color(rect.center() - galley.size() / 2.0, galley, color);
    if chosen {
        ripple(p, pos2(rect.left() + 10.0, rect.bottom() - 4.0), rect.width() - 20.0, Stroke::new(2.0, TROUT));
    } else if response.has_focus() {
        p.rect_stroke(rect, 5, Stroke::new(1.0, MIST), StrokeKind::Inside);
    }
    response.clicked()
}

pub fn ripple(p: &Painter, from: Pos2, width: f32, stroke: Stroke) {
    let n = (width / 2.0) as usize;
    let line = (0..=n).map(|i| {
        let x = i as f32 * width / n as f32;
        from + vec2(x, (x * std::f32::consts::TAU / 16.0).sin() * 1.6)
    });
    p.add(Shape::line(line.collect(), stroke));
}

/// Text that ends in "…" instead of leaving its place.
pub fn clipped(ui: &Ui, at: Pos2, width: f32, s: &str, font: FontId, color: Color32) -> Vec2 {
    let mut job = egui::text::LayoutJob::simple_singleline(s.into(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width);
    let g = ui.painter().layout_job(job);
    let size = g.size();
    ui.painter().galley(at, g, color);
    size
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_line_crosses_a_stone() {
        let stone = Rect::from_min_size(pos2(100.0, 100.0), vec2(240.0, 150.0));
        for row in 0..40 {
            for x in 0..60 {
                let (x, y0) = (x as f32 * 8.0, row as f32 * 9.0);
                let above = y0 < stone.center().y;
                let y = around(stone, x, y0, above);
                // Distance to the core of a rectangle with corners of radius 30.
                let core = stone.shrink(30.0).distance_to_pos(pos2(x, y));
                assert!(core > 28.0, "{x} {y0} -> {y}");
                // No kinks: neighbouring points stay neighbours.
                assert!((around(stone, x + 1.0, y0, above) - y).abs() < 12.0, "{x} {y0}");
            }
        }
        assert_eq!(around(stone, 5000.0, 7.0, true), 7.0);
    }
}
