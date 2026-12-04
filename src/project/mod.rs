//! Discovering and loading a Laravel (PHP) project.

mod composer;
mod packages;

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use walkdir::WalkDir;

pub use composer::{Composer, Dependency};
pub use packages::{PackageSupport, Support, classify_package};

use crate::diagnostics::{Diagnostic, Severity, display_path};
use crate::php::{self, PhpFile, short_name};

/// What a PHP file is, as far as porting is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FileKind {
    Migration,
    Model,
    Controller,
    FormRequest,
    Routes,
    BroadcastChannels,
    ConsoleRoutes,
    Middleware,
    Job,
    Mail,
    Notification,
    Event,
    Listener,
    Policy,
    Command,
    Provider,
    Seeder,
    Factory,
    Config,
    Livewire,
    Filament,
    Other,
}

impl FileKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Migration => "Migrations",
            Self::Model => "Models",
            Self::Controller => "Controllers",
            Self::FormRequest => "Form requests",
            Self::Routes => "Route files",
            Self::BroadcastChannels => "Broadcast channels",
            Self::ConsoleRoutes => "Console routes",
            Self::Middleware => "Middleware",
            Self::Job => "Jobs",
            Self::Mail => "Mailables",
            Self::Notification => "Notifications",
            Self::Event => "Events",
            Self::Listener => "Listeners",
            Self::Policy => "Policies",
            Self::Command => "Console commands",
            Self::Provider => "Service providers",
            Self::Seeder => "Seeders",
            Self::Factory => "Factories",
            Self::Config => "Config files",
            Self::Livewire => "Livewire components",
            Self::Filament => "Filament resources",
            Self::Other => "Other classes",
        }
    }
}

/// A parsed PHP file of the project.
#[derive(Debug)]
pub struct SourceFile {
    pub path: PathBuf,
    /// The path relative to the project root, with forward slashes.
    pub relative: String,
    pub kind: FileKind,
    pub php: PhpFile,
}

impl SourceFile {
    /// The file name without its directory or `.php` extension.
    pub fn stem(&self) -> &str {
        self.path.file_stem().and_then(|stem| stem.to_str()).unwrap_or_default()
    }
}

/// Counts of the front-end files a project renders.
#[derive(Debug, Default, Clone, Copy, Serialize)]
pub struct FrontendSummary {
    pub blade_views: usize,
    pub inertia_pages: usize,
}

/// A loaded Laravel project.
#[derive(Debug)]
pub struct Project {
    pub root: PathBuf,
    pub composer: Composer,
    pub files: Vec<SourceFile>,
    pub frontend: FrontendSummary,
    pub test_files: usize,
    /// Problems found while loading, such as a file that is not UTF-8. They
    /// do not stop the analysis and are reported with the other diagnostics.
    pub diagnostics: Vec<Diagnostic>,
}

