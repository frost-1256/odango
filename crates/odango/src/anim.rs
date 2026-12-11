//! Short animations: the cursor gliding to its new cell, smooth scrolling,
//! panes moving to a new layout, and the blinking cursor fading.
//!
//! Each animation is a value that eases from an offset back to zero. Frames
//! are only drawn while one is running (the caller asks for the next frame),
//! so an idle terminal stays idle.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use odango_mux::PaneId;
use odango_mux::layout::Rect;

pub const CURSOR: Duration = Duration::from_millis(90);
pub const SCROLL: Duration = Duration::from_millis(140);
pub const LAYOUT: Duration = Duration::from_millis(160);
/// How long a blinking cursor takes to fade in or out, in a few steps
/// (each step is a frame; drawing every vsync would cost ~10x the CPU of a
/// plain blink).
pub const BLINK_FADE: Duration = Duration::from_millis(120);
pub const BLINK_STEPS: u32 = 3;

/// Ease out (fast start, gentle stop): 0 → 1.
fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// A value going from `from` to zero over `duration`.
#[derive(Clone, Copy, Debug)]
pub struct Offset<T> {
    from: T,
    start: Instant,
    duration: Duration,
}

impl<T: Lerp> Offset<T> {
    pub fn new(from: T, duration: Duration, now: Instant) -> Self {
        Self {
            from,
            start: now,
            duration,
        }
    }

    /// The remaining offset (`None` once finished).
    pub fn at(&self, now: Instant) -> Option<T> {
        let t =
            now.saturating_duration_since(self.start).as_secs_f32() / self.duration.as_secs_f32();
        (t < 1.0).then(|| self.from.scale(1.0 - ease(t)))
    }
}

pub trait Lerp: Copy {
    fn scale(self, k: f32) -> Self;
}

impl Lerp for f32 {
    fn scale(self, k: f32) -> Self {
        self * k
    }
}

impl Lerp for (f32, f32) {
    fn scale(self, k: f32) -> Self {
        (self.0 * k, self.1 * k)
    }
}

impl Lerp for [f32; 4] {
    fn scale(self, k: f32) -> Self {
        self.map(|v| v * k)
    }
}

/// Animation state of one pane.
#[derive(Default)]
struct PaneAnim {
    /// Last cursor cell seen, and its pixel position.
    cursor: Option<(usize, usize)>,
    cursor_glide: Option<Offset<(f32, f32)>>,
    /// Last display offset and history position (`Term::history_base`).
    view: Option<(usize, u64)>,
    scroll: Option<Offset<f32>>,
    /// Where the pane was drawn last (its area in the layout).
    rect: Option<Rect>,
    layout: Option<Offset<[f32; 4]>>,
}

/// What to draw for a pane this frame.
pub struct PaneFrame {
    /// Cursor position in pixels from the pane's first cell while gliding.
    pub cursor_px: Option<(f32, f32)>,
    pub scroll_px: f32,
    /// The pane's area while it moves; `None` = its layout area.
    pub rect: Option<Rect>,
}

pub struct Animator {
    panes: HashMap<PaneId, PaneAnim>,
    /// Some animation still runs: another frame is needed.
    running: bool,
    /// Multiplier for the durations (2 = twice as fast).
    speed: f32,
}

impl Default for Animator {
    fn default() -> Self {
        Self {
            panes: HashMap::new(),
            running: false,
            speed: 1.0,
        }
    }
}

impl Animator {
    /// Whether the last frame had an animation in progress.
    pub fn running(&self) -> bool {
        self.running
    }

    /// `speed` = 2 runs every animation twice as fast.
    pub fn set_speed(&mut self, speed: f32) {
        self.speed = speed.clamp(0.1, 5.0);
    }

    fn duration(&self, base: Duration) -> Duration {
        base.div_f32(self.speed)
    }

    /// Forget panes that are gone.
    pub fn retain(&mut self, alive: impl Fn(PaneId) -> bool) {
        self.panes.retain(|id, _| alive(*id));
    }

