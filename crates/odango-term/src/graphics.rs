//! Images: the Kitty graphics protocol (`APC G … ST`) and Sixel (`DCS … q … ST`).
//!
//! Images are decoded to premultiplied RGBA when they arrive and kept per
//! screen (the primary and alternate screens have separate storage, as the
//! Kitty protocol asks). A placement puts (part of) an image at a cell; on
//! the primary screen it is anchored to an absolute line (content line +
//! `scrolled`), so it moves with the text and goes away when that text falls
//! off the scrollback. The renderer reads them through [`Term::images`].
//!
//! Sizes are kept in cells as well as pixels: a session client may draw with
//! another font size than the server's terminal, and must still put the
//! image over the same cells.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::cell::{Color, Flags};
use crate::snapshot::{R, W};
use crate::term::{State, Term};

const DIACRITICS: [char; 297] = [
    '\u{0305}',
    '\u{030D}',
    '\u{030E}',
    '\u{0310}',
    '\u{0312}',
    '\u{033D}',
    '\u{033E}',
    '\u{033F}',
    '\u{0346}',
    '\u{034A}',
    '\u{034B}',
    '\u{034C}',
    '\u{0350}',
    '\u{0351}',
    '\u{0352}',
    '\u{0357}',
    '\u{035B}',
    '\u{0363}',
    '\u{0364}',
    '\u{0365}',
    '\u{0366}',
    '\u{0367}',
    '\u{0368}',
    '\u{0369}',
    '\u{036A}',
    '\u{036B}',
    '\u{036C}',
    '\u{036D}',
    '\u{036E}',
    '\u{036F}',
    '\u{0483}',
    '\u{0484}',
    '\u{0485}',
    '\u{0486}',
    '\u{0487}',
    '\u{0592}',
    '\u{0593}',
    '\u{0594}',
    '\u{0595}',
    '\u{0597}',
    '\u{0598}',
    '\u{0599}',
    '\u{059C}',
    '\u{059D}',
    '\u{059E}',
    '\u{059F}',
    '\u{05A0}',
    '\u{05A1}',
    '\u{05A8}',
    '\u{05A9}',
    '\u{05AB}',
    '\u{05AC}',
    '\u{05AF}',
    '\u{05C4}',
    '\u{0610}',
    '\u{0611}',
    '\u{0612}',
    '\u{0613}',
    '\u{0614}',
    '\u{0615}',
    '\u{0616}',
    '\u{0617}',
    '\u{0657}',
    '\u{0658}',
    '\u{0659}',
    '\u{065A}',
    '\u{065B}',
    '\u{065D}',
    '\u{065E}',
    '\u{06D6}',
    '\u{06D7}',
    '\u{06D8}',
    '\u{06D9}',
    '\u{06DA}',
    '\u{06DB}',
    '\u{06DC}',
    '\u{06DF}',
    '\u{06E0}',
    '\u{06E1}',
    '\u{06E2}',
    '\u{06E4}',
    '\u{06E7}',
    '\u{06E8}',
    '\u{06EB}',
    '\u{06EC}',
    '\u{0730}',
    '\u{0732}',
    '\u{0733}',
    '\u{0735}',
    '\u{0736}',
    '\u{073A}',
    '\u{073D}',
    '\u{073F}',
    '\u{0740}',
    '\u{0741}',
    '\u{0743}',
    '\u{0745}',
    '\u{0747}',
    '\u{0749}',
    '\u{074A}',
    '\u{07EB}',
    '\u{07EC}',
    '\u{07ED}',
    '\u{07EE}',
    '\u{07EF}',
    '\u{07F0}',
    '\u{07F1}',
    '\u{07F3}',
    '\u{0816}',
    '\u{0817}',
    '\u{0818}',
    '\u{0819}',
    '\u{081B}',
    '\u{081C}',
    '\u{081D}',
    '\u{081E}',
    '\u{081F}',
    '\u{0820}',
    '\u{0821}',
    '\u{0822}',
    '\u{0823}',
    '\u{0825}',
    '\u{0826}',
    '\u{0827}',
    '\u{0829}',
    '\u{082A}',
    '\u{082B}',
    '\u{082C}',
    '\u{082D}',
    '\u{0951}',
    '\u{0953}',
    '\u{0954}',
    '\u{0F82}',
    '\u{0F83}',
    '\u{0F86}',
    '\u{0F87}',
    '\u{135D}',
    '\u{135E}',
    '\u{135F}',
    '\u{17DD}',
    '\u{193A}',
    '\u{1A17}',
    '\u{1A75}',
    '\u{1A76}',
    '\u{1A77}',
    '\u{1A78}',
    '\u{1A79}',
    '\u{1A7A}',
    '\u{1A7B}',
    '\u{1A7C}',
    '\u{1B6B}',
    '\u{1B6D}',
    '\u{1B6E}',
    '\u{1B6F}',
    '\u{1B70}',
    '\u{1B71}',
    '\u{1B72}',
    '\u{1B73}',
    '\u{1CD0}',
    '\u{1CD1}',
    '\u{1CD2}',
    '\u{1CDA}',
    '\u{1CDB}',
    '\u{1CE0}',
    '\u{1DC0}',
    '\u{1DC1}',
    '\u{1DC3}',
    '\u{1DC4}',
    '\u{1DC5}',
    '\u{1DC6}',
    '\u{1DC7}',
    '\u{1DC8}',
    '\u{1DC9}',
    '\u{1DCB}',
    '\u{1DCC}',
    '\u{1DD1}',
    '\u{1DD2}',
    '\u{1DD3}',
    '\u{1DD4}',
    '\u{1DD5}',
    '\u{1DD6}',
    '\u{1DD7}',
    '\u{1DD8}',
    '\u{1DD9}',
    '\u{1DDA}',
    '\u{1DDB}',
    '\u{1DDC}',
    '\u{1DDD}',
    '\u{1DDE}',
    '\u{1DDF}',
    '\u{1DE0}',
    '\u{1DE1}',
    '\u{1DE2}',
    '\u{1DE3}',
    '\u{1DE4}',
    '\u{1DE5}',
    '\u{1DE6}',
    '\u{1DFE}',
    '\u{20D0}',
    '\u{20D1}',
    '\u{20D4}',
    '\u{20D5}',
    '\u{20D6}',
    '\u{20D7}',
    '\u{20DB}',
    '\u{20DC}',
    '\u{20E1}',
    '\u{20E7}',
    '\u{20E9}',
    '\u{20F0}',
    '\u{2CEF}',
    '\u{2CF0}',
    '\u{2CF1}',
    '\u{2DE0}',
    '\u{2DE1}',
    '\u{2DE2}',
    '\u{2DE3}',
    '\u{2DE4}',
    '\u{2DE5}',
    '\u{2DE6}',
    '\u{2DE7}',
    '\u{2DE8}',
    '\u{2DE9}',
    '\u{2DEA}',
    '\u{2DEB}',
    '\u{2DEC}',
    '\u{2DED}',
    '\u{2DEE}',
    '\u{2DEF}',
    '\u{2DF0}',
    '\u{2DF1}',
    '\u{2DF2}',
    '\u{2DF3}',
    '\u{2DF4}',
    '\u{2DF5}',
    '\u{2DF6}',
    '\u{2DF7}',
    '\u{2DF8}',
    '\u{2DF9}',
    '\u{2DFA}',
    '\u{2DFB}',
    '\u{2DFC}',
    '\u{2DFD}',
    '\u{2DFE}',
    '\u{2DFF}',
    '\u{A66F}',
    '\u{A67C}',
    '\u{A67D}',
    '\u{A6F0}',
    '\u{A6F1}',
    '\u{A8E0}',
    '\u{A8E1}',
    '\u{A8E2}',
    '\u{A8E3}',
    '\u{A8E4}',
    '\u{A8E5}',
    '\u{A8E6}',
    '\u{A8E7}',
    '\u{A8E8}',
    '\u{A8E9}',
    '\u{A8EA}',
    '\u{A8EB}',
    '\u{A8EC}',
    '\u{A8ED}',
    '\u{A8EE}',
    '\u{A8EF}',
    '\u{A8F0}',
    '\u{A8F1}',
    '\u{AAB0}',
    '\u{AAB2}',
    '\u{AAB3}',
    '\u{AAB7}',
    '\u{AAB8}',
    '\u{AABE}',
    '\u{AABF}',
    '\u{AAC1}',
    '\u{FE20}',
    '\u{FE21}',
    '\u{FE22}',
    '\u{FE23}',
    '\u{FE24}',
    '\u{FE25}',
    '\u{FE26}',
    '\u{10A0F}',
    '\u{10A38}',
    '\u{1D185}',
    '\u{1D186}',
    '\u{1D187}',
    '\u{1D188}',
    '\u{1D189}',
    '\u{1D1AA}',
    '\u{1D1AB}',
    '\u{1D1AC}',
    '\u{1D1AD}',
    '\u{1D242}',
    '\u{1D243}',
    '\u{1D244}',
];

/// Image data kept per screen; the least recently used images without
/// placements go first beyond this.
const STORAGE_LIMIT: usize = 320 << 20;
/// Largest image side, in pixels.
const MAX_SIDE: u32 = 10_000;
/// Largest file read for `t=f` / `t=t` / `t=s`.
const MAX_FILE: u64 = 400 << 20;
/// Ids for Sixel images (Kitty ids are chosen by applications).
const SIXEL_IDS: u32 = 0x8000_0000;

static SERIAL: AtomicU64 = AtomicU64::new(1);

/// Decoded image data.
#[derive(Clone)]
pub struct Image {
    /// Unique in this process (the renderer's texture cache key).
    pub serial: u64,
    pub width: u32,
    pub height: u32,
    /// Premultiplied RGBA, `width * height * 4` bytes.
    pub rgba: Arc<[u8]>,
}

impl std::fmt::Debug for Image {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Image")
            .field("serial", &self.serial)
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

impl Image {
    /// Decode a PNG file's bytes (premultiplied, like images from
    /// applications).
    pub fn from_png(data: &[u8]) -> Result<Self, String> {
        decode_png(data).map_err(|e| e.split_once(':').map_or(e, |(_, m)| m).to_owned())
    }

    fn new(width: u32, height: u32, rgba: Vec<u8>) -> Self {
        Self {
            serial: SERIAL.fetch_add(1, Ordering::Relaxed),
            width,
            height,
            rgba: rgba.into(),
        }
    }
}

struct Stored {
    image: Image,
    /// Kitty image number (`I=`), 0 = none.
    number: u32,
    /// For eviction: larger = used more recently.
    used: u64,
    /// Kitty virtual placement (`U=1` with `c=`/`r=`): the cells the image
    /// is fitted into for Unicode placeholders. (0, 0) = from the image size.
    virt: (u32, u32),
    /// Frames after the first (Kitty `a=f`, animated GIFs). Not in
    /// snapshots: a reattached terminal shows the first frame.
    anim: Option<Box<Animation>>,
}

impl Stored {
    fn bytes(&self) -> usize {
        self.image.rgba.len()
            + self
                .anim
                .as_ref()
                .map_or(0, |a| a.frames.iter().map(|f| f.image.rgba.len()).sum())
    }

    /// The frame to show at `now`.
    fn frame(&self, now: Instant) -> &Image {
        match &self.anim {
            Some(a) => a.image(&self.image, a.frame_at(now).0),
            None => &self.image,
        }
    }

    /// When the frame shown changes next, if it does.
    fn next_change(&self, now: Instant) -> Option<Instant> {
        self.anim.as_ref().and_then(|a| a.frame_at(now).1)
    }
}

/// Kitty's gap between frames when none is given (ms).
const DEFAULT_GAP: i32 = 40;
/// At most this many frames per image.
const MAX_FRAMES: usize = 2048;

struct Frame {
    image: Image,
    /// Milliseconds to show it; 0 or less: skipped.
    gap: i32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Play {
    Stopped,
    /// Plays to the last frame and waits there for more (`s=2`).
    Loading,
    Running,
}

/// Kitty animation state. Frame 0 is [`Stored::image`].
struct Animation {
    /// Frames 1.. (0-based).
    frames: Vec<Frame>,
    root_gap: i32,
    play: Play,
    /// How many times to play; 0 = forever.
    loops: u32,
    /// The frame shown while stopped.
    current: usize,
    /// When frame 0 of the first cycle started (while playing).
    epoch: Instant,
}

impl Animation {
    fn new() -> Self {
        Self {
            frames: Vec::new(),
            root_gap: DEFAULT_GAP,
            play: Play::Stopped,
            loops: 0,
            current: 0,
            epoch: Instant::now(),
        }
    }

