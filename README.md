<p align="center">
  <img src="assets/logo.svg" alt="lara2rust logo" width="280">
</p>

<h1 align="center">lara2rust</h1>

<p align="center"><strong>Port a Laravel (PHP) application to <a href="https://github.com/laravel/rust">Laravel for Rust</a>.</strong></p>

lara2rust reads a Laravel application and generates the matching Laravel for Rust code: migrations, models, form requests, route files, and typed handler stubs. Everything it cannot translate is listed in a report and marked with a `TODO(lara2rust)` comment in the generated code, so you always know what is left.

```console
$ lara2rust analyze ./my-php-app
acme/blog
Laravel 11.9.2 · PHP ^8.2 · 28 PHP files

Estimated automatic coverage: 54%  ██████████░░░░░░░░░░

  ✓ Migrations          6/6 clean  automatic   Schema builder migrations; `down()` is dropped.
  ◐ Models              3/4 clean  partial     Typed `#[model]` structs with relationships.
  ◐ Controllers                 6  scaffolded  Typed handler signatures; bodies are quoted for porting.
  ◐ Form requests       2/3 clean  partial     `#[laravel::input]` structs with `#[validate]` rules.
  ◐ Route files         0/3 clean  partial     Route files; route names become handler links.
  · Jobs                        1  manual      Rewrite as queued jobs (see the queues guide).
  ...
```

The generated code is checked in CI: the [fixture applications](tests/fixtures) are converted and compiled against the real `laravel-rust` crate on every change, and the build must be free of warnings.

> [!NOTE]
> lara2rust is not affiliated with Laravel. Laravel for Rust is in beta, and lara2rust targets `laravel-rust` 0.1.

## What it converts

| PHP | Rust | How far |
|---|---|---|
| `database/migrations/*.php` | `database/migrations/*.rs` | Fully, for the schema builder. `down()` is dropped because Rust migrations are forward-only. The cache, queue, and session tables use the framework's own macros. |
| Eloquent models | `#[model]` structs in `src/models` | Fields are typed from the schema the migrations build, adjusted by `$casts` and `$hidden`. `hasMany`, `hasOne`, `belongsTo`, and `belongsToMany` become relationship fields. Scopes, accessors, and other methods are quoted for porting. |
| Form requests | `#[laravel::input]` structs in `src/http/requests` | Field types come from the rules (`integer` gives `i64`, `nullable` gives `Option<T>`, `sometimes` gives `Sometimes<T>`). Most built-in rules translate, including `unique`/`exists` with `ignore`. A request named after a model becomes a fill struct (`fills = Post`). |
| Route files | `src/routes/*.rs` | Verbs, groups, prefixes, middleware (`auth`, `verified`, `guest`, `throttle`), resources, redirects, and view or Inertia routes. Route names are dropped, and the report maps each name to the handler to link with `route!(...)`. |
| Controllers | Handler modules in `src/http/handlers` | Typed signatures: route-bound models, `Valid<T>` for form requests, `Params<T>` for scalar parameters, and an input struct for inline `$request->validate([...])`. Bodies are business logic: each handler quotes its PHP and ends in `todo!()`. |

lara2rust also inventories what it does not convert (jobs, mailables, policies, middleware, Blade views, and so on). It classifies your Composer packages by whether Laravel for Rust has an equivalent.

## Installation

lara2rust needs Rust 1.99 or later.

```shell
cargo install --git https://github.com/bilelbho/lara2rust
```

Or build from a clone:

```shell
cargo install --path .
```

## Usage

### 1. Analyze

```shell
lara2rust analyze path/to/php-app
lara2rust analyze path/to/php-app --verbose               # list every item to port
lara2rust analyze path/to/php-app --format markdown -o report.md
lara2rust analyze path/to/php-app --format json           # for scripts and CI
```

### 2. Convert

Create a Laravel for Rust application, then generate the code into it:

```shell
laravel new my-app --rust
lara2rust convert path/to/php-app --into my-app
```

lara2rust never overwrites your files unless you pass `--force`. Existing files, such as the application's own `User` model, are skipped and listed. Module declarations (`mod post;` in `src/models/mod.rs`) are merged into the existing files. Running `convert` again is safe.

| Option | Effect |
|---|---|
| `--only migrations,models,requests,routes,handlers` | Generate only some components. |
| `--dry-run` | Show what would be written. |
| `--force` | Overwrite files that already exist. |
| `--no-report` | Skip writing `LARA2RUST_REPORT.md`. |
| `--format json` | Print the report as JSON. |

### 3. Finish the port

1. Read `LARA2RUST_REPORT.md` in the Rust application.
2. Register any extra route files in `src/app.rs` (the report names them).
3. Run `cargo check` and fix what the compiler reports.
4. Search for `TODO(lara2rust)` and `todo!(` and port each item.

## An example

This PHP form request:

```php
class UpdatePostRequest extends FormRequest
{
    public function authorize(): bool
    {
        return auth()->check();
    }

    public function rules(): array
    {
        return [
            'title' => 'sometimes|required|string|max:255',
            'slug' => ['sometimes', 'required', 'alpha_dash', Rule::unique('posts')->ignore($this->post)],
            'featured' => 'boolean',
        ];
    }
}
```

becomes:

```rust
#[laravel::input(fills = Post)]
#[validate(authenticated)]
pub struct UpdatePost {
    #[validate(required, max_length(255))]
    pub title: Sometimes<String>,
    #[validate(required, alpha_dash, unique("posts", "slug", ignore = route::<Post>("post")))]
    pub slug: Sometimes<String>,
    pub featured: Sometimes<bool>,
}
```

`UpdatePostRequest` is named after the `Post` model and its fields are columns of `posts`, so the struct becomes a fill struct: `update!(post { ..input })` writes only the fields the request sent.

The [`tests/snapshots`](tests/snapshots) directory holds the complete output for the [fixture application](tests/fixtures/blog).

## How it works

1. **Parse.** PHP is parsed with [mago](https://github.com/carthage-software/mago)'s parser and lowered into a small owned IR (`src/php`). The converters only see the IR, so parser upgrades touch one file.
2. **Replay the schema.** Migrations are converted in order, and every column change is replayed into an in-memory schema (`src/schema.rs`).
3. **Name things once.** A registry decides the Rust name of every model, request, and controller module (`src/convert/registry.rs`), so all generated files agree.
4. **Convert.** Each converter in `src/convert` emits Rust through a small code writer and records a diagnostic for anything it cannot translate.
5. **Report.** `src/report` turns the diagnostics into the terminal summary, the Markdown report, and JSON.

## Limitations

- lara2rust generates the structure of an application, not its logic. Controller bodies, model methods, jobs, and the like need porting by hand.
- Only literal PHP is translated. Rules built at runtime, dynamic route registration, and `rules()` methods with logic are quoted instead.
- The coverage percentage is an estimate, weighted by file count.
- The generated code targets `laravel-rust` 0.1. Laravel for Rust is in beta, so its APIs may change.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

lara2rust is open-source software licensed under the [MIT license](LICENSE).
