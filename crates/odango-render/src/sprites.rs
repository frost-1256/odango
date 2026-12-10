//! Characters drawn by odango instead of the font: box drawing (U+2500–257F),
//! block elements (U+2580–259F), Braille (U+2800–28FF) and the Powerline
//! separators (U+E0B0–E0B7).
//!
//! Fonts draw these at their own size and position, which leaves gaps or
//! overlaps between cells (and many fonts lack them). Drawn here they fill
//! the cell exactly, so lines join across cells and line heights.
//!
//! Output is a coverage mask the size of one cell (`w` × `h`), tinted with
//! the text color like any glyph.

/// Light line thickness for a font's stroke thickness; heavy is twice that.
fn light(t: u32) -> u32 {
    t.max(1)
}

/// A `w` × `h` coverage mask for `c`, or `None` if `c` is left to the font.
pub fn draw(c: char, w: u32, h: u32, stroke: u32) -> Option<Vec<u8>> {
    if w == 0 || h == 0 {
        return None;
    }
    let mut canvas = Canvas::new(w, h);
    let t = light(stroke);
    match c as u32 {
        0x2500..=0x257f => box_drawing(&mut canvas, c as u32, t)?,
        0x2580..=0x259f => block(&mut canvas, c as u32),
        0x2800..=0x28ff => braille(&mut canvas, c as u32 - 0x2800),
        0xe0b0..=0xe0b7 => powerline(&mut canvas, c as u32, t),
        _ => return None,
    }
    Some(canvas.data)
}

struct Canvas {
    w: u32,
    h: u32,
    data: Vec<u8>,
}

impl Canvas {
    fn new(w: u32, h: u32) -> Self {
        Self {
            w,
            h,
            data: vec![0; (w * h) as usize],
        }
    }

    /// Fill `[x0, x1) × [y0, y1)` (clamped to the canvas) with `alpha`.
    fn rect(&mut self, x0: i64, y0: i64, x1: i64, y1: i64, alpha: u8) {
        let (x0, x1) = (x0.clamp(0, self.w as i64), x1.clamp(0, self.w as i64));
        let (y0, y1) = (y0.clamp(0, self.h as i64), y1.clamp(0, self.h as i64));
        for y in y0..y1 {
            let row = (y as u32 * self.w) as usize;
            for x in x0..x1 {
                let p = &mut self.data[row + x as usize];
                *p = (*p).max(alpha);
            }
        }
    }

    /// Antialiased shape: coverage of `inside` sampled 4×4 per pixel.
    fn shape(&mut self, inside: impl Fn(f32, f32) -> bool) {
        const N: u32 = 4;
        for y in 0..self.h {
            for x in 0..self.w {
                let mut hits = 0;
                for sy in 0..N {
                    for sx in 0..N {
                        let px = x as f32 + (sx as f32 + 0.5) / N as f32;
                        let py = y as f32 + (sy as f32 + 0.5) / N as f32;
                        hits += inside(px, py) as u32;
                    }
                }
                if hits > 0 {
                    let a = (hits * 255 / (N * N)) as u8;
                    let p = &mut self.data[(y * self.w + x) as usize];
                    *p = (*p).max(a);
                }
            }
        }
    }
}

// ---------------------------------------------------------------- box drawing

/// Arm weights: 0 none, 1 light, 2 heavy, 3 double.
#[derive(Clone, Copy)]
struct Arms {
    up: u8,
    right: u8,
    down: u8,
    left: u8,
}

