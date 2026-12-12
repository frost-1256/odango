/// A terminal color as written by the application. Resolved to RGB by the renderer.
///
/// `repr(u8)`: a tag byte (0, 1, 2) then the variant's bytes, so
/// [`cell_bits`] can build a cell's bytes itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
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
    /// A Kitty Unicode placeholder cell (the image is drawn separately).
    pub const PLACEHOLDER: Self = Self(1 << 14);
    /// Part of a Sixel image. Writing or erasing the cell clears the flag,
    /// which removes that cell's part of the image (as on a VT340, where
    /// the image is pixels in the cells, not a layer above them).
    pub const SIXEL: Self = Self(1 << 15);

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

const _: () = assert!(std::mem::offset_of!(Cell, fg) == 4);
const _: () = assert!(std::mem::offset_of!(Cell, bg) == 8);
const _: () = assert!(std::mem::offset_of!(Cell, flags) == 12);
const _: () = assert!(std::mem::offset_of!(Cell, ul) == 14);
const _: () = assert!(std::mem::size_of::<Color>() == 4);

/// The bytes of `c` as a `u128` (little-endian), built from its fields.
///
/// Reading a `Cell` as an integer directly would read the padding inside
/// `Color` (uninitialized memory: undefined behavior, and an optimized
/// build did miscompile around it). These bits are fully initialized, and
/// turning them back into a `Cell` ([`from_bits`]) is sound: they are a
/// valid `Cell`'s representation (tags 0–2, the variant's bytes after it).
#[inline]
pub(crate) fn cell_bits(c: &Cell) -> u128 {
    #[inline]
    fn color(c: Color) -> u128 {
        match c {
            Color::Default => 0,
            Color::Indexed(n) => 1 | (n as u128) << 8,
            Color::Rgb(r, g, b) => 2 | (r as u128) << 8 | (g as u128) << 16 | (b as u128) << 24,
        }
    }
    c.ch as u128
        | color(c.fg) << 32
        | color(c.bg) << 64
        | (c.flags.0 as u128) << 96
        | (c.ul as u128) << 112
}

/// The cell whose bits are `bits`.
///
/// # Safety
/// `bits` must come from [`cell_bits`], with at most an ASCII character
/// ORed into an empty `ch`.
#[cfg(test)]
#[inline]
pub(crate) unsafe fn from_bits(bits: u128) -> Cell {
    // SAFETY: per the caller, a valid `Cell`'s bytes (see `cell_bits`).
    unsafe { std::mem::transmute::<u128, Cell>(bits) }
}

/// A cell's bits with the character left out, for writing runs of ASCII:
/// each cell is then one OR and one 16-byte store.
#[derive(Clone, Copy)]
pub(crate) struct CellTemplate(u128);

impl CellTemplate {
    /// `cell.ch` must be `'\0'`.
    #[inline]
    pub(crate) fn new(cell: Cell) -> Self {
        debug_assert_eq!(cell.ch, '\0');
        Self(cell_bits(&cell))
    }

    /// Write the template with `c` as the character into `cell`: one OR
    /// and one 16-byte store, where assigning a `Cell` stores field by field.
    #[inline(always)]
    pub(crate) fn write(self, cell: &mut Cell, c: char) {
        // SAFETY: `ch` is the low 32 bits and empty in the template, so this
        // is `cell_bits` of the template with `ch = c`: a valid `Cell`.
        unsafe {
            (cell as *mut Cell)
                .cast::<u128>()
                .write_unaligned(self.0 | c as u128)
        };
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn with_ascii(self, b: u8) -> Cell {
        debug_assert!(b.is_ascii());
        // SAFETY: bits from `cell_bits` with `ch` going from '\0' to an
        // ASCII character.
        unsafe { from_bits(self.0 | b as u128) }
    }
}

const _: () = assert!(std::mem::size_of::<Cell>() == 16);

/// Cells as 16-byte blocks, for the SIMD kernels to write. Only whole valid
/// cells (bits from [`cell_bits`], with at most an ASCII character ORed into
/// an empty `ch`) may be written through it.
#[inline]
pub(crate) fn as_bytes16(cells: &mut [Cell]) -> &mut [[u8; 16]] {
    // SAFETY: same size, `[u8; 16]` has no alignment requirement, and the
    // borrow is exclusive. Padding is only ever written, never read.
    unsafe { std::slice::from_raw_parts_mut(cells.as_mut_ptr().cast(), cells.len()) }
}

impl CellTemplate {
    /// `dst[i] = self.with_ascii(src[i])` for every `i` (same lengths).
    #[inline]
    pub(crate) fn write_ascii(self, dst: &mut [Cell], src: &[u8]) {
        debug_assert!(src.is_ascii());
        odango_simd::expand_ascii16(as_bytes16(dst), src, self.0.to_le_bytes());
    }
}

#[cfg(target_endian = "big")]
compile_error!("cell_bits assumes a little-endian target");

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

#[cfg(test)]
mod bits_tests {
    use super::*;

    #[test]
    fn cell_bits_round_trip() {
        let colors = [
            Color::Default,
            Color::Indexed(0),
            Color::Indexed(255),
            Color::Rgb(1, 2, 3),
            Color::Rgb(255, 0, 128),
        ];
        for fg in colors {
            for bg in colors {
                for ch in ['\0', ' ', 'a', '日', '\u{10ffff}'] {
                    let c = Cell {
                        ch,
                        fg,
                        bg,
                        flags: Flags(0x8421),
                        ul: 300,
                    };
                    // SAFETY: bits from `cell_bits`.
                    assert_eq!(unsafe { from_bits(cell_bits(&c)) }, c);
                }
            }
        }
        let t = CellTemplate::new(Cell {
            ch: '\0',
            ..Cell::default()
        });
        assert_eq!(
            t.with_ascii(b'x'),
            Cell {
                ch: 'x',
                ..Cell::default()
            }
        );
    }
}
