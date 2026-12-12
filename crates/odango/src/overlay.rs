//! What modules draw over the terminal (`docs/DESIGN.md` §8.15): layers of
//! text and boxes placed in cells relative to a pane or the window, and
//! toasts. Kept as data and turned into a few quads per frame, so drawing
//! costs nothing until a module draws, and a module never sits in the
//! frame path (its commands arrive between frames).

use std::time::{Duration, Instant};

use odango_config::{Palette, Rgb};
use odango_mux::PaneId;
use odango_render::{Label, Scene};
use serde_json::Value;
use unicode_width::UnicodeWidthStr;

/// Most items one layer may hold (a runaway module can't flood a frame).
pub const MAX_ITEMS: usize = 512;
/// Most toasts on screen at once (the oldest go first).
const MAX_TOASTS: usize = 5;

/// A pixel rect.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Anchor {
    TopLeft,
    Top,
    TopRight,
    Left,
    Center,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
}

impl Anchor {
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "top-left" => Self::TopLeft,
            "top" => Self::Top,
            "top-right" => Self::TopRight,
            "left" => Self::Left,
            "center" => Self::Center,
            "right" => Self::Right,
            "bottom-left" => Self::BottomLeft,
            "bottom" => Self::Bottom,
            "bottom-right" => Self::BottomRight,
            _ => return None,
        })
    }

    /// (-1 | 0 | 1) per axis: start, middle, end.
    fn sides(self) -> (i8, i8) {
        match self {
            Self::TopLeft => (-1, -1),
            Self::Top => (0, -1),
            Self::TopRight => (1, -1),
            Self::Left => (-1, 0),
            Self::Center => (0, 0),
            Self::Right => (1, 0),
            Self::BottomLeft => (-1, 1),
            Self::Bottom => (0, 1),
            Self::BottomRight => (1, 1),
        }
    }
}

/// A color as a module gives it: resolved against the palette when drawn,
/// so a theme change recolors what modules drew.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Color {
    Rgb(Rgb),
    Indexed(u8),
    Foreground,
    Background,
    Cursor,
    Selection,
}

impl Color {
    pub fn parse(v: &Value) -> Option<Self> {
        if let Some(n) = v.as_u64() {
            return u8::try_from(n).ok().map(Self::Indexed);
        }
        let s = v.as_str()?;
        Some(match s {
            "foreground" | "fg" => Self::Foreground,
            "background" | "bg" => Self::Background,
            "cursor" => Self::Cursor,
            "selection" => Self::Selection,
            _ => {
                let hex = s.strip_prefix('#')?;
                let n = u32::from_str_radix(hex, 16).ok()?;
                match hex.len() {
                    6 => Self::Rgb(Rgb::hex(n)),
                    3 => {
                        let d = |s: u32| ((n >> s) & 0xf) as u8 * 17;
                        Self::Rgb(Rgb(d(8), d(4), d(0)))
                    }
                    _ => return None,
                }
            }
        })
    }

