//! VT parser state machine and terminal grid model.
//!
//! Parsing uses odango's own state machine with a SIMD fast path for text
//! (`docs/DESIGN.md` §4.2); the `vte` crate is only a test reference.

mod cell;
mod grid;
pub mod parser;
mod term;

pub use cell::{Cell, Color, Flags};
pub use grid::Row;
pub use term::{Cursor, Modes, Term};
