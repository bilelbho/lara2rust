//! End-to-end tests of the `lara2rust` command against the fixture project.

use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use predicates::prelude::*;

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/blog")
}

fn lara2rust() -> Command {
    let mut command = Command::cargo_bin("lara2rust").unwrap();
    command.env("NO_COLOR", "1");
    command
}

#[test]
fn analyze_prints_a_summary() {
    lara2rust()
        .arg("analyze")
        .arg(fixture())
        .assert()
        .success()
        .stdout(predicate::str::contains("acme/blog"))
        .stdout(predicate::str::contains("Estimated automatic coverage:"))
        .stdout(predicate::str::contains("Migrations"))
        .stdout(predicate::str::contains("spatie/laravel-permission"))
        .stdout(predicate::str::contains("\u{1b}[").not());
}

#[test]
fn analyze_reports_json() {
    let output = lara2rust().args(["analyze", "--format", "json"]).arg(fixture()).output().unwrap();
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    assert_eq!(report["project"]["name"], "acme/blog");
    assert_eq!(report["project"]["laravel"], "11.9.2");
    let components = report["components"].as_array().unwrap();
    let migrations = components.iter().find(|row| row["kind"] == "migration").unwrap();
    assert_eq!(migrations["files"], 6);
    assert_eq!(migrations["coverage"], "automatic");
    let jobs = components.iter().find(|row| row["kind"] == "job").unwrap();
    assert_eq!(jobs["coverage"], "manual");
    let percent = report["summary"]["coverage_percent"].as_u64().unwrap();
    assert!((1..100).contains(&percent), "coverage was {percent}");
    assert!(
        report["route_names"]
            .as_array()
            .unwrap()
            .iter()
            .any(|name| name["name"] == "dashboard" && name["handler"] == "dashboard::handle")
    );
}

#[test]
fn analyze_writes_a_markdown_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("report.md");
    lara2rust().args(["analyze", "--format", "markdown", "--output"]).arg(&path).arg(fixture()).assert().success();
    let markdown = fs::read_to_string(path).unwrap();
    assert!(markdown.starts_with("# Porting report: acme/blog\n"));
    assert!(markdown.contains("| `dashboard` | `dashboard::handle` |"));
}

#[test]
fn convert_writes_files_and_merges_module_declarations() {
    let dir = tempfile::tempdir().unwrap();
    // A fresh Laravel for Rust application already declares its User model.
    fs::create_dir_all(dir.path().join("src/models")).unwrap();
    fs::write(dir.path().join("Cargo.toml"), "[package]\nname = \"app\"\n").unwrap();
    fs::write(dir.path().join("src/models/mod.rs"), "mod user;\npub use user::User;\n").unwrap();
    fs::write(dir.path().join("src/models/user.rs"), "// the application's own User model\n").unwrap();

    lara2rust()
        .arg("convert")
        .arg(fixture())
        .arg("--into")
        .arg(dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("skipped src/models/user.rs"));

    let read = |path: &str| fs::read_to_string(dir.path().join(path)).unwrap();
    assert_eq!(read("src/models/user.rs"), "// the application's own User model\n");
    assert_eq!(read("src/models/mod.rs").matches("mod user;").count(), 1);
    assert!(read("src/models/mod.rs").contains("pub use post::Post;"));
    assert!(read("src/routes/web.rs").contains("pub fn routes(route: &mut Router) {"));
    assert!(read("database/migrations/0001_01_01_000001_create_cache_table.rs").contains("laravel::cache::tables!();"));
    assert!(read("LARA2RUST_REPORT.md").contains("already existed and were skipped"));

    // A second run changes nothing.
    lara2rust()
        .arg("convert")
        .arg(fixture())
        .arg("--into")
        .arg(dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("0 created, 0 updated, 0 overwritten"));
}

#[test]
fn convert_respects_only_and_dry_run() {
    let dir = tempfile::tempdir().unwrap();
    lara2rust()
        .arg("convert")
        .arg(fixture())
        .arg("--into")
        .arg(dir.path())
        .args(["--only", "migrations,models", "--dry-run"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Dry run: nothing was written."));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);

    lara2rust()
        .arg("convert")
        .arg(fixture())
        .arg("--into")
        .arg(dir.path())
        .args(["--only", "migrations"])
        .assert()
        .success();
    assert!(dir.path().join("database/migrations").is_dir());
    assert!(!dir.path().join("src/models").exists());
}

#[test]
fn convert_refuses_to_write_into_the_php_application() {
    lara2rust()
        .arg("convert")
        .arg(fixture())
        .arg("--into")
        .arg(fixture())
        .assert()
        .failure()
        .stderr(predicate::str::contains("--into points at the PHP application"));
}

#[test]
fn rejects_directories_that_are_not_laravel_projects() {
    let dir = tempfile::tempdir().unwrap();
    lara2rust()
        .arg("analyze")
        .arg(dir.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("does not look like a Laravel project"));
}

/// Writes a minimal Laravel project with the given files into a temporary directory.
fn project(files: &[(&str, &[u8])]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("composer.json"), r#"{"name": "acme/app", "require": {}}"#).unwrap();
    for (path, contents) in files {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
    dir
}

#[test]
fn analyzes_deeply_nested_php() {
    let depth = 5_000;
    let source = format!(
        "<?php\nnamespace App\\Models;\nclass Deep extends \\Illuminate\\Database\\Eloquent\\Model\n{{\n    protected $nested = {}{};\n    protected $joined = 'a'{};\n}}\n",
        "[".repeat(depth),
        "]".repeat(depth),
        " . 'a'".repeat(depth),
    );
    let dir = project(&[("app/Models/Deep.php", source.as_bytes())]);
    lara2rust().arg("analyze").arg(dir.path()).assert().success().stdout(predicate::str::contains("acme/app"));
}

#[test]
fn reports_files_that_are_not_utf8_and_keeps_going() {
    // "café" in Latin-1.
    let model = b"<?php\nnamespace App\\Models;\nuse Illuminate\\Database\\Eloquent\\Model;\nclass Cafe extends Model\n{\n    protected $table = 'caf\xe9s';\n}\n";
    let dir = project(&[("app/Models/Cafe.php", model)]);
    fs::write(dir.path().join("composer.json"), "{ not json").unwrap();
    let output = lara2rust().args(["analyze", "--format", "json"]).arg(dir.path()).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let codes: Vec<_> = report["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|diagnostic| (diagnostic["code"].as_str().unwrap(), diagnostic["file"].as_str().unwrap()))
        .collect();
    assert!(codes.contains(&("php-encoding", "app/Models/Cafe.php")), "{codes:?}");
    assert!(codes.contains(&("composer-json", "composer.json")), "{codes:?}");
}

#[test]
fn convert_names_the_file_it_cannot_write() {
    let into = tempfile::tempdir().unwrap();
    // A file where the generated routes directory goes; files are written in
    // path order, so the migrations and models come first.
    fs::create_dir_all(into.path().join("src")).unwrap();
    fs::write(into.path().join("src/routes"), "").unwrap();
    lara2rust()
        .args(["convert", "--no-report"])
        .arg(fixture())
        .arg("--into")
        .arg(into.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("These files were written before the error:"))
        .stderr(predicate::str::contains("database/migrations/"))
        .stderr(predicate::str::contains("cannot write src/routes/"));
}
