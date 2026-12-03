//! What Laravel for Rust offers in place of common Composer packages.
//!
//! The notes reflect the `laravel-rust` 0.1 documentation. Keep them factual:
//! when in doubt, a package is `Unknown`, not `Builtin`.

use serde::Serialize;

/// How a Composer package carries over to Laravel for Rust.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Support {
    /// The framework includes an equivalent.
    Builtin,
    /// The framework covers part of what the package does.
    Partial,
    /// There is no equivalent yet; the feature must be rebuilt or dropped.
    Missing,
    /// A PHP development tool with no runtime role, such as a linter.
    DevTool,
    /// lara2rust does not know this package.
    Unknown,
}

impl Support {
    pub fn label(self) -> &'static str {
        match self {
            Self::Builtin => "built in",
            Self::Partial => "partial",
            Self::Missing => "no equivalent",
            Self::DevTool => "dev tool",
            Self::Unknown => "unknown",
        }
    }
}

/// A package's support level and what to use instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PackageSupport {
    pub support: Support,
    pub note: &'static str,
}

const fn entry(support: Support, note: &'static str) -> PackageSupport {
    PackageSupport { support, note }
}

/// Looks up a Composer package by name.
pub fn classify_package(name: &str) -> PackageSupport {
    use Support::{Builtin, DevTool, Missing, Partial, Unknown};

    match name {
        "laravel/framework" => entry(Builtin, "The framework itself."),
        "inertiajs/inertia-laravel" => entry(Builtin, "Inertia is built in (`laravel::inertia`) and on by default."),
        "laravel/socialite" => entry(Builtin, "Social login is built in for Google, GitHub, and Microsoft."),
        "laravel/scout" => entry(Builtin, "Full-text search is built in (`laravel::search`, `search` feature)."),
        "laravel/reverb" | "pusher/pusher-php-server" => {
            entry(Builtin, "Broadcasting over Reverb is built in (`reverb` feature).")
        }
        "predis/predis" => entry(Builtin, "Redis is built in (`redis` feature)."),
        "league/flysystem-aws-s3-v3" => entry(Builtin, "S3-compatible disks are built in (`s3` feature)."),
        "aws/aws-sdk-php" => {
            entry(Partial, "SES mail, SQS queues, and S3 disks are built in; other AWS calls need a crate.")
        }
        "laravel/sanctum" | "laravel/passport" => entry(
            Partial,
            "Session auth is built in. API tokens need a `RequestGuard`; there is no token issuing package yet.",
        ),
        "laravel/fortify" | "laravel/breeze" | "laravel/jetstream" | "laravel/ui" => entry(
            Partial,
            "Login, registration, password reset, and email verification are built in; port the pages and handlers.",
        ),
        "laravel/horizon" => entry(Missing, "No Horizon dashboard; queues and workers are built in."),
        "laravel/telescope" | "laravel/pulse" => {
            entry(Missing, "No equivalent dashboard; use `tracing` and OpenTelemetry (`opentelemetry` feature).")
        }
        "laravel/cashier" | "laravel/cashier-paddle" => {
            entry(Missing, "No billing package; call the provider's API with the HTTP client.")
        }
        "laravel/octane" => entry(Builtin, "Not needed: the application is a long-running async server already."),
        "laravel/pennant" => entry(Builtin, "Feature flags are built in (`laravel::feature`)."),
        "laravel/prompts" | "nunomaduro/termwind" => {
            entry(Partial, "Console commands are built in; interactive prompts differ.")
        }
        "livewire/livewire" | "livewire/volt" => {
            entry(Missing, "No Livewire equivalent; rebuild the components as Inertia pages.")
        }
        "filament/filament" => entry(Missing, "No Filament equivalent; rebuild the admin panel."),
        "spatie/laravel-permission" => {
            entry(Missing, "No roles package; model roles with policies and your own tables.")
        }
        "spatie/laravel-medialibrary" => entry(Missing, "No media library; use storage disks and your own tables."),
        "spatie/laravel-data" => entry(Builtin, "Not needed: typed input structs and `Serialize` structs cover it."),
        "spatie/laravel-query-builder" => entry(Partial, "Use typed `Query<T>` input with the query builder."),
        "spatie/laravel-activitylog" | "owen-it/laravel-auditing" => {
            entry(Missing, "No audit log package; use model events.")
        }
        "spatie/laravel-backup" => entry(Missing, "No backup package."),
        "spatie/laravel-sluggable" => entry(Partial, "Use `laravel::str` helpers in a model hook."),
        "barryvdh/laravel-dompdf" | "spatie/laravel-pdf" => entry(Missing, "No PDF package; use a Rust PDF crate."),
        "maatwebsite/excel" => entry(Missing, "No spreadsheet package; use a Rust CSV or XLSX crate."),
        "intervention/image" => entry(Missing, "No image package; use the `image` crate."),
        "guzzlehttp/guzzle" => entry(Builtin, "The HTTP client is built in (`laravel::client`)."),
        "sentry/sentry-laravel" => entry(Builtin, "Sentry reporting is covered in the errors guide."),
        "doctrine/dbal" => entry(Builtin, "Not needed: the schema builder changes columns directly."),
        "laravel/pint"
        | "laravel/sail"
        | "phpunit/phpunit"
        | "pestphp/pest"
        | "pestphp/pest-plugin-laravel"
        | "mockery/mockery"
        | "fakerphp/faker"
        | "nunomaduro/collision"
        | "spatie/laravel-ignition"
        | "larastan/larastan"
        | "nunomaduro/larastan"
        | "phpstan/phpstan"
        | "barryvdh/laravel-debugbar"
        | "barryvdh/laravel-ide-helper"
        | "laravel/pail"
        | "laravel/tinker"
        | "rector/rector"
        | "friendsofphp/php-cs-fixer" => {
            entry(DevTool, "PHP tooling; use `cargo test`, `cargo clippy`, and `rustfmt` instead.")
        }
        _ => entry(Unknown, "Check whether the application still needs it, and find a Rust crate if so."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_known_and_unknown_packages() {
        assert_eq!(classify_package("inertiajs/inertia-laravel").support, Support::Builtin);
        assert_eq!(classify_package("livewire/livewire").support, Support::Missing);
        assert_eq!(classify_package("laravel/pint").support, Support::DevTool);
        assert_eq!(classify_package("acme/internal").support, Support::Unknown);
    }
}