    fn len(&self) -> usize {
        self.frames.len() + 1
    }

    fn gap(&self, i: usize) -> u64 {
        let g = if i == 0 {
            self.root_gap
        } else {
            self.frames[i - 1].gap
        };
        g.max(0) as u64
    }

    fn image<'a>(&'a self, root: &'a Image, i: usize) -> &'a Image {
        if i == 0 {
            root
        } else {
            &self.frames[i - 1].image
        }
    }

    /// Milliseconds from the start of a cycle to frame `i`.
    fn offset(&self, i: usize) -> u64 {
        (0..i).map(|j| self.gap(j)).sum()
    }

    fn total(&self) -> u64 {
        self.offset(self.len())
    }

    /// The frame at `now`, and when the next one starts.
    fn frame_at(&self, now: Instant) -> (usize, Option<Instant>) {
        let total = self.total();
        if self.play == Play::Stopped || total == 0 {
            return (self.current.min(self.len() - 1), None);
        }
        let elapsed = now.saturating_duration_since(self.epoch).as_millis() as u64;
        let last = self.len() - 1;
        let done = match self.play {
            Play::Loading => elapsed >= total,
            _ => self.loops > 0 && elapsed >= total * self.loops as u64,
        };
        if done {
            return (last, None);
        }
        let cycle = elapsed / total * total;
        let mut at = cycle;
        for i in 0..self.len() {
            let end = at + self.gap(i);
            if elapsed < end {
                return (i, Some(self.epoch + Duration::from_millis(end)));
            }
            at = end;
        }
        (last, None)
    }

    /// Make frame `i` the current one (from now on, if playing).
    fn seek(&mut self, i: usize, now: Instant) {
        self.current = i.min(self.len() - 1);
        self.epoch = now - Duration::from_millis(self.offset(self.current));
    }

    fn set_play(&mut self, play: Play, now: Instant) {
        if play == self.play {
            return;
        }
        let current = self.frame_at(now).0;
        self.play = play;
        self.seek(current, now);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Placement {
    image: u32,
    /// Kitty placement id (`p=`), 0 = none.
    id: u32,
    /// Primary screen: absolute line (content line + `scrolled`).
    /// Alternate screen: screen row.
    line: i64,
    col: usize,
    /// Cells covered.
    cols: usize,
    rows: usize,
    /// Source rectangle in the image, in pixels.
    src: [u32; 4],
    /// Drawn rectangle relative to the top-left of the first cell, in cells.
    rect: [f32; 4],
    z: i32,
}

/// One image to draw: see [`Term::images`].
pub struct ImageView<'a> {
    pub image: &'a Image,
    /// Content line of the top-left cell (0 = top of the screen, negative =
    /// scrollback) and its column.
    pub line: isize,
    pub col: usize,
    /// Drawn rectangle (x, y, w, h) relative to that cell, in cells.
    pub rect: [f32; 4],
    /// Source rectangle, normalized (u0, v0, u1, v1).
    pub uv: [f32; 4],
    /// Below the text when negative.
    pub z: i32,
}

#[derive(Default)]
pub(crate) struct Graphics {
    images: HashMap<u32, Stored>,
    placements: Vec<Placement>,
    bytes: usize,
    tick: u64,
    next_sixel: u32,
    /// When an animated image on screen changes frame next (set by
    /// `Term::images`).
    next_frame: Cell<Option<Instant>>,
    /// An iTerm2 `MultipartFile` being received: its arguments and data.
    iterm_upload: Option<(Vec<u8>, Vec<u8>)>,
}

impl Graphics {
    fn touch(&mut self, id: u32) {
        self.tick += 1;
        if let Some(s) = self.images.get_mut(&id) {
            s.used = self.tick;
        }
    }

    fn insert(&mut self, id: u32, number: u32, image: Image) {
        self.remove_image(id, false);
        self.bytes += image.rgba.len();
        self.tick += 1;
        self.images.insert(
            id,
            Stored {
                image,
                number,
                used: self.tick,
                virt: (0, 0),
                anim: None,
            },
        );
        self.evict(id);
    }

    fn set_virtual(&mut self, id: u32, cols: u32, rows: u32) {
        if let Some(s) = self.images.get_mut(&id) {
            s.virt = (cols, rows);
        }
    }

    fn remove_image(&mut self, id: u32, placements: bool) {
        if let Some(s) = self.images.remove(&id) {
            self.bytes -= s.bytes();
        }
        if placements {
            self.placements.retain(|p| p.image != id);
        }
    }

    /// Stay under the storage limit, keeping `keep`.
    fn evict(&mut self, keep: u32) {
        while self.bytes > STORAGE_LIMIT {
            let placed = |id: u32| self.placements.iter().any(|p| p.image == id);
            let victim = self
                .images
                .iter()
                .filter(|(id, _)| **id != keep)
                .min_by_key(|(id, s)| (placed(**id), s.used))
                .map(|(id, _)| *id);
            match victim {
                Some(id) => self.remove_image(id, true),
                None => break,
            }
        }
    }

    fn by_number(&self, number: u32) -> Option<u32> {
        self.images
            .iter()
            .filter(|(_, s)| s.number == number)
            .max_by_key(|(_, s)| s.used)
            .map(|(id, _)| *id)
    }

    /// Drop images that only `placements` referred to and nothing refers to now.
    fn free_unplaced(&mut self, ids: &[u32]) {
        for &id in ids {
            if !self.placements.iter().any(|p| p.image == id) {
                self.remove_image(id, false);
            }
        }
    }

    pub(crate) fn save(&self, w: &mut W) {
        w.usize(self.images.len());
        let mut images: Vec<_> = self.images.iter().collect();
        images.sort_unstable_by_key(|(id, _)| **id);
        for (id, s) in images {
            w.u32(*id);
            w.u32(s.number);
            w.u64(s.used);
            w.u32(s.image.width);
            w.u32(s.image.height);
            w.bytes(&s.image.rgba);
        }
        w.usize(self.placements.len());
        for p in &self.placements {
            w.u32(p.image);
            w.u32(p.id);
            w.u64(p.line as u64);
            w.usize(p.col);
            w.usize(p.cols);
            w.usize(p.rows);
            for v in p.src {
                w.u32(v);
            }
            for v in p.rect {
                w.u32(v.to_bits());
            }
            w.u32(p.z as u32);
        }
        w.u64(self.tick);
        w.u32(self.next_sixel);
    }

    pub(crate) fn load(r: &mut R) -> Option<Self> {
        let mut g = Graphics::default();
        let n = r.len(20)?;
        for _ in 0..n {
            let id = r.u32()?;
            let number = r.u32()?;
            let used = r.u64()?;
            let width = r.u32()?;
            let height = r.u32()?;
            let rgba = r.bytes()?;
            if width > MAX_SIDE
                || height > MAX_SIDE
                || rgba.len() != width as usize * height as usize * 4
            {
                return None;
            }
            g.bytes += rgba.len();
            let image = Image::new(width, height, rgba.to_vec());
            g.images.insert(
                id,
                Stored {
                    image,
                    number,
                    used,
                    // Not saved (keeps the format): placeholders fall back
                    // to the image's own size after a reattach.
                    virt: (0, 0),
                    anim: None,
                },
            );
        }
        let n = r.len(40)?;
        for _ in 0..n {
            let p = Placement {
                image: r.u32()?,
                id: r.u32()?,
                line: r.u64()? as i64,
                col: r.usize()?,
                cols: r.usize()?,
                rows: r.usize()?,
                src: [r.u32()?, r.u32()?, r.u32()?, r.u32()?],
                rect: [
                    f32::from_bits(r.u32()?),
                    f32::from_bits(r.u32()?),
                    f32::from_bits(r.u32()?),
                    f32::from_bits(r.u32()?),
                ],
                z: r.u32()? as i32,
            };
            let image = g.images.get(&p.image)?;
            let [x, y, w, h] = p.src;
            if x.checked_add(w)? > image.image.width || y.checked_add(h)? > image.image.height {
                return None;
            }
            g.placements.push(p);
        }
        g.tick = r.u64()?;
        g.next_sixel = r.u32()?;
        Some(g)
    }
}

/// A Kitty transmission split into chunks (`m=1`), being collected.
#[derive(Default)]
pub(crate) struct Upload {
    /// The first chunk's keys.
    control: Vec<u8>,
    /// Payload so far, base64-decoded.
    data: Vec<u8>,
}

impl Upload {
    pub(crate) fn save(&self, w: &mut W) {
        w.bytes(&self.control);
        w.bytes(&self.data);
    }
    pub(crate) fn load(r: &mut R) -> Option<Self> {
        Some(Self {
            control: r.bytes()?.to_vec(),
            data: r.bytes()?.to_vec(),
        })
    }
}

/// The keys of a Kitty graphics command.
#[derive(Clone, Copy, Debug)]
struct Command {
    action: u8,
    quiet: u32,
    format: u32,
    medium: u8,
    compression: u8,
    width: u32,
    height: u32,
    size: u32,
    offset: u32,
    id: u32,
    number: u32,
    placement: u32,
    more: bool,
    src: [u32; 4],
    cell_offset: [u32; 2],
    cols: u32,
    rows: u32,
    /// `U=1`: Unicode placeholders (no cursor placement).
    placeholders: bool,
    keep_cursor: bool,
    z: i32,
    delete: u8,
}

impl Default for Command {
    fn default() -> Self {
        Self {
            action: b't',
            quiet: 0,
            format: 32,
            medium: b'd',
            compression: 0,
            width: 0,
            height: 0,
            size: 0,
            offset: 0,
            id: 0,
            number: 0,
            placement: 0,
            more: false,
            src: [0; 4],
            cell_offset: [0; 2],
            cols: 0,
            rows: 0,
            placeholders: false,
            keep_cursor: false,
            z: 0,
            delete: b'a',
        }
    }
}

impl Command {
    fn parse(control: &[u8]) -> Command {
        let mut c = Command::default();
        for pair in control.split(|&b| b == b',') {
            let Some((&key, rest)) = pair.split_first() else {
                continue;
            };
            let Some(value) = rest.strip_prefix(b"=") else {
                continue;
            };
            let num = || -> u32 {
                std::str::from_utf8(value)
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0)
            };
            let ch = value.first().copied().unwrap_or(0);
            match key {
                b'a' => c.action = ch,
                b'q' => c.quiet = num(),
                b'f' => c.format = num(),
                b't' => c.medium = ch,
                b'o' => c.compression = ch,
                b's' => c.width = num(),
                b'v' => c.height = num(),
                b'S' => c.size = num(),
                b'O' => c.offset = num(),
                b'i' => c.id = num(),
                b'I' => c.number = num(),
                b'p' => c.placement = num(),
                b'm' => c.more = num() == 1,
                b'x' => c.src[0] = num(),
                b'y' => c.src[1] = num(),
                b'w' => c.src[2] = num(),
                b'h' => c.src[3] = num(),
                b'X' => c.cell_offset[0] = num(),
                b'Y' => c.cell_offset[1] = num(),
                b'c' => c.cols = num(),
                b'r' => c.rows = num(),
                b'U' => c.placeholders = num() != 0,
                b'C' => c.keep_cursor = num() == 1,
                b'z' => {
                    c.z = std::str::from_utf8(value)
                        .ok()
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0)
                }
                b'd' => c.delete = ch,
                _ => {}
            }
        }
        c
    }
}

/// Standard base64, skipping anything outside the alphabet (line breaks).
fn base64_decode(input: &[u8], out: &mut Vec<u8>) {
    let mut acc = 0u32;
    let mut bits = 0;
    for &b in input {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
}

fn premultiply(rgba: &mut [u8]) {
    for px in rgba.chunks_exact_mut(4) {
        let a = px[3] as u32;
        if a != 255 {
            for c in &mut px[..3] {
                *c = ((*c as u32 * a + 127) / 255) as u8;
            }
        }
    }
}

fn decode_png(data: &[u8]) -> Result<Image, &'static str> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(|_| "EBADPNG:not a PNG")?;
    let (w, h) = reader.info().size();
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
        return Err("EINVAL:bad image size");
    }
    let mut buf = vec![0; reader.output_buffer_size().ok_or("EINVAL:bad image size")?];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|_| "EBADPNG:corrupt PNG")?;
    let px = (w * h) as usize;
    let mut rgba = Vec::with_capacity(px * 4);
    let src = &buf[..info.buffer_size()];
    match info.color_type {
        png::ColorType::Rgba => rgba.extend_from_slice(&src[..px * 4]),
        png::ColorType::Rgb => {
            for p in src.chunks_exact(3).take(px) {
                rgba.extend_from_slice(&[p[0], p[1], p[2], 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for p in src.chunks_exact(2).take(px) {
                rgba.extend_from_slice(&[p[0], p[0], p[0], p[1]]);
            }
        }
        png::ColorType::Grayscale => {
            for &g in src.iter().take(px) {
                rgba.extend_from_slice(&[g, g, g, 255]);
            }
        }
        png::ColorType::Indexed => return Err("EBADPNG:unexpanded palette"),
    }
    if rgba.len() != px * 4 {
        return Err("EBADPNG:short image");
    }
    premultiply(&mut rgba);
    Ok(Image::new(w, h, rgba))
}

/// Draw the `rect` (x, y, w, h) of `src` (width `rect` source image's
/// width is its row length: `src.len() / 4 / height`) at `at` on `canvas`
/// (`width` x `height`), blending premultiplied pixels unless `replace`.
fn compose(
    canvas: &mut [u8],
    width: u32,
    src: &[u8],
    rect: [u32; 4],
    at: [u32; 2],
    height: u32,
    replace: bool,
) {
    let [rx, ry, rw, rh] = rect.map(|v| v as usize);
    let (w, h) = (width as usize, height as usize);
    // The source is either a whole frame (`width` wide) or decoded data
    // exactly `rw` wide starting at 0.
    let src_w = if rx == 0 && ry == 0 && src.len() == rw * rh * 4 {
        rw
    } else {
        w
    };
    let [ax, ay] = at.map(|v| v as usize);
    for y in 0..rh {
        let dy = ay + y;
        if dy >= h {
            break;
        }
        for x in 0..rw {
            let dx = ax + x;
            if dx >= w {
                break;
            }
            let Some(s) = src
                .get(((ry + y) * src_w + rx + x) * 4..)
                .and_then(|p| p.get(..4))
            else {
                continue;
            };
            let d = &mut canvas[(dy * w + dx) * 4..][..4];
            if replace || s[3] == 255 {
                d.copy_from_slice(s);
            } else if s[3] != 0 {
                let k = 255 - s[3] as u32;
                for i in 0..4 {
                    d[i] = (s[i] as u32 + (d[i] as u32 * k + 127) / 255).min(255) as u8;
                }
            }
        }
    }
}

fn decode_jpeg(data: &[u8]) -> Result<Image, &'static str> {
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    let options = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGBA)
        .set_max_width(MAX_SIDE as usize)
        .set_max_height(MAX_SIDE as usize);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), options);
    let rgba = decoder.decode().map_err(|_| "EBADJPEG:corrupt JPEG")?;
    let info = decoder.info().ok_or("EBADJPEG:corrupt JPEG")?;
    let (w, h) = (info.width as u32, info.height as u32);
    if w == 0 || h == 0 || rgba.len() != w as usize * h as usize * 4 {
        return Err("EBADJPEG:corrupt JPEG");
    }
    Ok(Image::new(w, h, rgba))
}

