//! Snapshot tests of everything lara2rust generates from the fixture project.
//!
//! When an intended change alters the output, review and accept the new
//! snapshots with `cargo insta review` (install it with `cargo install cargo-insta`).

use std::fmt::Write as _;
use std::path::Path;

use lara2rust::convert::{self, Options};
use lara2rust::project::Project;
use lara2rust::report::{Report, render_markdown};

fn convert_fixture() -> (Project, convert::Conversion) {
    let project = Project::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/blog")).unwrap();
    let conversion = convert::convert(&project, &Options::default());
    (project, conversion)
}

#[test]
fn generated_files() {
    let (_, conversion) = convert_fixture();
    let mut all = String::new();
    for (path, _) in conversion.output.iter() {
        let _ = write!(all, "==> {path} <==\n{}\n", conversion.output.render(path).unwrap());
    }
    insta::assert_snapshot!("generated_files", all);
}

#[test]
fn markdown_report() {
    let (project, conversion) = convert_fixture();
    let report = Report::build(&project, &conversion, Vec::new());
    let markdown = render_markdown(&report).replace(env!("CARGO_PKG_VERSION"), "[version]");
    insta::assert_snapshot!("markdown_report", markdown);
}
