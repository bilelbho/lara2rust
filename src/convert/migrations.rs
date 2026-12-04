//! Converts `database/migrations/*.php` into Laravel for Rust migrations.
//!
//! Each PHP migration becomes a Rust file with a single `migrate` function.
//! Rust migrations are forward-only, so `up()` is converted and `down()` is
//! dropped. Every schema change is also replayed into a [`Schema`], which the
//! model converter reads to type model fields.

use crate::codegen::naming::snake;
use crate::codegen::writer::{columns_arg, scalar_literal, string_array, string_literal};
use crate::codegen::{OutputTree, RustWriter};
use crate::diagnostics::FileDiagnostics;
use crate::php::{Arg, ChainCall, ChainRoot, Class, Expr, Stmt, StmtKind, argument, short_name};
use crate::project::SourceFile;
use crate::schema::{Column, ColumnKind, Schema, Table};

/// Tables that a Laravel for Rust driver creates with its own macro.
const FRAMEWORK_TABLES: &[(&[&str], &str, &str)] = &[
    (&["cache", "cache_locks"], "laravel::cache::tables!();", "cache"),
    (&["jobs", "job_batches", "failed_jobs"], "laravel::queue::tables!();", "queue"),
    (&["sessions"], "laravel::session::table!();", "session"),
];

/// Converts one migration file, adding the Rust migration(s) to `output`.
pub fn convert(file: &SourceFile, schema: &mut Schema, output: &mut OutputTree, diags: &mut FileDiagnostics<'_>) {
    let Some(class) = migration_class(file) else {
        diags.error(
            "migration-not-found",
            None,
            "no migration class found; expected `return new class extends Migration { ... }`",
        );
        return;
    };
    let Some(up) = class.method("up") else {
        diags.error("migration-without-up", Some(class.line), "the migration has no `up` method");
        return;
    };
    if class.method("down").is_some_and(|down| !down.body.is_empty()) {
        diags.info(
            "migration-down-dropped",
            class.method("down").map(|down| down.line),
            "`down()` was dropped: Laravel for Rust migrations are forward-only; undo a change with a new migration",
        );
    }

    let stem = file.stem().to_owned();
    let mut body = MigrationBody::default();
    let mut framework_macros: Vec<(&str, &str)> = Vec::new();

    let mut statements = Vec::new();
    expand(&up.body, class, 0, &mut statements, diags);

    for stmt in statements {
        if let Some(group) = framework_group(stmt) {
            replay_framework_table(stmt, schema);
            if !framework_macros.iter().any(|(_, name)| *name == group.2) {
                framework_macros.push((group.1, group.2));
            }
            continue;
        }
        body.statement(stmt, schema, diags);
    }

    let base = format!("database/migrations/{stem}.rs");
    if body.is_empty() && framework_macros.len() == 1 {
        // The whole migration creates one driver's tables: use the driver's macro.
        let (macro_call, name) = framework_macros[0];
        diags.info(
            "migration-framework-tables",
            Some(up.line),
            format!("the {name} tables are created with `{macro_call}`, which matches the framework's own schema"),
        );
        output.source(base, framework_file(&file.relative, macro_call), Some(&file.relative));
        return;
    }

    for (macro_call, name) in &framework_macros {
        let split_name = format!("database/migrations/{}_create_{name}_tables.rs", timestamp_prefix(&stem));
        diags.info(
            "migration-framework-tables",
            Some(up.line),
            format!("the {name} tables moved to their own migration, `{split_name}`, which uses `{macro_call}`"),
        );
        output.source(split_name, framework_file(&file.relative, macro_call), Some(&file.relative));
    }
    if !body.is_empty() {
        output.source(base, body.render(&file.relative), Some(&file.relative));
    }
}

/// Flattens what `up()` runs: calls to the migration's own helper methods are
/// inlined, and guards that only make a migration safe to re-run are unwrapped.
fn expand<'a>(
    statements: &'a [Stmt],
    class: &'a Class,
    depth: usize,
    out: &mut Vec<&'a Stmt>,
    diags: &mut FileDiagnostics<'_>,
) {
    for stmt in statements {
        if let Some((inner, note)) = guard_body(stmt) {
            if let Some((code, message)) = note {
                diags.info(code, Some(stmt.line), message);
            }
            expand(inner, class, depth, out, diags);
            continue;
        }
        if depth < 8
            && let StmtKind::Expr(Expr::MethodCall { object, method, args }) = &stmt.kind
            && matches!(object.as_ref(), Expr::Var(var) if var == "this")
            && args.is_empty()
            && let Some(helper) = class.method(method)
        {
            expand(&helper.body, class, depth + 1, out, diags);
            continue;
        }
        out.push(stmt);
    }
}

type GuardNote = Option<(&'static str, &'static str)>;

/// The statements inside a wrapper that a forward-only migration does not
/// need: a `try`/`catch`, a bare block, or a check that a table or column
/// exists. Returns `None` for any other statement.
fn guard_body(stmt: &Stmt) -> Option<(&[Stmt], GuardNote)> {
    match &stmt.kind {
        StmtKind::Block(body) => Some((body, None)),
        StmtKind::Try { body, has_finally: false } => Some((
            body,
            Some((
                "migration-try-dropped",
                "the `try`/`catch` around this change was dropped: a failed migration stops `laravel migrate`",
            )),
        )),
        // `if (Schema::hasTable('x')) { return; }` skips a migration that already ran.
        StmtKind::If { condition, then, otherwise }
            if otherwise.is_empty()
                && is_schema_check(condition)
                && matches!(then.as_slice(), [Stmt { kind: StmtKind::Return(None), .. }]) =>
        {
            Some((
                &[],
                Some((
                    "migration-check-dropped",
                    "the early `return` for an already-applied change was dropped: Laravel runs each migration once",
                )),
            ))
        }
        StmtKind::If { condition, then, otherwise } if otherwise.is_empty() && is_schema_check(condition) => Some((
            then,
            Some((
                "migration-check-dropped",
                "the table or column existence check was dropped: Laravel records each migration and runs it once",
            )),
        )),
        _ => None,
    }
}