/// A GIF's frames, composed on the full canvas, with their delays (ms).
fn decode_gif(data: &[u8]) -> Result<Vec<Frame>, &'static str> {
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    let mut decoder = options
        .read_info(std::io::Cursor::new(data))
        .map_err(|_| "EBADGIF:not a GIF")?;
    let (w, h) = (decoder.width() as usize, decoder.height() as usize);
    if w == 0 || h == 0 || w > MAX_SIDE as usize || h > MAX_SIDE as usize {
        return Err("EBADGIF:bad size");
    }
    let mut canvas = vec![0u8; w * h * 4];
    let mut frames = Vec::new();
    let mut total = 0usize;
    while let Some(f) = decoder
        .read_next_frame()
        .map_err(|_| "EBADGIF:corrupt GIF")?
    {
        let previous = (f.dispose == gif::DisposalMethod::Previous).then(|| canvas.clone());
        let (fx, fy) = (f.left as usize, f.top as usize);
        let (fw, fh) = (f.width as usize, f.height as usize);
        for y in 0..fh.min(h.saturating_sub(fy)) {
            for x in 0..fw.min(w.saturating_sub(fx)) {
                let src = &f.buffer[(y * fw + x) * 4..][..4];
                if src[3] != 0 {
                    canvas[((fy + y) * w + fx + x) * 4..][..4].copy_from_slice(src);
                }
            }
        }
        let mut rgba = canvas.clone();
        premultiply(&mut rgba);
        total += rgba.len();
        // Browsers show delays under 20 ms as 100 ms.
        let gap = match f.delay as i32 * 10 {
            d if d < 20 => 100,
            d => d,
        };
        frames.push(Frame {
            image: Image::new(w as u32, h as u32, rgba),
            gap,
        });
        if frames.len() >= MAX_FRAMES || total as u64 > MAX_FILE {
            break;
        }
        match f.dispose {
            gif::DisposalMethod::Background => {
                for y in fy..(fy + fh).min(h) {
                    for x in fx..(fx + fw).min(w) {
                        canvas[(y * w + x) * 4..][..4].fill(0);
                    }
                }
            }
            gif::DisposalMethod::Previous => {
                if let Some(p) = previous {
                    canvas = p;
                }
            }
            _ => {}
        }
    }
    if frames.is_empty() {
        return Err("EBADGIF:no frames");
    }
    Ok(frames)
}

/// The pixels of a transmission, by medium (`t=`).
fn read_medium(cmd: &Command, payload: Vec<u8>) -> Result<Vec<u8>, &'static str> {
    if cmd.medium == b'd' {
        return Ok(payload);
    }
    let name = String::from_utf8(payload).map_err(|_| "EINVAL:bad file name")?;
    let path = match cmd.medium {
        b'f' | b't' => std::path::PathBuf::from(&name),
        b's' => {
            if name.contains('/') {
                return Err("EINVAL:bad shared memory name");
            }
            std::path::Path::new("/dev/shm").join(&name)
        }
        _ => return Err("EINVAL:unknown transmission medium"),
    };
    // Regular files only: no devices, pipes or /proc.
    let meta = std::fs::metadata(&path).map_err(|_| "EBADF:cannot read the file")?;
    if !meta.is_file() || path.starts_with("/proc") || path.starts_with("/sys") {
        return Err("EBADF:not a regular file");
    }
    let data = {
        use std::io::{Read, Seek};
        let mut f = std::fs::File::open(&path).map_err(|_| "EBADF:cannot read the file")?;
        f.seek(std::io::SeekFrom::Start(cmd.offset as u64))
            .map_err(|_| "EBADF:bad offset")?;
        let limit = if cmd.size > 0 {
            cmd.size as u64
        } else {
            MAX_FILE
        };
        let mut data = Vec::new();
        f.take(limit.min(MAX_FILE))
            .read_to_end(&mut data)
            .map_err(|_| "EBADF:cannot read the file")?;
        data
    };
    // Temporary files and shared memory are the terminal's to remove.
    let temporary = match cmd.medium {
        b't' => {
            name.contains("tty-graphics-protocol")
                && (path.starts_with(std::env::temp_dir())
                    || path.starts_with("/tmp")
                    || path.starts_with("/dev/shm"))
        }
        b's' => true,
        _ => false,
    };
    if temporary {
        let _ = std::fs::remove_file(&path);
    }
    Ok(data)
}

fn decode(cmd: &Command, payload: Vec<u8>) -> Result<Image, &'static str> {
    let mut data = read_medium(cmd, payload)?;
    if cmd.compression == b'z' {
        data = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&data, MAX_FILE as usize)
            .map_err(|_| "EINVAL:bad zlib data")?;
    }
    match cmd.format {
        100 => decode_png(&data),
        24 | 32 => {
            let (w, h) = (cmd.width, cmd.height);
            if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
                return Err("EINVAL:bad image size");
            }
            let px = w as usize * h as usize;
            let bpp = if cmd.format == 24 { 3 } else { 4 };
            if data.len() < px * bpp {
                return Err("ENODATA:not enough pixel data");
            }
            let mut rgba = if bpp == 4 {
                data.truncate(px * 4);
                data
            } else {
                let mut v = Vec::with_capacity(px * 4);
                for p in data.chunks_exact(3).take(px) {
                    v.extend_from_slice(&[p[0], p[1], p[2], 255]);
                }
                v
            };
            premultiply(&mut rgba);
            Ok(Image::new(w, h, rgba))
        }
        _ => Err("EINVAL:unknown format"),
    }
}

impl State {
    fn graphics_mut(&mut self) -> &mut Graphics {
        &mut self.graphics[self.modes.alt_screen as usize]
    }

    fn graphics(&self) -> &Graphics {
        &self.graphics[self.modes.alt_screen as usize]
    }

    /// The absolute line of screen row `y` (see [`Placement::line`]).
    fn abs_line(&self, y: usize) -> i64 {
        if self.modes.alt_screen {
            y as i64
        } else {
            y as i64 + self.scrolled as i64
        }
    }

    /// A Kitty graphics command (`APC G<control>;<payload> ST`).
    pub(crate) fn kitty_graphics(&mut self, data: &[u8]) {
        let (control, payload) = match data.iter().position(|&b| b == b';') {
            Some(i) => (&data[..i], &data[i + 1..]),
            None => (data, &[][..]),
        };
        if let Some(upload) = &mut self.upload {
            // A continuation chunk: only `m` (and `q`) count.
            base64_decode(payload, &mut upload.data);
            if Command::parse(control).more {
                if upload.data.len() > MAX_FILE as usize {
                    self.upload = None;
                }
                return;
            }
            let upload = self.upload.take().unwrap();
            let cmd = Command::parse(&upload.control);
            self.kitty_command(cmd, upload.data);
            return;
        }
        let cmd = Command::parse(control);
        let mut bytes = Vec::with_capacity(payload.len() / 4 * 3);
        base64_decode(payload, &mut bytes);
        if cmd.more && matches!(cmd.action, b't' | b'T' | b'q' | b'f') {
            self.upload = Some(Upload {
                control: control.to_vec(),
                data: bytes,
            });
            return;
        }
        self.kitty_command(cmd, bytes);
    }

    fn kitty_reply(&mut self, cmd: &Command, result: Result<(), &str>) {
        if cmd.id == 0 && cmd.number == 0 {
            return;
        }
        match (&result, cmd.quiet) {
            (_, 2) | (Ok(()), 1) => return,
            _ => {}
        }
        let mut reply = format!("\x1b_Gi={}", cmd.id);
        if cmd.number != 0 {
            reply.push_str(&format!(",I={}", cmd.number));
        }
        if cmd.placement != 0 {
            reply.push_str(&format!(",p={}", cmd.placement));
        }
        reply.push(';');
        reply.push_str(result.err().unwrap_or("OK"));
        reply.push_str("\x1b\\");
        self.responses.extend_from_slice(reply.as_bytes());
    }

