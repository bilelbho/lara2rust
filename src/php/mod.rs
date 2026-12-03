//! PHP parsing.
//!
//! [`parse`] turns PHP source into the owned IR in [`ir`], which every
//! converter works on.

pub mod ir;
mod lower;

pub use ir::*;
pub use lower::parse;
