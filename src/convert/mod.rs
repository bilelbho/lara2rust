//! Converting a Laravel project into Laravel for Rust source files.
//!
//! [`convert`] runs every converter in dependency order:
//!
//! 1. Migrations, which also rebuild the [`Schema`].
//! 2. The [`Registry`] of Rust names for models, requests, and controllers.
//! 3. Models, typed from the schema.
//! 4. Form requests, typed from their rules and the schema.
//! 5. Route files, which also record which handlers they call.
//! 6. Handler modules, for the controllers and route closures.

pub mod handlers;
pub mod migrations;
pub mod models;
pub mod registry;
pub mod relation_graph;
pub mod requests;
pub mod routes;
pub mod validation;

use std::collections::BTreeSet;
use std::fmt;

use serde::Serialize;

use crate::codegen::OutputTree;
use crate::convert::relation_graph::RelationCycles;
use crate::diagnostics::{Diagnostic, Diagnostics, FileDiagnostics};
use crate::project::{FileKind, Project};
use crate::schema::Schema;

pub use registry::Registry;
pub use routes::{RouteName, RouteTable};

/// A part of the application lara2rust can generate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Component {
    Migrations,
    Models,
    Requests,
    Routes,
    Handlers,
}

impl Component {
    pub const ALL: [Self; 5] = [Self::Migrations, Self::Models, Self::Requests, Self::Routes, Self::Handlers];
}

impl fmt::Display for Component {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Migrations => "migrations",
            Self::Models => "models",
            Self::Requests => "requests",
            Self::Routes => "routes",
            Self::Handlers => "handlers",
        })
    }
}

/// Which components to generate.
#[derive(Debug, Clone)]
pub struct Options {
    pub components: BTreeSet<Component>,
}

impl Default for Options {
    fn default() -> Self {
        Self { components: Component::ALL.into_iter().collect() }
    }
}

impl Options {
    fn wants(&self, component: Component) -> bool {
        self.components.contains(&component)
    }
}

/// The result of converting a project.
#[derive(Debug)]
pub struct Conversion {
    pub output: OutputTree,
    pub diagnostics: Vec<Diagnostic>,
    pub schema: Schema,
    pub routes: RouteTable,
    /// The PHP files that produced Rust code, by path.
    pub converted: BTreeSet<String>,
}

/// Converts a loaded project.
pub fn convert(project: &Project, options: &Options) -> Conversion {
    let mut sink = Diagnostics::new();
    let mut output = OutputTree::new();
    let mut scratch = OutputTree::new();
    let mut converted = BTreeSet::new();

    for diagnostic in &project.diagnostics {
        sink.push(diagnostic.severity, diagnostic.code, &diagnostic.file, diagnostic.line, diagnostic.message.clone());
    }
    for file in &project.files {
        for error in &file.php.errors {
            sink.push(
                crate::diagnostics::Severity::Error,
                "php-syntax",
                &file.relative,
                None,
                format!("PHP syntax error: {error}"),
            );
        }
    }

    // Migrations always run: models and requests need the schema they build.
    let mut schema = Schema::new();
    for file in project.files_of(FileKind::Migration) {
        let target = if options.wants(Component::Migrations) { &mut output } else { &mut scratch };
        migrations::convert(file, &mut schema, target, &mut FileDiagnostics::new(file.relative.clone(), &mut sink));
        if options.wants(Component::Migrations) {
            converted.insert(file.relative.clone());
        }
    }

    let mut registry = Registry::build(project);

    if options.wants(Component::Models) {
        let cycles = RelationCycles::build(project, &registry);
        for file in project.files_of(FileKind::Model) {
            models::convert(
                file,
                &schema,
                &registry,
                &cycles,
                &mut output,
                &mut FileDiagnostics::new(file.relative.clone(), &mut sink),
            );
            converted.insert(file.relative.clone());
        }
    }

    if options.wants(Component::Requests) {
        for file in project.files_of(FileKind::FormRequest) {
            requests::convert(
                file,
                &schema,
                &registry,
                &mut output,
                &mut FileDiagnostics::new(file.relative.clone(), &mut sink),
            );
            converted.insert(file.relative.clone());
        }
    }

    // Routes always run: handlers need to know which actions are routed.
    let mut route_table = RouteTable::default();
    for file in project.files_of(FileKind::Routes) {
        if options.wants(Component::Routes) {
            routes::convert(
                file,
                &mut registry,
                &mut route_table,
                &mut output,
                &mut FileDiagnostics::new(file.relative.clone(), &mut sink),
            );
            converted.insert(file.relative.clone());
        } else {
            let mut ignored = Diagnostics::new();
            routes::convert(
                file,
                &mut registry,
                &mut route_table,
                &mut scratch,
                &mut FileDiagnostics::new(file.relative.clone(), &mut ignored),
            );
        }
    }

    if options.wants(Component::Handlers) {
        handlers::convert(project, &registry, &route_table, &mut output, &mut sink);
        converted.extend(project.files_of(FileKind::Controller).map(|file| file.relative.clone()));
    }

    Conversion { output, diagnostics: sink.into_sorted(), schema, routes: route_table, converted }
}
