//! Renders the report as Markdown, for `LARA2RUST_REPORT.md` and `--format markdown`.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use super::{Coverage, Report};
use crate::diagnostics::Severity;
use crate::project::Support;

pub fn render(report: &Report) -> String {
    let mut out = String::new();
    let name = report.project.name.as_deref().unwrap_or("Laravel application");
    let _ = writeln!(out, "# Porting report: {name}\n");
    let mut facts = Vec::new();
    if let Some(laravel) = &report.project.laravel {
        facts.push(format!("Laravel {laravel}"));
    }
    if let Some(php) = &report.project.php {
        facts.push(format!("PHP {php}"));
    }
    facts.push(format!("target: {}", report.target));
    facts.push(format!("lara2rust {}", report.tool_version));
    let _ = writeln!(out, "{}\n", facts.join(" · "));

    summary(&mut out, report);
    components(&mut out, report);
    packages(&mut out, report);
    frontend(&mut out, report);
    route_names(&mut out, report);
    diagnostics(&mut out, report);
    next_steps(&mut out, report);
    out.trim_end().to_owned() + "\n"
}

fn summary(out: &mut String, report: &Report) {
    let summary = &report.summary;
    let _ = writeln!(out, "## Summary\n");
    let _ = writeln!(
        out,
        "lara2rust converts an estimated **{}%** of the {} PHP files it found. The rest is listed below.\n",
        summary.coverage_percent, summary.php_files
    );
    let _ = writeln!(out, "| | |\n|---|---|");
    let _ = writeln!(out, "| Generated Rust files | {} |", summary.generated_files);
    let _ = writeln!(out, "| Items to port by hand | {} |", summary.todos);
    let _ = writeln!(out, "| Features with no equivalent | {} |", summary.unsupported);
    let _ = writeln!(out, "| Files that failed to parse | {} |\n", summary.errors);
    let blocking: Vec<_> = report.blocking_packages().map(|package| format!("`{}`", package.name)).collect();
    if !blocking.is_empty() {
        let _ = writeln!(
            out,
            "> [!WARNING]\n> These packages have no Laravel for Rust equivalent: {}.\n",
            blocking.join(", ")
        );
    }
}

fn components(out: &mut String, report: &Report) {
    let _ = writeln!(out, "## Components\n");
    let _ = writeln!(out, "| Component | Files | Converted cleanly | Coverage | Notes |\n|---|---:|---:|---|---|");
    for row in &report.components {
        let clean = if matches!(row.coverage, Coverage::Automatic | Coverage::Partial) {
            row.clean.to_string()
        } else {
            "–".to_owned()
        };
        let _ =
            writeln!(out, "| {} | {} | {} | {} | {} |", row.label, row.files, clean, row.coverage.label(), row.note);
    }
    out.push('\n');
}

fn packages(out: &mut String, report: &Report) {
    let runtime: Vec<_> =
        report.packages.iter().filter(|package| !package.dev && package.support != Support::DevTool).collect();
    if runtime.is_empty() {
        return;
    }
    let _ = writeln!(out, "## Composer packages\n");
    let _ = writeln!(out, "| Package | Version | Laravel for Rust | Notes |\n|---|---|---|---|");
    for package in runtime {
        let _ = writeln!(
            out,
            "| `{}` | {} | {} | {} |",
            package.name,
            package.version,
            package.support.label(),
            package.note
        );
    }
    let dev = report.packages.iter().filter(|package| package.dev || package.support == Support::DevTool).count();
    if dev > 0 {
        let _ = writeln!(
            out,
            "\n{} PHP tooling and not needed after the port.",
            if dev == 1 { "1 development package is".to_owned() } else { format!("{dev} development packages are") }
        );
    }
    out.push('\n');
}

fn frontend(out: &mut String, report: &Report) {
    let frontend = &report.frontend;
    if frontend.inertia_pages == 0 && frontend.blade_views == 0 && report.tests == 0 {
        return;
    }
    let _ = writeln!(out, "## Front end and tests\n");
    if frontend.inertia_pages > 0 {
        let _ = writeln!(
            out,
            "- **{}** carry over: Laravel for Rust renders Inertia pages, so move them to `resources/js/pages/`.",
            super::count(frontend.inertia_pages, "Inertia page", "Inertia pages")
        );
    }
    if frontend.blade_views > 0 {
        let _ = writeln!(
            out,
            "- **{}** to rewrite as MiniJinja templates (`resources/views/*.html`) or Inertia pages.",
            super::count(frontend.blade_views, "Blade view", "Blade views")
        );
    }
    if report.tests > 0 {
        let _ = writeln!(
            out,
            "- **{}** to rewrite as Rust tests (`cargo test`).",
            super::count(report.tests, "PHP test file", "PHP test files")
        );
    }
    out.push('\n');
}