/// `Schema::hasTable(...)`, `!Schema::hasColumn(...)`, and the like.
fn is_schema_check(condition: &Expr) -> bool {
    match condition {
        Expr::Not(inner) => is_schema_check(inner),
        Expr::And(lhs, rhs) => is_schema_check(lhs) && is_schema_check(rhs),
        Expr::StaticCall { class, method, .. } => {
            short_name(class) == "Schema"
                && matches!(method.as_str(), "hasTable" | "hasColumn" | "hasColumns" | "hasIndex" | "hasView")
        }
        _ => false,
    }
}

/// Finds `return new class extends Migration { ... }` or a named migration class.
fn migration_class(file: &SourceFile) -> Option<&Class> {
    file.php
        .statements
        .iter()
        .find_map(|stmt| match &stmt.kind {
            StmtKind::Return(Some(Expr::AnonymousClass(class))) => Some(class.as_ref()),
            _ => None,
        })
        .or_else(|| file.php.classes.iter().find(|class| class.method("up").is_some()))
}

/// `2024_01_01_000000_create_posts_table` gives `2024_01_01_000000`.
fn timestamp_prefix(stem: &str) -> String {
    stem.split('_').take(4).collect::<Vec<_>>().join("_")
}

fn framework_file(origin: &str, macro_call: &str) -> String {
    let mut writer = RustWriter::new();
    writer.doc(format!("Converted from `{origin}` by lara2rust."));
    writer.line(macro_call);
    writer.finish()
}

/// If the statement is `Schema::create(<framework table>, ...)`, returns its group.
fn framework_group(stmt: &Stmt) -> Option<&'static (&'static [&'static str], &'static str, &'static str)> {
    let StmtKind::Expr(expr) = &stmt.kind else { return None };
    let (ChainRoot::Static(class), calls) = expr.flatten_chain() else { return None };
    if short_name(class) != "Schema" || calls.len() != 1 || calls[0].name != "create" {
        return None;
    }
    let table = calls[0].arg(0, "table")?.as_str()?;
    FRAMEWORK_TABLES.iter().find(|(tables, _, _)| tables.contains(&table))
}

fn replay_framework_table(stmt: &Stmt, schema: &mut Schema) {
    if let StmtKind::Expr(expr) = &stmt.kind
        && let (_, calls) = expr.flatten_chain()
        && let Some(table) = calls.first().and_then(|call| call.arg(0, "table")).and_then(Expr::as_str)
    {
        schema.create(table);
    }
}

/// The statements of a migration's `migrate` function.
#[derive(Default)]
struct MigrationBody {
    writer: RustWriter,
    statements: usize,
    uses_db: bool,
}

impl MigrationBody {
    fn is_empty(&self) -> bool {
        self.statements == 0
    }

    fn render(mut self, origin: &str) -> String {
        let mut file = RustWriter::new();
        file.doc(format!("Converted from `{origin}` by lara2rust."));
        file.import("laravel::db::AnyTransaction");
        if self.uses_db {
            file.import("laravel::db");
        }
        let body = std::mem::take(&mut self.writer).finish();
        file.block("pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {", "}", |w| {
            for line in body.lines() {
                w.line(line);
            }
            w.blank();
            w.line("Ok(())");
        });
        file.finish()
    }

    fn statement(&mut self, stmt: &Stmt, schema: &mut Schema, diags: &mut FileDiagnostics<'_>) {
        self.writer.blank();
        self.statements += 1;
        let StmtKind::Expr(expr) = &stmt.kind else {
            self.untranslated(stmt, diags, "this statement");
            return;
        };
        let (root, calls) = expr.flatten_chain();
        match root {
            ChainRoot::Static(class) if short_name(class) == "Schema" => self.schema_call(stmt, &calls, schema, diags),
            ChainRoot::Static(class) if short_name(class) == "DB" => self.db_call(stmt, &calls, diags),
            _ => self.untranslated(stmt, diags, "this statement"),
        }
    }

    fn untranslated(&mut self, stmt: &Stmt, diags: &mut FileDiagnostics<'_>, what: &str) {
        diags.todo(
            "migration-statement",
            Some(stmt.line),
            format!("port {what} by hand: `{}`", first_line(&stmt.source)),
        );
        self.writer.todo(format!("port {what} by hand."));
        self.writer.quote("", &stmt.source);
    }