impl Project {
    /// Loads and parses the Laravel project at `root`.
    pub fn load(root: &Path) -> Result<Self> {
        let root = root.canonicalize().with_context(|| format!("cannot open {}", root.display()))?;
        let root = strip_verbatim_prefix(&root);
        if !root.join("artisan").is_file() && !root.join("composer.json").is_file() {
            bail!("{} does not look like a Laravel project (no `artisan` or `composer.json` found)", root.display());
        }
        let mut diagnostics = Vec::new();
        let composer = Composer::load(&root).unwrap_or_else(|error| {
            diagnostics.push(load_diagnostic(
                Severity::Error,
                "composer-json",
                "composer.json",
                format!("{error:#}; packages are not listed"),
            ));
            Composer::default()
        });

        let mut files = Vec::new();
        let mut frontend = FrontendSummary::default();
        let mut test_files = 0;

        for entry in WalkDir::new(&root)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(|entry| !is_ignored_dir(&root, entry.path()))
        {
            let entry = entry.with_context(|| format!("cannot read {}", root.display()))?;
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            let relative = display_path(&root, path);
            let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();

            if name.ends_with(".blade.php") {
                frontend.blade_views += 1;
                continue;
            }
            if is_inertia_page(&relative) {
                frontend.inertia_pages += 1;
                continue;
            }
            if path.extension().and_then(|ext| ext.to_str()) != Some("php") {
                continue;
            }
            if relative.starts_with("tests/") {
                test_files += 1;
                continue;
            }
            let Some(location_kind) = kind_from_location(&relative) else { continue };

            let bytes = fs::read(path).with_context(|| format!("cannot read {relative}"))?;
            let source = match String::from_utf8(bytes) {
                Ok(source) => source,
                Err(error) => {
                    diagnostics.push(load_diagnostic(
                        Severity::Todo,
                        "php-encoding",
                        &relative,
                        "the file is not UTF-8; invalid bytes were replaced with U+FFFD, so check the strings copied from it",
                    ));
                    String::from_utf8_lossy(error.as_bytes()).into_owned()
                }
            };
            let php = php::parse(&relative, &source);
            let kind = match location_kind {
                FileKind::Other => kind_from_class(&php),
                // Packages keep their own definitions in `routes/`, such as breadcrumbs.
                FileKind::Routes if !source.contains("Route::") => FileKind::Other,
                kind => kind,
            };
            files.push(SourceFile { path: path.to_path_buf(), relative, kind, php });
        }

        inherit_kinds(&mut files);
        Ok(Self { root, composer, files, frontend, test_files, diagnostics })
    }

    /// The files of one kind, in path order.
    pub fn files_of(&self, kind: FileKind) -> impl Iterator<Item = &SourceFile> {
        self.files.iter().filter(move |file| file.kind == kind)
    }

    pub fn count(&self, kind: FileKind) -> usize {
        self.files_of(kind).count()
    }

    /// Finds the file that declares a class.
    pub fn class_file(&self, fqcn: &str) -> Option<&SourceFile> {
        self.files.iter().find(|file| file.php.classes.iter().any(|class| class.fqcn.as_deref() == Some(fqcn)))
    }
}

fn load_diagnostic(severity: Severity, code: &'static str, file: &str, message: impl Into<String>) -> Diagnostic {
    Diagnostic { severity, code, file: file.to_owned(), line: None, message: message.into() }
}

/// On Windows, `canonicalize` returns `\\?\C:\...` paths, which read badly in
/// output. Strip the prefix when the path is an ordinary drive path.
fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.chars().nth(1) == Some(':') => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

fn is_ignored_dir(root: &Path, path: &Path) -> bool {
    let relative = display_path(root, path);
    matches!(
        relative.as_str(),
        "vendor" | "node_modules" | "storage" | "bootstrap" | "public" | ".git" | "lang" | "target"
    ) || relative.starts_with('.') && relative != "."
}

fn is_inertia_page(relative: &str) -> bool {
    let in_pages = relative.starts_with("resources/js/Pages/") || relative.starts_with("resources/js/pages/");
    in_pages && [".vue", ".tsx", ".jsx", ".svelte"].iter().any(|extension| relative.ends_with(extension))
}

/// Classifies a file by where it lives, or returns `None` for PHP files that
/// lara2rust does not look at. `Some(FileKind::Other)` means "look at the class".
fn kind_from_location(relative: &str) -> Option<FileKind> {
    let kind = match relative {
        "routes/channels.php" => FileKind::BroadcastChannels,
        "routes/console.php" => FileKind::ConsoleRoutes,
        path if path.starts_with("routes/") => FileKind::Routes,
        path if path.starts_with("database/migrations/") => FileKind::Migration,
        path if path.starts_with("database/seeders/") => FileKind::Seeder,
        path if path.starts_with("database/factories/") => FileKind::Factory,
        path if path.starts_with("config/") => FileKind::Config,
        path if path.starts_with("app/Models/") => FileKind::Model,
        path if path.starts_with("app/Http/Controllers/") => FileKind::Controller,
        path if path.starts_with("app/Http/Requests/") => FileKind::FormRequest,
        path if path.starts_with("app/Http/Middleware/") => FileKind::Middleware,
        path if path.starts_with("app/Jobs/") => FileKind::Job,
        path if path.starts_with("app/Mail/") => FileKind::Mail,
        path if path.starts_with("app/Notifications/") => FileKind::Notification,
        path if path.starts_with("app/Events/") => FileKind::Event,
        path if path.starts_with("app/Listeners/") => FileKind::Listener,
        path if path.starts_with("app/Policies/") => FileKind::Policy,
        path if path.starts_with("app/Console/Commands/") => FileKind::Command,
        path if path.starts_with("app/Providers/") => FileKind::Provider,
        path if path.starts_with("app/Livewire/") || path.starts_with("app/Http/Livewire/") => FileKind::Livewire,
        path if path.starts_with("app/Filament/") => FileKind::Filament,
        path if path.starts_with("app/") => FileKind::Other,
        _ => return None,
    };
    Some(kind)
}