    fn kitty_command(&mut self, mut cmd: Command, payload: Vec<u8>) {
        match cmd.action {
            b't' | b'T' | b'q' => {
                let image = decode(&cmd, payload);
                if cmd.action == b'q' {
                    self.kitty_reply(&cmd, image.map(|_| ()));
                    return;
                }
                let image = match image {
                    Ok(image) => image,
                    Err(e) => {
                        self.kitty_reply(&cmd, Err(e));
                        return;
                    }
                };
                if cmd.id == 0 {
                    // Only a number (or nothing): the terminal picks the id.
                    let g = self.graphics();
                    cmd.id = (1..SIXEL_IDS)
                        .rev()
                        .find(|id| !g.images.contains_key(id))
                        .unwrap_or(1);
                    if cmd.number == 0 && cmd.action == b't' {
                        // Nobody can refer to it.
                        return;
                    }
                }
                let (id, number) = (cmd.id, cmd.number);
                let placeholders = cmd.placeholders;
                self.graphics_mut().insert(id, number, image);
                if placeholders {
                    self.graphics_mut().set_virtual(id, cmd.cols, cmd.rows);
                    // The image itself changed; existing placeholder cells do
                    // not touch a row.
                    self.dirty = true;
                }
                let result = if cmd.action == b'T' && !placeholders {
                    self.place(&cmd, id)
                } else {
                    Ok(())
                };
                self.kitty_reply(&cmd, result);
            }
            b'p' => {
                let id = if cmd.id != 0 {
                    Some(cmd.id).filter(|id| self.graphics().images.contains_key(id))
                } else {
                    self.graphics().by_number(cmd.number)
                };
                let result = match id {
                    // A virtual placement: drawn where placeholder cells
                    // refer to it, never at the cursor.
                    Some(id) if cmd.placeholders => {
                        cmd.id = id;
                        self.graphics_mut().set_virtual(id, cmd.cols, cmd.rows);
                        self.dirty = true;
                        Ok(())
                    }
                    Some(id) => {
                        cmd.id = id;
                        self.place(&cmd, id)
                    }
                    None => Err("ENOENT:no such image"),
                };
                self.kitty_reply(&cmd, result);
            }
            b'd' => self.kitty_delete(&cmd),
            b'f' => {
                let result = self.kitty_frame(&mut cmd, payload);
                self.kitty_reply(&cmd, result);
            }
            b'a' => {
                let result = self.kitty_animate(&mut cmd);
                self.kitty_reply(&cmd, result);
            }
            b'c' => {
                let result = self.kitty_compose(&mut cmd);
                self.kitty_reply(&cmd, result);
            }
            // Animation (`f`, `a`, `c`) and the rest.
            _ => self.kitty_reply(&cmd, Err("EINVAL:unsupported action")),
        }
    }