fn route_names(out: &mut String, report: &Report) {
    if report.route_names.is_empty() {
        return;
    }
    let _ = writeln!(out, "## Route names\n");
    let _ = writeln!(
        out,
        "Laravel for Rust identifies routes by their handlers. Replace `route('name', ...)` with `route!(handler, ...)` and `to_route('name')` with `redirect!(handler, ...)`:\n"
    );
    let _ = writeln!(out, "| PHP route name | Rust handler |\n|---|---|");
    for name in &report.route_names {
        let _ = writeln!(out, "| `{}` | `{}` |", name.name, name.handler);
    }
    out.push('\n');
}

fn diagnostics(out: &mut String, report: &Report) {
    let relevant: Vec<_> =
        report.diagnostics.iter().filter(|diagnostic| diagnostic.severity != Severity::Info).collect();
    let notes: Vec<_> = report.diagnostics.iter().filter(|diagnostic| diagnostic.severity == Severity::Info).collect();
    if relevant.is_empty() && notes.is_empty() {
        return;
    }
    let _ = writeln!(out, "## To port by hand\n");
    if relevant.is_empty() {
        let _ = writeln!(out, "Nothing. Every converted file translated cleanly.\n");
    } else {
        let _ =
            writeln!(out, "Each item has a matching `TODO(lara2rust)` comment or `todo!()` in the generated code.\n");
        let mut by_file: BTreeMap<&str, Vec<_>> = BTreeMap::new();
        for diagnostic in relevant {
            by_file.entry(diagnostic.file.as_str()).or_default().push(diagnostic);
        }
        for (file, items) in by_file {
            let _ = writeln!(out, "### `{file}`\n");
            for item in items {
                let location = item.line.map(|line| format!("line {line}: ")).unwrap_or_default();
                let _ = writeln!(out, "- **{}** {location}{} `{}`", item.severity, item.message, item.code);
            }
            out.push('\n');
        }
    }
    if !notes.is_empty() {
        let _ = writeln!(
            out,
            "<details>\n<summary>{} about changes in behavior</summary>\n",
            super::count(notes.len(), "note", "notes")
        );
        for note in notes {
            let location = note.line.map(|line| format!(":{line}")).unwrap_or_default();
            let _ = writeln!(out, "- `{}{location}`: {}", note.file, note.message);
        }
        let _ = writeln!(out, "\n</details>\n");
    }
}

/// From about this many models, their relationships need a higher `recursion_limit`.
const LARGE_MODEL_COUNT: usize = 40;

fn next_steps(out: &mut String, report: &Report) {
    let _ = writeln!(out, "## Next steps\n");
    let mut steps = Vec::new();
    if report.files.is_empty() {
        steps.push("Create a Laravel for Rust application with `laravel new my-app --rust`.".to_owned());
        steps.push("Generate the code into it with `lara2rust convert <php-app> --into my-app`.".to_owned());
    } else {
        let skipped: Vec<String> = report
            .files
            .iter()
            .filter(|file| file.status == crate::codegen::FileStatus::Skipped)
            .map(|file| format!("`{}`", file.path))
            .collect();
        if !skipped.is_empty() {
            steps.push(format!(
                "These files already existed and were skipped: {}. To merge them by hand, convert into an empty directory to see the generated versions, or run again with `--force` to overwrite them.",
                skipped.join(", ")
            ));
        }
    }
    let models =
        report.components.iter().find(|row| row.kind == crate::project::FileKind::Model).map_or(0, |row| row.files);
    if models >= LARGE_MODEL_COUNT {
        steps.push(format!(
            "Add `#![recursion_limit = \"512\"]` at the top of `src/lib.rs`: with {models} related models, checking that they are `Send` exceeds the compiler's default limit."
        ));
    }
    steps.push("Run `cargo check`, and fix what the compiler reports.".to_owned());
    steps.push("Search for `TODO(lara2rust)` and `todo!(` and port each item.".to_owned());
    steps.push(
        "Run `laravel migrate:fresh` against a development database and compare the schema with the PHP application's."
            .to_owned(),
    );
    for (index, step) in steps.iter().enumerate() {
        let _ = writeln!(out, "{}. {step}", index + 1);
    }
}
