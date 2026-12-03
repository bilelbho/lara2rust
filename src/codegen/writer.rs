//! A small builder for readable Rust source files.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use crate::php::Expr;

/// Builds a Rust source file line by line, with indentation, `use`
/// declarations collected as the body is written, and `TODO` comments.
#[derive(Debug, Default)]
pub struct RustWriter {
    header: Vec<String>,
    inner_attributes: Vec<String>,
    imports: BTreeSet<String>,
    crate_imports: BTreeSet<String>,
    body: String,
    indent: usize,
}

/// The marker every generated TODO comment starts with, so they are easy to
/// find with a search.
pub const TODO: &str = "TODO(lara2rust)";

impl RustWriter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a `//!` line to the module documentation at the top of the file.
    pub fn doc(&mut self, line: impl Into<String>) -> &mut Self {
        self.header.push(line.into());
        self
    }

    /// Adds an inner attribute such as `#![allow(unused_variables)]`.
    pub fn inner_attribute(&mut self, attribute: impl Into<String>) -> &mut Self {
        self.inner_attributes.push(attribute.into());
        self
    }

    /// Adds `use <path>;`. Paths under `crate::` are grouped after the others.
    pub fn import(&mut self, path: impl Into<String>) -> &mut Self {
        let path = path.into();
        if path.starts_with("crate::") {
            self.crate_imports.insert(path);
        } else {
            self.imports.insert(path);
        }
        self
    }

    /// Writes one line at the current indentation.
    pub fn line(&mut self, text: impl AsRef<str>) -> &mut Self {
        let text = text.as_ref();
        if text.is_empty() {
            self.body.push('\n');
        } else {
            for _ in 0..self.indent {
                self.body.push_str("    ");
            }
            self.body.push_str(text);
            self.body.push('\n');
        }
        self
    }

    pub fn blank(&mut self) -> &mut Self {
        if !self.body.is_empty() && !self.body.ends_with("\n\n") && !self.body.ends_with("{\n") {
            self.body.push('\n');
        }
        self
    }

    pub fn indent(&mut self) -> &mut Self {
        self.indent += 1;
        self
    }

    pub fn dedent(&mut self) -> &mut Self {
        self.indent = self.indent.saturating_sub(1);
        self
    }

    /// Writes `open`, runs `body` one level deeper, then writes `close`.
    pub fn block(&mut self, open: impl AsRef<str>, close: &str, body: impl FnOnce(&mut Self)) -> &mut Self {
        self.line(open);
        self.indent();
        body(self);
        self.dedent();
        self.line(close);
        self
    }

    /// Writes a `// TODO(lara2rust): ...` comment.
    pub fn todo(&mut self, message: impl AsRef<str>) -> &mut Self {
        let message = message.as_ref();
        let mut lines = message.lines();
        if let Some(first) = lines.next() {
            self.line(format!("// {TODO}: {first}"));
        }
        for rest in lines {
            self.line(format!("// {rest}"));
        }
        self
    }

    /// Writes `code` as a commented-out block, prefixed by a label line.
    pub fn quote(&mut self, label: &str, code: &str) -> &mut Self {
        if !label.is_empty() {
            self.line(format!("// {label}"));
        }
        for line in code.lines() {
            if line.trim().is_empty() {
                self.line("//");
            } else {
                self.line(format!("//     {line}"));
            }
        }
        self
    }

    /// Finishes the file.
    pub fn finish(&self) -> String {
        let mut out = String::new();
        for line in &self.header {
            if line.is_empty() {
                out.push_str("//!\n");
            } else {
                let _ = writeln!(out, "//! {line}");
            }
        }
        if !self.header.is_empty() {
            out.push('\n');
        }
        for attribute in &self.inner_attributes {
            let _ = writeln!(out, "{attribute}");
        }
        if !self.inner_attributes.is_empty() {
            out.push('\n');
        }
        for import in group_imports(&self.imports) {
            let _ = writeln!(out, "use {import};");
        }
        if !self.imports.is_empty() && !self.crate_imports.is_empty() {
            out.push('\n');
        }
        for import in group_imports(&self.crate_imports) {
            let _ = writeln!(out, "use {import};");
        }
        if !self.imports.is_empty() || !self.crate_imports.is_empty() {
            out.push('\n');
        }
        out.push_str(self.body.trim_end_matches('\n'));
        out.push('\n');
        out
    }
}

