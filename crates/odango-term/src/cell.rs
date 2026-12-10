/// A terminal color as written by the application. Resolved to RGB by the renderer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Color {
    #[default]
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

/// Cell attribute flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Flags(pub(crate) u16);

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
    /// `ch` is an interned grapheme cluster (base + combining marks); see
    /// `Term::cluster`.
    pub const CLUSTER: Self = Self(1 << 10);

    /// Underline style (bits 11-13, see [`UnderlineStyle`]); `UNDERLINE` is
    /// also set whenever the style is not `None`, for a cheap check.
    const UL_SHIFT: u16 = 11;
    const UL_BITS: Self = Self(0b111 << Self::UL_SHIFT);

    /// Flags that describe the pen (SGR state) rather than the cell layout.
    pub const STYLE_MASK: Self = Self(0xff | Self::UL_BITS.0);

    #[inline]
    pub const fn underline_style(self) -> UnderlineStyle {
        match (self.0 >> Self::UL_SHIFT) & 0b111 {
            1 => UnderlineStyle::Single,
            2 => UnderlineStyle::Double,
            3 => UnderlineStyle::Curly,
            4 => UnderlineStyle::Dotted,
            5 => UnderlineStyle::Dashed,
            _ => UnderlineStyle::None,
        }
    }

    #[inline]
    pub fn set_underline(&mut self, style: UnderlineStyle) {
        self.remove(Self::UL_BITS | Self::UNDERLINE);
        if style != UnderlineStyle::None {
            self.0 |= (style as u16) << Self::UL_SHIFT | Self::UNDERLINE.0;
        }
    }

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

/// SGR 4 / 4:x / 21 underline styles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum UnderlineStyle {
    None = 0,
    Single = 1,
    Double = 2,
    Curly = 3,
    Dotted = 4,
    Dashed = 5,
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
/// `repr(C)` with `ch` first and no padding, for [`CellTemplate`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Cell {
    pub ch: char,
    pub fg: Color,
    pub bg: Color,
    pub flags: Flags,
    /// Underline color (SGR 58), resolved with `Term::underline_color`;
    /// 0 = the text color. Fits in what was padding.
    pub ul: u16,
}

const _: () = assert!(std::mem::size_of::<Cell>() == 16);
const _: () = assert!(std::mem::offset_of!(Cell, ch) == 0);

/// A cell's bits with the character left out, for writing runs of ASCII:
/// each cell is then one OR and one 16-byte store.
#[derive(Clone, Copy)]
pub(crate) struct CellTemplate(u128);

impl CellTemplate {
    /// `cell.ch` must be `'\0'`.
    #[inline]
    pub(crate) fn new(cell: Cell) -> Self {
        debug_assert_eq!(cell.ch, '\0');
        // SAFETY: `Cell` is 16 bytes with no padding (asserted above), so
        // every byte is initialized.
        Self(unsafe { std::mem::transmute::<Cell, u128>(cell) })
    }

    #[inline]
    pub(crate) fn with_ascii(self, b: u8) -> Cell {
        debug_assert!(b.is_ascii());
        // SAFETY: only the `ch` field (offset 0, little-endian on every
        // target odango supports) changes, from '\0' to an ASCII char; all
        // other fields keep the valid values from `new`.
        unsafe { std::mem::transmute::<u128, Cell>(self.0 | b as u128) }
    }
}

#[cfg(target_endian = "big")]
compile_error!("CellTemplate assumes a little-endian target");

impl Default for Cell {
    fn default() -> Self {
        Self {
            ch: ' ',
            fg: Color::Default,
            bg: Color::Default,
            flags: Flags::empty(),
            ul: 0,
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