    fn db_call(&mut self, stmt: &Stmt, calls: &[ChainCall<'_>], diags: &mut FileDiagnostics<'_>) {
        match calls {
            [call] if matches!(call.name, "statement" | "unprepared") && call.args.len() == 1 => {
                if let Some(sql) = call.arg(0, "query").and_then(Expr::as_str) {
                    self.writer.line(format!("tx.query({}).statement().await?;", string_literal(sql)));
                    diags.info(
                        "migration-raw-sql",
                        Some(stmt.line),
                        "raw SQL is sent as written; check that it suits every database you run",
                    );
                    return;
                }
                self.untranslated(stmt, diags, "this query");
            }
            _ => self.untranslated(stmt, diags, "this query"),
        }
    }

    fn schema_call(
        &mut self,
        stmt: &Stmt,
        calls: &[ChainCall<'_>],
        schema: &mut Schema,
        diags: &mut FileDiagnostics<'_>,
    ) {
        let calls = match calls {
            [connection, rest @ ..] if connection.name == "connection" && !rest.is_empty() => {
                diags.todo(
                    "migration-connection",
                    Some(stmt.line),
                    "`Schema::connection(...)` was dropped; run this migration with `laravel migrate --database <name>`",
                );
                rest
            }
            _ => calls,
        };
        let [call] = calls else {
            self.untranslated(stmt, diags, "this schema call");
            return;
        };
        let table = call.arg(0, "table").and_then(Expr::as_str);
        match (call.name, table) {
            ("create" | "table", Some(table)) => {
                let Some(Expr::Closure(closure)) = call.arg(1, "callback") else {
                    self.untranslated(stmt, diags, "this schema call");
                    return;
                };
                let creating = call.name == "create";
                let target = if creating { schema.create(table) } else { schema.alter(table) };
                let param = closure.params.first().map_or("table", |param| param.name.as_str());
                let mut blueprint =
                    Blueprint { table: target, table_var: param, creating, writer: RustWriter::new(), uses_db: false };
                for inner in &closure.body {
                    blueprint.statement(inner, diags);
                }
                self.uses_db |= blueprint.uses_db;
                let lines = blueprint.writer.finish();
                let method = if creating { "create" } else { "alter" };
                self.writer.line("tx.schema()");
                self.writer.indent();
                self.writer.block(format!(".{method}({}, |table| {{", string_literal(table)), "})", |w| {
                    for line in lines.lines() {
                        w.line(line);
                    }
                });
                self.writer.line(".await?;");
                self.writer.dedent();
            }
            ("drop" | "dropIfExists", Some(table)) => {
                let method = if call.name == "drop" { "drop" } else { "drop_if_exists" };
                self.writer.line(format!("tx.schema().{method}({}).await?;", string_literal(table)));
                schema.drop(table);
            }
            ("rename", Some(from)) => {
                let Some(to) = call.arg(1, "to").and_then(Expr::as_str) else {
                    self.untranslated(stmt, diags, "this schema call");
                    return;
                };
                self.writer.line(format!(
                    "tx.schema().rename({}, {}).await?;",
                    string_literal(from),
                    string_literal(to)
                ));
                schema.rename(from, to);
            }
            ("dropColumns", Some(table)) => {
                let Some(columns) = call.arg(1, "columns").and_then(Expr::as_string_or_list) else {
                    self.untranslated(stmt, diags, "this schema call");
                    return;
                };
                self.writer.line("tx.schema()");
                self.writer.indent();
                self.writer.block(format!(".alter({}, |table| {{", string_literal(table)), "})", |w| {
                    w.line(format!("table.drop_column({});", columns_arg(&columns)));
                });
                self.writer.line(".await?;");
                self.writer.dedent();
                for column in &columns {
                    schema.alter(table).drop_column(column);
                }
            }
            _ => self.untranslated(stmt, diags, "this schema call"),
        }
    }
}

/// Translates the statements inside a `Schema::create` or `Schema::table`
/// closure, and replays them into the table.
struct Blueprint<'a> {
    table: &'a mut Table,
    table_var: &'a str,
    creating: bool,
    writer: RustWriter,
    uses_db: bool,
}

/// A column-creating method, translated.
struct ColumnDef {
    call: String,
    modifiers: Vec<String>,
    columns: Vec<Column>,
}

impl ColumnDef {
    fn new(call: String, columns: Vec<Column>) -> Self {
        Self { call, modifiers: Vec::new(), columns }
    }
}

impl Blueprint<'_> {
    fn statement(&mut self, stmt: &Stmt, diags: &mut FileDiagnostics<'_>) {
        if let Some((inner, note)) = guard_body(stmt) {
            if let Some((code, message)) = note {
                diags.info(code, Some(stmt.line), message);
            }
            for inner in inner {
                self.statement(inner, diags);
            }
            return;
        }
        let StmtKind::Expr(expr) = &stmt.kind else {
            self.todo(stmt, diags);
            return;
        };
        let (ChainRoot::Expr(Expr::Var(var)), calls) = expr.flatten_chain() else {
            self.todo(stmt, diags);
            return;
        };
        if var != self.table_var || calls.is_empty() {
            self.todo(stmt, diags);
            return;
        }
        let line = Some(stmt.line);
        let (first, modifiers) = (calls[0], &calls[1..]);

        if let Some(def) = column_def(first, diags, line) {
            self.column(def, modifiers, diags, line);
        } else if first.name == "foreign" {
            self.foreign_key(first, modifiers, stmt, diags);
        } else if let Some(command) = self.command(first, diags, line) {
            if !modifiers.is_empty() {
                let extra: Vec<String> = modifiers.iter().filter_map(|call| index_modifier(call)).collect();
                if extra.len() == modifiers.len() {
                    self.writer.line(format!("table.{command}{};", extra.concat()));
                    return;
                }
                self.todo(stmt, diags);
                return;
            }
            self.writer.line(format!("table.{command};"));
        } else {
            self.todo(stmt, diags);
        }
    }

    fn todo(&mut self, stmt: &Stmt, diags: &mut FileDiagnostics<'_>) {
        diags.todo("migration-blueprint", Some(stmt.line), format!("port by hand: `{}`", first_line(&stmt.source)));
        self.writer.todo("port by hand.");
        self.writer.quote("", &stmt.source);
    }