    /// The image a command names (`i=`, else `I=`).
    fn named_image(&self, cmd: &mut Command) -> Result<u32, &'static str> {
        let id = if cmd.id != 0 {
            Some(cmd.id).filter(|id| self.graphics().images.contains_key(id))
        } else {
            self.graphics().by_number(cmd.number)
        };
        let id = id.ok_or("ENOENT:no such image")?;
        cmd.id = id;
        Ok(id)
    }

    /// `a=f`: a new animation frame, or an edit of one (`r=`).
    ///
    /// Keys: `x`,`y` where the data goes, `s`,`v` its size (for raw
    /// pixels), `c` the frame to start from (else a canvas of color `Y`),
    /// `X=1` replace instead of blending, `z` the gap in ms.
    fn kitty_frame(&mut self, cmd: &mut Command, payload: Vec<u8>) -> Result<(), &'static str> {
        let id = self.named_image(cmd)?;
        let data = decode(cmd, payload)?;
        let now = Instant::now();
        let g = self.graphics_mut();
        let stored = g.images.get_mut(&id).unwrap();
        let (w, h) = (stored.image.width, stored.image.height);
        let anim = stored
            .anim
            .get_or_insert_with(|| Box::new(Animation::new()));
        let frames = anim.len();
        let edit = cmd.rows as usize;
        if edit > frames {
            return Err("ENOENT:no such frame");
        }
        if edit == 0 && frames >= MAX_FRAMES {
            return Err("ENOSPC:too many frames");
        }
        let base = cmd.cols as usize;
        if base > frames {
            return Err("ENOENT:no such base frame");
        }
        let mut canvas: Vec<u8> = if edit > 0 {
            anim.image(&stored.image, edit - 1).rgba.to_vec()
        } else if base > 0 {
            anim.image(&stored.image, base - 1).rgba.to_vec()
        } else {
            // `Y`: 0xRRGGBBAA, premultiplied like the pixels.
            let [r, g2, b, a] = cmd.cell_offset[1].to_be_bytes();
            let mut px = [r, g2, b, a];
            premultiply(&mut px);
            px.repeat(w as usize * h as usize)
        };
        compose(
            &mut canvas,
            w,
            &data.rgba,
            [0, 0, data.width, data.height],
            [cmd.src[0], cmd.src[1]],
            h,
            cmd.cell_offset[0] == 1,
        );
        let image = Image::new(w, h, canvas);
        let added = image.rgba.len();
        if edit == 1 {
            let old = std::mem::replace(&mut stored.image, image);
            g.bytes = g.bytes + added - old.rgba.len();
            if cmd.z != 0 {
                anim.root_gap = cmd.z;
            }
        } else if edit > 1 {
            let frame = &mut anim.frames[edit - 2];
            let old = std::mem::replace(&mut frame.image, image);
            g.bytes = g.bytes + added - old.rgba.len();
            if cmd.z != 0 {
                frame.gap = cmd.z;
            }
        } else {
            // Loading mode that already reached the end goes on from here.
            if anim.play == Play::Loading && anim.frame_at(now).1.is_none() {
                let last = anim.len() - 1;
                anim.frames.push(Frame {
                    image,
                    gap: if cmd.z != 0 { cmd.z } else { DEFAULT_GAP },
                });
                anim.seek(last + 1, now);
            } else {
                anim.frames.push(Frame {
                    image,
                    gap: if cmd.z != 0 { cmd.z } else { DEFAULT_GAP },
                });
            }
            g.bytes += added;
        }
        g.evict(id);
        self.dirty = true;
        Ok(())
    }

    /// `a=a`: control the animation. `s` 1 stop / 2 loading / 3 run, `c`
    /// the current frame, `r` with `z` a frame's gap, `v` loops (1 =
    /// forever, n = n - 1 times).
    fn kitty_animate(&mut self, cmd: &mut Command) -> Result<(), &'static str> {
        let id = self.named_image(cmd)?;
        let now = Instant::now();
        let stored = self.graphics_mut().images.get_mut(&id).unwrap();
        let anim = stored
            .anim
            .get_or_insert_with(|| Box::new(Animation::new()));
        let current = anim.frame_at(now).0;
        if cmd.rows > 0 && cmd.z != 0 {
            match cmd.rows as usize {
                1 => anim.root_gap = cmd.z,
                r if r <= anim.len() => anim.frames[r - 2].gap = cmd.z,
                _ => return Err("ENOENT:no such frame"),
            }
            // Keep showing the same frame.
            anim.seek(current, now);
        }
        if cmd.height > 0 {
            anim.loops = cmd.height - 1;
            anim.seek(current, now);
        }
        if cmd.cols > 0 {
            anim.seek(cmd.cols as usize - 1, now);
        }
        match cmd.width {
            1 => anim.set_play(Play::Stopped, now),
            2 => anim.set_play(Play::Loading, now),
            3 => anim.set_play(Play::Running, now),
            _ => {}
        }
        self.dirty = true;
        Ok(())
    }

    /// `a=c`: copy a `w`x`h` rectangle at `X`,`Y` of frame `r` onto `x`,`y`
    /// of frame `c` (`C=1`: replace instead of blending).
    fn kitty_compose(&mut self, cmd: &mut Command) -> Result<(), &'static str> {
        let id = self.named_image(cmd)?;
        let g = self.graphics_mut();
        let stored = g.images.get_mut(&id).unwrap();
        let (w, h) = (stored.image.width, stored.image.height);
        let anim = stored
            .anim
            .get_or_insert_with(|| Box::new(Animation::new()));
        let (src, dst) = (cmd.rows as usize, cmd.cols as usize);
        if src == 0 || dst == 0 || src > anim.len() || dst > anim.len() {
            return Err("ENOENT:no such frame");
        }
        let source = anim.image(&stored.image, src - 1).clone();
        let mut canvas = anim.image(&stored.image, dst - 1).rgba.to_vec();
        let [sx, sy] = cmd.cell_offset;
        let rw = if cmd.src[2] == 0 { w } else { cmd.src[2] };
        let rh = if cmd.src[3] == 0 { h } else { cmd.src[3] };
        if sx.saturating_add(rw) > w || sy.saturating_add(rh) > h {
            return Err("EINVAL:rectangle outside the frame");
        }
        compose(
            &mut canvas,
            w,
            &source.rgba,
            [sx, sy, rw, rh],
            [cmd.src[0], cmd.src[1]],
            h,
            cmd.keep_cursor,
        );
        let image = Image::new(w, h, canvas);
        if dst == 1 {
            stored.image = image;
        } else {
            anim.frames[dst - 2].image = image;
        }
        self.dirty = true;
        Ok(())
    }

    /// Put image `id` at the cursor.
    fn place(&mut self, cmd: &Command, id: u32) -> Result<(), &'static str> {
        let (iw, ih) = {
            let s = &self.graphics().images[&id];
            (s.image.width, s.image.height)
        };
        let [sx, sy, sw, sh] = cmd.src;
        if sx >= iw || sy >= ih {
            return Err("EINVAL:source rectangle outside the image");
        }
        let sw = if sw == 0 { iw - sx } else { sw.min(iw - sx) };
        let sh = if sh == 0 { ih - sy } else { sh.min(ih - sy) };
        let (cw, ch) = (self.cell_px.0.max(1) as f32, self.cell_px.1.max(1) as f32);
        let ox = (cmd.cell_offset[0] as f32 / cw).min(0.999);
        let oy = (cmd.cell_offset[1] as f32 / ch).min(0.999);
        let (w, h) = match (cmd.cols, cmd.rows) {
            (0, 0) => (sw as f32 / cw, sh as f32 / ch),
            (c, 0) => {
                let w = c as f32;
                (w, w * cw * sh as f32 / sw as f32 / ch)
            }
            (0, r) => {
                let h = r as f32;
                (h * ch * sw as f32 / sh as f32 / cw, h)
            }
            (c, r) => (c as f32, r as f32),
        };
        let cols = ((ox + w).ceil() as usize).max(1);
        let rows = ((oy + h).ceil() as usize).max(1);
        let placement = Placement {
            image: id,
            id: cmd.placement,
            line: self.abs_line(self.cursor.y),
            col: self.cursor.x,
            cols,
            rows,
            src: [sx, sy, sw, sh],
            rect: [ox, oy, w, h],
            z: cmd.z,
        };
        self.add_placement(placement);
        if !cmd.keep_cursor {
            self.move_past(placement.col, cols, rows);
        }
        Ok(())
    }

    fn add_placement(&mut self, placement: Placement) {
        let oldest = self.abs_line(0) - self.grid.scrollback.len() as i64;
        let g = self.graphics_mut();
        if placement.id != 0 {
            g.placements
                .retain(|p| !(p.image == placement.image && p.id == placement.id));
        }
        // Placements whose text fell off the scrollback.
        g.placements.retain(|p| p.line + p.rows as i64 > oldest);
        g.placements.push(placement);
        g.touch(placement.image);
        self.dirty = true;
    }

    /// Kitty: the cursor goes to the cell after the image's last column, on
    /// its last row.
    fn move_past(&mut self, col: usize, cols: usize, rows: usize) {
        for _ in 1..rows {
            self.linefeed();
        }
        let x = col + cols;
        if x >= self.cols {
            self.cursor.x = self.cols - 1;
            self.cursor.wrap_pending = true;
        } else {
            self.cursor.x = x;
        }
    }

    fn kitty_delete(&mut self, cmd: &Command) {
        let free = cmd.delete.is_ascii_uppercase();
        let what = cmd.delete.to_ascii_lowercase();
        let screen = (self.abs_line(0), self.abs_line(self.rows - 1));
        let cursor = (self.abs_line(self.cursor.y), self.cursor.x);
        // `x` / `y` are 1-based cell coordinates here.
        let cell = (
            self.abs_line(cmd.src[1].saturating_sub(1) as usize),
            cmd.src[0].saturating_sub(1) as usize,
        );
        let number_id = (what == b'n')
            .then(|| self.graphics().by_number(cmd.number))
            .flatten();
        let covers = |p: &Placement, line: i64, col: usize| {
            (p.line..p.line + p.rows as i64).contains(&line)
                && (p.col..p.col + p.cols).contains(&col)
        };
        let matches = |p: &Placement| -> bool {
            match what {
                b'a' => p.line <= screen.1 && p.line + p.rows as i64 > screen.0,
                b'i' => p.image == cmd.id && (cmd.placement == 0 || p.id == cmd.placement),
                b'n' => Some(p.image) == number_id,
                b'c' => covers(p, cursor.0, cursor.1),
                b'p' => covers(p, cell.0, cell.1),
                b'q' => covers(p, cell.0, cell.1) && p.z == cmd.z,
                b'x' => (p.col..p.col + p.cols).contains(&cell.1),
                b'y' => (p.line..p.line + p.rows as i64).contains(&cell.0),
                b'z' => p.z == cmd.z,
                b'r' => (cmd.src[0]..=cmd.src[1]).contains(&p.image),
                _ => false,
            }
        };
        let g = &mut self.graphics[self.modes.alt_screen as usize];
        let mut affected: Vec<u32> = g
            .placements
            .iter()
            .filter(|p| matches(p))
            .map(|p| p.image)
            .collect();
        g.placements.retain(|p| !matches(p));
        if free {
            // Deleting by id / number frees the image even if never placed.
            match what {
                b'i' if cmd.placement == 0 => affected.push(cmd.id),
                b'n' => affected.extend(number_id),
                _ => {}
            }
            affected.sort_unstable();
            affected.dedup();
            g.free_unplaced(&affected);
        }
        self.dirty = true;
    }

    /// ED 2 / ED 3 / RIS: placements on the screen / in the scrollback go.
    pub(crate) fn clear_images(&mut self, screen: bool, scrollback: bool) {
        let top = self.abs_line(0);
        let bottom = self.abs_line(self.rows - 1);
        let g = self.graphics_mut();
        let before = g.placements.len();
        g.placements.retain(|p| {
            let end = p.line + p.rows as i64 - 1;
            let on_screen = p.line <= bottom && end >= top;
            let in_scrollback = p.line < top;
            !(screen && on_screen || scrollback && in_scrollback)
        });
        if g.placements.len() != before {
            self.dirty = true;
        }
    }

    /// A DCS string: Sixel images (`P1;P2;P3 q …`); the rest is ignored.
    pub(crate) fn dcs(&mut self, data: &[u8]) {
        let start = data
            .iter()
            .position(|b| !(b.is_ascii_digit() || *b == b';'))
            .unwrap_or(data.len());
        if data.get(start) != Some(&b'q') {
            return;
        }
        let params: Vec<u32> = data[..start]
            .split(|&b| b == b';')
            .map(|p| {
                std::str::from_utf8(p)
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0)
            })
            .collect();
        let transparent = params.get(1) == Some(&1);
        let Some(image) = sixel::decode(&data[start + 1..], transparent) else {
            return;
        };
        let (cw, ch) = (self.cell_px.0.max(1) as f32, self.cell_px.1.max(1) as f32);
        let size = (image.width as f32 / cw, image.height as f32 / ch);
        self.place_in_cells(image, Vec::new(), size, transparent);
        // As in xterm: the cursor stays on the image's last text row, at the
        // column the image started (applications send the newline).
        self.cursor.wrap_pending = false;
    }

    /// Put an image into the cells from the cursor on, `size` cells big
    /// (Sixel, iTerm2): it replaces the text there and, like text, goes
    /// away where it is written over. `frames` animate it (an animated
    /// GIF). The cursor ends on the image's last row, at its first column.
    fn place_in_cells(
        &mut self,
        image: Image,
        frames: Vec<Frame>,
        (wc, hc): (f32, f32),
        transparent: bool,
    ) {
        let g = self.graphics_mut();
        let id = SIXEL_IDS + g.next_sixel % SIXEL_IDS;
        g.next_sixel = g.next_sixel.wrapping_add(1);
        let (w, h) = (image.width, image.height);
        g.insert(id, 0, image);
        if !frames.is_empty() {
            let stored = g.images.get_mut(&id).unwrap();
            let mut anim = Animation::new();
            let mut frames = frames.into_iter();
            if let Some(first) = frames.next() {
                anim.root_gap = first.gap;
            }
            anim.frames = frames.collect();
            anim.play = Play::Running;
            g.bytes += anim
                .frames
                .iter()
                .map(|f| f.image.rgba.len())
                .sum::<usize>();
            stored.anim = Some(Box::new(anim));
            g.evict(id);
        }
        let cols = (wc.ceil() as usize).max(1);
        let rows = (hc.ceil() as usize).max(1);
        let col = self.cursor.x;
        // Make room first: the image starts at the cursor and scrolls the
        // screen like text would.
        for _ in 1..rows {
            self.linefeed();
        }
        let top = self.cursor.y + 1 - rows.min(self.cursor.y + 1);
        // The image replaces the text under it. Its cells are marked: text
        // written or erased there later clears the mark and with it that
        // cell's part of the image, as on a VT340 (see `Term::images`).
        let end = (col + cols).min(self.cols);
        let mut blank = crate::cell::Cell::default();
        blank.flags.insert(Flags::SIXEL);
        for y in top..=self.cursor.y {
            let row = &mut self.grid.rows[y];
            for cell in &mut row.cells[col..end] {
                *cell = blank;
            }
            row.touch(end);
        }
        // Older images this one hides completely, or whose cells were all
        // overwritten since: nothing of them can show any more.
        let (line, first) = (self.abs_line(top), self.abs_line(0));
        let rows_on_screen = self.rows;
        let gone: Vec<Placement> = self
            .graphics()
            .placements
            .iter()
            .filter(|p| p.image >= SIXEL_IDS)
            .filter(|p| {
                let covered = !transparent
                    && p.line >= line
                    && p.line + p.rows as i64 <= line + rows as i64
                    && p.col >= col
                    && p.col + p.cols <= col + cols;
                // Only judged when entirely on the screen.
                let on_screen =
                    p.line >= first && p.line + (p.rows as i64) <= first + rows_on_screen as i64;
                let erased = on_screen
                    && (0..p.rows).all(|r| {
                        let row = &self.grid.rows[(p.line - first) as usize + r];
                        let end = (p.col + p.cols).min(row.cells.len());
                        !row.cells[p.col.min(end)..end]
                            .iter()
                            .any(|c| c.flags.contains(Flags::SIXEL))
                    });
                covered || erased
            })
            .copied()
            .collect();
        let g = self.graphics_mut();
        g.placements.retain(|p| !gone.contains(p));
        // These images belong to their one placement: without it (deleted,
        // scrolled off, hidden) nothing can show them again.
        let orphans: Vec<u32> = g
            .images
            .keys()
            .copied()
            .filter(|&i| i >= SIXEL_IDS && i != id && !g.placements.iter().any(|p| p.image == i))
            .collect();
        for i in orphans {
            g.remove_image(i, false);
        }
        let placement = Placement {
            image: id,
            id: 0,
            line: self.abs_line(top),
            col,
            cols,
            rows,
            src: [0, 0, w, h],
            rect: [0.0, 0.0, wc, hc],
            z: -1,
        };
        self.add_placement(placement);
        self.cursor.x = col;
    }

    /// iTerm2's OSC 1337 (`File=…:<base64>`, or `MultipartFile=…`,
    /// `FilePart=…`, `FileEnd`): inline PNG, JPEG and GIF images.
    pub(crate) fn iterm2(&mut self, data: &[u8]) {
        if let Some(rest) = data.strip_prefix(b"File=") {
            let colon = rest.iter().position(|&b| b == b':').unwrap_or(rest.len());
            let mut bytes = Vec::with_capacity(rest.len() / 4 * 3);
            base64_decode(rest.get(colon + 1..).unwrap_or(&[]), &mut bytes);
            self.iterm2_file(&rest[..colon], &bytes);
        } else if let Some(args) = data.strip_prefix(b"MultipartFile=") {
            self.graphics_mut().iterm_upload = Some((args.to_vec(), Vec::new()));
        } else if let Some(part) = data.strip_prefix(b"FilePart=") {
            let g = self.graphics_mut();
            if let Some((_, bytes)) = &mut g.iterm_upload {
                base64_decode(part, bytes);
                if bytes.len() as u64 > MAX_FILE {
                    g.iterm_upload = None;
                }
            }
        } else if data == b"FileEnd" {
            if let Some((args, bytes)) = self.graphics_mut().iterm_upload.take() {
                self.iterm2_file(&args, &bytes);
            }
        }
    }

    fn iterm2_file(&mut self, args: &[u8], data: &[u8]) {
        let args = String::from_utf8_lossy(args);
        let arg = |key: &str| {
            args.split(';')
                .filter_map(|kv| kv.split_once('='))
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.to_owned())
        };
        // Not inline: a file download, which a terminal has no business doing.
        if arg("inline").as_deref() != Some("1") {
            return;
        }
        let decoded = if data.starts_with(b"GIF8") {
            decode_gif(data).map(|mut frames| {
                if frames.len() == 1 {
                    (frames.pop().unwrap().image, Vec::new())
                } else {
                    (frames[0].image.clone(), frames)
                }
            })
        } else if data.starts_with(&[0xff, 0xd8]) {
            decode_jpeg(data).map(|i| (i, Vec::new()))
        } else {
            decode_png(data).map(|i| (i, Vec::new()))
        };
        let Ok((image, frames)) = decoded else {
            return;
        };
        let (cw, ch) = (self.cell_px.0.max(1) as f32, self.cell_px.1.max(1) as f32);
        let natural = (image.width as f32 / cw, image.height as f32 / ch);
        // `N` cells, `Npx`, `N%` of the terminal, `auto`.
        let length = |v: Option<String>, cell: f32, whole: usize| -> Option<f32> {
            let v = v?;
            let n = |s: &str| s.parse::<f32>().ok().filter(|n| n.is_finite() && *n > 0.0);
            if let Some(px) = v.strip_suffix("px") {
                n(px).map(|p| p / cell)
            } else if let Some(pct) = v.strip_suffix('%') {
                n(pct).map(|p| p / 100.0 * whole as f32)
            } else {
                n(&v)
            }
        };
        let want_w = length(arg("width"), cw, self.cols);
        let want_h = length(arg("height"), ch, self.rows);
        let keep = arg("preserveAspectRatio").as_deref() != Some("0");
        let (nw, nh) = natural;
        let size = match (want_w, want_h) {
            (None, None) => {
                // As iTerm2: shrunk to the width of the terminal.
                let s = (self.cols as f32 / nw).min(1.0);
                (nw * s, nh * s)
            }
            (Some(w), None) => (w, if keep { w * nh / nw } else { nh }),
            (None, Some(h)) => (if keep { h * nw / nh } else { nw }, h),
            (Some(w), Some(h)) if keep => {
                let s = (w / nw).min(h / nh);
                (nw * s, nh * s)
            }
            (Some(w), Some(h)) => (w, h),
        };
        let size = (
            size.0.clamp(0.01, MAX_SIDE as f32),
            size.1.clamp(0.01, MAX_SIDE as f32),
        );
        let col = self.cursor.x;
        self.place_in_cells(image, frames, size, true);
        if arg("doNotMoveCursor").as_deref() != Some("1") {
            // As iTerm2: after the image, on its last row.
            let cols = (size.0.ceil() as usize).max(1);
            self.cursor.x = (col + cols).min(self.cols - 1);
            self.cursor.wrap_pending = col + cols >= self.cols;
        }
    }
}