/// Arms of U+2500..=U+257F as "URDL" digits; `.` marks characters drawn
/// specially (dashes, arcs, diagonals).
const BOX: [&str; 128] = [
    // 2500
    "0101", "0202", "1010", "2020", ".", ".", ".", ".", ".", ".", ".", ".", "0110", "0210", "0120",
    "0220", // 2510
    "0011", "0012", "0021", "0022", "1100", "1200", "2100", "2200", "1001", "1002", "2001", "2002",
    "1110", "1210", "2110", "1120", // 2520
    "2120", "2210", "1220", "2220", "1011", "1012", "2011", "1021", "2021", "2012", "1022", "2022",
    "0111", "0112", "0211", "0212", // 2530
    "0121", "0122", "0221", "0222", "1101", "1102", "1201", "1202", "2101", "2102", "2201", "2202",
    "1111", "1112", "1211", "1212", // 2540
    "2111", "1121", "2121", "2112", "2211", "1122", "1221", "2212", "1222", "2122", "2221", "2222",
    ".", ".", ".", ".", // 2550
    "0303", "3030", "0310", "0130", "0330", "0013", "0031", "0033", "1300", "3100", "3300", "1003",
    "3001", "3003", "1310", "3130", // 2560
    "3330", "1013", "3031", "3033", "0313", "0131", "0333", "1303", "3101", "3303", "1313", "3131",
    "3333", ".", ".", ".", // 2570
    ".", ".", ".", ".", "0001", "1000", "0100", "0010", "0002", "2000", "0200", "0020", "0201",
    "1020", "0102", "2010",
];

fn box_drawing(cv: &mut Canvas, c: u32, t: u32) -> Option<()> {
    let spec = BOX[(c - 0x2500) as usize];
    if spec != "." {
        let d: Vec<u8> = spec.bytes().map(|b| b - b'0').collect();
        lines(
            cv,
            Arms {
                up: d[0],
                right: d[1],
                down: d[2],
                left: d[3],
            },
            t,
        );
        return Some(());
    }
    match c {
        // Dashed lines: (count, heavy, vertical).
        0x2504..=0x250b | 0x254c..=0x254f => {
            let (n, i) = match c {
                0x2504..=0x2507 => (3, c - 0x2504),
                0x2508..=0x250b => (4, c - 0x2508),
                _ => (2, c - 0x254c),
            };
            dashes(cv, n, if i % 2 == 1 { 2 * t } else { t }, i >= 2);
        }
        0x256d..=0x2570 => arc(cv, c, t),
        0x2571..=0x2573 => {
            let (w, h) = (cv.w as f32, cv.h as f32);
            let half = t as f32 / 2.0;
            let len = (w * w + h * h).sqrt();
            // Distance from (x, y) to the diagonals, in pixels.
            let rising = move |x: f32, y: f32| ((h * x + w * y - w * h) / len).abs() <= half;
            let falling = move |x: f32, y: f32| ((h * x - w * y) / len).abs() <= half;
            match c {
                0x2571 => cv.shape(rising),
                0x2572 => cv.shape(falling),
                _ => cv.shape(|x, y| rising(x, y) || falling(x, y)),
            }
        }
        _ => return None,
    }
    Some(())
}

/// Start of a line of thickness `th` centered in `len`. Every character uses
/// the same formula, so lines line up across cells.
fn center(len: u32, th: u32) -> i64 {
    (len as i64 - th as i64) / 2
}

/// Positions of a double line's two strokes across an axis of `len`:
/// `(a0, a1, b0, b1)`, each stroke `t` thick with a gap of `t`.
fn double(len: u32, t: u32) -> (i64, i64, i64, i64) {
    let a0 = center(len, 3 * t);
    let t = t as i64;
    (a0, a0 + t, a0 + 2 * t, a0 + 3 * t)
}

