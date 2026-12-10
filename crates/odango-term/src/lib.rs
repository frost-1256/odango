//! VT parser state machine and terminal grid model.
//!
//! Parsing uses odango's own state machine with a SIMD fast path for text
//! (`docs/DESIGN.md` §4.2); the `vte` crate is only a test reference.

mod cell;
mod deco;
mod graphics;
mod grid;
mod osc;
pub mod parser;
mod selection;
mod shell;
mod snapshot;
mod term;
mod text;
pub mod workload;

pub use cell::{Cell, Color, Flags, UnderlineStyle};
pub use deco::Hyperlink;
pub use graphics::{Image, ImageView};
pub use grid::Row;
pub use regex;
pub use selection::{Point, SelectionKind, SelectionSpans};
pub use shell::CommandFinished;
pub use term::{
    COLOR_BG, COLOR_COUNT, COLOR_CURSOR, COLOR_FG, ClipboardRequest, Cursor, CursorShape, Modes,
    MouseEncoding, MouseMode, Notification, Term,
};
pub use text::{LineText, URL_PATTERN};
