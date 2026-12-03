# Changelog

All notable changes to this project are documented in this file. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- `lara2rust analyze`: inventories a Laravel application, estimates how much converts automatically, and classifies its Composer packages. Prints text, Markdown, or JSON.
- `lara2rust convert`: generates Laravel for Rust code into an existing application, merging module declarations and skipping existing files unless `--force` is given.
- Converters for migrations, Eloquent models, form requests, route files, and controllers (as typed handler stubs).
- `LARA2RUST_REPORT.md`, which lists every item to port by hand and maps route names to handlers.
