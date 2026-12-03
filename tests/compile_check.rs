//! Checks that the code generated from the fixture compiles against the real
//! `laravel-rust` crate.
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

#[test]
#[ignore = "builds laravel-rust; run with `cargo test --test compile_check -- --ignored`"]
fn generated_code_compiles_against_laravel_rust() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let app = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("compile-check");

    // Keep `target/` between runs so the dependencies only build once.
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
    fs::copy(root.join("tests/compile/lib.rs.in"), app.join("src/lib.rs")).unwrap();

    let project = Project::load(&root.join("tests/fixtures/blog")).unwrap();
    let conversion = convert::convert(&project, &Options::default());
    conversion.output.write(&app, WriteOptions::default()).unwrap();

    let output = Command::new(env!("CARGO"))
        .args(["check", "--message-format=short"])
        .current_dir(&app)
        .env("CARGO_TARGET_DIR", app.join("target"))
        .output()
        .expect("cargo runs");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let errors: Vec<&str> = stderr.lines().filter(|line| line.contains("error")).collect();
    assert!(
        output.status.success(),
        "the generated code does not compile:\n{}\n\nFull output in {}",
        errors.join("\n"),
        app.display()
    );
}