    fn column(
        &mut self,
        mut def: ColumnDef,
        modifiers: &[ChainCall<'_>],
        diags: &mut FileDiagnostics<'_>,
        line: Option<usize>,
    ) {
        let mut column_mods = std::mem::take(&mut def.modifiers);
        let mut fk_mods = Vec::new();
        let mut changed = false;
        let mut references: (Option<String>, Option<String>) = (None, None);

        for modifier in modifiers {
            let args = modifier.args;
            match modifier.name {
                "nullable" => {
                    if argument(args, 0, "value").and_then(Expr::as_bool) == Some(false) {
                        continue;
                    }
                    column_mods.push(".nullable()".to_owned());
                    def.columns.iter_mut().for_each(|column| column.nullable = true);
                }
                // `->default(null)` only restates that a nullable column defaults to NULL.
                "default" if argument(args, 0, "value") == Some(&Expr::Null) => {}
                "default" => {
                    if let Some(Some(value)) = argument(args, 0, "value").map(|value| self.default_value(value)) {
                        column_mods.push(format!(".default({value})"));
                        def.columns.iter_mut().for_each(|column| column.has_default = true);
                    } else {
                        diags.todo(
                            "migration-default",
                            line,
                            "this default value has no direct translation; set it by hand",
                        );
                        column_mods.push(format!("/* {}: default value */", crate::codegen::TODO));
                        def.columns.iter_mut().for_each(|column| column.has_default = true);
                    }
                }
                "useCurrent" => {
                    column_mods.push(".use_current()".to_owned());
                    def.columns.iter_mut().for_each(|column| column.has_default = true);
                }
                "useCurrentOnUpdate" => column_mods.push(".use_current_on_update()".to_owned()),
                "unsigned" => column_mods.push(".unsigned()".to_owned()),
                "autoIncrement" => {
                    column_mods.push(".auto_increment()".to_owned());
                    def.columns.iter_mut().for_each(|column| column.auto_increment = true);
                }
                "startingValue" | "from" => match argument(args, 0, "startingValue").and_then(Expr::as_int) {
                    Some(value) => column_mods.push(format!(".starting_value({value})")),
                    None => unsupported_modifier(modifier, diags, line, &mut column_mods),
                },
                "comment" | "charset" | "collation" | "after" => {
                    match argument(args, 0, "value").and_then(Expr::as_str) {
                        Some(value) => column_mods.push(format!(".{}({})", modifier.name, string_literal(value))),
                        None => unsupported_modifier(modifier, diags, line, &mut column_mods),
                    }
                }
                "first" | "invisible" | "spatialIndex" => {
                    column_mods.push(format!(".{}()", snake(modifier.name)));
                }
                "primary" => {
                    column_mods.push(".primary()".to_owned());
                    if let [column] = def.columns.as_mut_slice() {
                        column.primary = true;
                    }
                }
                "unique" | "index" | "fullText" => {
                    if argument(args, 0, "indexName").is_some() {
                        diags.info(
                            "migration-index-name",
                            line,
                            "the custom index name was dropped; Laravel names it `{table}_{columns}_{kind}`",
                        );
                    }
                    column_mods.push(format!(".{}()", snake(modifier.name)));
                }
                "change" => {
                    changed = true;
                    column_mods.push(".change()".to_owned());
                }
                "constrained" => match argument(args, 0, "table").and_then(Expr::as_str) {
                    Some(table) => {
                        fk_mods.push(format!(".references({})", string_literal(table)));
                        if let Some(column) =
                            argument(args, 1, "column").and_then(Expr::as_str).filter(|column| *column != "id")
                        {
                            fk_mods.push(format!(".column({})", string_literal(column)));
                        }
                    }
                    None => fk_mods.push(".constrained()".to_owned()),
                },
                "references" => references.1 = argument(args, 0, "columns").and_then(Expr::as_str).map(str::to_owned),
                "on" => references.0 = argument(args, 0, "table").and_then(Expr::as_str).map(str::to_owned),
                "cascadeOnDelete" | "cascadeOnUpdate" | "restrictOnDelete" | "restrictOnUpdate" | "nullOnDelete"
                | "nullOnUpdate" | "noActionOnDelete" | "noActionOnUpdate" | "deferrable" => {
                    fk_mods.push(format!(".{}()", snake(modifier.name)));
                }
                "onDelete" | "onUpdate" => match foreign_action(modifier) {
                    Some(action) => fk_mods.push(action),
                    None => unsupported_modifier(modifier, diags, line, &mut fk_mods),
                },
                _ => unsupported_modifier(modifier, diags, line, &mut column_mods),
            }
        }

        if let Some(table) = references.0 {
            fk_mods.insert(0, format!(".references({})", string_literal(&table)));
            if let Some(column) = references.1.filter(|column| column != "id") {
                fk_mods.insert(1, format!(".column({})", string_literal(&column)));
            }
        } else if references.1.is_some() {
            diags.todo(
                "migration-foreign-key",
                line,
                "`references()` without `on()`: name the referenced table by hand",
            );
        }

        // Rust requires column modifiers before `constrained`/`references`,
        // which switch the builder over to the foreign key.
        self.writer.line(format!("table.{}{}{};", def.call, column_mods.concat(), fk_mods.concat()));

        if changed && self.creating {
            diags.info("migration-change-in-create", line, "`change()` inside `Schema::create` has no effect");
        }
        for column in def.columns {
            self.table.upsert(column);
        }
    }

    fn default_value(&mut self, value: &Expr) -> Option<String> {
        if let Some(literal) = scalar_literal(value) {
            return Some(literal);
        }
        let raw_sql = match value {
            Expr::StaticCall { class, method, args } if short_name(class) == "DB" && method == "raw" => {
                argument(args, 0, "value").and_then(Expr::as_str)
            }
            Expr::New { class, args } if short_name(class) == "Expression" => {
                argument(args, 0, "value").and_then(Expr::as_str)
            }
            _ => None,
        }?;
        self.uses_db = true;
        Some(format!("db::raw!({})", string_literal(raw_sql)))
    }

    fn foreign_key(
        &mut self,
        first: ChainCall<'_>,
        modifiers: &[ChainCall<'_>],
        stmt: &Stmt,
        diags: &mut FileDiagnostics<'_>,
    ) {
        let Some(columns) = first.arg(0, "columns").and_then(Expr::as_string_or_list) else {
            self.todo(stmt, diags);
            return;
        };
        let mut referenced_table = None;
        let mut referenced_columns = None;
        let mut actions = Vec::new();
        for modifier in modifiers {
            match modifier.name {
                "references" => referenced_columns = modifier.arg(0, "columns").and_then(Expr::as_string_or_list),
                "on" => referenced_table = modifier.arg(0, "table").and_then(Expr::as_str).map(str::to_owned),
                "onDelete" | "onUpdate" => {
                    if let Some(action) = foreign_action(modifier) {
                        actions.push(action);
                    } else {
                        self.todo(stmt, diags);
                        return;
                    }
                }
                "cascadeOnDelete" | "cascadeOnUpdate" | "restrictOnDelete" | "restrictOnUpdate" | "nullOnDelete"
                | "nullOnUpdate" | "noActionOnDelete" | "noActionOnUpdate" | "deferrable" => {
                    actions.push(format!(".{}()", snake(modifier.name)));
                }
                _ => {
                    self.todo(stmt, diags);
                    return;
                }
            }
        }
        let (Some(table), Some(referenced)) = (referenced_table, referenced_columns) else {
            self.todo(stmt, diags);
            return;
        };
        self.writer.line(format!(
            "table.foreign({}).references({}, {}){};",
            string_array(&columns),
            string_literal(&table),
            string_array(&referenced),
            actions.concat()
        ));
    }

    /// Translates blueprint methods that change indexes or existing columns.
    fn command(&mut self, call: ChainCall<'_>, diags: &mut FileDiagnostics<'_>, line: Option<usize>) -> Option<String> {
        let first_string = || call.args.first().and_then(|arg| arg.value.as_str()).map(str::to_owned);
        let columns = || call.arg(0, "columns").and_then(Expr::as_string_or_list);
        let command = match call.name {
            "primary" | "unique" | "index" | "fullText" | "spatialIndex" => {
                let columns = columns()?;
                if call.name == "primary"
                    && let [single] = columns.as_slice()
                    && let Some(column) = self.table.column_mut(single)
                {
                    column.primary = true;
                }
                let mut text = format!("{}({})", snake(call.name), columns_arg(&columns));
                if let Some(name) = call.arg(1, "name").and_then(Expr::as_str) {
                    text.push_str(&format!(".name({})", string_literal(name)));
                }
                text
            }
            "dropColumn" => {
                let mut names = Vec::new();
                for arg in call.args {
                    names.extend(arg.value.as_string_or_list()?);
                }
                for name in &names {
                    self.table.drop_column(name);
                }
                format!("drop_column({})", columns_arg(&names))
            }
            "renameColumn" => {
                let from = call.arg(0, "from")?.as_str()?;
                let to = call.arg(1, "to")?.as_str()?;
                self.table.rename_column(from, to);
                format!("rename_column({}, {})", string_literal(from), string_literal(to))
            }
            "dropForeign" | "dropUnique" | "dropIndex" | "dropFullText" | "dropSpatialIndex" => {
                let target = call.args.first()?;
                let argument = match &target.value {
                    Expr::String(name) => string_literal(name),
                    other => string_array(&other.as_string_list()?),
                };
                format!("{}({argument})", snake(call.name))
            }
            "dropPrimary" => "drop_primary()".to_owned(),
            "dropTimestamps" | "dropTimestampsTz" => {
                self.table.drop_column("created_at");
                self.table.drop_column("updated_at");
                "drop_timestamps()".to_owned()
            }
            "dropSoftDeletes" | "dropSoftDeletesTz" => {
                let column = first_string().unwrap_or_else(|| "deleted_at".to_owned());
                self.table.drop_column(&column);
                if column == "deleted_at" {
                    "drop_soft_deletes()".to_owned()
                } else {
                    format!("drop_column({})", string_literal(&column))
                }
            }
            "dropRememberToken" => {
                self.table.drop_column("remember_token");
                "drop_remember_token()".to_owned()
            }
            "dropMorphs" => {
                let name = first_string()?;
                self.table.drop_column(&format!("{name}_type"));
                self.table.drop_column(&format!("{name}_id"));
                format!("drop_morphs({})", string_literal(&name))
            }
            "dropConstrainedForeignId" => {
                let column = first_string()?;
                self.table.drop_column(&column);
                format!("drop_constrained_foreign_id({})", string_literal(&column))
            }
            "dropConstrainedForeignIdFor" => {
                let column = foreign_column_for(call.args)?;
                self.table.drop_column(&column);
                format!("drop_constrained_foreign_id({})", string_literal(&column))
            }
            "renameIndex" => {
                let from = call.arg(0, "from")?.as_str()?;
                let to = call.arg(1, "to")?.as_str()?;
                format!("rename_index({}, {})", string_literal(from), string_literal(to))
            }
            "engine" | "charset" | "collation" | "comment" => {
                format!("{}({})", call.name, string_literal(&first_string()?))
            }
            "temporary" => "temporary()".to_owned(),
            _ => return None,
        };
        let _ = (diags, line);
        Some(command)
    }
}

/// Modifiers allowed after an index command, such as `->algorithm('gin')`.
fn index_modifier(call: &ChainCall<'_>) -> Option<String> {
    match call.name {
        "algorithm" | "language" | "name" => {
            Some(format!(".{}({})", call.name, string_literal(call.arg(0, "value")?.as_str()?)))
        }
        "online" => Some(".online()".to_owned()),
        _ => None,
    }
}

fn unsupported_modifier(
    call: &ChainCall<'_>,
    diags: &mut FileDiagnostics<'_>,
    line: Option<usize>,
    out: &mut Vec<String>,
) {
    diags.todo("migration-modifier", line, format!("the `->{}()` modifier has no direct translation", call.name));
    out.push(format!("/* {}: ->{}() */", crate::codegen::TODO, call.name));
}

fn foreign_action(call: &ChainCall<'_>) -> Option<String> {
    let action = call.arg(0, "action")?.as_str()?.to_ascii_lowercase();
    let event = if call.name == "onDelete" { "delete" } else { "update" };
    let verb = match action.as_str() {
        "cascade" => "cascade",
        "restrict" => "restrict",
        "set null" => "null",
        "no action" => "no_action",
        _ => return None,
    };
    Some(format!(".{verb}_on_{event}()"))
}

/// The column `foreignIdFor(Model::class)` creates: `user_id` for `User`.
fn foreign_column_for(args: &[Arg]) -> Option<String> {
    if let Some(column) = argument(args, 1, "column").and_then(Expr::as_str) {
        return Some(column.to_owned());
    }
    match argument(args, 0, "model")? {
        Expr::ClassName(class) => Some(format!("{}_id", snake(short_name(class)))),
        _ => None,
    }
}

/// Translates a column-creating blueprint method, if `call` is one.
fn column_def(call: ChainCall<'_>, diags: &mut FileDiagnostics<'_>, line: Option<usize>) -> Option<ColumnDef> {
    use ColumnKind as K;

    let name_arg = |default: &str| -> Option<String> {
        match call.arg(0, "column") {
            Some(Expr::String(name)) => Some(name.clone()),
            Some(_) => None,
            None => Some(default.to_owned()),
        }
    };
    let simple = |method: &str, name: String, kind: ColumnKind| {
        ColumnDef::new(format!("{method}({})", string_literal(&name)), vec![Column::new(name, kind)])
    };
    let int_arg = |index: usize, name: &str| call.arg(index, name).and_then(Expr::as_int);

    let method = call.name;
    let def = match method {
        "id" => match call.arg(0, "column").and_then(Expr::as_str) {
            Some(name) if name != "id" => key_column(format!("big_increments({})", string_literal(name)), name),
            _ => key_column("id()".to_owned(), "id"),
        },
        "increments" | "bigIncrements" | "mediumIncrements" | "smallIncrements" | "tinyIncrements" => {
            let name = name_arg("id")?;
            key_column(format!("{}({})", snake(method), string_literal(&name)), &name)
        }
        "integer" | "bigInteger" | "mediumInteger" | "smallInteger" | "tinyInteger" => {
            let mut def = simple(&snake(method), name_arg("")?, K::Integer);
            if call.arg(1, "autoIncrement").and_then(Expr::as_bool) == Some(true) {
                def.modifiers.push(".auto_increment()".to_owned());
                def.columns[0].auto_increment = true;
            }
            if call.arg(2, "unsigned").and_then(Expr::as_bool) == Some(true) {
                def.modifiers.push(".unsigned()".to_owned());
            }
            def
        }
        "unsignedInteger"
        | "unsignedBigInteger"
        | "unsignedMediumInteger"
        | "unsignedSmallInteger"
        | "unsignedTinyInteger" => {
            let base = snake(method.trim_start_matches("unsigned"));
            let mut def = simple(&base, name_arg("")?, K::Integer);
            if call.arg(1, "autoIncrement").and_then(Expr::as_bool) == Some(true) {
                def.modifiers.push(".auto_increment()".to_owned());
                def.columns[0].auto_increment = true;
            }
            def.modifiers.push(".unsigned()".to_owned());
            def
        }
        "float" => {
            let mut def = simple("float", name_arg("")?, K::Float);
            if let Some(precision) = int_arg(1, "precision") {
                def.modifiers.push(format!(".precision({precision})"));
            }
            def
        }
        "double" => simple("double", name_arg("")?, K::Float),
        "decimal" | "unsignedDecimal" => {
            let name = name_arg("")?;
            let total = int_arg(1, "total").unwrap_or(8);
            let places = int_arg(2, "places").unwrap_or(2);
            let mut def = ColumnDef::new(
                format!("decimal({}, {total}, {places})", string_literal(&name)),
                vec![Column::new(name, K::Decimal)],
            );
            if method == "unsignedDecimal" {
                def.modifiers.push(".unsigned()".to_owned());
            }
            def
        }
        "boolean" => simple("boolean", name_arg("")?, K::Boolean),
        "char" | "string" => {
            let mut def = simple(method, name_arg("")?, K::Text);
            if let Some(length) = int_arg(1, "length") {
                def.modifiers.push(format!(".length({length})"));
            }
            def
        }
        "tinyText" | "text" | "mediumText" | "longText" => simple(&snake(method), name_arg("")?, K::Text),
        "enum" | "set" => {
            let name = name_arg("")?;
            let Some(values) = call.arg(1, "allowed").and_then(Expr::as_string_list) else {
                diags.todo(
                    "migration-enum-values",
                    line,
                    "the allowed values are not a literal list; write them by hand",
                );
                return None;
            };
            let rust = if method == "enum" { "enumeration" } else { "set" };
            ColumnDef::new(
                format!("{rust}({}, {})", string_literal(&name), string_array(&values)),
                vec![Column::new(name, K::Text)],
            )
        }
        "json" | "jsonb" => simple(method, name_arg("")?, K::Json),
        "date" => simple("date", name_arg("")?, K::Date),
        "time" | "timeTz" => with_precision(simple(&snake(method), name_arg("")?, K::Time), int_arg(1, "precision")),
        "dateTime" | "dateTimeTz" => {
            if method == "dateTimeTz" {
                diags.info(
                    "migration-datetime-tz",
                    line,
                    "`dateTimeTz` became `date_time`; use `timestamp` to store a moment with its time zone",
                );
            }
            with_precision(simple("date_time", name_arg("")?, K::DateTime), int_arg(1, "precision"))
        }
        "timestamp" | "timestampTz" => {
            with_precision(simple("timestamp", name_arg("")?, K::Timestamp), int_arg(1, "precision"))
        }
        "timestamps" | "timestampsTz" | "nullableTimestamps" => ColumnDef::new(
            "timestamps()".to_owned(),
            vec![
                Column::new("created_at", K::Timestamp).nullable(),
                Column::new("updated_at", K::Timestamp).nullable(),
            ],
        ),
        "softDeletes" | "softDeletesTz" => {
            let name = name_arg("deleted_at")?;
            if name == "deleted_at" {
                ColumnDef::new("soft_deletes()".to_owned(), vec![Column::new(name, K::Timestamp).nullable()])
            } else {
                let mut def = simple("timestamp", name, K::Timestamp);
                def.modifiers.push(".nullable()".to_owned());
                def.columns[0].nullable = true;
                def
            }
        }
        "year" => simple("year", name_arg("")?, K::Year),
        "binary" => {
            let mut def = simple("binary", name_arg("")?, K::Binary);
            if let Some(length) = int_arg(1, "length") {
                def.modifiers.push(format!(".length({length})"));
            }
            def
        }
        "uuid" => simple("uuid", name_arg("uuid")?, K::Uuid),
        "ulid" => simple("ulid", name_arg("ulid")?, K::Ulid),
        "foreignId" => simple("foreign_id", name_arg("")?, K::Integer),
        "foreignUuid" => simple("foreign_uuid", name_arg("")?, K::Uuid),
        "foreignUlid" => simple("foreign_ulid", name_arg("")?, K::Ulid),
        "foreignIdFor" => {
            let Some(column) = foreign_column_for(call.args) else {
                diags.todo(
                    "migration-foreign-id-for",
                    line,
                    "`foreignIdFor` needs a `Model::class` argument to translate",
                );
                return None;
            };
            simple("foreign_id", column, K::Integer)
        }
        "ipAddress" => simple("ip_address", name_arg("ip_address")?, K::IpAddress),
        "macAddress" => simple("mac_address", name_arg("mac_address")?, K::Text),
        "geometry" | "geography" => simple(method, name_arg("")?, K::Spatial),
        "vector" => {
            let name = name_arg("")?;
            let dimensions = int_arg(1, "dimensions")?;
            ColumnDef::new(
                format!("vector({}, {dimensions})", string_literal(&name)),
                vec![Column::new(name, K::Vector)],
            )
        }
        "morphs" | "nullableMorphs" | "uuidMorphs" | "nullableUuidMorphs" | "ulidMorphs" | "nullableUlidMorphs" => {
            let name = name_arg("")?;
            let nullable = method.starts_with("nullable");
            let id_kind = if method.contains("Uuid") {
                K::Uuid
            } else if method.contains("Ulid") {
                K::Ulid
            } else {
                K::Integer
            };
            let mut type_column = Column::new(format!("{name}_type"), K::Text);
            let mut id_column = Column::new(format!("{name}_id"), id_kind);
            type_column.nullable = nullable;
            id_column.nullable = nullable;
            ColumnDef::new(format!("{}({})", snake(method), string_literal(&name)), vec![type_column, id_column])
        }
        "rememberToken" => ColumnDef::new(
            "remember_token()".to_owned(),
            vec![Column::new("remember_token", K::RememberToken).nullable()],
        ),
        _ => return None,
    };
    Some(def)
}

fn key_column(call: String, name: &str) -> ColumnDef {
    let mut column = Column::new(name, ColumnKind::Integer);
    column.auto_increment = true;
    column.primary = true;
    ColumnDef::new(call, vec![column])
}

fn with_precision(mut def: ColumnDef, precision: Option<i64>) -> ColumnDef {
    if let Some(precision) = precision {
        def.modifiers.push(format!(".precision({precision})"));
    }
    def
}

fn first_line(source: &str) -> String {
    let line = source.lines().next().unwrap_or_default().trim();
    if source.lines().count() > 1 { format!("{line} ...") } else { line.to_owned() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::Diagnostics;
    use crate::php;
    use crate::project::FileKind;

    fn run(name: &str, source: &str) -> (OutputTree, Schema, Diagnostics) {
        let file = SourceFile {
            path: format!("database/migrations/{name}.php").into(),
            relative: format!("database/migrations/{name}.php"),
            kind: FileKind::Migration,
            php: php::parse(name, source),
        };
        let mut schema = Schema::new();
        let mut output = OutputTree::new();
        let mut sink = Diagnostics::new();
        convert(&file, &mut schema, &mut output, &mut FileDiagnostics::new(file.relative.clone(), &mut sink));
        (output, schema, sink)
    }

    #[test]
    fn converts_a_create_table_migration() {
        let (output, schema, diags) = run(
            "2024_05_01_000000_create_posts_table",
            r"<?php
use Illuminate\Database\Migrations\Migration;
use Illuminate\Database\Schema\Blueprint;
use Illuminate\Support\Facades\Schema;

return new class extends Migration
{
    public function up(): void
    {
        Schema::create('posts', function (Blueprint $table) {
            $table->id();
            $table->foreignId('user_id')->constrained()->cascadeOnDelete();
            $table->string('title', 120);
            $table->string('slug')->unique();
            $table->text('body')->nullable();
            $table->enum('status', ['draft', 'published'])->default('draft');
            $table->unsignedInteger('views')->default(0);
            $table->timestamp('published_at')->nullable();
            $table->timestamps();
            $table->index(['user_id', 'published_at']);
        });
    }

    public function down(): void
    {
        Schema::dropIfExists('posts');
    }
};
",
        );
        let rust = output.render("database/migrations/2024_05_01_000000_create_posts_table.rs").unwrap();
        assert_eq!(
            rust,
            r#"//! Converted from `database/migrations/2024_05_01_000000_create_posts_table.php` by lara2rust.

use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("posts", |table| {
            table.id();
            table.foreign_id("user_id").constrained().cascade_on_delete();
            table.string("title").length(120);
            table.string("slug").unique();
            table.text("body").nullable();
            table.enumeration("status", ["draft", "published"]).default("draft");
            table.integer("views").unsigned().default(0);
            table.timestamp("published_at").nullable();
            table.timestamps();
            table.index(["user_id", "published_at"]);
        })
        .await?;

    Ok(())
}
"#
        );

        let posts = schema.table("posts").unwrap();
        let names: Vec<_> = posts.columns.iter().map(|column| column.name.as_str()).collect();
        assert_eq!(
            names,
            ["id", "user_id", "title", "slug", "body", "status", "views", "published_at", "created_at", "updated_at"]
        );
        assert!(posts.column("body").unwrap().nullable);
        assert!(posts.column("views").unwrap().has_default);
        assert!(diags.iter().all(|diag| diag.code == "migration-down-dropped"));
    }

    #[test]
    fn orders_foreign_key_modifiers_after_column_modifiers() {
        let (output, _, _) = run(
            "2024_05_02_000000_add_editor",
            r"<?php
return new class extends Migration {
    public function up(): void {
        Schema::table('posts', function (Blueprint $table) {
            $table->foreignId('editor_id')->constrained('users')->nullable()->onDelete('set null');
            $table->dropColumn(['legacy', 'old']);
            $table->renameColumn('body', 'content');
            $table->foreign('team_id')->references('id')->on('teams')->cascadeOnDelete();
        });
    }
};
",
        );
        let rust = output.render("database/migrations/2024_05_02_000000_add_editor.rs").unwrap();
        assert!(
            rust.contains(r#"table.foreign_id("editor_id").nullable().references("users").null_on_delete();"#),
            "{rust}"
        );
        assert!(rust.contains(r#"table.drop_column(["legacy", "old"]);"#));
        assert!(rust.contains(r#"table.rename_column("body", "content");"#));
        assert!(rust.contains(r#"table.foreign(["team_id"]).references("teams", ["id"]).cascade_on_delete();"#));
        assert!(rust.contains(".alter(\"posts\", |table| {"));
    }

    #[test]
    fn splits_framework_tables_out_of_mixed_migrations() {
        let (output, schema, _) = run(
            "0001_01_01_000000_create_users_table",
            r"<?php
return new class extends Migration {
    public function up(): void {
        Schema::create('users', function (Blueprint $table) {
            $table->id();
            $table->string('email')->unique();
            $table->rememberToken();
        });
        Schema::create('sessions', function (Blueprint $table) {
            $table->string('id')->primary();
        });
    }
};
",
        );
        assert!(output.contains("database/migrations/0001_01_01_000000_create_users_table.rs"));
        assert_eq!(
            output.render("database/migrations/0001_01_01_000000_create_session_tables.rs").unwrap(),
            "//! Converted from `database/migrations/0001_01_01_000000_create_users_table.php` by lara2rust.\n\nlaravel::session::table!();\n"
        );
        assert!(schema.table("users").unwrap().column("remember_token").unwrap().nullable);
    }

    #[test]
    fn uses_the_driver_macro_for_framework_only_migrations() {
        let (output, _, _) = run(
            "0001_01_01_000001_create_cache_table",
            r"<?php
return new class extends Migration {
    public function up(): void {
        Schema::create('cache', function (Blueprint $table) { $table->string('key')->primary(); });
        Schema::create('cache_locks', function (Blueprint $table) { $table->string('key')->primary(); });
    }
};
",
        );
        assert_eq!(
            output.render("database/migrations/0001_01_01_000001_create_cache_table.rs").unwrap(),
            "//! Converted from `database/migrations/0001_01_01_000001_create_cache_table.php` by lara2rust.\n\nlaravel::cache::tables!();\n"
        );
    }

    #[test]
    fn sees_through_helpers_guards_and_try_blocks() {
        let (output, schema, diags) = run(
            "2016_06_16_000000_create_support_tables",
            r"<?php
return new class extends Migration {
    public function up(): void
    {
        if (Schema::hasTable('legacy')) {
            return;
        }
        $this->createAccountTypes();
    }

    private function createAccountTypes(): void
    {
        if (!Schema::hasTable('account_types') && !Schema::hasTable('old_types')) {
            try {
                Schema::create('account_types', static function (Blueprint $table): void {
                    $table->increments('id');
                    $table->integer('parent_id', false, true)->default(null)->nullable();
                    if (!Schema::hasColumn('account_types', 'type')) {
                        $table->string('type', 50);
                    }
                });
            } catch (QueryException $e) {
                app('log')->error($e->getMessage());
            }
        }
    }
};
",
        );
        let rust = output.render("database/migrations/2016_06_16_000000_create_support_tables.rs").unwrap();
        assert!(!rust.contains("TODO"), "{rust}");
        assert!(rust.contains(r#"table.increments("id");"#));
        assert!(rust.contains(r#"table.integer("parent_id").unsigned().nullable();"#), "{rust}");
        assert!(rust.contains(r#"table.string("type").length(50);"#));
        assert_eq!(schema.table("account_types").unwrap().columns.len(), 3);
        let codes: Vec<_> = diags.iter().map(|diag| diag.code).collect();
        assert!(codes.contains(&"migration-try-dropped") && codes.contains(&"migration-check-dropped"));
    }

    #[test]
    fn quotes_what_it_cannot_translate() {
        let (output, _, diags) = run(
            "2024_05_03_000000_backfill",
            r"<?php
return new class extends Migration {
    public function up(): void {
        DB::statement('UPDATE posts SET views = 0');
        foreach (User::all() as $user) { $user->touch(); }
    }
};
",
        );
        let rust = output.render("database/migrations/2024_05_03_000000_backfill.rs").unwrap();
        assert!(rust.contains(r#"tx.query("UPDATE posts SET views = 0").statement().await?;"#));
        assert!(rust.contains("// TODO(lara2rust): port this statement by hand."));
        assert!(rust.contains("//     foreach (User::all() as $user) { $user->touch(); }"));
        assert!(diags.iter().any(|diag| diag.code == "migration-statement" && diag.line == Some(5)));
    }
}
