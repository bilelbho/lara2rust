# Changelog

All notable changes to this project are documented in this file. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- `lara2rust analyze`: inventories a Laravel application, estimates how much converts automatically, and classifies its Composer packages. Prints text, Markdown, or JSON.
- `lara2rust convert`: generates Laravel for Rust code into an existing application, merging module declarations and skipping existing files unless `--force` is given.
- Converters for migrations, Eloquent models, form requests, route files, and controllers (as typed handler stubs).
- `LARA2RUST_REPORT.md`, which lists every item to port by hand and maps route names to handlers.

### Fixed

Found by converting real-world open-source Laravel applications and compiling the result:

- Large, densely related model graphs no longer produce models that `cargo check` cannot finish: inverse relationships that close too many cycles are left out as TODOs.
- Controllers with the same short name get distinct handler modules.
- Migrations wrapped in helpers, guards, and `try` blocks are read.
- Legacy `'Controller@method'` and array route actions, route namespaces, and middleware classes are converted.
- Models that extend the project's own base model are recognized.
- Nullable, cast, and missing relationship keys, reserved model method names, and generated type name collisions are handled.
- Keyword module names such as `box` are written to `box.rs`.
- camelCase input fields become snake_case fields with `#[serde(rename)]`, and `'*'` rules are reported instead of producing an invalid field.
- Unused imports are no longer emitted in models and empty handler modules.

Found in a review of the project:

- Deeply nested PHP no longer crashes lara2rust with a stack overflow.
- A PHP file that is not UTF-8 is read with a `php-encoding` diagnostic instead of stopping the run, and a malformed `composer.json` is reported as a `composer-json` error.
- A failed write names the file, and lists the files already written.
- `Route::match` with an invalid method name becomes a TODO instead of code that panics at startup, and a single extension method such as `PROPFIND` is registered with `route.on`.
