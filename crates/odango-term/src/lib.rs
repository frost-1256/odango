//! VT parser state machine and terminal grid model.
//!
//! Parsing uses odango's own state machine with a SIMD fast path for text
//! (`docs/DESIGN.md` §4.2); the `vte` crate is only a test reference.

mod cell;
mod grid;
mod osc;
pub mod parser;
mod selection;
mod term;

pub use cell::{Cell, Color, Flags, UnderlineStyle};
pub use grid::Row;
pub use selection::{Point, SelectionKind, SelectionSpans};
pub use term::{
    COLOR_BG, COLOR_COUNT, COLOR_CURSOR, COLOR_FG, ClipboardRequest, Cursor, CursorShape, Modes,
    MouseEncoding, MouseMode, Term,
};
