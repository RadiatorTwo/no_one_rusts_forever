//! The launcher's look, after the game's menus: a blue ground with orange circles and a slowly
//! turning flower, a band of light behind the screen's title, words on crooked green boards (the
//! chosen one white), the blue box for hints and the arrow. Everything is drawn here; no picture,
//! font or logo of the game is used. The fonts (SIL Open Font License, launcher/assets): Galindo
//! for the menus' words, Anton for the titles, Inter for the small text.

use launcher::egui::epaint::Mesh;
use launcher::egui::{
    self, Align2, Color32, CornerRadius, CursorIcon, FontData, FontDefinitions, FontFamily, FontId, Frame, Painter, Pos2,
    Rect, Response, Sense, Shape, Stroke, TextStyle, Ui, Vec2, pos2, vec2,
};
use launcher::{Look, SideTabs};
use std::f32::consts::TAU;
use std::sync::Arc;
use std::time::Duration;

// measured in the game's menus
const BLUE: Color32 = Color32::from_rgb(52, 143, 217);
const ORANGE: Color32 = Color32::from_rgb(239, 163, 7);
const ORANGE_LIGHT: Color32 = Color32::from_rgb(245, 186, 59);
const ORANGE_PALE: Color32 = Color32::from_rgb(253, 203, 94);
const GREEN: Color32 = Color32::from_rgb(185, 205, 95);
const RED: Color32 = Color32::from_rgb(239, 116, 49);
const BOX: Color32 = Color32::from_rgb(27, 172, 255);
const BOX_TOP: Color32 = Color32::from_rgb(27, 111, 179);
const BOX_HOVER: Color32 = Color32::from_rgb(120, 214, 255);
// the flower and the band are light added to what is under them (alpha 0: added)
const FLOWER: Color32 = Color32::from_rgba_premultiplied(16, 56, 4, 0);
const BAND_UPPER: Color32 = Color32::from_rgba_premultiplied(16, 55, 20, 0);
const BAND_LOWER: Color32 = Color32::from_rgba_premultiplied(0, 43, 38, 0);

const TEXT: Color32 = Color32::from_rgb(12, 14, 8);
const TEXT_DIM: Color32 = Color32::from_rgb(52, 60, 22);
const DISABLED: Color32 = Color32::from_rgb(112, 122, 74);
const SHADOW: Color32 = Color32::from_black_alpha(90);

const WORDS: &str = "galindo";
const TITLES: &str = "anton";
const SMALL: &str = "inter";

/// The band's middle, from the window's top; the header's title stands on it.
const BAND_Y: f32 = 38.0;
/// The Play button's width and the gap before it, which the box for hints leaves free.
const PLAY_ROOM: f32 = 176.0;

fn words(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(WORDS.into()))
}

fn titles(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(TITLES.into()))
}

pub struct GameLook;

impl Look for GameLook {
    fn window_size(&self) -> ([f32; 2], [f32; 2]) {
        ([980.0, 630.0], [820.0, 540.0])
    }

    fn install(&self, ctx: &egui::Context) {
        let mut fonts = FontDefinitions::default();
        let own: [(&str, &'static [u8]); 3] = [
            (WORDS, include_bytes!("../assets/Galindo-Regular.ttf")),
            (TITLES, include_bytes!("../assets/Anton-Regular.ttf")),
            (SMALL, include_bytes!("../assets/Inter-Bold.ttf")),
        ];
        // egui's own fonts behind each, for the signs it lacks
        let behind = fonts.families[&FontFamily::Proportional].clone();
        for (name, data) in own {
            fonts.font_data.insert(name.into(), Arc::new(FontData::from_static(data)));
            let mut family = vec![name.to_string()];
            family.extend(behind.iter().cloned());
            if name == SMALL {
                fonts.families.insert(FontFamily::Proportional, family.clone());
            }
            fonts.families.insert(FontFamily::Name(name.into()), family);
        }
        ctx.set_fonts(fonts);

        let mut style = (*ctx.global_style()).clone();
        style.text_styles.insert(TextStyle::Body, FontId::proportional(13.5));
        style.text_styles.insert(TextStyle::Button, FontId::proportional(13.0));
        style.spacing.interact_size.y = 24.0;
        style.spacing.combo_width = 124.0;
        let v = &mut style.visuals;
        *v = egui::Visuals::light();
        v.panel_fill = BLUE;
        // the lists' and the hints' ground
        v.window_fill = BOX_HOVER;
        v.window_stroke = Stroke::new(2.0, BOX_TOP);
        v.window_corner_radius = CornerRadius::ZERO;
        v.menu_corner_radius = CornerRadius::ZERO;
        v.extreme_bg_color = Color32::from_rgb(222, 232, 170);
        v.faint_bg_color = GREEN;
        v.weak_text_color = Some(TEXT_DIM);
        v.selection.bg_fill = ORANGE;
        v.selection.stroke = Stroke::new(1.5, TEXT);
        v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, TEXT_DIM);
        for (w, fill) in [
            (&mut v.widgets.inactive, BOX),
            (&mut v.widgets.hovered, ORANGE_PALE),
            (&mut v.widgets.active, ORANGE_LIGHT),
            (&mut v.widgets.open, ORANGE_PALE),
        ] {
            w.bg_fill = fill;
            w.weak_bg_fill = fill;
            w.bg_stroke = Stroke::new(1.0, BOX_TOP);
            w.fg_stroke = Stroke::new(1.5, TEXT);
            w.corner_radius = CornerRadius::ZERO;
            w.expansion = 0.0;
        }
        ctx.set_global_style(style);
    }