/// Merges imports that share a parent module, as rustfmt's style would:
/// `a::B` and `a::c` become `a::{B, c}`. Glob and already-grouped imports are
/// kept as they are.
fn group_imports(imports: &BTreeSet<String>) -> Vec<String> {
    let mut groups: std::collections::BTreeMap<&str, BTreeSet<&str>> = std::collections::BTreeMap::new();
    let mut standalone = Vec::new();
    for import in imports {
        match import.rsplit_once("::") {
            Some((parent, leaf)) if !leaf.contains(['{', '*']) && !parent.contains('{') => {
                groups.entry(parent).or_default().insert(leaf);
            }
            _ => standalone.push(import.clone()),
        }
    }
    // A grouped import such as `a::{B, c}` absorbs plain `a::D` imports.
    let mut merged = Vec::new();
    for import in standalone {
        if let Some((parent, list)) = import.split_once("::{")
            && let Some(extra) = groups.remove(parent)
        {
            let mut items: BTreeSet<String> = list.trim_end_matches('}').split(", ").map(str::to_owned).collect();
            items.extend(extra.into_iter().map(str::to_owned));
            merged.push(format!("{parent}::{{{}}}", items.into_iter().collect::<Vec<_>>().join(", ")));
        } else {
            merged.push(import);
        }
    }
    for (parent, leaves) in groups {
        merged.push(match leaves.len() {
            1 => format!("{parent}::{}", leaves.first().expect("one leaf")),
            _ => format!("{parent}::{{{}}}", leaves.into_iter().collect::<Vec<_>>().join(", ")),
        });
    }
    merged.sort();
    merged
}

/// A Rust string literal, using a raw string when that reads better.
pub fn string_literal(value: &str) -> String {
    let needs_escape = value.contains('"') || value.contains('\\');
    if needs_escape && !value.contains("\"#") { format!("r#\"{value}\"#") } else { format!("{value:?}") }
}

/// A Rust array of string literals: `["a", "b"]`.
pub fn string_array(values: &[String]) -> String {
    let items: Vec<String> = values.iter().map(|value| string_literal(value)).collect();
    format!("[{}]", items.join(", "))
}

/// The arguments for a method that takes one column or a list of columns:
/// `"email"` for one, `["team_id", "email"]` for several.
pub fn columns_arg(columns: &[String]) -> String {
    match columns {
        [single] => string_literal(single),
        _ => string_array(columns),
    }
}

/// A PHP scalar as a Rust literal, if it is one.
pub fn scalar_literal(expr: &Expr) -> Option<String> {
    match expr {
        Expr::String(value) => Some(string_literal(value)),
        Expr::Int(value) => Some(value.to_string()),
        Expr::Float(value) => {
            let text = value.to_string();
            Some(if text.contains('.') || text.contains('e') { text } else { format!("{text}.0") })
        }
        Expr::Bool(value) => Some(value.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_files_with_imports_and_indentation() {
        let mut writer = RustWriter::new();
        writer.doc("Generated.");
        writer.import("crate::models::Post").import("laravel::prelude::*");
        writer.block("pub fn routes(route: &mut Router) {", "}", |w| {
            w.todo("check this\nsecond line");
            w.line("route.get(\"/\", home::show);");
        });
        assert_eq!(
            writer.finish(),
            "//! Generated.\n\nuse laravel::prelude::*;\n\nuse crate::models::Post;\n\npub fn routes(route: &mut Router) {\n    // TODO(lara2rust): check this\n    // second line\n    route.get(\"/\", home::show);\n}\n"
        );
    }

    #[test]
    fn formats_literals() {
        assert_eq!(string_literal("plain"), "\"plain\"");
        assert_eq!(string_literal(r"\A[a-z]+\z"), r##"r#"\A[a-z]+\z"#"##);
        assert_eq!(scalar_literal(&Expr::Float(2.0)).as_deref(), Some("2.0"));
        assert_eq!(columns_arg(&["a".into(), "b".into()]), "[\"a\", \"b\"]");
    }
}