    pub fn resolve(self, p: &Palette) -> Rgb {
        match self {
            Self::Rgb(c) => c,
            Self::Indexed(i) => p.indexed(i),
            Self::Foreground => p.foreground,
            Self::Background => p.background,
            Self::Cursor => p.cursor,
            Self::Selection => p.selection_background,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Shape {
    Text {
        text: String,
        bold: bool,
    },
    /// Filled.
    Rect,
    /// Outline.
    Frame,
    /// A line under the area.
    Underline,
}

/// One thing a layer draws. Positions and sizes are in cells (fractions
/// allowed), counted from the `anchor` side of the pane or window.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    shape: Shape,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    anchor: Anchor,
    fg: Option<Color>,
    bg: Option<Color>,
    alpha: f32,
}

/// Where a layer that is not attached to a pane is placed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bounds {
    /// The terminal area: inside the padding and below the tab bar.
    Content,
    /// The whole client window, padding and tab bar included.
    Window,
}

/// What one module drew under one name.
pub struct Layer {
    pub module: usize,
    pub name: String,
    /// Placed in this pane (only drawn while it is on screen), else the
    /// area chosen by `bounds`.
    pub pane: Option<PaneId>,
    pub bounds: Bounds,
    pub items: Vec<Item>,
    pub expires: Option<Instant>,
    /// Higher draws later (over lower ones).
    pub z: i32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Level {
    Info,
    Good,
    Bad,
}

pub struct Toast {
    pub module: usize,
    pub text: String,
    pub level: Level,
    pub expires: Instant,
}

/// Parse a `draw` command's `items`.
pub fn parse_items(items: &Value) -> Result<Vec<Item>, String> {
    let list = items.as_array().ok_or("`items` must be a list")?;
    if list.len() > MAX_ITEMS {
        return Err(format!("at most {MAX_ITEMS} items per layer"));
    }
    list.iter()
        .enumerate()
        .map(|(i, v)| parse_item(v).map_err(|e| format!("items[{i}]: {e}")))
        .collect()
}

fn parse_item(v: &Value) -> Result<Item, String> {
    let num = |k: &str, default: f32| -> Result<f32, String> {
        match v.get(k) {
            None | Some(Value::Null) => Ok(default),
            Some(n) => n
                .as_f64()
                .map(|n| n as f32)
                .filter(|n| n.is_finite() && n.abs() <= 10_000.0)
                .ok_or(format!("`{k}` must be a number")),
        }
    };
    let color = |k: &str| -> Result<Option<Color>, String> {
        match v.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(c) => Color::parse(c).map(Some).ok_or(format!(
                "`{k}`: \"#rrggbb\", 0-255 or foreground/background/cursor/selection"
            )),
        }
    };
    let kind = v.get("type").and_then(Value::as_str).unwrap_or("text");
    let shape = match kind {
        "text" => {
            let text = v
                .get("text")
                .and_then(Value::as_str)
                .ok_or("text needs `text`")?
                .replace(['\n', '\r', '\t'], " ");
            let bold = v.get("bold").and_then(Value::as_bool).unwrap_or(false);
            Shape::Text { text, bold }
        }
        "rect" => Shape::Rect,
        "box" | "frame" => Shape::Frame,
        "underline" => Shape::Underline,
        t => return Err(format!("unknown type `{t}` (text, rect, box, underline)")),
    };
    let anchor = match v.get("anchor").and_then(Value::as_str) {
        None => Anchor::TopLeft,
        Some(a) => Anchor::parse(a).ok_or(format!("unknown anchor `{a}`"))?,
    };
    Ok(Item {
        shape,
        x: num("x", 0.0)?,
        y: num("y", 0.0)?,
        w: num("w", 1.0)?.max(0.0),
        h: num("h", 1.0)?.max(0.0),
        anchor,
        fg: color("fg")?,
        bg: color("bg")?,
        alpha: num("alpha", 1.0)?.clamp(0.0, 1.0),
    })
}

pub fn parse_level(s: Option<&str>) -> Level {
    match s {
        Some("good" | "ok" | "success") => Level::Good,
        Some("bad" | "error" | "warn" | "warning") => Level::Bad,
        _ => Level::Info,
    }
}

pub fn push_toast(toasts: &mut Vec<Toast>, toast: Toast) {
    toasts.push(toast);
    if toasts.len() > MAX_TOASTS {
        toasts.remove(0);
    }
}

/// Cell metrics and scale for placing things.
pub struct Grid {
    pub cw: f32,
    pub ch: f32,
    pub scale: f32,
}

/// Add a layer's items, placed in `area`, to the scene.
pub fn draw_layer(scene: &mut Scene, layer: &Layer, area: Area, g: &Grid, palette: &Palette) {
    for item in &layer.items {
        draw_item(scene, item, area, g, palette);
    }
}

fn draw_item(scene: &mut Scene, item: &Item, area: Area, g: &Grid, palette: &Palette) {
    let (w, h) = match &item.shape {
        Shape::Text { text, .. } => (text.width() as f32 * g.cw, g.ch),
        _ => (item.w * g.cw, item.h * g.ch),
    };
    let (sx, sy) = item.anchor.sides();
    let place = |side: i8, start: f32, len: f32, size: f32, offset: f32| match side {
        -1 => start + offset,
        0 => start + (len - size) / 2.0 + offset,
        _ => start + len - size - offset,
    };
    let x = place(sx, area.x, area.w, w, item.x * g.cw).round();
    let y = place(sy, area.y, area.h, h, item.y * g.ch).round();
    // Kept inside the area.
    let x0 = x.max(area.x);
    let y0 = y.max(area.y);
    let x1 = (x + w).min(area.x + area.w);
    let y1 = (y + h).min(area.y + area.h);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let mut fill = |r: [f32; 4], c: Rgb, alpha: f32| {
        if alpha >= 1.0 {
            scene.overlays.push((r, c));
        } else if alpha > 0.0 {
            scene.tints.push((r, c, alpha));
        }
    };
    let rect = [x0, y0, x1 - x0, y1 - y0];
    let fg = item.fg.map(|c| c.resolve(palette));
    let bg = item.bg.map(|c| c.resolve(palette));
    let t = g.scale.round().max(1.0);
    match &item.shape {
        Shape::Text { text, bold } => {
            if let Some(bg) = bg {
                fill(rect, bg, item.alpha);
            }
            scene.labels.push(Label {
                x,
                y,
                text: text.clone(),
                color: fg.unwrap_or(palette.foreground),
                bold: *bold,
                max_x: area.x + area.w,
            });
        }
        Shape::Rect => fill(rect, bg.or(fg).unwrap_or(palette.foreground), item.alpha),
        Shape::Frame => {
            if let Some(bg) = bg {
                fill(rect, bg, item.alpha);
            }
            let c = fg.unwrap_or(palette.cursor);
            let [rx, ry, rw, rh] = rect;
            fill([rx, ry, rw, t], c, 1.0);
            fill([rx, ry + rh - t, rw, t], c, 1.0);
            fill([rx, ry, t, rh], c, 1.0);
            fill([rx + rw - t, ry, t, rh], c, 1.0);
        }
        Shape::Underline => {
            let c = fg.or(bg).unwrap_or(palette.cursor);
            fill([rect[0], rect[1] + rect[3] - t, rect[2], t], c, item.alpha);
        }
    }
}

/// The toasts, stacked up from the bottom right of `area`.
pub fn draw_toasts(scene: &mut Scene, toasts: &[Toast], area: Area, g: &Grid, palette: &Palette) {
    let pad = (g.cw * 0.75).round();
    let gap = (g.ch * 0.4).round();
    let border = g.scale.round().max(1.0);
    let max_w = (area.w * 0.6).max(g.cw * 10.0);
    let mut bottom = area.y + area.h - gap;
    for toast in toasts.iter().rev() {
        let text_w = (toast.text.width() as f32 * g.cw).min(max_w - 2.0 * pad);
        let w = text_w + 2.0 * pad;
        let h = g.ch + 2.0 * pad;
        let x = area.x + area.w - w - gap;
        let y = bottom - h;
        if y < area.y {
            break;
        }
        let accent = match toast.level {
            Level::Info => palette.cursor,
            Level::Good => palette.ansi[2],
            Level::Bad => palette.ansi[1],
        };
        scene.overlays.push(([x, y, w, h], accent));
        scene.overlays.push((
            [x + border, y + border, w - 2.0 * border, h - 2.0 * border],
            palette.background.mix(palette.foreground, 0.08),
        ));
        scene.labels.push(Label {
            x: x + pad,
            y: y + pad,
            text: toast.text.clone(),
            color: palette.foreground,
            bold: false,
            max_x: x + w - pad,
        });
        bottom = y - gap;
    }
}

/// When a toast or layer goes, if any does.
pub fn next_expiry(layers: &[Layer], toasts: &[Toast]) -> Option<Instant> {
    layers
        .iter()
        .filter_map(|l| l.expires)
        .chain(toasts.iter().map(|t| t.expires))
        .min()
}

/// Drop what expired by `now`; true when something did.
pub fn expire(layers: &mut Vec<Layer>, toasts: &mut Vec<Toast>, now: Instant) -> bool {
    let before = layers.len() + toasts.len();
    layers.retain(|l| l.expires.is_none_or(|e| e > now));
    toasts.retain(|t| t.expires > now);
    layers.len() + toasts.len() != before
}

/// `ms` (milliseconds) from a command, as a deadline.
pub fn deadline(v: Option<&Value>, now: Instant) -> Option<Instant> {
    let ms = v?.as_u64()?;
    Some(now + Duration::from_millis(ms.min(24 * 3600 * 1000)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn grid() -> Grid {
        Grid {
            cw: 10.0,
            ch: 20.0,
            scale: 1.0,
        }
    }

    const AREA: Area = Area {
        x: 100.0,
        y: 50.0,
        w: 400.0,
        h: 200.0,
    };

    #[test]
    fn items_parse_and_reject() {
        let items = parse_items(&json!([
            {"text": "hi", "fg": "#ff0000", "bg": 4, "anchor": "top-right"},
            {"type": "rect", "x": 1, "y": 2, "w": 3, "h": 1, "bg": "#abc", "alpha": 0.5},
            {"type": "box", "w": 5, "h": 2, "fg": "cursor"},
            {"type": "underline", "w": 4}
        ]))
        .unwrap();
        assert_eq!(items.len(), 4);
        assert_eq!(items[1].bg, Some(Color::Rgb(Rgb(0xaa, 0xbb, 0xcc))));
        assert!(parse_items(&json!([{"type": "circle"}])).is_err());
        assert!(parse_items(&json!([{"text": "x", "fg": "red"}])).is_err());
        assert!(parse_items(&json!([{"text": "x", "anchor": "middle"}])).is_err());
        assert!(parse_items(&json!([{"type": "rect", "x": "1"}])).is_err());
        assert!(parse_items(&json!({})).is_err());
    }

    #[test]
    fn anchors_place_in_cells() {
        let p = Palette::default();
        let items = parse_items(&json!([
            {"text": "abc", "anchor": "bottom-right", "x": 1, "y": 0, "bg": "#000000"},
            {"type": "rect", "anchor": "center", "w": 2, "h": 1, "bg": "#ffffff", "alpha": 0.25},
        ]))
        .unwrap();
        let layer = Layer {
            module: 0,
            name: "t".into(),
            pane: None,
            bounds: Bounds::Content,
            items,
            expires: None,
            z: 0,
        };
        let mut scene = Scene::default();
        draw_layer(&mut scene, &layer, AREA, &grid(), &p);
        // "abc" is 30 px wide, one cell (10 px) in from the right edge.
        assert_eq!(scene.labels[0].x, 100.0 + 400.0 - 30.0 - 10.0);
        assert_eq!(scene.labels[0].y, 50.0 + 200.0 - 20.0);
        assert_eq!(scene.overlays[0].0, [460.0, 230.0, 30.0, 20.0]);
        // Translucent: a tint, centered.
        assert_eq!(scene.tints[0].0, [290.0, 140.0, 20.0, 20.0]);
        assert_eq!(scene.tints[0].2, 0.25);
    }

    #[test]
    fn items_outside_are_cut_or_skipped() {
        let p = Palette::default();
        let items = parse_items(&json!([
            {"type": "rect", "x": -2, "w": 5, "h": 1, "bg": "#ffffff"},
            {"type": "rect", "x": 100, "w": 5, "h": 1, "bg": "#ffffff"},
        ]))
        .unwrap();
        let layer = Layer {
            module: 0,
            name: "t".into(),
            pane: None,
            bounds: Bounds::Content,
            items,
            expires: None,
            z: 0,
        };
        let mut scene = Scene::default();
        draw_layer(&mut scene, &layer, AREA, &grid(), &p);
        assert_eq!(scene.overlays.len(), 1);
        assert_eq!(scene.overlays[0].0, [100.0, 50.0, 30.0, 20.0]);
    }

    #[test]
    fn toasts_stack_and_expire() {
        let now = Instant::now();
        let mut toasts = Vec::new();
        for i in 0..7 {
            push_toast(
                &mut toasts,
                Toast {
                    module: 0,
                    text: format!("t{i}"),
                    level: Level::Info,
                    expires: now + Duration::from_millis(100 * i),
                },
            );
        }
        assert_eq!(toasts.len(), MAX_TOASTS);
        assert_eq!(toasts[0].text, "t2");
        let mut scene = Scene::default();
        let tall = Area { h: 400.0, ..AREA };
        draw_toasts(&mut scene, &toasts, tall, &grid(), &Palette::default());
        assert_eq!(scene.labels.len(), MAX_TOASTS);
        // The newest is at the bottom.
        assert_eq!(scene.labels[0].text, "t6");
        assert!(scene.labels[0].y > scene.labels[1].y);
        // Those that do not fit are left out, oldest first.
        let mut short = Scene::default();
        draw_toasts(&mut short, &toasts, AREA, &grid(), &Palette::default());
        assert!(short.labels.len() < MAX_TOASTS);
        assert_eq!(short.labels[0].text, "t6");
        let mut layers = Vec::new();
        assert_eq!(
            next_expiry(&layers, &toasts),
            Some(now + Duration::from_millis(200))
        );
        assert!(expire(
            &mut layers,
            &mut toasts,
            now + Duration::from_millis(450)
        ));
        assert_eq!(toasts.len(), 2);
        assert!(!expire(
            &mut layers,
            &mut toasts,
            now + Duration::from_millis(450)
        ));
    }
}
