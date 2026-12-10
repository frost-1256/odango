/// A terminal color as written by the application. Resolved to RGB by the renderer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Color {
    #[default]
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

/// Cell attribute flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Flags(u16);

impl Flags {
    pub const BOLD: Self = Self(1 << 0);
    pub const DIM: Self = Self(1 << 1);
    pub const ITALIC: Self = Self(1 << 2);
    pub const UNDERLINE: Self = Self(1 << 3);
    pub const BLINK: Self = Self(1 << 4);
    pub const REVERSE: Self = Self(1 << 5);
    pub const HIDDEN: Self = Self(1 << 6);
    pub const STRIKE: Self = Self(1 << 7);
    /// First half of a double-width character.
    pub const WIDE: Self = Self(1 << 8);
    /// Second half of a double-width character (draws nothing).
    pub const WIDE_SPACER: Self = Self(1 << 9);

    /// Flags that describe the pen (SGR state) rather than the cell layout.
    pub const STYLE_MASK: Self = Self(0xff);

    #[inline]
    pub const fn empty() -> Self {
        Self(0)
    }
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
    #[inline]
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }
    #[inline]
    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }
    #[inline]
    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }
}

impl std::ops::BitOr for Flags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

/// One cell of the grid.
///
/// Prototype layout is 16 bytes; the design target is 8 (see `docs/DESIGN.md` §4.8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub fg: Color,
    pub bg: Color,
    pub flags: Flags,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            ch: ' ',
            fg: Color::Default,
            bg: Color::Default,
            flags: Flags::empty(),
        }
    }
}

impl Cell {
    /// A blank cell that keeps the background of `pen` (background color erase).
    #[inline]
    pub fn blank(pen: &Cell) -> Self {
        Self {
            bg: pen.bg,
            ..Self::default()
        }
    }
}
