//! Checks that the code generated from the fixtures compiles, without
//! warnings, against the real `laravel-rust` crate.
//!
//! The check downloads and builds `laravel-rust` and its dependencies, so it
//! is ignored by default. Run it with:
//!
//! ```shell
//! cargo test --test compile_check -- --ignored
//! ```

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use lara2rust::codegen::WriteOptions;
use lara2rust::convert::{self, Options};
use lara2rust::project::Project;

/// The fixtures, each with the application shell (`src/lib.rs`) that
/// registers its routes.
const FIXTURES: &[&str] = &["blog", "edge-cases"];

#[test]
#[ignore = "builds laravel-rust; run with `cargo test --test compile_check -- --ignored`"]
fn generated_code_compiles_against_laravel_rust() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    // One application directory for every fixture, so `target/` is shared and
    // the dependencies only build once.
    let app = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("compile-check");

    for fixture in FIXTURES {
        for generated in ["src", "database", "Cargo.toml", "Cargo.lock"] {
            let path = app.join(generated);
            if path.is_dir() {
                fs::remove_dir_all(&path).unwrap();
            } else if path.exists() {
                fs::remove_file(&path).unwrap();
            }
        }
        fs::create_dir_all(app.join("src")).unwrap();
        fs::copy(root.join("tests/compile/Cargo.toml.in"), app.join("Cargo.toml")).unwrap();
        fs::copy(root.join(format!("tests/compile/{fixture}.lib.rs.in")), app.join("src/lib.rs")).unwrap();

        let project = Project::load(&root.join("tests/fixtures").join(fixture)).unwrap();
        let conversion = convert::convert(&project, &Options::default());
        conversion.output.write(&app, WriteOptions::default()).unwrap();

        let output = Command::new(env!("CARGO"))
            .args(["check", "--message-format=short"])
            .current_dir(&app)
            .env("CARGO_TARGET_DIR", app.join("target"))
            .output()
            .expect("cargo runs");
        let stderr = String::from_utf8_lossy(&output.stderr);
        // Dependencies' warnings are capped, so every warning is in generated code.
        let problems: Vec<&str> =
            stderr.lines().filter(|line| line.contains(": error") || line.contains(": warning")).collect();
        let summary = if problems.is_empty() { stderr.to_string() } else { problems.join("\n") };
        assert!(
            output.status.success() && problems.is_empty(),
            "the code generated from `{fixture}` does not compile cleanly:\n{summary}\n\nFull output in {}",
            app.display()
        );
    }
}
