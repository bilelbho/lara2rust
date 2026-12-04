# Contributing to lara2rust

Thanks for helping. Bug reports with a PHP snippet that converts badly are the most useful contribution of all.

## Reporting a conversion bug

Open an issue with:

1. The smallest PHP snippet that shows the problem (a migration, a rules array, a route).
2. What lara2rust generated.
3. What it should have generated, or the compiler error the generated code produced.

## Development

`rust-toolchain.toml` pins the toolchain that CI uses, so `rustup` installs it on the first build. lara2rust itself builds with Rust 1.99 or later.

```shell
cargo test                                          # unit, CLI, and snapshot tests
cargo test --test compile_check -- --ignored        # compiles the generated code against laravel-rust
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

The compile check builds `laravel-rust` and its dependencies the first time, which takes a few minutes. Later runs reuse the build.

### Snapshots

`tests/snapshots.rs` records everything lara2rust generates from the fixtures in `tests/fixtures`, and checks that every generated file parses as Rust. `blog` is a typical small application; `edge-cases` holds synthetic versions of constructs that broke conversions of real applications. When you change the output on purpose, review the new snapshots and accept them:

```shell
cargo install cargo-insta
cargo insta review
```

When you add support for a new construct, add it to `blog`, so the snapshot and the compile check cover it. When you fix a bug found on a real application, add a minimal, synthetic reproduction to `edge-cases`, without names from that application.

## Code layout

| Path | Purpose |
|---|---|
| `src/php` | Parsing PHP into an owned IR. Only `lower.rs` depends on the parser crate. |
| `src/project` | Finding and classifying the files of a Laravel project, and its Composer packages. |
| `src/schema.rs` | The schema rebuilt from the migrations. |
| `src/convert` | One converter per component, plus the shared name registry. |
| `src/codegen` | The Rust code writer, naming helpers, and the output file tree. |
| `src/report` | The report model and its text and Markdown renderers. |

## Guidelines

- **Never guess silently.** If a construct cannot be translated faithfully, quote it in a `TODO(lara2rust)` comment and record a diagnostic. A missing translation is better than a wrong one.
- **Target the documented API.** Generated code must match the `laravel-rust` documentation. The compile check enforces this.
- **Keep the output deterministic.** The same input must always produce byte-identical output.
- Keep each diagnostic `code` stable once released; scripts may rely on them.
