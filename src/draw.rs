//! Draws the keys. Coordinates are for a 96 pixel key and scaled to the real size.

use crate::monitors::Monitor;
use std::sync::LazyLock;
use tiny_skia::{Color, FillRule, Paint, Path, PathBuilder, Pixmap, Stroke, Transform};
use ttf_parser::{Face, OutlineBuilder};

static FONT: LazyLock<Face> =
    LazyLock::new(|| Face::parse(include_bytes!("../assets/fonts/NotoSans-Bold.ttf"), 0).expect("built-in font"));

const BLUE: u32 = 0x4da3ff;
const WHITE: u32 = 0xffffff;
const LIGHT: u32 = 0xa0a0a0;
const GREY: u32 = 0x8a8a8a;
const DARK: u32 = 0x404040;

/// Moves glyph outlines to their place on the key.
struct Glyph<'a> {
    path: &'a mut PathBuilder,
    x: f32,
    y: f32,
    scale: f32,
}

impl Glyph<'_> {
    fn at(&self, x: f32, y: f32) -> (f32, f32) {
        (self.x + x * self.scale, self.y - y * self.scale)
    }
}

impl OutlineBuilder for Glyph<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        let (x, y) = self.at(x, y);
        self.path.move_to(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let (x, y) = self.at(x, y);
        self.path.line_to(x, y);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let ((x1, y1), (x, y)) = (self.at(x1, y1), self.at(x, y));
        self.path.quad_to(x1, y1, x, y);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let ((x1, y1), (x2, y2), (x, y)) = (self.at(x1, y1), self.at(x2, y2), self.at(x, y));
        self.path.cubic_to(x1, y1, x2, y2, x, y);
    }
    fn close(&mut self) {
        self.path.close();
    }
}

struct Key {
    image: Pixmap,
    scale: f32,
}

impl Key {
    fn new(size: u32) -> Self {
        let size = size.clamp(16, 1024);
        let mut image = Pixmap::new(size, size).expect("valid key size");
        image.fill(Color::BLACK);
        Key { image, scale: size as f32 / 96.0 }
    }

    fn paint(color: u32) -> Paint<'static> {
        let [_, r, g, b] = color.to_be_bytes();
        let mut paint = Paint::default();
        paint.set_color_rgba8(r, g, b, 255);
        paint
    }

    fn fill(&mut self, path: Option<Path>, color: u32) {
        if let Some(path) = path {
            let scale = Transform::from_scale(self.scale, self.scale);
            self.image.fill_path(&path, &Self::paint(color), FillRule::Winding, scale, None);
        }
    }

    fn stroke(&mut self, path: Option<Path>, width: f32, color: u32) {
        if let Some(path) = path {
            let scale = Transform::from_scale(self.scale, self.scale);
            let stroke = Stroke { width, ..Default::default() };
            self.image.stroke_path(&path, &Self::paint(color), &stroke, scale, None);
        }
    }

    fn polygon(&mut self, points: &[(f32, f32)], color: u32) {
        self.fill(line(points, true), color);
    }

    /// A monitor on its stand, `top` to `bottom` being the screen.
    fn monitor(&mut self, top: f32, bottom: f32, foot: f32, color: u32) {
        let (l, r, t, b, c) = (28.5, 67.5, top + 1.5, bottom - 1.5, 2.5);
        let mut path = PathBuilder::new();
        path.move_to(l + c, t);
        path.line_to(r - c, t);
        path.quad_to(r, t, r, t + c);
        path.line_to(r, b - c);
        path.quad_to(r, b, r - c, b);
        path.line_to(l + c, b);
        path.quad_to(l, b, l, b - c);
        path.line_to(l, t + c);
        path.quad_to(l, t, l + c, t);
        path.close();
        self.stroke(path.finish(), 3.0, color);
        self.stroke(line(&[(48.0, bottom - 0.5), (48.0, foot)], false), 4.0, color);
        self.stroke(line(&[(38.0, foot), (58.0, foot)], false), 3.0, color);
    }

    /// Text centered on `y`, shrunk until it fits `width`.
    fn text(&mut self, y: f32, text: &str, mut size: f32, width: f32, color: u32) {
        let em = f32::from(FONT.units_per_em());
        let glyphs: Vec<_> = text.chars().map(|c| FONT.glyph_index(c).unwrap_or_default()).collect();
        let advance = |g| f32::from(FONT.glyph_hor_advance(g).unwrap_or(0)) / em;
        let length: f32 = glyphs.iter().map(|g| advance(*g)).sum();
        while size > 7.0 && length * size > width {
            size -= 0.5;
        }
        let middle = f32::from(FONT.ascender() + FONT.descender()) / 2.0 / em;
        let mut x = 48.0 - length * size / 2.0;
        let mut path = PathBuilder::new();
        for g in glyphs {
            FONT.outline_glyph(g, &mut Glyph { path: &mut path, x, y: y + middle * size, scale: size / em });
            x += advance(g) * size;
        }
        self.fill(path.finish(), color);
    }

    fn png(self) -> Vec<u8> {
        self.image.encode_png().unwrap_or_default()
    }
}