fn lines(cv: &mut Canvas, a: Arms, t: u32) {
    let (w, h) = (cv.w, cv.h);
    let thick = |weight: u8| if weight == 2 { 2 * t } else { t };
    let (cx, cy) = (w as i64 / 2, h as i64 / 2);
    let (xa0, xa1, xb0, xb1) = double(w, t);
    let (ya0, ya1, yb0, yb1) = double(h, t);

    // The extent of the perpendicular lines a single / heavy arm must reach.
    let vband = |a: &Arms| -> Option<(i64, i64)> {
        let th = thick(a.up.max(a.down).min(2));
        (a.up | a.down != 0).then(|| (center(w, th), center(w, th) + th as i64))
    };
    let hband = |a: &Arms| -> Option<(i64, i64)> {
        let th = thick(a.left.max(a.right).min(2));
        (a.left | a.right != 0).then(|| (center(h, th), center(h, th) + th as i64))
    };
    // Where a double perpendicular line on one side sits: (near, far)
    // boundaries for arms coming from that side.
    let vdouble = a.up == 3 || a.down == 3;
    let hdouble = a.left == 3 || a.right == 3;

    // Horizontal arms.
    for (weight, is_left) in [(a.left, true), (a.right, false)] {
        if weight == 0 {
            continue;
        }
        let straight = if is_left { a.right } else { a.left } != 0;
        if weight == 3 {
            // Two strokes; each stops at the vertical line it meets.
            // (stroke band, perpendicular on its side, perpendicular opposite)
            for (y0, y1, near_arm, far_arm) in [(ya0, ya1, a.up, a.down), (yb0, yb1, a.down, a.up)]
            {
                let reach = if near_arm != 0 {
                    // Inner corner: meet the nearest vertical stroke.
                    Some(vline_edge(near_arm, w, t, is_left, true))
                } else if straight {
                    None
                } else if far_arm != 0 {
                    // Outer corner: run to the far vertical stroke.
                    Some(vline_edge(far_arm, w, t, is_left, false))
                } else {
                    None
                };
                let (x0, x1) = match (is_left, reach) {
                    (true, Some(e)) => (0, e),
                    (true, None) => (0, cx),
                    (false, Some(s)) => (s, w as i64),
                    (false, None) => (cx, w as i64),
                };
                cv.rect(x0, y0, x1, y1, 255);
            }
        } else {
            let th = thick(weight);
            let y0 = center(h, th);
            let (s, e) = if vdouble && !straight {
                // Meet a double vertical: the near stroke if it continues on
                // both sides, otherwise the far one (outer corner).
                let both = a.up != 0 && a.down != 0;
                if is_left == both {
                    (xa0, xa1)
                } else {
                    (xb0, xb1)
                }
            } else {
                let own = (center(w, th), center(w, th) + th as i64);
                match vband(&a) {
                    Some((s, e)) if !vdouble => (s.min(own.0), e.max(own.1)),
                    _ => own,
                }
            };
            let (x0, x1) = if is_left { (0, e) } else { (s, w as i64) };
            cv.rect(x0, y0, x1, y0 + th as i64, 255);
        }
    }

    // Vertical arms (the same rules with the axes swapped).
    for (weight, is_up) in [(a.up, true), (a.down, false)] {
        if weight == 0 {
            continue;
        }
        let straight = if is_up { a.down } else { a.up } != 0;
        if weight == 3 {
            for (x0, x1, near_arm, far_arm) in
                [(xa0, xa1, a.left, a.right), (xb0, xb1, a.right, a.left)]
            {
                let reach = if near_arm != 0 {
                    Some(hline_edge(near_arm, h, t, is_up, true))
                } else if straight {
                    None
                } else if far_arm != 0 {
                    Some(hline_edge(far_arm, h, t, is_up, false))
                } else {
                    None
                };
                let (y0, y1) = match (is_up, reach) {
                    (true, Some(e)) => (0, e),
                    (true, None) => (0, cy),
                    (false, Some(s)) => (s, h as i64),
                    (false, None) => (cy, h as i64),
                };
                cv.rect(x0, y0, x1, y1, 255);
            }
        } else {
            let th = thick(weight);
            let x0 = center(w, th);
            let (s, e) = if hdouble && !straight {
                let both = a.left != 0 && a.right != 0;
                if is_up == both {
                    (ya0, ya1)
                } else {
                    (yb0, yb1)
                }
            } else {
                let own = (center(h, th), center(h, th) + th as i64);
                match hband(&a) {
                    Some((s, e)) if !hdouble => (s.min(own.0), e.max(own.1)),
                    _ => own,
                }
            };
            let (y0, y1) = if is_up { (0, e) } else { (s, h as i64) };
            cv.rect(x0, y0, x0 + th as i64, y1, 255);
        }
    }
}

