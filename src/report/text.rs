//! Renders the report for the terminal.

use std::fmt::Write as _;

use anstyle::{AnsiColor, Style};

use super::{Coverage, Report};
use crate::codegen::FileStatus;
use crate::diagnostics::Severity;
use crate::project::Support;

const BOLD: Style = Style::new().bold();
const DIM: Style = Style::new().dimmed();
const GREEN: Style = AnsiColor::Green.on_default();
const YELLOW: Style = AnsiColor::Yellow.on_default();
const RED: Style = AnsiColor::Red.on_default();
const CYAN: Style = AnsiColor::Cyan.on_default();

/// Renders the report. `anstream` strips the styles when the output is not a
/// terminal or `NO_COLOR` is set.
pub fn render(report: &Report, verbose: bool) -> String {
    let mut out = String::new();
    let name = report.project.name.as_deref().unwrap_or("Laravel application");
    let _ = writeln!(out, "{BOLD}{name}{BOLD:#}");
    let mut facts = Vec::new();
    if let Some(laravel) = &report.project.laravel {
        facts.push(format!("Laravel {laravel}"));
    }
    if let Some(php) = &report.project.php {
        facts.push(format!("PHP {php}"));
    }
    facts.push(format!("{} PHP files", report.summary.php_files));
    let _ = writeln!(out, "{DIM}{}{DIM:#}\n", facts.join(" · "));

    let percent = report.summary.coverage_percent;
    let style = match percent {
        70.. => GREEN,
        40..70 => YELLOW,
        _ => RED,
    };
    let _ = writeln!(out, "Estimated automatic coverage: {style}{BOLD}{percent}%{BOLD:#}{style:#}  {}\n", bar(percent));

    let label_width = report.components.iter().map(|row| row.label.len()).max().unwrap_or(0);
    for row in &report.components {
        let (style, symbol) = match row.coverage {
            Coverage::Automatic => (GREEN, "✓"),
            Coverage::Partial | Coverage::Scaffolded => (YELLOW, "◐"),
            Coverage::Manual => (DIM, "·"),
            Coverage::Unsupported => (RED, "✗"),
        };
        let detail = match row.coverage {
            Coverage::Automatic | Coverage::Partial => format!("{}/{} clean", row.clean, row.files),
            _ => format!("{}", row.files),
        };
        let _ = writeln!(
            out,
            "  {style}{symbol}{style:#} {:<label_width$}  {:>10}  {style}{:<11}{style:#} {DIM}{}{DIM:#}",
            row.label,
            detail,
            row.coverage.label(),
            row.note
        );
    }

    let blocking: Vec<_> = report.blocking_packages().collect();
    let partial: Vec<_> =
        report.packages.iter().filter(|package| !package.dev && package.support == Support::Partial).collect();
    if !blocking.is_empty() || !partial.is_empty() {
        let _ = writeln!(out, "\n{BOLD}Packages{BOLD:#}");
        for package in blocking {
            let _ = writeln!(out, "  {RED}✗{RED:#} {:<32} {DIM}{}{DIM:#}", package.name, package.note);
        }
        for package in partial {
            let _ = writeln!(out, "  {YELLOW}◐{YELLOW:#} {:<32} {DIM}{}{DIM:#}", package.name, package.note);
        }
    }

    if report.frontend.inertia_pages > 0 || report.frontend.blade_views > 0 {
        let _ = writeln!(out, "\n{BOLD}Front end{BOLD:#}");
        if report.frontend.inertia_pages > 0 {
            let _ = writeln!(
                out,
                "  {GREEN}✓{GREEN:#} {} carry over as they are",
                super::count(report.frontend.inertia_pages, "Inertia page", "Inertia pages")
            );
        }
        if report.frontend.blade_views > 0 {
            let _ = writeln!(
                out,
                "  {DIM}·{DIM:#} {} to rewrite as MiniJinja templates",
                super::count(report.frontend.blade_views, "Blade view", "Blade views")
            );
        }
    }

    let summary = &report.summary;
    let _ = writeln!(
        out,
        "\n{} to port by hand, {} unsupported, {}.",
        summary.todos,
        summary.unsupported,
        super::count(summary.errors, "parse error", "parse errors")
    );

    if verbose {
        let _ = writeln!(out);
        for diagnostic in &report.diagnostics {
            let style = match diagnostic.severity {
                Severity::Info => CYAN,
                Severity::Todo => YELLOW,
                Severity::Unsupported | Severity::Error => RED,
            };
            let location = diagnostic.line.map(|line| format!(":{line}")).unwrap_or_default();
            let _ = writeln!(
                out,
                "{style}{:>11}{style:#} {}{location} {}",
                diagnostic.severity.label(),
                diagnostic.file,
                diagnostic.message
            );
        }
    } else if !report.diagnostics.is_empty() {
        let _ =
            writeln!(out, "{DIM}Run with --verbose to list each item, or --format markdown for a full report.{DIM:#}");
    }

    if !report.files.is_empty() {
        let count = |status: FileStatus| report.files.iter().filter(|file| file.status == status).count();
        let _ = writeln!(
            out,
            "\n{BOLD}Files{BOLD:#}: {GREEN}{} created{GREEN:#}, {} updated, {} overwritten, {} unchanged, {YELLOW}{} skipped{YELLOW:#}",
            count(FileStatus::Created),
            count(FileStatus::Updated),
            count(FileStatus::Overwritten),
            count(FileStatus::Unchanged),
            count(FileStatus::Skipped)
        );
        for file in report.files.iter().filter(|file| file.status == FileStatus::Skipped) {
            let _ = writeln!(
                out,
                "  {YELLOW}skipped{YELLOW:#} {} {DIM}(already exists; use --force to overwrite){DIM:#}",
                file.path
            );
        }
    }
    out
}

fn bar(percent: u8) -> String {
    let filled = usize::from(percent) / 5;
    format!("{GREEN}{}{GREEN:#}{DIM}{}{DIM:#}", "█".repeat(filled), "░".repeat(20 - filled))
}