    /// Slide the content by `lines` (positive = towards older output).
    fn scroll_by(a: &mut PaneAnim, lines: isize, cell_h: f32, now: Instant, duration: Duration) {
        let current = a.scroll.and_then(|s| s.at(now)).unwrap_or(0.0);
        // The content jumps by `lines`; start drawn where it was.
        let from = (current - lines as f32 * cell_h).clamp(-4000.0, 4000.0);
        a.scroll = Some(Offset::new(from, duration, now));
    }

    /// The layout changed: panes move from where they were drawn to their new
    /// areas. `appeared` gives new panes a starting rect (an edge they grow
    /// from).
    pub fn relayout(
        &mut self,
        panes: &[(PaneId, Rect)],
        appeared: impl Fn(Rect) -> Rect,
        now: Instant,
    ) {
        let had_panes = panes
            .iter()
            .any(|(id, _)| self.panes.get(id).is_some_and(|a| a.rect.is_some()));
        let layout_duration = self.duration(LAYOUT);
        for &(id, to) in panes {
            let a = self.panes.entry(id).or_default();
            let from = match (a.rect, a.layout.and_then(|l| l.at(now))) {
                (Some(r), Some(off)) => Some(add(r, off)),
                (Some(r), None) => Some(r),
                // A new pane next to existing ones grows out of its edge.
                (None, _) if had_panes => Some(appeared(to)),
                (None, _) => None,
            };
            a.rect = Some(to);
            if let Some(from) = from
                && from != to
            {
                let off = [from.x - to.x, from.y - to.y, from.w - to.w, from.h - to.h];
                a.layout = Some(Offset::new(off, layout_duration, now));
                self.running = true;
            }
        }
    }

    /// Record the layout without animating (window resize, tab switch).
    pub fn place(&mut self, panes: &[(PaneId, Rect)]) {
        for &(id, r) in panes {
            let a = self.panes.entry(id).or_default();
            a.rect = Some(r);
            a.layout = None;
        }
    }

    /// Begin a frame: clears `running`, which [`Animator::pane`] sets again
    /// while something moves.
    pub fn begin(&mut self) {
        self.running = false;
    }

    /// This frame's offsets for a pane whose cursor is at `cursor` (cell, or
    /// `None` when hidden), with cells of `cell` pixels. `view` is the
    /// display offset and `Term::history_base`: when the user scrolls (the
    /// offset changes), the content slides to its new place; new output
    /// arriving does not animate.
    #[allow(clippy::too_many_arguments)]
    pub fn pane(
        &mut self,
        id: PaneId,
        cursor: Option<(usize, usize)>,
        view: (usize, u64),
        cell: (f32, f32),
        enabled: bool,
        now: Instant,
    ) -> PaneFrame {
        let cursor_duration = self.duration(CURSOR);
        let scroll_duration = self.duration(SCROLL);
        let a = self.panes.entry(id).or_default();
        if let Some(old) = a.view.replace(view)
            && old.0 != view.0
            && enabled
        {
            // Top line of the view, counted from the start of the history.
            let top = |(offset, base): (usize, u64)| base as i64 - offset as i64;
            let lines = (top(old) - top(view)) as isize;
            if lines.unsigned_abs() <= 1000 {
                Self::scroll_by(a, lines, cell.1, now, scroll_duration);
            }
        }
        if !enabled {
            a.cursor = cursor;
            a.cursor_glide = None;
            a.scroll = None;
            a.layout = None;
            return PaneFrame {
                cursor_px: None,
                scroll_px: 0.0,
                rect: None,
            };
        }
        if cursor != a.cursor {
            if let (Some(old), Some(new)) = (a.cursor, cursor) {
                let current = a.cursor_glide.and_then(|g| g.at(now)).unwrap_or((0.0, 0.0));
                let dx = (old.0 as f32 - new.0 as f32) * cell.0 + current.0;
                let dy = (old.1 as f32 - new.1 as f32) * cell.1 + current.1;
                a.cursor_glide = Some(Offset::new((dx, dy), cursor_duration, now));
            } else {
                a.cursor_glide = None;
            }
            a.cursor = cursor;
        }
        let glide = a.cursor_glide.and_then(|g| g.at(now));
        let cursor_px = match (glide, cursor) {
            (Some((dx, dy)), Some((x, y))) => {
                Some((x as f32 * cell.0 + dx, y as f32 * cell.1 + dy))
            }
            _ => None,
        };
        let scroll_px = a.scroll.and_then(|s| s.at(now)).unwrap_or(0.0);
        let rect = match (a.rect, a.layout.and_then(|l| l.at(now))) {
            (Some(r), Some(off)) => Some(add(r, off)),
            _ => None,
        };
        if glide.is_none() {
            a.cursor_glide = None;
        }
        if scroll_px == 0.0 {
            a.scroll = None;
        }
        if rect.is_none() {
            a.layout = None;
        }
        self.running |= cursor_px.is_some() || scroll_px != 0.0 || rect.is_some();
        PaneFrame {
            cursor_px,
            scroll_px: scroll_px.round(),
            rect,
        }
    }
}

