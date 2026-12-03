//! The migration report: what a project contains, what lara2rust converts, and
//! what is left to port by hand.

mod markdown;
mod text;

use std::collections::BTreeMap;

use serde::Serialize;

pub use markdown::render as render_markdown;
pub use text::render as render_text;

use crate::codegen::WrittenFile;
use crate::convert::{Conversion, RouteName};
use crate::diagnostics::{Diagnostic, Severity};
use crate::project::{FileKind, FrontendSummary, Project, Support, classify_package};

/// How much of a component lara2rust handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Coverage {
    /// Converted with nothing left to port.
    Automatic,
    /// Converted, with TODOs left in the generated code.
    Partial,
    /// Structure generated; the logic must be ported by hand.
    Scaffolded,
    /// Not converted.
    Manual,
    /// No equivalent exists in Laravel for Rust.
    Unsupported,
}

impl Coverage {
    pub fn label(self) -> &'static str {
        match self {
            Self::Automatic => "automatic",
            Self::Partial => "partial",
            Self::Scaffolded => "scaffolded",
            Self::Manual => "manual",
            Self::Unsupported => "unsupported",
        }
    }
}

/// One kind of file and how far it converts.
#[derive(Debug, Clone, Serialize)]
pub struct ComponentRow {
    pub kind: FileKind,
    pub label: &'static str,
    pub files: usize,
    /// Files converted with no TODOs.
    pub clean: usize,
    pub coverage: Coverage,
    pub note: &'static str,
}

/// A Composer package and its Laravel for Rust counterpart.
#[derive(Debug, Clone, Serialize)]
pub struct PackageRow {
    pub name: String,
    pub version: String,
    pub dev: bool,
    pub support: Support,
    pub note: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectInfo {
    pub name: Option<String>,
    pub laravel: Option<String>,
    pub php: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    /// An estimate of the share of the PHP code lara2rust converts, from 0 to 100.
    pub coverage_percent: u8,
    pub php_files: usize,
    pub generated_files: usize,
    pub todos: usize,
    pub unsupported: usize,
    pub errors: usize,
}

/// Everything `analyze` and `convert` report.
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub tool_version: &'static str,
    pub target: &'static str,
    pub project: ProjectInfo,
    pub summary: Summary,
    pub components: Vec<ComponentRow>,
    pub packages: Vec<PackageRow>,
    pub frontend: FrontendSummary,
    pub tests: usize,
    pub route_names: Vec<RouteName>,
    pub diagnostics: Vec<Diagnostic>,
    /// The files written, for `convert`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<WrittenFile>,
}

/// `1 Blade view`, `2 Blade views`.
pub(crate) fn count(n: usize, singular: &str, plural: &str) -> String {
    format!("{n} {}", if n == 1 { singular } else { plural })
}

/// The Laravel for Rust version the generated code targets.
pub const TARGET: &str = "laravel-rust 0.1";

/// What happens to each kind of file, and how much it counts towards coverage.
fn component_policy(kind: FileKind) -> (Option<f64>, Coverage, &'static str) {
    match kind {
        FileKind::Migration => (Some(1.0), Coverage::Automatic, "Schema builder migrations; `down()` is dropped."),
        FileKind::Model => (Some(1.0), Coverage::Automatic, "Typed `#[model]` structs with relationships."),
        FileKind::FormRequest => {
            (Some(1.0), Coverage::Automatic, "`#[laravel::input]` structs with `#[validate]` rules.")
        }
        FileKind::Routes => (Some(1.0), Coverage::Automatic, "Route files; route names become handler links."),
        FileKind::Controller => {
            (Some(0.25), Coverage::Scaffolded, "Typed handler signatures; bodies are quoted for porting.")
        }
        FileKind::Livewire => (None, Coverage::Unsupported, "No Livewire equivalent; rebuild as Inertia pages."),
        FileKind::Filament => (None, Coverage::Unsupported, "No Filament equivalent."),
        FileKind::Middleware => (None, Coverage::Manual, "Rewrite as `#[middleware]` functions."),
        FileKind::Job => (None, Coverage::Manual, "Rewrite as queued jobs (see the queues guide)."),
        FileKind::Mail => (None, Coverage::Manual, "Rewrite as mailable structs."),
        FileKind::Notification => (None, Coverage::Manual, "Rewrite with `laravel::notification`."),
        FileKind::Event => (None, Coverage::Manual, "Rewrite as event structs."),
        FileKind::Listener => (None, Coverage::Manual, "Rewrite as `#[listener]` functions."),
        FileKind::Policy => (None, Coverage::Manual, "Rewrite as policies (see the authorization guide)."),
        FileKind::Command => (None, Coverage::Manual, "Rewrite as console commands."),
        FileKind::ConsoleRoutes => {
            (None, Coverage::Manual, "Move closures to commands and the schedule to `src/console/mod.rs`.")
        }
        FileKind::BroadcastChannels => {
            (None, Coverage::Manual, "Move channel authorization to `src/routes/channels.rs`.")
        }
        FileKind::Provider => (
            None,
            Coverage::Manual,
            "Register services with `#[singleton]` or `#[bind]`; most providers are unnecessary.",
        ),
        FileKind::Seeder => (None, Coverage::Manual, "Rewrite as seeders."),
        FileKind::Factory => (None, Coverage::Manual, "Rewrite as factories."),
        FileKind::Config => (None, Coverage::Manual, "Most settings move to `.env`; others to `src/config`."),
        FileKind::Other => (None, Coverage::Manual, "Application code to port by hand."),
    }
}