/// For a horizontal double stroke coming from the left (`from_left`) or the
/// right: the x where it should end / start to meet the vertical arm of
/// `weight`, at its near or far side.
fn vline_edge(weight: u8, w: u32, t: u32, from_left: bool, near: bool) -> i64 {
    if weight == 3 {
        let (a0, a1, b0, b1) = double(w, t);
        match (from_left, near) {
            (true, true) => a1,
            (true, false) => b1,
            (false, true) => b0,
            (false, false) => a0,
        }
    } else {
        let th = if weight == 2 { 2 * t } else { t };
        let s = center(w, th);
        if from_left { s + th as i64 } else { s }
    }
}

/// [`vline_edge`] for vertical double strokes meeting horizontal arms.
fn hline_edge(weight: u8, h: u32, t: u32, from_top: bool, near: bool) -> i64 {
    vline_edge(weight, h, t, from_top, near)
}

fn dashes(cv: &mut Canvas, n: u32, th: u32, vertical: bool) {
    let len = if vertical { cv.h } else { cv.w } as i64;
    let across = if vertical { cv.w } else { cv.h };
    let p0 = center(across, th);
    let seg = len as f32 / n as f32;
    // Gaps half a dash wide, split between both ends of each segment so the
    // pattern repeats evenly across cells.
    let gap = (seg / 4.0).max(1.0);
    for i in 0..n {
        let s = (i as f32 * seg + gap / 2.0).round() as i64;
        let e = ((i + 1) as f32 * seg - gap / 2.0).round() as i64;
        if vertical {
            cv.rect(p0, s, p0 + th as i64, e, 255);
        } else {
            cv.rect(s, p0, e, p0 + th as i64, 255);
        }
    }
}

/// Rounded corners ╭ ╮ ╯ ╰: a quarter circle joining the two half lines.
fn arc(cv: &mut Canvas, c: u32, t: u32) {
    let (w, h) = (cv.w as f32, cv.h as f32);
    // Line centers, matching straight lines.
    let lx = center(cv.w, t) as f32 + t as f32 / 2.0;
    let ly = center(cv.h, t) as f32 + t as f32 / 2.0;
    let r = (w - lx).min(lx).min(h - ly).min(ly).max(1.0);
    // (towards x, towards y): which edges the arc connects to.
    let (dx, dy) = match c {
        0x256d => (1.0, 1.0),   // ╭ right, down
        0x256e => (-1.0, 1.0),  // ╮ left, down
        0x256f => (-1.0, -1.0), // ╯ left, up
        _ => (1.0, -1.0),       // ╰ right, up
    };
    let (ox, oy) = (lx + dx * r, ly + dy * r);
    let half = t as f32 / 2.0;
    cv.shape(|x, y| {
        let (rx, ry) = (x - ox, y - oy);
        if rx * dx <= 0.0 && ry * dy <= 0.0 {
            // In the arc's quadrant: distance to the circle.
            ((rx * rx + ry * ry).sqrt() - r).abs() <= half
        } else if rx * dx > 0.0 && ry * dy <= 0.0 {
            // Straight run towards the x edge.
            (y - ly).abs() <= half
        } else if ry * dy > 0.0 && rx * dx <= 0.0 {
            // Straight run towards the y edge.
            (x - lx).abs() <= half
        } else {
            false
        }
    });
    // Snap the straight ends to the same pixels as straight lines.
    let (x0, y0) = (center(cv.w, t), center(cv.h, t));
    let t = t as i64;
    if dx > 0.0 {
        cv.rect(ox.ceil() as i64, y0, cv.w as i64, y0 + t, 255);
    } else {
        cv.rect(0, y0, ox.floor() as i64, y0 + t, 255);
    }
    if dy > 0.0 {
        cv.rect(x0, oy.ceil() as i64, x0 + t, cv.h as i64, 255);
    } else {
        cv.rect(x0, 0, x0 + t, oy.floor() as i64, 255);
    }
}