fn add(r: Rect, off: [f32; 4]) -> Rect {
    Rect {
        x: r.x + off[0],
        y: r.y + off[1],
        w: (r.w + off[2]).max(0.0),
        h: (r.h + off[3]).max(0.0),
    }
}

/// Which fade step a blinking cursor is at, `since` its last toggle
/// (`BLINK_STEPS` = done). `fade` is the full fade duration (already scaled
/// by `animation_speed`).
pub fn blink_step(since: Duration, fade: Duration) -> u32 {
    let step = fade / BLINK_STEPS;
    ((since.as_nanos() / step.as_nanos()) as u32).min(BLINK_STEPS)
}

/// When the next fade step is due (`None` once done).
pub fn next_blink_step(fade_at: Instant, now: Instant, fade: Duration) -> Option<Instant> {
    let step = blink_step(now.saturating_duration_since(fade_at), fade);
    (step < BLINK_STEPS).then(|| fade_at + fade / BLINK_STEPS * (step + 1))
}

/// Opacity of a blinking cursor `since` its last toggle to `on`.
pub fn blink_alpha(on: bool, since: Duration, fade: Duration) -> f32 {
    let t = ease(blink_step(since, fade) as f32 / BLINK_STEPS as f32);
    if on { t } else { 1.0 - t }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, w: f32) -> Rect {
        Rect {
            x,
            y: 0.0,
            w,
            h: 100.0,
        }
    }

    #[test]
    fn speed_scales_animation_durations() {
        let now = Instant::now();
        let cell = (10.0, 20.0);
        let view = (0, 0);
        let mut fast = Animator::default();
        fast.set_speed(2.0);
        fast.pane(1, Some((0, 0)), view, cell, true, now);
        fast.pane(1, Some((10, 0)), view, cell, true, now);
        // 90 ms base / 2 = 45 ms.
        let mid = fast.pane(
            1,
            Some((10, 0)),
            view,
            cell,
            true,
            now + Duration::from_millis(30),
        );
        assert!(mid.cursor_px.is_some());
        let done = fast.pane(
            1,
            Some((10, 0)),
            view,
            cell,
            true,
            now + Duration::from_millis(46),
        );
        assert!(done.cursor_px.is_none());

        let mut normal = Animator::default();
        normal.pane(1, Some((0, 0)), view, cell, true, now);
        normal.pane(1, Some((10, 0)), view, cell, true, now);
        let still = normal.pane(
            1,
            Some((10, 0)),
            view,
            cell,
            true,
            now + Duration::from_millis(60),
        );
        assert!(still.cursor_px.is_some());
    }

    #[test]
    fn blink_fade_uses_the_scaled_duration() {
        let fade = Duration::from_millis(60);
        assert_eq!(blink_step(Duration::from_millis(20), fade), 1);
        assert_eq!(blink_step(Duration::from_millis(40), fade), 2);
        assert_eq!(blink_step(Duration::from_millis(60), fade), BLINK_STEPS);
        assert_eq!(blink_alpha(true, fade, fade), 1.0);
    }

    #[test]
    fn offsets_ease_to_zero() {
        let now = Instant::now();
        let o = Offset::new(100.0f32, Duration::from_millis(100), now);
        assert_eq!(o.at(now), Some(100.0));
        let mid = o.at(now + Duration::from_millis(50)).unwrap();
        assert!(mid > 0.0 && mid < 50.0, "{mid}"); // eased out: past halfway
        assert_eq!(o.at(now + Duration::from_millis(100)), None);
    }

    #[test]
    fn cursor_glides_from_its_old_cell() {
        let now = Instant::now();
        let mut a = Animator::default();
        a.begin();
        let f = a.pane(1, Some((0, 0)), (0, 0), (10.0, 20.0), true, now);
        assert!(f.cursor_px.is_none() && !a.running());
        let f = a.pane(1, Some((3, 1)), (0, 0), (10.0, 20.0), true, now);
        assert_eq!(f.cursor_px, Some((0.0, 0.0)));
        assert!(a.running());
        let later = now + CURSOR;
        a.begin();
        let f = a.pane(1, Some((3, 1)), (0, 0), (10.0, 20.0), true, later);
        assert!(f.cursor_px.is_none() && !a.running());
    }

    #[test]
    fn scrolling_starts_where_the_content_was() {
        let now = Instant::now();
        let mut a = Animator::default();
        a.pane(1, None, (0, 50), (10.0, 20.0), true, now);
        // Scrolled 3 lines up into the history: the content moved down, so
        // it starts drawn 3 lines higher.
        let f = a.pane(1, None, (3, 50), (10.0, 20.0), true, now);
        assert_eq!(f.scroll_px, -60.0);
        // New output while scrolled up keeps the view still.
        let later = now + SCROLL;
        let f = a.pane(1, None, (5, 52), (10.0, 20.0), true, later);
        assert_eq!(f.scroll_px, 0.0);
        // Back to the bottom (animates), then new output there does not.
        let f = a.pane(1, None, (0, 52), (10.0, 20.0), true, later);
        assert_eq!(f.scroll_px, 100.0);
        let done = later + SCROLL;
        let f = a.pane(1, None, (0, 60), (10.0, 20.0), true, done);
        assert_eq!(f.scroll_px, 0.0);
    }

    #[test]
    fn layout_moves_panes_and_grows_new_ones() {
        let now = Instant::now();
        let mut a = Animator::default();
        a.place(&[(1, rect(0.0, 100.0))]);
        // Split: pane 1 shrinks, pane 2 grows out of the right edge.
        a.relayout(
            &[(1, rect(0.0, 50.0)), (2, rect(50.0, 50.0))],
            |r| Rect {
                x: r.x + r.w,
                w: 0.0,
                ..r
            },
            now,
        );
        let one = a
            .pane(1, None, (0, 0), (10.0, 20.0), true, now)
            .rect
            .unwrap();
        let two = a
            .pane(2, None, (0, 0), (10.0, 20.0), true, now)
            .rect
            .unwrap();
        assert_eq!((one.x, one.w), (0.0, 100.0));
        assert_eq!((two.x, two.w), (100.0, 0.0));
        let done = now + LAYOUT;
        assert!(
            a.pane(1, None, (0, 0), (10.0, 20.0), true, done)
                .rect
                .is_none()
        );
    }

    #[test]
    fn blink_fades() {
        assert_eq!(blink_alpha(true, Duration::ZERO, BLINK_FADE), 0.0);
        assert_eq!(blink_alpha(true, BLINK_FADE, BLINK_FADE), 1.0);
        assert_eq!(blink_alpha(false, BLINK_FADE, BLINK_FADE), 0.0);
    }
}
