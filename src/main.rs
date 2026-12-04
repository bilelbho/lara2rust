//! The `lara2rust` command line tool.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anstream::{eprintln, print, println};
use anstyle::{AnsiColor, Style};
use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};

use lara2rust::codegen::{WriteOptions, WrittenFile};
use lara2rust::convert::{self, Component, Options};
use lara2rust::project::Project;
use lara2rust::report::{self, Report};

/// Analyze a Laravel (PHP) application and port it to Laravel for Rust.
#[derive(Debug, Parser)]
#[command(name = "lara2rust", version, about, long_about = None, propagate_version = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Report what a Laravel application contains and how much of it converts.
    Analyze(AnalyzeArgs),
    /// Generate Laravel for Rust code from a Laravel application.
    Convert(ConvertArgs),
}

#[derive(Debug, Args)]
struct AnalyzeArgs {
    /// The Laravel application's root directory.
    #[arg(default_value = ".")]
    path: PathBuf,
    /// The report format.
    #[arg(long, short, value_enum, default_value_t = Format::Text)]
    format: Format,
    /// Write the report to a file instead of standard output.
    #[arg(long, short)]
    output: Option<PathBuf>,
    /// List every item to port by hand.
    #[arg(long, short)]
    verbose: bool,
}

#[derive(Debug, Args)]
struct ConvertArgs {
    /// The Laravel application's root directory.
    #[arg(default_value = ".")]
    path: PathBuf,
    /// The Laravel for Rust application to write into, usually one created
    /// with `laravel new my-app --rust`.
    #[arg(long, value_name = "DIR")]
    into: PathBuf,
    /// Generate only these components.
    #[arg(long, value_enum, value_delimiter = ',', value_name = "COMPONENTS")]
    only: Vec<Component>,
    /// Overwrite files that already exist.
    #[arg(long)]
    force: bool,
    /// Show what would be written without writing anything.
    #[arg(long)]
    dry_run: bool,
    /// Do not write `LARA2RUST_REPORT.md` into the output directory.
    #[arg(long)]
    no_report: bool,
    /// The summary format.
    #[arg(long, short, value_enum, default_value_t = Format::Text)]
    format: Format,
    /// List every item to port by hand.
    #[arg(long, short)]
    verbose: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Format {
    Text,
    Markdown,
    Json,
}

const REPORT_FILE: &str = "LARA2RUST_REPORT.md";

/// The PHP parser and the converters recurse over the syntax tree, so deeply
/// nested input (generated config or translation arrays) overflows the 1 MiB
/// main-thread stack Windows gives a process. The work runs on a thread with
/// a larger stack; the memory is only reserved, not committed.
const STACK_SIZE: usize = 256 * 1024 * 1024;

fn main() -> ExitCode {
    let cli = Cli::parse();
    let worker = std::thread::Builder::new().name("lara2rust".into()).stack_size(STACK_SIZE).spawn(move || run(cli));
    match worker {
        Ok(handle) => handle.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
        Err(error) => fail(&anyhow::Error::new(error).context("cannot start the worker thread")),
    }
}

fn run(cli: Cli) -> ExitCode {
    let result = match cli.command {
        Command::Analyze(args) => analyze(&args),
        Command::Convert(args) => convert(&args),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => fail(&error),
    }
}

fn fail(error: &anyhow::Error) -> ExitCode {
    let red = AnsiColor::Red.on_default().bold();
    eprintln!("{red}error:{red:#} {error:#}");
    ExitCode::FAILURE
}

fn analyze(args: &AnalyzeArgs) -> Result<()> {
    let project = Project::load(&args.path)?;
    let conversion = convert::convert(&project, &Options::default());
    let report = Report::build(&project, &conversion, Vec::new());
    let rendered = render(&report, args.format, args.verbose)?;
    match &args.output {
        Some(path) => {
            fs::write(path, strip_styles(&rendered, args.format))
                .with_context(|| format!("cannot write {}", path.display()))?;
            eprintln!("Wrote the report to {}", path.display());
        }
        None => print!("{rendered}"),
    }
    Ok(())
}

fn convert(args: &ConvertArgs) -> Result<()> {
    let project = Project::load(&args.path)?;
    ensure_separate(&project.root, &args.into)?;
    if !args.into.join("Cargo.toml").is_file() {
        let yellow = AnsiColor::Yellow.on_default().bold();
        eprintln!(
            "{yellow}warning:{yellow:#} {} is not a Rust project yet; create the application first with `laravel new <name> --rust`",
            args.into.display()
        );
    }

    let options = if args.only.is_empty() {
        Options::default()
    } else {
        Options { components: args.only.iter().copied().collect() }
    };
    let conversion = convert::convert(&project, &options);
    let written = match conversion.output.write(&args.into, WriteOptions { force: args.force, dry_run: args.dry_run }) {
        Ok(written) => written,
        Err(error) => {
            report_partial_write(&error.written, args.dry_run);
            return Err(anyhow::Error::new(error).context(format!("cannot write into {}", args.into.display())));
        }
    };
    let report = Report::build(&project, &conversion, written);

    if !args.no_report && !args.dry_run {
        fs::create_dir_all(&args.into)?;
        fs::write(args.into.join(REPORT_FILE), report::render_markdown(&report))
            .with_context(|| format!("cannot write {REPORT_FILE}"))?;
    }

    print!("{}", render(&report, args.format, args.verbose)?);
    if args.format == Format::Text {
        let dim = Style::new().dimmed();
        if args.dry_run {
            println!("{dim}Dry run: nothing was written.{dim:#}");
        } else if !args.no_report {
            println!("{dim}The full report is in {}.{dim:#}", args.into.join(REPORT_FILE).display());
        }
    }
    Ok(())
}

/// Lists the files a failed write already changed, so the user knows what is
/// on disk.
fn report_partial_write(written: &[WrittenFile], dry_run: bool) {
    let changed: Vec<_> = written.iter().filter(|file| file.status.changes_disk()).collect();
    if dry_run || changed.is_empty() {
        return;
    }
    eprintln!("These files were written before the error:");
    for file in changed {
        eprintln!("  {:<11} {}", file.status.label(), file.path);
    }
}

fn render(report: &Report, format: Format, verbose: bool) -> Result<String> {
    Ok(match format {
        Format::Text => report::render_text(report, verbose),
        Format::Markdown => report::render_markdown(report),
        Format::Json => serde_json::to_string_pretty(report)? + "\n",
    })
}

/// Text reports carry terminal styles; files should not.
fn strip_styles(rendered: &str, format: Format) -> String {
    if format != Format::Text {
        return rendered.to_owned();
    }
    let mut out = Vec::new();
    let mut stream = anstream::StripStream::new(&mut out);
    let _ = std::io::Write::write_all(&mut stream, rendered.as_bytes());
    String::from_utf8_lossy(&out).into_owned()
}

/// Refuses to write the Rust code into the PHP application itself.
fn ensure_separate(php_root: &Path, into: &Path) -> Result<()> {
    let Ok(into) = into.canonicalize() else { return Ok(()) };
    let php_root = php_root.canonicalize().unwrap_or_else(|_| php_root.to_path_buf());
    if into == php_root {
        bail!("--into points at the PHP application; choose a separate directory for the Rust application");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_the_cli() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }
}
