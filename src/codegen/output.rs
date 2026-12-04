//! The set of files a conversion produces, and writing them to disk.
//!
//! Generated files are meant to be layered onto a fresh Laravel for Rust
//! application (`laravel new my-app --rust`). That application already has
//! files such as `src/models/mod.rs`, so module declarations are *merged* into
//! existing files rather than overwriting them, and other existing files are
//! skipped unless `--force` is given.

use std::collections::BTreeMap;
use std::path::Path;
use std::{error, fmt, fs, io};

use serde::Serialize;

/// A generated file, keyed by its path relative to the output directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputFile {
    /// A whole file.
    Source { contents: String, origin: Option<String> },
    /// Lines that must appear in the file, such as `pub mod posts;`. Missing
    /// lines are appended, and the file is created if needed.
    Lines(Vec<String>),
}

/// What happened to a file when the output was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FileStatus {
    Created,
    Overwritten,
    Updated,
    Unchanged,
    /// The file already existed and `--force` was not given.
    Skipped,
}

impl FileStatus {
    /// Whether writing a file with this status changes what is on disk.
    pub fn changes_disk(self) -> bool {
        matches!(self, Self::Created | Self::Overwritten | Self::Updated)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Overwritten => "overwritten",
            Self::Updated => "updated",
            Self::Unchanged => "unchanged",
            Self::Skipped => "skipped",
        }
    }
}

/// A file as written (or as it would be written, in a dry run).
#[derive(Debug, Clone, Serialize)]
pub struct WrittenFile {
    pub path: String,
    pub status: FileStatus,
    /// The PHP file the Rust file was generated from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

/// A file that could not be written, and the files written before it.
#[derive(Debug)]
pub struct WriteError {
    /// The file that failed, relative to the output directory.
    pub path: String,
    /// The files handled before the failure; some of them may be on disk.
    pub written: Vec<WrittenFile>,
    pub source: io::Error,
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "cannot write {}", self.path)
    }
}

impl error::Error for WriteError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        Some(&self.source)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct WriteOptions {
    /// Overwrite existing files instead of skipping them.
    pub force: bool,
    /// Compute statuses without touching the disk.
    pub dry_run: bool,
}

/// Every file a conversion generates.
#[derive(Debug, Default)]
pub struct OutputTree {
    files: BTreeMap<String, OutputFile>,
}

impl OutputTree {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a whole file generated from the PHP file `origin`. Lines already
    /// required in the same file, such as `pub mod comments;` in a parent
    /// handler module, are kept.
    pub fn source(&mut self, path: impl Into<String>, contents: String, origin: Option<&str>) {
        let path = path.into();
        let pending = match self.files.remove(&path) {
            Some(OutputFile::Lines(lines)) => lines,
            _ => Vec::new(),
        };
        self.files.insert(path.clone(), OutputFile::Source { contents, origin: origin.map(str::to_owned) });
        for line in pending {
            self.ensure_line(path.clone(), line);
        }
    }

    /// Requires `line` to appear in the file at `path`.
    pub fn ensure_line(&mut self, path: impl Into<String>, line: impl Into<String>) {
        let line = line.into();
        let entry = self.files.entry(path.into()).or_insert_with(|| OutputFile::Lines(Vec::new()));
        match entry {
            OutputFile::Lines(lines) => {
                if !lines.contains(&line) {
                    lines.push(line);
                }
            }
            OutputFile::Source { contents, .. } => {
                if !contents.lines().any(|existing| existing.trim() == line.trim()) {
                    contents.push_str(&line);
                    contents.push('\n');
                }
            }
        }
    }

    /// Declares a module and re-exports one of its items, as Laravel for Rust
    /// applications do in `src/models/mod.rs`.
    pub fn ensure_module(&mut self, mod_file: &str, module: &str, reexport: Option<&str>, public: bool) {
        let visibility = if public { "pub " } else { "" };
        self.ensure_line(mod_file, format!("{visibility}mod {module};"));
        if let Some(item) = reexport {
            self.ensure_line(mod_file, format!("pub use {module}::{item};"));
        }
    }

    pub fn get(&self, path: &str) -> Option<&OutputFile> {
        self.files.get(path)
    }

    pub fn contains(&self, path: &str) -> bool {
        self.files.contains_key(path)
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &OutputFile)> {
        self.files.iter()
    }

    /// The contents a file would have if written into an empty directory.
    pub fn render(&self, path: &str) -> Option<String> {
        self.files.get(path).map(|file| match file {
            OutputFile::Source { contents, .. } => contents.clone(),
            OutputFile::Lines(lines) => merge_lines("", lines),
        })
    }