/// The low 24 bits of the image id a placeholder cell's foreground color
/// encodes (256-color: the index).
fn placeholder_id(color: Color) -> Option<u32> {
    match color {
        Color::Rgb(r, g, b) => Some((r as u32) << 16 | (g as u32) << 8 | b as u32),
        Color::Indexed(i) => Some(i as u32),
        Color::Default => None,
    }
}

/// Row, column and most significant byte of the image id, from the
/// diacritics after U+10EEEE; each may be left out.
fn placeholder_marks(text: &str) -> [Option<u32>; 3] {
    let mut chars = text.chars().skip(1);
    let mut index = || {
        chars
            .next()
            .and_then(|c| DIACRITICS.binary_search(&c).ok())
            .map(|i| i as u32)
    };
    [index(), index(), index()]
}

/// One placeholder cell, resolved: image id, image row, image column.
#[derive(Clone, Copy, PartialEq)]
struct Mark {
    id: u32,
    row: u32,
    col: u32,
}

/// Where an image lies in the cells of its virtual placement:
/// (x, y, w, h) in cells, from the placement's top-left cell, and the
/// placement's size in whole cells.
fn virtual_box(stored: &Stored, cell_px: (u32, u32)) -> ([f32; 4], (u32, u32)) {
    let (cw, ch) = (cell_px.0.max(1) as f32, cell_px.1.max(1) as f32);
    let (iw, ih) = (
        stored.image.width.max(1) as f32,
        stored.image.height.max(1) as f32,
    );
    let (nw, nh) = (iw / cw, ih / ch);
    let (bc, br) = match stored.virt {
        (0, 0) => return ([0.0, 0.0, nw, nh], (nw.ceil() as u32, nh.ceil() as u32)),
        (c, 0) => (c, (c as f32 * nh / nw).ceil().max(1.0) as u32),
        (0, r) => ((r as f32 * nw / nh).ceil().max(1.0) as u32, r),
        (c, r) => (c, r),
    };
    // Fitted into the box, keeping the aspect ratio, centered (as kitty).
    let scale = (bc as f32 / nw).min(br as f32 / nh);
    let (w, h) = (nw * scale, nh * scale);
    (
        [(bc as f32 - w) / 2.0, (br as f32 - h) / 2.0, w, h],
        (bc, br),
    )
}

impl Term {
    /// The images to draw on the screen and in the scrollback, in drawing
    /// order (lowest `z` first).
    pub fn images(&self) -> Vec<ImageView<'_>> {
        let s = &self.state;
        let g = s.graphics();
        let base = s.abs_line(0);
        let first = self.first_line() as i64;
        let offset = self.display_offset() as i64;
        let now = Instant::now();
        let mut next_frame: Option<Instant> = None;
        let mut animated = |stored: &Stored| {
            if let Some(at) = stored.next_change(now) {
                next_frame = Some(next_frame.map_or(at, |n| n.min(at)));
            }
        };
        // Content line -> row, for lines in the view.
        let row_at = |line: i64| -> Option<&crate::grid::Row> {
            let y = line + offset;
            (y >= 0 && y < s.rows as i64).then(|| self.visible_row(y as usize))
        };
        let mut out: Vec<ImageView> = Vec::new();
        for p in &g.placements {
            let line = p.line - base;
            if line + (p.rows as i64) <= first || line >= s.rows as i64 {
                continue;
            }
            let Some(stored) = g.images.get(&p.image) else {
                continue;
            };
            animated(stored);
            let (iw, ih) = (stored.image.width as f32, stored.image.height as f32);
            let [x, y, w, h] = p.src.map(|v| v as f32);
            if p.image < SIXEL_IDS {
                out.push(ImageView {
                    image: stored.frame(now),
                    line: line as isize,
                    col: p.col,
                    rect: p.rect,
                    uv: [x / iw, y / ih, (x + w) / iw, (y + h) / ih],
                    z: p.z,
                });
                continue;
            }
            // Sixel: only the cells still marked as the image's (text
            // written over it replaced those parts).
            let [_, _, wc, hc] = p.rect;
            for r in 0..p.rows {
                let Some(row) = row_at(line + r as i64) else {
                    continue;
                };
                let end = (p.col + p.cols).min(row.cells.len());
                let mut c = p.col;
                while c < end {
                    if !row.cells[c].flags.contains(Flags::SIXEL) {
                        c += 1;
                        continue;
                    }
                    let run = c;
                    while c < end && row.cells[c].flags.contains(Flags::SIXEL) {
                        c += 1;
                    }
                    let (x0, x1) = ((run - p.col) as f32, ((c - p.col) as f32).min(wc));
                    let (y0, y1) = (r as f32, (r as f32 + 1.0).min(hc));
                    if x1 <= x0 || y1 <= y0 {
                        continue;
                    }
                    out.push(ImageView {
                        image: stored.frame(now),
                        line: line as isize + r as isize,
                        col: run,
                        rect: [0.0, 0.0, x1 - x0, y1 - y0],
                        uv: [x0 / wc, y0 / hc, x1 / wc, y1 / hc],
                        z: p.z,
                    });
                }
            }
        }
        // Kitty Unicode placeholders: the image is not a placement but is
        // referenced by cells carrying U+10EEEE. Scanning the cells makes the
        // image disappear as soon as those cells are overwritten or cleared,
        // which normal placements do not do.
        for y in 0..s.rows {
            let row = self.visible_row(y);
            let line = y as isize - offset as isize;
            // Missing diacritics come from the cell to the left (same
            // colors): same row and id byte, next column.
            let mut left: Option<(Color, Color, u16, Mark, u32)> = None;
            let mut run: Option<(usize, Mark, usize)> = None;
            let mut flush = |run: Option<(usize, Mark, usize)>| {
                let (x, m, len) = run?;
                let stored = g.images.get(&m.id)?;
                animated(stored);
                let ([ox, oy, w, h], (bc, br)) = virtual_box(stored, s.cell_px);
                if m.row >= br || m.col >= bc {
                    return None;
                }
                let len = len.min((bc - m.col) as usize);
                let (c0, c1) = (m.col as f32, (m.col as usize + len) as f32);
                let (r0, r1) = (m.row as f32, m.row as f32 + 1.0);
                let (x0, x1) = (c0.max(ox), c1.min(ox + w));
                let (y0, y1) = (r0.max(oy), r1.min(oy + h));
                if x1 <= x0 || y1 <= y0 {
                    return None;
                }
                Some(ImageView {
                    image: stored.frame(now),
                    line,
                    col: x,
                    rect: [x0 - c0, y0 - r0, x1 - x0, y1 - y0],
                    uv: [(x0 - ox) / w, (y0 - oy) / h, (x1 - ox) / w, (y1 - oy) / h],
                    z: 0,
                })
            };
            for (x, cell) in row.cells.iter().enumerate() {
                let mark = cell
                    .flags
                    .contains(Flags::PLACEHOLDER)
                    .then(|| placeholder_id(cell.fg))
                    .flatten()
                    .map(|low| {
                        let [r, c, msb] = self
                            .cluster(cell)
                            .map(placeholder_marks)
                            .unwrap_or([None; 3]);
                        let prev = left
                            .filter(|l| {
                                (l.0, l.1, l.2) == (cell.fg, cell.bg, cell.ul) && l.4 == low
                            })
                            .map(|l| l.3);
                        let row = r.or(prev.map(|p| p.row)).unwrap_or(0);
                        let col = c
                            .or(prev.filter(|p| p.row == row).map(|p| p.col + 1))
                            .unwrap_or(0);
                        let msb = msb.or(prev.map(|p| p.id >> 24)).unwrap_or(0);
                        (
                            low,
                            Mark {
                                id: msb << 24 | low,
                                row,
                                col,
                            },
                        )
                    });
                left = mark.map(|(low, m)| (cell.fg, cell.bg, cell.ul, m, low));
                match (mark, &mut run) {
                    (Some((_, m)), Some((_, rm, len)))
                        if m.id == rm.id && m.row == rm.row && m.col == rm.col + *len as u32 =>
                    {
                        *len += 1;
                    }
                    (Some((_, m)), _) => {
                        out.extend(flush(run.take()));
                        run = Some((x, m, 1));
                    }
                    (None, _) => out.extend(flush(run.take())),
                }
            }
            out.extend(flush(run.take()));
        }
        g.next_frame.set(next_frame);
        out.sort_by_key(|v| v.z);
        out
    }

    /// When an animated image drawn by the last [`Term::images`] shows its
    /// next frame: draw again then.
    pub fn next_image_frame(&self) -> Option<Instant> {
        self.state.graphics().next_frame.get()
    }

    /// Size of a cell in pixels, for image placement and size reports.
    pub fn set_cell_size(&mut self, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.state.cell_px = (width, height);
        }
    }

    pub fn cell_size(&self) -> (u32, u32) {
        self.state.cell_px
    }
}

mod sixel {
    use super::{Image, MAX_SIDE};

    /// VT340 default colors, in percent.
    const DEFAULT: [[u8; 3]; 16] = [
        [0, 0, 0],
        [20, 20, 80],
        [80, 13, 13],
        [20, 80, 20],
        [80, 20, 80],
        [20, 80, 80],
        [80, 80, 20],
        [53, 53, 53],
        [26, 26, 26],
        [33, 33, 60],
        [60, 26, 26],
        [33, 60, 33],
        [60, 33, 60],
        [33, 60, 60],
        [60, 60, 33],
        [80, 80, 80],
    ];

    /// Pixels at most (the image is kept as RGBA).
    const MAX_PIXELS: usize = 32 << 20;

    fn pct(v: u32) -> u8 {
        (v.min(100) * 255 / 100) as u8
    }

    /// DEC HLS: hue 0 = blue, 120 = red, 240 = green.
    pub(super) fn hls(h: u32, l: u32, s: u32) -> [u8; 3] {
        let h = ((h + 240) % 360) as f32 / 360.0;
        let l = l.min(100) as f32 / 100.0;
        let s = s.min(100) as f32 / 100.0;
        if s == 0.0 {
            let v = (l * 255.0).round() as u8;
            return [v, v, v];
        }
        let q = if l < 0.5 {
            l * (1.0 + s)
        } else {
            l + s - l * s
        };
        let p = 2.0 * l - q;
        let f = |mut t: f32| {
            t = t.rem_euclid(1.0);
            let v = if t < 1.0 / 6.0 {
                p + (q - p) * 6.0 * t
            } else if t < 0.5 {
                q
            } else if t < 2.0 / 3.0 {
                p + (q - p) * (2.0 / 3.0 - t) * 6.0
            } else {
                p
            };
            (v * 255.0).round() as u8
        };
        [f(h + 1.0 / 3.0), f(h), f(h - 1.0 / 3.0)]
    }

    struct Canvas {
        w: usize,
        h: usize,
        px: Vec<u32>,
        /// Extent actually drawn.
        max_x: usize,
        max_y: usize,
    }

    impl Canvas {
        fn ensure(&mut self, w: usize, h: usize) -> bool {
            if w <= self.w && h <= self.h {
                return true;
            }
            let nw = w
                .max(self.w)
                .next_power_of_two()
                .min(MAX_SIDE as usize)
                .max(w);
            let nh = h
                .max(self.h)
                .next_power_of_two()
                .min(MAX_SIDE as usize)
                .max(h);
            if nw > MAX_SIDE as usize || nh > MAX_SIDE as usize || nw * nh > MAX_PIXELS {
                return false;
            }
            let mut px = vec![0u32; nw * nh];
            for y in 0..self.h {
                px[y * nw..y * nw + self.w].copy_from_slice(&self.px[y * self.w..(y + 1) * self.w]);
            }
            self.px = px;
            self.w = nw;
            self.h = nh;
            true
        }
    }

