//! Snapshot tests of everything lara2rust generates from the fixture projects.
//!
//! `blog` is a typical small application. `edge-cases` holds synthetic
//! versions of constructs that broke conversions of real applications: a
//! dense cycle of model relationships, a camelCase column and input field,
//! wildcard rules, a controller named after a Rust keyword, extension HTTP methods,
//! and a route group with only comments.
//!
//! When an intended change alters the output, review and accept the new
//! snapshots with `cargo insta review` (install it with `cargo install cargo-insta`).

use std::fmt::Write as _;
use std::path::Path;

use lara2rust::convert::{self, Options};
use lara2rust::project::Project;
use lara2rust::report::{Report, render_markdown};

const FIXTURES: &[&str] = &["blog", "edge-cases"];

fn convert_fixture(name: &str) -> (Project, convert::Conversion) {
    let project = Project::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)).unwrap();
    let conversion = convert::convert(&project, &Options::default());
    (project, conversion)
}

fn all_files(conversion: &convert::Conversion) -> String {
    let mut all = String::new();
    for (path, _) in conversion.output.iter() {
        let _ = write!(all, "==> {path} <==\n{}\n", conversion.output.render(path).unwrap());
    }
    all
}

#[test]
fn generated_files() {
    let (_, conversion) = convert_fixture("blog");
    insta::assert_snapshot!("generated_files", all_files(&conversion));
}

#[test]
fn edge_case_files() {
    let (_, conversion) = convert_fixture("edge-cases");
    insta::assert_snapshot!("edge_case_files", all_files(&conversion));
}

/// A cheap check that every generated file is valid Rust syntax, without
/// building `laravel-rust` as the compile check does.
#[test]
fn generated_files_are_valid_rust() {
    for fixture in FIXTURES {
        let (_, conversion) = convert_fixture(fixture);
        for (path, _) in
            conversion.output.iter().filter(|(path, _)| Path::new(path).extension().is_some_and(|ext| ext == "rs"))
        {
            let source = conversion.output.render(path).unwrap();
            if let Err(error) = syn::parse_file(&source) {
                panic!("{fixture}: {path} is not valid Rust: {error}\n\n{source}");
            }
        }
    }
}

#[test]
fn markdown_report() {
    let (project, conversion) = convert_fixture("blog");
    let report = Report::build(&project, &conversion, Vec::new());
    let markdown = render_markdown(&report).replace(env!("CARGO_PKG_VERSION"), "[version]");
    insta::assert_snapshot!("markdown_report", markdown);
}