// ------------------------------------------------------------- block elements

fn block(cv: &mut Canvas, c: u32) {
    let (w, h) = (cv.w as i64, cv.h as i64);
    // Eighths, rounded so neighbouring cells tile without seams.
    let ex = |n: i64| (w * n + 4) / 8;
    let ey = |n: i64| (h * n + 4) / 8;
    let (hx, hy) = (ex(4), ey(4));
    match c {
        0x2580 => cv.rect(0, 0, w, hy, 255),
        0x2581..=0x2587 => cv.rect(0, ey((0x2588 - c) as i64), w, h, 255),
        0x2588 => cv.rect(0, 0, w, h, 255),
        0x2589..=0x258f => cv.rect(0, 0, ex((0x2590 - c) as i64), h, 255),
        0x2590 => cv.rect(hx, 0, w, h, 255),
        0x2591 => cv.rect(0, 0, w, h, 0x40),
        0x2592 => cv.rect(0, 0, w, h, 0x80),
        0x2593 => cv.rect(0, 0, w, h, 0xc0),
        0x2594 => cv.rect(0, 0, w, ey(1), 255),
        0x2595 => cv.rect(ex(7), 0, w, h, 255),
        _ => {
            // Quadrants: bits upper-left, upper-right, lower-left, lower-right.
            let q: u8 = match c {
                0x2596 => 0b0010,
                0x2597 => 0b0001,
                0x2598 => 0b1000,
                0x2599 => 0b1011,
                0x259a => 0b1001,
                0x259b => 0b1110,
                0x259c => 0b1101,
                0x259d => 0b0100,
                0x259e => 0b0110,
                _ => 0b0111, // 259F
            };
            if q & 0b1000 != 0 {
                cv.rect(0, 0, hx, hy, 255);
            }
            if q & 0b0100 != 0 {
                cv.rect(hx, 0, w, hy, 255);
            }
            if q & 0b0010 != 0 {
                cv.rect(0, hy, hx, h, 255);
            }
            if q & 0b0001 != 0 {
                cv.rect(hx, hy, w, h, 255);
            }
        }
    }
}

// -------------------------------------------------------------------- braille

fn braille(cv: &mut Canvas, bits: u32) {
    // Dot order: 1 2 3 down the left column, 4 5 6 down the right, then 7 8.
    const DOTS: [(u32, u32); 8] = [
        (0, 0),
        (0, 1),
        (0, 2),
        (1, 0),
        (1, 1),
        (1, 2),
        (0, 3),
        (1, 3),
    ];
    let (w, h) = (cv.w as f32, cv.h as f32);
    let (sx, sy) = (w / 2.0, h / 4.0);
    let r = (sx.min(sy) * 0.32).max(0.75);
    let centers: Vec<(f32, f32)> = DOTS
        .iter()
        .enumerate()
        .filter(|(i, _)| bits & (1 << i) != 0)
        .map(|(_, &(col, row))| ((col as f32 + 0.5) * sx, (row as f32 + 0.5) * sy))
        .collect();
    cv.shape(|x, y| {
        centers
            .iter()
            .any(|&(cx, cy)| (x - cx) * (x - cx) + (y - cy) * (y - cy) <= r * r)
    });
}

// ------------------------------------------------------------------ powerline