    /// Writes every file under `root`. On failure, the error names the file
    /// and lists the files handled before it.
    pub fn write(&self, root: &Path, options: WriteOptions) -> Result<Vec<WrittenFile>, WriteError> {
        let mut written = Vec::with_capacity(self.files.len());
        for (relative, file) in &self.files {
            match write_file(&root.join(relative), file, options) {
                Ok((status, origin)) => written.push(WrittenFile { path: relative.clone(), status, origin }),
                Err(source) => return Err(WriteError { path: relative.clone(), written, source }),
            }
        }
        Ok(written)
    }
}

fn write_file(path: &Path, file: &OutputFile, options: WriteOptions) -> io::Result<(FileStatus, Option<String>)> {
    let existing = match fs::read_to_string(path) {
        Ok(contents) => Some(contents),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let (status, contents, origin) = match file {
        OutputFile::Source { contents, origin } => {
            let status = match &existing {
                None => FileStatus::Created,
                Some(current) if current == contents => FileStatus::Unchanged,
                Some(_) if options.force => FileStatus::Overwritten,
                Some(_) => FileStatus::Skipped,
            };
            (status, contents.clone(), origin.clone())
        }
        OutputFile::Lines(lines) => {
            let current = existing.as_deref().unwrap_or_default();
            let merged = merge_lines(current, lines);
            let status = match &existing {
                None => FileStatus::Created,
                Some(current) if *current == merged => FileStatus::Unchanged,
                Some(_) => FileStatus::Updated,
            };
            (status, merged, None)
        }
    };
    if !options.dry_run && status.changes_disk() {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, contents)?;
    }
    Ok((status, origin))
}

/// Appends the lines missing from `current`, keeping its existing content.
fn merge_lines(current: &str, lines: &[String]) -> String {
    let mut merged = current.to_owned();
    for line in lines {
        if merged.lines().any(|existing| existing.trim() == line.trim()) {
            continue;
        }
        if !merged.is_empty() && !merged.ends_with('\n') {
            merged.push('\n');
        }
        merged.push_str(line);
        merged.push('\n');
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_module_declarations_into_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("src/models")).unwrap();
        fs::write(dir.path().join("src/models/mod.rs"), "mod user;\npub use user::User;\n").unwrap();

        let mut tree = OutputTree::new();
        tree.ensure_module("src/models/mod.rs", "user", Some("User"), false);
        tree.ensure_module("src/models/mod.rs", "post", Some("Post"), false);
        tree.source("src/models/user.rs", "// new user\n".into(), Some("app/Models/User.php"));

        let written = tree.write(dir.path(), WriteOptions::default()).unwrap();
        let status = |path: &str| written.iter().find(|file| file.path == path).unwrap().status;
        assert_eq!(status("src/models/mod.rs"), FileStatus::Updated);
        assert_eq!(status("src/models/user.rs"), FileStatus::Created);
        assert_eq!(
            fs::read_to_string(dir.path().join("src/models/mod.rs")).unwrap(),
            "mod user;\npub use user::User;\nmod post;\npub use post::Post;\n"
        );

        fs::write(dir.path().join("src/models/user.rs"), "// hand written\n").unwrap();
        let written = tree.write(dir.path(), WriteOptions::default()).unwrap();
        assert_eq!(written.iter().find(|file| file.path == "src/models/user.rs").unwrap().status, FileStatus::Skipped);
        assert_eq!(fs::read_to_string(dir.path().join("src/models/user.rs")).unwrap(), "// hand written\n");
    }

    #[test]
    fn dry_runs_do_not_touch_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        let mut tree = OutputTree::new();
        tree.source("a.rs", "fn a() {}\n".into(), None);
        let written = tree.write(dir.path(), WriteOptions { force: false, dry_run: true }).unwrap();
        assert_eq!(written[0].status, FileStatus::Created);
        assert!(!dir.path().join("a.rs").exists());
    }

    #[test]
    fn write_errors_name_the_file_and_keep_what_was_written() {
        let dir = tempfile::tempdir().unwrap();
        // A file where the generator needs a directory.
        fs::write(dir.path().join("b"), "").unwrap();
        let mut tree = OutputTree::new();
        tree.source("a.rs", "fn a() {}\n".into(), None);
        tree.source("b/c.rs", "fn c() {}\n".into(), None);
        let error = tree.write(dir.path(), WriteOptions::default()).unwrap_err();
        assert_eq!(error.path, "b/c.rs");
        assert_eq!(error.to_string(), "cannot write b/c.rs");
        assert_eq!(error.written.len(), 1);
        assert_eq!(error.written[0].path, "a.rs");
        assert_eq!(error.written[0].status, FileStatus::Created);
    }
}