    pub(super) fn decode(data: &[u8], transparent: bool) -> Option<Image> {
        let mut palette = [0u32; 256];
        for (i, c) in DEFAULT.iter().enumerate() {
            palette[i] =
                u32::from_le_bytes([pct(c[0] as u32), pct(c[1] as u32), pct(c[2] as u32), 255]);
        }
        let mut canvas = Canvas {
            w: 0,
            h: 0,
            px: Vec::new(),
            max_x: 0,
            max_y: 0,
        };
        let mut declared = (0usize, 0usize);
        let mut color = palette[0];
        let (mut x, mut y) = (0usize, 0usize);
        let mut i = 0;
        // Numbers after `"`, `#` or `!`.
        let numbers = |i: &mut usize| -> Vec<u32> {
            let mut out = vec![0u32];
            while let Some(&b) = data.get(*i) {
                match b {
                    b'0'..=b'9' => {
                        let last = out.last_mut().unwrap();
                        *last = last.saturating_mul(10).saturating_add((b - b'0') as u32);
                    }
                    b';' => out.push(0),
                    _ => break,
                }
                *i += 1;
            }
            out
        };
        while i < data.len() {
            let b = data[i];
            i += 1;
            match b {
                b'"' => {
                    let n = numbers(&mut i);
                    if n.len() >= 4 {
                        declared = (n[2] as usize, n[3] as usize);
                        if !canvas.ensure(declared.0, declared.1) {
                            return None;
                        }
                    }
                }
                b'#' => {
                    let n = numbers(&mut i);
                    let reg = n[0] as usize % 256;
                    if n.len() >= 5 {
                        let rgb = match n[1] {
                            1 => hls(n[2], n[3], n[4]),
                            _ => [pct(n[2]), pct(n[3]), pct(n[4])],
                        };
                        palette[reg] = u32::from_le_bytes([rgb[0], rgb[1], rgb[2], 255]);
                    }
                    color = palette[reg];
                }
                b'!' => {
                    let n = numbers(&mut i)[0] as usize;
                    if let Some(&c) = data.get(i)
                        && (0x3f..=0x7e).contains(&c)
                    {
                        i += 1;
                        if !paint(&mut canvas, x, y, c - 0x3f, n.min(MAX_SIDE as usize), color) {
                            return None;
                        }
                        x += n;
                    }
                }
                b'$' => x = 0,
                b'-' => {
                    x = 0;
                    y += 6;
                }
                0x3f..=0x7e => {
                    if !paint(&mut canvas, x, y, b - 0x3f, 1, color) {
                        return None;
                    }
                    x += 1;
                }
                _ => {}
            }
        }
        let w = if declared.0 > 0 {
            declared.0.max(canvas.max_x)
        } else {
            canvas.max_x
        };
        let h = if declared.1 > 0 {
            declared.1
        } else {
            canvas.max_y
        };
        let (w, h) = (w.min(canvas.w), h.min(canvas.h));
        if w == 0 || h == 0 {
            return None;
        }
        let background = if transparent { 0 } else { palette[0] };
        let mut rgba = Vec::with_capacity(w * h * 4);
        for row in 0..h {
            for &p in &canvas.px[row * canvas.w..row * canvas.w + w] {
                let p = if p == 0 { background } else { p };
                rgba.extend_from_slice(&p.to_le_bytes());
            }
        }
        Some(Image::new(w as u32, h as u32, rgba))
    }

    /// Draw one sixel (6 vertical pixels, `bits`) `count` times from (x, y).
    fn paint(c: &mut Canvas, x: usize, y: usize, bits: u8, count: usize, color: u32) -> bool {
        if count == 0 {
            return true;
        }
        if bits == 0 {
            c.max_x = c.max_x.max(x + count);
            return true;
        }
        if !c.ensure(x + count, y + 6) {
            return false;
        }
        for i in 0..6 {
            if bits & (1 << i) != 0 {
                let row = (y + i) * c.w;
                c.px[row + x..row + x + count].fill(color);
                c.max_y = c.max_y.max(y + i + 1);
            }
        }
        c.max_x = c.max_x.max(x + count);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term() -> Term {
        let mut t = Term::new(20, 10);
        t.set_cell_size(10, 20);
        t
    }

    fn b64(data: &[u8]) -> String {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in data.chunks(3) {
            let n = chunk
                .iter()
                .enumerate()
                .fold(0u32, |n, (i, &b)| n | (b as u32) << (16 - 8 * i));
            for i in 0..4 {
                if i <= chunk.len() {
                    out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    #[test]
    fn base64_round_trip() {
        for data in [&b""[..], b"a", b"ab", b"abc", b"\xff\x00\x10hello"] {
            let mut out = Vec::new();
            base64_decode(b64(data).as_bytes(), &mut out);
            assert_eq!(out, data);
        }
    }

    #[test]
    fn transmit_and_display_rgba() {
        let mut t = term();
        // 20x40 px = 2x2 cells, red, half transparent.
        let px: Vec<u8> = [255u8, 0, 0, 128].repeat(20 * 40);
        t.advance(format!("ab\x1b_Ga=T,f=32,s=20,v=40,i=7;{}\x1b\\", b64(&px)).as_bytes());
        assert_eq!(t.take_responses(), b"\x1b_Gi=7;OK\x1b\\");
        let images = t.images();
        assert_eq!(images.len(), 1);
        let v = &images[0];
        assert_eq!((v.line, v.col), (0, 2));
        assert_eq!(v.rect, [0.0, 0.0, 2.0, 2.0]);
        assert_eq!(&v.image.rgba[..4], &[128, 0, 0, 128]);
        // The cursor goes after the image, on its last row.
        assert_eq!((t.cursor().x, t.cursor().y), (4, 1));
    }

    fn png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut e = png::Encoder::new(&mut out, w, h);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        let mut writer = e.write_header().unwrap();
        writer
            .write_image_data(&rgba.repeat((w * h) as usize))
            .unwrap();
        drop(writer);
        out
    }

    fn gif(frames: &[[u8; 3]], delay_cs: u16) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let palette: Vec<u8> = frames.concat();
            let mut e = gif::Encoder::new(&mut out, 4, 4, &palette).unwrap();
            for (i, _) in frames.iter().enumerate() {
                let f = gif::Frame {
                    width: 4,
                    height: 4,
                    delay: delay_cs,
                    buffer: std::borrow::Cow::Owned(vec![i as u8; 16]),
                    ..Default::default()
                };
                e.write_frame(&f).unwrap();
            }
        }
        out
    }

    #[test]
    fn kitty_animation_frames_and_control() {
        let mut t = term();
        let red = b64(&[255u8, 0, 0, 255].repeat(4));
        t.advance(format!("\x1b_Ga=T,f=32,s=2,v=2,i=3,q=2;{red}\x1b\\").as_bytes());
        // Frame 2: blue on a copy of frame 1, top-left pixel only, 100 ms.
        let blue = b64(&[0u8, 0, 255, 255]);
        t.advance(format!("\x1b_Ga=f,i=3,c=1,s=1,v=1,z=100,q=2;{blue}\x1b\\").as_bytes());
        let g = t.state.graphics();
        let stored = &g.images[&3];
        let anim = stored.anim.as_ref().unwrap();
        assert_eq!(anim.len(), 2);
        assert_eq!(
            &anim.frames[0].image.rgba[..8],
            &[0, 0, 255, 255, 255, 0, 0, 255]
        );
        assert_eq!(anim.play, Play::Stopped);
        // Not playing: frame 1, nothing to wait for.
        let now = Instant::now();
        assert_eq!(anim.frame_at(now), (0, None));
        // Run: 40 ms of frame 1, 100 ms of frame 2, again.
        t.advance(b"\x1b_Ga=a,i=3,s=3,q=2\x1b\\");
        let anim = t.state.graphics().images[&3].anim.as_ref().unwrap();
        let e = anim.epoch;
        assert_eq!(anim.frame_at(e + Duration::from_millis(10)).0, 0);
        assert_eq!(anim.frame_at(e + Duration::from_millis(50)).0, 1);
        assert_eq!(
            anim.frame_at(e + Duration::from_millis(150)),
            (0, Some(e + Duration::from_millis(180)))
        );
        // Two plays (v=3), then it stays on the last frame.
        t.advance(b"\x1b_Ga=a,i=3,v=3,c=1,q=2\x1b\\");
        let anim = t.state.graphics().images[&3].anim.as_ref().unwrap();
        let e = anim.epoch;
        assert_eq!(anim.frame_at(e + Duration::from_millis(200)).0, 1);
        assert_eq!(anim.frame_at(e + Duration::from_millis(281)), (1, None));
        // Compose frame 2's top-left pixel onto frame 1 at (1, 1).
        t.advance(b"\x1b_Ga=c,i=3,r=2,c=1,w=1,h=1,x=1,y=1,q=2\x1b\\");
        let stored = &t.state.graphics().images[&3];
        assert_eq!(&stored.image.rgba[12..16], &[0, 0, 255, 255]);
        assert_eq!(&stored.image.rgba[..4], &[255, 0, 0, 255]);
        // Stop: stays where it is.
        t.advance(b"\x1b_Ga=a,i=3,s=1,c=2,q=2\x1b\\");
        let anim = t.state.graphics().images[&3].anim.as_ref().unwrap();
        assert_eq!(
            anim.frame_at(Instant::now() + Duration::from_secs(9)),
            (1, None)
        );
        // Unknown frames are errors.
        t.advance(b"\x1b_Ga=c,i=3,r=7,c=1\x1b\\");
        assert!(
            String::from_utf8(t.take_responses())
                .unwrap()
                .contains("ENOENT")
        );
    }

    #[test]
    fn iterm2_inline_png() {
        let mut t = term();
        let data = b64(&png(20, 40, [0, 255, 0, 255]));
        // Not inline: ignored.
        t.advance(format!("\x1b]1337;File=size=1:{data}\x07").as_bytes());
        assert!(t.images().is_empty());
        t.advance(format!("ab\x1b]1337;File=inline=1;width=4:{data}\x07").as_bytes());
        let images = t.images();
        // 4 cells wide, aspect kept: 20x40 px -> 4x4 cells (10x20 px cells).
        assert_eq!(images.len(), 4);
        assert_eq!((images[0].line, images[0].col), (0, 2));
        assert_eq!(images[0].rect, [0.0, 0.0, 4.0, 1.0]);
        // After the image, on its last row.
        assert_eq!((t.cursor().x, t.cursor().y), (6, 3));
        // Typing over it removes that part, as with Sixel.
        t.advance(b"\x1b[1;3HXXXX");
        assert_eq!(t.images().len(), 3);
        // Multipart, ended with ST.
        let mut t = term();
        let (a, b) = data.split_at(8);
        t.advance(format!("\x1b]1337;MultipartFile=inline=1;height=1\x07\x1b]1337;FilePart={a}\x07\x1b]1337;FilePart={b}\x1b\\\x1b]1337;FileEnd\x07").as_bytes());
        let images = t.images();
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].rect, [0.0, 0.0, 1.0, 1.0]);
        // Text after a big OSC 1337 is still text.
        t.advance(b"\r\nok");
        assert_eq!(t.cursor().x, 2);
    }

    #[test]
    fn iterm2_animated_gif() {
        let mut t = term();
        let data = b64(&gif(&[[255, 0, 0], [0, 0, 255]], 5));
        t.advance(format!("\x1b]1337;File=inline=1:{data}\x1b\\").as_bytes());
        let images = t.images();
        assert_eq!(images.len(), 1);
        assert_eq!(&images[0].image.rgba[..4], &[255, 0, 0, 255]);
        assert!(t.next_image_frame().is_some());
        let g = t.state.graphics();
        let stored = g.images.values().next().unwrap();
        let anim = stored.anim.as_ref().unwrap();
        assert_eq!(
            (anim.len(), anim.root_gap, anim.play),
            (2, 50, Play::Running)
        );
        let second = stored.frame(anim.epoch + Duration::from_millis(60));
        assert_eq!(&second.rgba[..4], &[0, 0, 255, 255]);
    }

