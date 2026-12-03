//! lara2rust analyzes a Laravel (PHP) application and ports it to
//! [Laravel for Rust](https://github.com/laravel/rust).
//!
//! The library behind the `lara2rust` command line tool:
//!
//! - [`project`] discovers and parses a Laravel project.
//! - [`convert`] generates Laravel for Rust code from it.
//! - [`report`] describes what was converted and what is left to port.
//!
//! ```no_run
//! use std::path::Path;
//!
//! let project = lara2rust::project::Project::load(Path::new("../my-php-app"))?;
//! let conversion = lara2rust::convert::convert(&project, &Default::default());
//! let report = lara2rust::report::Report::build(&project, &conversion, Vec::new());
//! println!("{}", lara2rust::report::render_markdown(&report));
//! # Ok::<(), anyhow::Error>(())
//! ```

pub mod codegen;
pub mod convert;
pub mod diagnostics;
pub mod php;
pub mod project;
pub mod report;
pub mod schema;