    fn background(&self, painter: &Painter, rect: Rect) {
        let time = painter.ctx().input(|i| i.time) as f32;
        let (w, h) = (rect.width(), rect.height());
        painter.rect_filled(rect, 0, BLUE);
        // circles in one another, from the right
        let at = |x: f32, y: f32| pos2(rect.left() + x * w, rect.top() + y * h);
        painter.circle_filled(at(1.0, 0.62), w * 0.66, ORANGE);
        painter.circle_filled(at(1.08, 0.62), w * 0.56, ORANGE_LIGHT);
        painter.circle_filled(at(1.14, 0.80), w * 0.46, ORANGE_PALE);
        flower(painter, pos2(rect.right() - 150.0, rect.top() + h * 0.50), 205.0, time * 0.12);
        // the band: two crooked strips, brightest where they lie over each other
        let y = rect.top() + BAND_Y;
        let sway = (time * 0.35).sin() * 4.0;
        for (top, bottom, sway, colour) in [(-25.0, 17.0, sway, BAND_UPPER), (-17.0, 26.0, -sway, BAND_LOWER)] {
            let strip = vec![
                pos2(rect.left(), y + top + sway),
                pos2(rect.right(), y + top - sway),
                pos2(rect.right(), y + bottom + sway),
                pos2(rect.left(), y + bottom - sway),
            ];
            painter.add(Shape::convex_polygon(strip, colour, Stroke::NONE));
        }
        // the box for hints, with the status line in it
        let hint = Rect::from_min_max(
            pos2(rect.left() + 20.0, rect.bottom() - 58.0),
            pos2(rect.right() - 20.0 - PLAY_ROOM, rect.bottom() - 12.0),
        );
        painter.rect_filled(hint.translate(vec2(5.0, 6.0)), 0, Color32::from_rgba_premultiplied(0, 50, 60, 0));
        painter.rect_filled(hint, 0, BOX);
        painter.rect_filled(Rect::from_min_size(hint.min, vec2(hint.width(), 5.0)), 0, BOX_TOP);
        painter.ctx().request_repaint_after(Duration::from_millis(33));
    }