    #[test]
    fn unicode_placeholders_inherit_marks() {
        // As ratatui-image (glry) draws them: only the first cell of a row
        // has diacritics (row, column 0, id's high byte); the rest are bare
        // U+10EEEE. The id has a high byte, so the color alone is not it.
        let mut t = term();
        let id: u32 = 0x0500_0007;
        let px = b64(&[0u8, 0, 255, 255].repeat(30 * 40));
        t.advance(format!("\x1b_Ga=T,f=32,s=30,v=40,i={id},U=1,q=2;{px}\x1b\\").as_bytes());
        for (r, mark) in DIACRITICS.iter().take(2).enumerate() {
            let row = format!(
                "\x1b[{};3H\x1b[38;2;0;0;7m\u{10EEEE}{}{}{}\u{10EEEE}\u{10EEEE}\x1b[0m",
                r + 1,
                mark,
                DIACRITICS[0],
                DIACRITICS[5],
            );
            t.advance(row.as_bytes());
        }
        let images = t.images();
        assert_eq!(images.len(), 2);
        for (r, v) in images.iter().enumerate() {
            assert_eq!((v.line, v.col), (r as isize, 2));
            assert_eq!(v.rect, [0.0, 0.0, 3.0, 1.0]);
            assert_eq!(v.uv, [0.0, r as f32 * 0.5, 1.0, (r + 1) as f32 * 0.5]);
        }
        // Without the high byte the cells name another (missing) image.
        t.advance(b"\x1b[2J\x1b[1;1H\x1b[38;2;0;0;7m\xf4\x8e\xbb\xae\x1b[0m");
        assert!(t.images().is_empty());
    }

    #[test]
    fn virtual_placement_is_not_at_the_cursor() {
        let mut t = term();
        let px = b64(&[255u8, 0, 0, 255].repeat(10 * 20));
        t.advance(format!("\x1b_Ga=t,f=32,s=10,v=20,i=9,q=2;{px}\x1b\\").as_bytes());
        // Fitted into 4x2 cells (40x40 px): 20x40 px, centered.
        t.advance(b"\x1b_Ga=p,U=1,i=9,c=4,r=2,q=2\x1b\\");
        assert!(t.images().is_empty());
        assert_eq!((t.cursor().x, t.cursor().y), (0, 0));
        let p =
            |row: usize, col: usize| format!("\u{10EEEE}{}{}", DIACRITICS[row], DIACRITICS[col]);
        t.advance(
            format!(
                "\x1b[38;2;0;0;9m{}{}{}{}",
                p(0, 0),
                p(0, 1),
                p(0, 2),
                p(0, 3)
            )
            .as_bytes(),
        );
        let images = t.images();
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].rect, [1.0, 0.0, 2.0, 1.0]);
        assert_eq!(images[0].uv, [0.0, 0.0, 1.0, 0.5]);
    }

    #[test]
    fn sixel_cells_written_over_lose_the_image() {
        let mut t = term();
        // 30x40 px = 3x2 cells.
        let band = "#1!30~";
        let sixel = format!(
            "\x1bP0;1q\"1;1;30;40#1;2;100;0;0{}\x1b\\",
            [band; 7].join("-")
        );
        t.advance(sixel.as_bytes());
        assert_eq!(t.images().len(), 2);
        // yazi erases a preview by writing spaces over it.
        t.advance(b"\x1b[1;2H \x1b[2;1H   ");
        let images = t.images();
        assert_eq!(images.len(), 2);
        assert_eq!((images[0].line, images[0].col), (0, 0));
        assert_eq!(images[0].rect, [0.0, 0.0, 1.0, 1.0]);
        assert_eq!((images[1].line, images[1].col), (0, 2));
        assert_eq!(images[1].uv, [2.0 / 3.0, 0.0, 1.0, 0.5]);
        t.advance(b"\x1b[2J");
        assert!(t.images().is_empty());
        // The next image drops the old, now invisible one.
        t.advance(b"\x1b[1;1H");
        t.advance(sixel.as_bytes());
        let g = t.state.graphics();
        assert_eq!(g.placements.len(), 1);
        assert_eq!(g.images.len(), 1);
    }

    #[test]
    fn unicode_placeholders_follow_cells() {
        let mut t = term();
        // 20x40 px = 2x2 cells.
        let px = b64(&[255u8, 0, 0, 255].repeat(20 * 40));
        t.advance(format!("\x1b_Ga=T,f=32,s=20,v=40,i=7,U=1,q=2;{px}\x1b\\").as_bytes());
        assert!(t.images().is_empty(), "U=1 must not place at the cursor");
        assert_eq!((t.cursor().x, t.cursor().y), (0, 0));
        // The image id is in the foreground color; row/column are the first
        // two combining marks (DIACRITICS[0], DIACRITICS[1]).
        let p =
            |row: usize, col: usize| format!("\u{10EEEE}{}{}", DIACRITICS[row], DIACRITICS[col]);
        t.advance(format!("\x1b[38;2;0;0;7m\x1b[1;1H{}{}", p(0, 0), p(0, 1)).as_bytes());
        t.advance(format!("\x1b[2;1H{}{}\x1b[0m", p(1, 0), p(1, 1)).as_bytes());
        let images = t.images();
        assert_eq!(images.len(), 2);
        assert_eq!((images[0].line, images[0].col), (0, 0));
        assert_eq!(images[0].rect, [0.0, 0.0, 2.0, 1.0]);
        assert_eq!(images[0].uv, [0.0, 0.0, 1.0, 0.5]);
        assert_eq!((images[1].line, images[1].col), (1, 0));
        assert_eq!(images[1].uv, [0.0, 0.5, 1.0, 1.0]);
        // Erasing the cells (as yazi does between previews) removes the image.
        t.advance(b"\x1b[2J");
        assert!(t.images().is_empty());
        // The image data is still there for a later set of placeholders.
        t.advance(format!("\x1b[38;2;0;0;7m\x1b[1;1H{}", p(0, 0)).as_bytes());
        assert_eq!(t.images().len(), 1);
    }

    #[test]
    fn chunks_numbers_and_quiet() {
        let mut t = term();
        let data = b64(&[0u8, 255, 0].repeat(10 * 20));
        let (a, b) = data.split_at(100);
        t.advance(format!("\x1b_Gf=24,s=10,v=20,I=5,m=1;{a}\x1b\\\x1b_Gm=0;{b}\x1b\\").as_bytes());
        let reply = String::from_utf8(t.take_responses()).unwrap();
        assert!(reply.ends_with(",I=5;OK\x1b\\"), "{reply}");
        assert!(t.images().is_empty());
        // Put it by number, quietly.
        t.advance(b"\x1b_Ga=p,I=5,q=1\x1b\\");
        assert!(t.take_responses().is_empty());
        assert_eq!(t.images().len(), 1);
        t.advance(b"\x1b_Ga=p,i=99\x1b\\");
        assert_eq!(t.take_responses(), b"\x1b_Gi=99;ENOENT:no such image\x1b\\");
    }

    #[test]
    fn placements_scroll_with_text_and_get_deleted() {
        let mut t = term();
        let px = b64(&[1u8, 2, 3, 255].repeat(10 * 20));
        t.advance(format!("\x1b_Ga=T,f=32,s=10,v=20,i=1,q=2;{px}\x1b\\").as_bytes());
        t.advance(b"\r\n".repeat(12).as_slice());
        let images = t.images();
        assert_eq!(images[0].line, -3);
        // Delete by id: placements go, the image stays for later puts.
        t.advance(b"\x1b_Ga=d,d=i,i=1\x1b\\");
        assert!(t.images().is_empty());
        t.advance(b"\x1b_Ga=p,i=1,q=2\x1b\\");
        assert_eq!(t.images().len(), 1);
        // Uppercase frees the data.
        t.advance(b"\x1b_Ga=d,d=I,i=1\x1b\\\x1b_Ga=p,i=1\x1b\\");
        assert!(t.take_responses().ends_with(b"ENOENT:no such image\x1b\\"));
        // Clearing the screen removes what is on it.
        t.advance(format!("\x1b_Ga=T,f=32,s=10,v=20,i=2,q=2;{px}\x1b\\").as_bytes());
        t.advance(b"\x1b[2J");
        assert!(t.images().is_empty());
    }

    #[test]
    fn png_and_zlib() {
        // A 2x1 PNG: one opaque blue pixel, one transparent.
        let mut png_bytes = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png_bytes, 2, 1);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&[0, 0, 255, 255, 9, 9, 9, 0]).unwrap();
        }
        let mut t = term();
        t.advance(format!("\x1b_Ga=T,f=100,i=3;{}\x1b\\", b64(&png_bytes)).as_bytes());
        assert_eq!(t.take_responses(), b"\x1b_Gi=3;OK\x1b\\");
        assert_eq!(&*t.images()[0].image.rgba, &[0, 0, 255, 255, 0, 0, 0, 0]);
        let raw = [7u8, 8, 9].repeat(4);
        let z = miniz_oxide::deflate::compress_to_vec_zlib(&raw, 6);
        t.advance(format!("\x1b_Ga=t,f=24,o=z,s=2,v=2,i=4;{}\x1b\\", b64(&z)).as_bytes());
        assert_eq!(t.take_responses(), b"\x1b_Gi=4;OK\x1b\\");
        t.advance(b"\x1b_Ga=t,f=100,i=5;AAAA\x1b\\");
        assert!(t.take_responses().starts_with(b"\x1b_Gi=5;EBADPNG"));
    }

    #[test]
    fn files_are_read_and_temporary_ones_removed() {
        let dir = std::env::temp_dir().join(format!("odango-gfx-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tty-graphics-protocol-x");
        std::fs::write(&path, [1u8, 2, 3].repeat(4)).unwrap();
        let mut t = term();
        let name = b64(path.to_str().unwrap().as_bytes());
        t.advance(format!("\x1b_Ga=t,t=t,f=24,s=2,v=2,i=1;{name}\x1b\\").as_bytes());
        assert_eq!(t.take_responses(), b"\x1b_Gi=1;OK\x1b\\");
        assert!(!path.exists());
        let dev = b64(b"/dev/zero");
        t.advance(format!("\x1b_Ga=t,t=f,f=24,s=2,v=2,i=2;{dev}\x1b\\").as_bytes());
        assert!(t.take_responses().starts_with(b"\x1b_Gi=2;EBADF"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sixel_image() {
        let mut t = term();
        t.advance(b"x\r\n");
        // 3 columns of red, 12 pixels tall (two bands), declared 3x12.
        t.advance(b"\x1bP0;1q\"1;1;3;12#1;2;100;0;0#1!3~-!3~\x1b\\");
        let images = t.images();
        assert_eq!(images.len(), 1);
        let v = &images[0];
        assert_eq!((v.image.width, v.image.height), (3, 12));
        assert_eq!(&v.image.rgba[..4], &[255, 0, 0, 255]);
        assert_eq!(v.z, -1);
        assert_eq!((v.line, v.col), (1, 0));
        // On the image's last row, at its column.
        assert_eq!((t.cursor().x, t.cursor().y), (0, 1));
        assert!(sixel::decode(b"#0;1;0;50;100", false).is_none());
    }

    #[test]
    fn sixel_hls() {
        assert_eq!(sixel::hls(120, 50, 100), [255, 0, 0]);
        assert_eq!(sixel::hls(0, 50, 100), [0, 0, 255]);
    }

    #[test]
    fn snapshot_keeps_images() {
        let mut t = term();
        let px = b64(&[5u8, 6, 7, 255].repeat(4));
        t.advance(format!("\x1b_Ga=T,f=32,s=2,v=2,i=9,q=2;{px}\x1b\\").as_bytes());
        // Mid-upload too.
        t.advance(format!("\x1b_Ga=T,f=32,s=2,v=2,i=10,q=2,m=1;{}\x1b\\", &px[..8]).as_bytes());
        let mut copy = Term::restore(&t.snapshot()).unwrap();
        for term in [&mut t, &mut copy] {
            term.advance(format!("\x1b_Gm=0;{}\x1b\\", &px[8..]).as_bytes());
        }
        let ids = |t: &Term| -> Vec<(isize, usize, Vec<u8>)> {
            t.images()
                .iter()
                .map(|v| (v.line, v.col, v.image.rgba.to_vec()))
                .collect()
        };
        assert_eq!(ids(&t).len(), 2);
        assert_eq!(ids(&t), ids(&copy));
        assert_eq!(t.snapshot(), copy.snapshot());
    }
}