/// Classifies classes that extend one of the project's own base classes, such
/// as `class Page extends Acme\App\Model`, like their base class.
fn inherit_kinds(files: &mut [SourceFile]) {
    const INHERITED: &[FileKind] = &[
        FileKind::Model,
        FileKind::FormRequest,
        FileKind::Controller,
        FileKind::Mail,
        FileKind::Notification,
        FileKind::Command,
    ];
    loop {
        let kinds: std::collections::HashMap<String, FileKind> = files
            .iter()
            .flat_map(|file| file.php.classes.iter().filter_map(move |class| Some((class.fqcn.clone()?, file.kind))))
            .collect();
        let mut changed = false;
        for file in files.iter_mut().filter(|file| file.kind == FileKind::Other) {
            let inherited = file
                .php
                .primary_class()
                .and_then(|class| class.extends.as_deref())
                .and_then(|parent| kinds.get(parent))
                .filter(|kind| INHERITED.contains(kind));
            if let Some(&kind) = inherited {
                file.kind = kind;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
}

/// Classifies a class outside Laravel's usual directories by its parent class
/// and interfaces.
fn kind_from_class(php: &PhpFile) -> FileKind {
    let Some(class) = php.primary_class() else { return FileKind::Other };
    let parent_fqcn = class.extends.as_deref().unwrap_or_default();
    if matches!(
        parent_fqcn,
        "Illuminate\\Database\\Eloquent\\Model"
            | "Illuminate\\Foundation\\Auth\\User"
            | "Illuminate\\Database\\Eloquent\\Relations\\Pivot"
            | "Illuminate\\Database\\Eloquent\\Relations\\MorphPivot"
    ) {
        return FileKind::Model;
    }
    let parent = short_name(parent_fqcn);
    match parent {
        "Model" | "Authenticatable" | "Pivot" => FileKind::Model,
        "FormRequest" => FileKind::FormRequest,
        "Controller" => FileKind::Controller,
        "Mailable" => FileKind::Mail,
        "Notification" => FileKind::Notification,
        "Command" => FileKind::Command,
        "ServiceProvider" => FileKind::Provider,
        "Component" if class.extends.as_deref().is_some_and(|name| name.starts_with("Livewire\\")) => {
            FileKind::Livewire
        }
        _ if class.implements_short("ShouldQueue") => FileKind::Job,
        _ => FileKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_by_location() {
        assert_eq!(kind_from_location("routes/web.php"), Some(FileKind::Routes));
        assert_eq!(kind_from_location("routes/console.php"), Some(FileKind::ConsoleRoutes));
        assert_eq!(kind_from_location("app/Models/Post.php"), Some(FileKind::Model));
        assert_eq!(kind_from_location("app/Support/Helpers.php"), Some(FileKind::Other));
        assert_eq!(kind_from_location("resources/lang/en.php"), None);
    }

    #[test]
    fn classifies_by_parent_class() {
        let php = php::parse(
            "x.php",
            "<?php namespace App\\Domain; use Illuminate\\Database\\Eloquent\\Model; class Invoice extends Model {}",
        );
        assert_eq!(kind_from_class(&php), FileKind::Model);
    }
}