    fn header(&self, ui: &mut Ui, title: &str, version: &str) {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());
        let p = ui.painter();
        let left = rect.left_center() + vec2(18.0, 0.0);
        shadowed(p, left, Align2::LEFT_CENTER, &title.to_uppercase(), titles(33.0));
        p.text(rect.right_center(), Align2::RIGHT_CENTER, format!("v{version}"), FontId::proportional(12.0), TEXT);
    }

    fn side_tabs(&self) -> Option<SideTabs> {
        Some(SideTabs {
            width: 186.0,
            gap: 32.0,
            tab_height: 36.0,
            margin: vec2(22.0, 26.0),
            right: 110.0,
        })
    }

    fn menu(&self, painter: &Painter, rect: Rect) {
        board(painter, rect, [vec2(-8.0, 10.0), vec2(8.0, -4.0), vec2(-4.0, 8.0), vec2(8.0, -2.0)], GREEN, 7.0);
    }

    fn tab(&self, ui: &mut Ui, text: &str, size: Vec2, on: bool) -> Response {
        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
        let colour = word_colour(ui, on || response.hovered());
        fitted(ui.painter(), rect, Align2::LEFT_CENTER, text, 20.0, colour);
        response.on_hover_cursor(CursorIcon::PointingHand)
    }

    fn panel(&self, painter: &Painter, rect: Rect) {
        board(painter, rect, [vec2(-8.0, 6.0), vec2(14.0, -8.0), vec2(-4.0, 6.0), vec2(8.0, -4.0)], GREEN, 8.0);
    }

    fn section(&self, ui: &mut Ui, text: &str) {
        ui.add_space(2.0);
        let font = words(18.0);
        let wide = ui.painter().layout_no_wrap(text.to_string(), font.clone(), TEXT).size().x;
        let (rect, _) = ui.allocate_exact_size(vec2(wide + 48.0, 32.0), Sense::hover());
        let p = ui.painter();
        // the red blob the game sets its headings on
        p.add(Shape::ellipse_filled(rect.center(), rect.size() * 0.5, RED));
        p.text(rect.center(), Align2::CENTER_CENTER, text, font, TEXT);
        ui.add_space(4.0);
    }

    fn note(&self, ui: &mut Ui, text: &str) {
        ui.label(egui::RichText::new(text).color(TEXT_DIM).size(12.5));
    }

    fn button(&self, ui: &mut Ui, text: &str) -> Response {
        let wide = ui.painter().layout_no_wrap(text.to_string(), words(15.0), TEXT).size().x;
        let (rect, response) = ui.allocate_exact_size(vec2(wide + 34.0, 32.0), Sense::click());
        let hover = response.hovered() && ui.is_enabled();
        let fill = if hover { ORANGE_PALE } else { ORANGE };
        let ground = rect.shrink2(vec2(4.0, 3.0));
        board(ui.painter(), ground, [vec2(-3.0, 2.0), vec2(3.0, -1.0), vec2(-1.0, 1.0), vec2(1.0, -1.0)], fill, 3.0);
        let colour = if ui.is_enabled() { TEXT } else { DISABLED };
        ui.painter().text(ground.center(), Align2::CENTER_CENTER, text, words(15.0), colour);
        response.on_hover_cursor(CursorIcon::PointingHand)
    }

    fn big_button(&self, ui: &mut Ui, text: &str, size: Vec2, main: bool) -> Response {
        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
        let colour = word_colour(ui, response.hovered());
        let p = ui.painter();
        if main {
            arrow(p, rect);
            // the word on the shaft, a little into the head
            let word = Rect::from_min_max(rect.min + vec2(12.0, 0.0), rect.max - vec2(rect.height() * 0.45, 0.0));
            fitted(p, word, Align2::CENTER_CENTER, text, rect.height() * 0.58, colour);
        } else {
            let ground = rect.shrink(3.0);
            board(p, ground, [vec2(-3.0, 2.0), vec2(3.0, -2.0), vec2(-1.0, 2.0), vec2(2.0, -1.0)], GREEN, 4.0);
            fitted(p, ground.shrink2(vec2(8.0, 0.0)), Align2::CENTER_CENTER, text, rect.height() * 0.58, colour);
        }
        response.on_hover_cursor(CursorIcon::PointingHand)
    }

    fn dialog_title(&self, ui: &mut Ui, text: &str) {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
        shadowed(ui.painter(), rect.left_center(), Align2::LEFT_CENTER, &text.to_uppercase(), titles(26.0));
    }

    fn dialog_frame(&self, _ctx: &egui::Context) -> Frame {
        Frame::new().fill(ORANGE_LIGHT).stroke(Stroke::new(4.0, RED)).inner_margin(22)
    }

    fn error_colour(&self) -> Color32 {
        // on the blue box
        Color32::from_rgb(140, 0, 0)
    }

    fn status_inset(&self) -> f32 {
        12.0
    }
}

/// A menu word's colour: black, the one chosen or pointed at white, as in the game.
fn word_colour(ui: &Ui, chosen: bool) -> Color32 {
    match (ui.is_enabled(), chosen) {
        (false, _) => DISABLED,
        (_, true) => Color32::WHITE,
        _ => TEXT,
    }
}

/// A crooked board with its shadow: `rect` with its corners moved (from the upper left one,
/// clockwise).
fn board(p: &Painter, rect: Rect, moved: [Vec2; 4], fill: Color32, shadow: f32) {
    let corners = [rect.left_top(), rect.right_top(), rect.right_bottom(), rect.left_bottom()];
    let points: Vec<Pos2> = corners.iter().zip(moved).map(|(c, m)| *c + m).collect();
    let under = points.iter().map(|c| *c + vec2(shadow, shadow)).collect();
    p.add(Shape::convex_polygon(under, SHADOW, Stroke::NONE));
    p.add(Shape::convex_polygon(points, fill, Stroke::NONE));
}

