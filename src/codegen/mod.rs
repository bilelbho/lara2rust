//! Helpers for generating Rust source code.

pub mod naming;
pub mod output;
pub mod writer;

pub use output::{FileStatus, OutputFile, OutputTree, WriteError, WriteOptions, WrittenFile};
pub use writer::{RustWriter, TODO, scalar_literal, string_literal};