impl Report {
    pub fn build(project: &Project, conversion: &Conversion, files: Vec<WrittenFile>) -> Self {
        let mut issues_by_file: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
        for diagnostic in &conversion.diagnostics {
            let entry = issues_by_file.entry(diagnostic.file.as_str()).or_default();
            match diagnostic.severity {
                Severity::Info => {}
                Severity::Todo | Severity::Unsupported => entry.0 += 1,
                Severity::Error => entry.1 += 1,
            }
        }

        let mut counts: BTreeMap<FileKind, (usize, usize)> = BTreeMap::new();
        let mut score = 0.0;
        for file in &project.files {
            let (weight, _, _) = component_policy(file.kind);
            let (todos, errors) = issues_by_file.get(file.relative.as_str()).copied().unwrap_or_default();
            let entry = counts.entry(file.kind).or_default();
            entry.0 += 1;
            let converted = conversion.converted.contains(&file.relative);
            if converted && todos == 0 && errors == 0 {
                entry.1 += 1;
            }
            if let (Some(weight), true) = (weight, converted) {
                score += match (todos, errors) {
                    (_, 1..) => 0.0,
                    (0, 0) => weight,
                    _ => weight * 0.6,
                };
            }
        }

        let components = counts
            .iter()
            .map(|(&kind, &(files, clean))| {
                let (weight, mut coverage, note) = component_policy(kind);
                if weight.is_some() && coverage == Coverage::Automatic && clean < files {
                    coverage = Coverage::Partial;
                }
                let converted = project.files_of(kind).any(|file| conversion.converted.contains(&file.relative));
                if weight.is_some() && !converted {
                    coverage = Coverage::Manual;
                }
                ComponentRow { kind, label: kind.label(), files, clean, coverage, note }
            })
            .collect();

        let mut packages: Vec<PackageRow> = project
            .composer
            .dependencies
            .iter()
            .map(|dependency| {
                let support = classify_package(&dependency.name);
                PackageRow {
                    name: dependency.name.clone(),
                    version: dependency.locked.clone().unwrap_or_else(|| dependency.constraint.clone()),
                    dev: dependency.dev,
                    support: support.support,
                    note: support.note,
                }
            })
            .collect();
        packages.sort_by(|a, b| (a.dev, a.support, &a.name).cmp(&(b.dev, b.support, &b.name)));

        let php_files = project.files.len();
        let count = |severity: Severity| {
            conversion.diagnostics.iter().filter(|diagnostic| diagnostic.severity == severity).count()
        };
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)]
        let coverage_percent =
            if php_files == 0 { 0 } else { ((score / php_files as f64) * 100.0).round().clamp(0.0, 100.0) as u8 };

        Self {
            tool_version: env!("CARGO_PKG_VERSION"),
            target: TARGET,
            project: ProjectInfo {
                name: project.composer.name.clone(),
                laravel: project.composer.laravel_version(),
                php: project.composer.php.clone(),
            },
            summary: Summary {
                coverage_percent,
                php_files,
                generated_files: conversion.output.len(),
                todos: count(Severity::Todo),
                unsupported: count(Severity::Unsupported),
                errors: count(Severity::Error),
            },
            components,
            packages,
            frontend: project.frontend,
            tests: project.test_files,
            route_names: conversion.routes.names.clone(),
            diagnostics: conversion.diagnostics.clone(),
            files,
        }
    }

    /// Packages a project still needs a plan for.
    pub fn blocking_packages(&self) -> impl Iterator<Item = &PackageRow> {
        self.packages.iter().filter(|package| !package.dev && package.support == Support::Missing)
    }
}