fn powerline(cv: &mut Canvas, c: u32, t: u32) {
    let (w, h) = (cv.w as f32, cv.h as f32);
    let mid = h / 2.0;
    // Mirror the left-pointing / left-rounded variants.
    let flip = matches!(c, 0xe0b2 | 0xe0b3 | 0xe0b6 | 0xe0b7);
    let fx = move |x: f32| if flip { w - x } else { x };
    let half = t as f32 / 2.0;
    match c {
        0xe0b0 | 0xe0b2 => cv.shape(|x, y| {
            // Solid triangle pointing away from the edge at x = 0.
            fx(x) <= w * (1.0 - (y - mid).abs() / mid)
        }),
        0xe0b1 | 0xe0b3 => {
            let len = (w * w + mid * mid).sqrt();
            cv.shape(|x, y| {
                // Thin chevron: distance to the two edges of the triangle.
                let d = (mid * fx(x) - w * (mid - (y - mid).abs())).abs() / len;
                d <= half
            })
        }
        0xe0b4 | 0xe0b6 => cv.shape(|x, y| {
            let (nx, ny) = (fx(x) / w, (y - mid) / mid);
            nx * nx + ny * ny <= 1.0
        }),
        _ => cv.shape(|x, y| {
            // Outline of the half ellipse.
            let (nx, ny) = (fx(x) / w, (y - mid) / mid);
            let r = (nx * nx + ny * ny).sqrt();
            // Approximate pixel distance to the ellipse.
            ((r - 1.0) * w.min(mid)).abs() <= half
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(data: &[u8], w: u32, x: u32, y: u32) -> u8 {
        data[(y * w + x) as usize]
    }

    #[test]
    fn horizontal_and_vertical_lines_reach_the_edges() {
        let (w, h) = (9, 19);
        let hz = draw('─', w, h, 1).unwrap();
        let y = center(h, 1) as u32;
        assert!((0..w).all(|x| px(&hz, w, x, y) == 255));
        assert_eq!(hz.iter().filter(|&&a| a > 0).count(), w as usize);

        let vt = draw('│', w, h, 1).unwrap();
        let x = center(w, 1) as u32;
        assert!((0..h).all(|y| px(&vt, w, x, y) == 255));
    }

    #[test]
    fn corners_join_their_arms() {
        let (w, h) = (9, 19);
        let c = draw('┌', w, h, 1).unwrap();
        let (x, y) = (center(w, 1) as u32, center(h, 1) as u32);
        assert_eq!(px(&c, w, w - 1, y), 255);
        assert_eq!(px(&c, w, x, h - 1), 255);
        assert_eq!(px(&c, w, x, y), 255);
        assert_eq!(px(&c, w, 0, y), 0);
        assert_eq!(px(&c, w, x, 0), 0);
    }

    #[test]
    fn double_corner_strokes_meet() {
        let (w, h) = (10, 20);
        let c = draw('╔', w, h, 1).unwrap();
        let (xa0, _, xb0, _) = double(w, 1);
        let (ya0, _, yb0, _) = double(h, 1);
        // Outer stroke: corner at (xa0, ya0); inner at (xb0, yb0).
        assert_eq!(px(&c, w, xa0 as u32, ya0 as u32), 255);
        assert_eq!(px(&c, w, xb0 as u32, yb0 as u32), 255);
        // Nothing left of the outer vertical stroke or above the outer horizontal one.
        assert_eq!(px(&c, w, 0, ya0 as u32), 0);
        assert_eq!(px(&c, w, xa0 as u32, 0), 0);
        // The inner corner is not filled across.
        assert_eq!(px(&c, w, xb0 as u32 - 1, yb0 as u32 + 2), 0);
    }

    #[test]
    fn every_supported_char_draws_something() {
        for c in (0x2500..=0x259f)
            .chain(0x2801..=0x28ff)
            .chain(0xe0b0..=0xe0b7)
        {
            let c = char::from_u32(c).unwrap();
            let data = draw(c, 9, 19, 1).unwrap_or_else(|| panic!("{c:?} not drawn"));
            assert!(data.iter().any(|&a| a > 0), "{c:?} is empty");
        }
        assert!(draw('a', 9, 19, 1).is_none());
    }

    #[test]
    fn blocks_tile() {
        let (w, h) = (9, 19);
        let full = draw('█', w, h, 1).unwrap();
        assert!(full.iter().all(|&a| a == 255));
        // Upper and lower halves together cover the cell exactly once.
        let up = draw('▀', w, h, 1).unwrap();
        let down = draw('▄', w, h, 1).unwrap();
        assert!(
            up.iter()
                .zip(&down)
                .all(|(&a, &b)| (a == 255) != (b == 255))
        );
    }
}