fn line(points: &[(f32, f32)], close: bool) -> Option<Path> {
    let mut path = PathBuilder::new();
    for (i, (x, y)) in points.iter().enumerate() {
        if i == 0 { path.move_to(*x, *y) } else { path.line_to(*x, *y) }
    }
    if close {
        path.close();
    }
    path.finish()
}

fn short(name: &str) -> String {
    name.replace("DisplayPort", "DP")
}

pub fn blank(size: u32) -> Vec<u8> {
    Key::new(size).png()
}

pub fn searching(size: u32) -> Vec<u8> {
    let mut key = Key::new(size);
    key.text(48.0, "...", 24.0, 88.0, GREY);
    key.png()
}

pub fn name(size: u32, m: &Monitor) -> Vec<u8> {
    let mut key = Key::new(size);
    let (live, accent) = if m.present { (WHITE, BLUE) } else { (GREY, GREY) };
    key.monitor(6.0, 32.0, 39.0, accent);
    key.text(50.0, &m.vendor, 16.0, 90.0, live);
    key.text(66.0, if m.place.is_empty() { &m.model } else { &m.place }, 16.0, 90.0, live);
    // "?" marks an input we inferred rather than read from the monitor
    let sure = m.known || m.inputs.len() == 1;
    let now = short(m.input_name(m.current).unwrap_or("unknown")) + if sure { "" } else { "?" };
    key.text(84.0, &now, 13.0, 90.0, LIGHT);
    key.png()
}

pub fn next(size: u32, m: &Monitor) -> Vec<u8> {
    let mut key = Key::new(size);
    let usable = m.inputs.len() > 1;
    let (live, accent) = match (usable, m.present) {
        (true, true) => (WHITE, BLUE),
        (true, false) => (GREY, GREY),
        (false, _) => (GREY, DARK),
    };
    key.polygon(&[(38.0, 14.0), (62.0, 32.0), (38.0, 50.0)], accent);
    key.text(64.0, "Next", 15.0, 90.0, live);
    if !usable {
        key.text(82.0, "no other input", 13.0, 90.0, GREY);
    } else if m.input_name(m.current).is_some()
        && let Some((_, target)) = m.next()
    {
        key.text(82.0, &short(target), 13.0, 90.0, LIGHT);
    }
    key.png()
}

pub fn rescan(size: u32, busy: bool) -> Vec<u8> {
    let mut key = Key::new(size);
    let color = if busy { GREY } else { BLUE };
    let arc: Vec<_> = (20..=310)
        .step_by(5)
        .map(|a| (a as f32).to_radians())
        .map(|a| (48.0 + 15.5 * a.cos(), 32.0 + 15.5 * a.sin()))
        .collect();
    key.stroke(line(&arc, false), 5.0, color);
    key.polygon(&[(55.0, 26.0), (69.0, 27.0), (65.0, 12.0)], color);
    let (label, color) = if busy { ("Scanning", GREY) } else { ("Rescan", WHITE) };
    key.text(72.0, label, 15.0, 90.0, color);
    key.png()
}

/// The key to press once after installing.
pub fn setup(size: u32, status: &[String]) -> Vec<u8> {
    let mut key = Key::new(size);
    key.monitor(8.0, 36.0, 44.0, BLUE);
    key.text(59.0, "Monitors", 16.0, 90.0, WHITE);
    for (i, text) in status.iter().take(2).enumerate() {
        key.text(75.0 + 13.0 * i as f32, text, 12.0, 92.0, LIGHT);
    }
    key.png()
}