/// The game's arrow ("Back"), to the right.
fn arrow(p: &Painter, rect: Rect) {
    let base = rect.right() - rect.height() * 0.75;
    let (top, bottom) = (rect.top(), rect.bottom());
    for (by, fill) in [(vec2(5.0, 5.0), SHADOW), (Vec2::ZERO, GREEN)] {
        // the shaft reaches into the head, so that no seam shows (not the shadow's: twice as dark)
        let end = if fill == SHADOW { base } else { base + 6.0 };
        let shaft = vec![pos2(rect.left(), top), pos2(end, top + 6.0), pos2(end, bottom - 5.0), pos2(rect.left() + 5.0, bottom)];
        let head = vec![pos2(base, top - 7.0), pos2(rect.right() + 4.0, rect.center().y), pos2(base, bottom + 7.0)];
        for part in [shaft, head] {
            let part = part.into_iter().map(|c| c + by).collect();
            p.add(Shape::convex_polygon(part, fill, Stroke::NONE));
        }
    }
}

/// A word at one side or in the middle of `rect`, smaller if it does not fit.
fn fitted(p: &Painter, rect: Rect, align: Align2, text: &str, size: f32, colour: Color32) {
    let wide = p.layout_no_wrap(text.to_string(), words(size), colour).size().x;
    let size = size * (rect.width() / wide.max(1.0)).min(1.0);
    p.text(align.pos_in_rect(&rect), align, text, words(size), colour);
}

/// A screen's title: white with a hard black shadow.
fn shadowed(p: &Painter, pos: Pos2, align: Align2, text: &str, font: FontId) {
    for d in [3.0, 2.0, 1.0] {
        p.text(pos + vec2(d, d), align, text, font.clone(), Color32::BLACK);
    }
    p.text(pos, align, text, font, Color32::WHITE);
}

/// How far the flower reaches in a direction, of its size: five round petals.
fn petal(angle: f32) -> f32 {
    0.16 + 0.84 * (angle * 2.5).cos().abs().powf(0.62)
}

/// The flower, `size` from its middle to a petal's end, turned by `turn`.
fn flower(p: &Painter, middle: Pos2, size: f32, turn: f32) {
    const N: u32 = 360;
    let mut m = Mesh::default();
    m.colored_vertex(middle, FLOWER);
    for k in 0..N {
        let a = k as f32 / N as f32 * TAU;
        let (r, dir) = (petal(a) * size, Vec2::angled(a + turn));
        m.colored_vertex(middle + dir * r, FLOWER);
        // a soft edge
        m.colored_vertex(middle + dir * (r + 1.5), Color32::TRANSPARENT);
    }
    for k in 0..N {
        let (a, b) = (1 + 2 * k, 1 + 2 * ((k + 1) % N));
        m.add_triangle(0, a, b);
        m.add_triangle(a, a + 1, b);
        m.add_triangle(b, a + 1, b + 1);
    }
    p.add(Shape::mesh(m));
}

/// The window's icon: the flower on an orange disc.
pub fn icon() -> egui::IconData {
    const N: u32 = 64;
    const FINE: u32 = 4;
    let middle = N as f32 / 2.0;
    let mut rgba = Vec::with_capacity((N * N * 4) as usize);
    for y in 0..N {
        for x in 0..N {
            // (colours added up over the points of a pixel inside the disc)
            let (mut sum, mut inside) = ([0u32; 3], 0);
            for k in 0..FINE * FINE {
                let part = |k: u32| (k as f32 + 0.5) / FINE as f32;
                let d = vec2(x as f32 + part(k % FINE), y as f32 + part(k / FINE)) - Vec2::splat(middle);
                if d.length() > middle {
                    continue;
                }
                let on = d.length() < petal(d.angle() + TAU / 4.0) * middle * 0.88;
                let c = if on { Color32::from_rgb(255, 255, 94) } else { ORANGE };
                for (s, c) in sum.iter_mut().zip([c.r(), c.g(), c.b()]) {
                    *s += c as u32;
                }
                inside += 1;
            }
            rgba.extend(sum.map(|s| (s / inside.max(1)) as u8));
            rgba.push((inside * 255 / (FINE * FINE)) as u8);
        }
    }
    egui::IconData { rgba, width: N, height: N }
}
