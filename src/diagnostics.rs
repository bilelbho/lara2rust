//! Findings collected while analyzing and converting a project.
//!
//! Every construct lara2rust cannot translate becomes a [`Diagnostic`], so the
//! report can list exactly what is left to port by hand. The generated code
//! carries a matching `TODO(lara2rust)` comment at the same spot.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::Serialize;

/// How much attention a diagnostic needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// Something converted with a small change in behavior worth knowing about.
    Info,
    /// Something that needs to be ported or checked by hand.
    Todo,
    /// Something that has no equivalent in Laravel for Rust yet.
    Unsupported,
    /// A file could not be read or parsed.
    Error,
}

impl Severity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Todo => "todo",
            Self::Unsupported => "unsupported",
            Self::Error => "error",
        }
    }
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// A single finding, tied to a file and line of the PHP project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    pub severity: Severity,
    /// A stable, kebab-case identifier, such as `route-name-dropped`.
    pub code: &'static str,
    /// The PHP file, relative to the project root, with forward slashes.
    pub file: String,
    pub line: Option<usize>,
    pub message: String,
}

/// Collects diagnostics for one source file.
#[derive(Debug, Default)]
pub struct Diagnostics {
    items: Vec<Diagnostic>,
}

impl Diagnostics {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(
        &mut self,
        severity: Severity,
        code: &'static str,
        file: &str,
        line: Option<usize>,
        message: impl Into<String>,
    ) {
        self.items.push(Diagnostic { severity, code, file: file.to_owned(), line, message: message.into() });
    }

    pub fn extend(&mut self, other: Diagnostics) {
        self.items.extend(other.items);
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Diagnostic> {
        self.items.iter()
    }

    /// Returns the diagnostics sorted by file, line, and code.
    pub fn into_sorted(mut self) -> Vec<Diagnostic> {
        self.items.sort_by(|a, b| (&a.file, a.line, a.code).cmp(&(&b.file, b.line, b.code)));
        self.items.dedup();
        self.items
    }
}

/// A file-scoped handle that records diagnostics against one PHP file.
#[derive(Debug)]
pub struct FileDiagnostics<'a> {
    pub file: String,
    sink: &'a mut Diagnostics,
}

impl<'a> FileDiagnostics<'a> {
    pub fn new(file: impl Into<String>, sink: &'a mut Diagnostics) -> Self {
        Self { file: file.into(), sink }
    }

    pub fn info(&mut self, code: &'static str, line: Option<usize>, message: impl Into<String>) {
        self.sink.push(Severity::Info, code, &self.file, line, message);
    }

    pub fn todo(&mut self, code: &'static str, line: Option<usize>, message: impl Into<String>) {
        self.sink.push(Severity::Todo, code, &self.file, line, message);
    }

    pub fn unsupported(&mut self, code: &'static str, line: Option<usize>, message: impl Into<String>) {
        self.sink.push(Severity::Unsupported, code, &self.file, line, message);
    }

    pub fn error(&mut self, code: &'static str, line: Option<usize>, message: impl Into<String>) {
        self.sink.push(Severity::Error, code, &self.file, line, message);
    }
}

/// Formats a path relative to `root` with forward slashes, for stable output
/// on every platform.
pub fn display_path(root: &Path, path: &Path) -> String {
    let relative: PathBuf = path.strip_prefix(root).map_or_else(|_| path.to_path_buf(), Path::to_path_buf);
    relative.to_string_lossy().replace('\\', "/")
}
