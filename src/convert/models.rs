//! Converts Eloquent models into `#[model]` structs.
//!
//! Eloquent models leave their columns implicit; Laravel for Rust models
//! declare each one as a typed field. The fields come from the [`Schema`]
//! rebuilt from the migrations, adjusted by the model's `$casts` and
//! `$hidden`. Relationship methods become relationship fields.

use std::collections::{BTreeMap, BTreeSet};

use crate::codegen::naming::{file_stem, ident, singular, snake, table_for_model};
use crate::codegen::{OutputTree, RustWriter, TODO, string_literal};
use crate::convert::registry::{ModelInfo, Registry};
use crate::convert::relation_graph::RelationCycles;
use crate::diagnostics::FileDiagnostics;
use crate::php::{ChainRoot, Class, Expr, Method, Visibility, short_name};
use crate::project::SourceFile;
use crate::schema::{Column, ColumnKind, Schema};

/// Converts every model class in a file.
pub fn convert(
    file: &SourceFile,
    schema: &Schema,
    registry: &Registry,
    cycles: &RelationCycles,
    output: &mut OutputTree,
    diags: &mut FileDiagnostics<'_>,
) {
    for class in &file.php.classes {
        let Some(info) = class.fqcn.as_deref().and_then(|fqcn| registry.model(fqcn)) else { continue };
        let contents = ModelWriter::new(class, info, schema, registry, cycles, diags).write(&file.relative);
        output.source(format!("src/models/{}.rs", file_stem(&info.module)), contents, Some(&file.relative));
        output.ensure_module("src/models/mod.rs", &info.module, Some(&info.name), false);
    }
}

/// A relationship field.
struct Relation {
    attribute: String,
    field: String,
    ty: String,
}

struct ModelWriter<'a, 'd> {
    class: &'a Class,
    info: &'a ModelInfo,
    schema: &'a Schema,
    registry: &'a Registry,
    cycles: &'a RelationCycles,
    diags: &'a mut FileDiagnostics<'d>,
    imports: BTreeSet<String>,
    model_imports: BTreeSet<String>,
    relation_types: BTreeSet<&'static str>,
    /// Methods to quote at the end of the file for porting by hand.
    notes: Vec<(String, &'a Method)>,
}

impl<'a, 'd> ModelWriter<'a, 'd> {
    fn new(
        class: &'a Class,
        info: &'a ModelInfo,
        schema: &'a Schema,
        registry: &'a Registry,
        cycles: &'a RelationCycles,
        diags: &'a mut FileDiagnostics<'d>,
    ) -> Self {
        Self {
            class,
            info,
            schema,
            registry,
            cycles,
            diags,
            imports: BTreeSet::new(),
            model_imports: BTreeSet::new(),
            relation_types: BTreeSet::new(),
            notes: Vec::new(),
        }
    }

    fn write(mut self, origin: &str) -> String {
        let line = Some(self.class.line);
        let casts = casts(self.class);
        let hidden: BTreeSet<String> = string_list_property(self.class, "hidden").into_iter().collect();
        let primary_key = string_property(self.class, "primaryKey");
        self.traits(line);
        self.properties(line);

        let mut fields = Vec::new();
        match self.schema.table(&self.info.table) {
            Some(table) if !table.columns.is_empty() => {
                // The key: `$primaryKey`, else the table's primary column, else `id`.
                let mut key = primary_key
                    .clone()
                    .or_else(|| table.key().map(|column| column.name.clone()))
                    .unwrap_or_else(|| "id".to_owned());
                if table.created && table.column(&key).is_none() {
                    // A model needs a key; mark the first column and flag it.
                    let first = table.columns[0].name.clone();
                    self.diags.todo(
                        "model-key",
                        line,
                        format!(
                            "the `{}` table has no single-column key; `{first}` was marked `#[key]`, so check it",
                            self.info.table
                        ),
                    );
                    fields.push(vec![format!("// {TODO}: choose the key column; the table has no single-column key.")]);
                    key = first;
                }
                if !table.created {
                    self.diags.todo(
                        "model-table-incomplete",
                        line,
                        format!(
                            "no migration creates the `{}` table (is it in a schema dump?), so only the columns that later migrations add are known",
                            self.info.table
                        ),
                    );
                    fields.push(vec![format!(
                        "// {TODO}: add the columns that the `{}` table had before its first migration here.",
                        self.info.table
                    )]);
                    if table.column(&key).is_none() {
                        fields.push(vec!["pub id: i64,".to_owned()]);
                    }
                }
                for column in &table.columns {
                    fields.push(self.field(column, casts.get(&column.name).map(String::as_str), &hidden, Some(&key)));
                }
            }
            _ => {
                self.diags.todo(
                    "model-table-not-found",
                    line,
                    format!(
                        "no migration creates the `{}` table, so the model's fields could not be inferred",
                        self.info.table
                    ),
                );
                fields.push(vec![
                    format!("// {TODO}: declare the columns of the `{}` table.", self.info.table),
                    "pub id: i64,".to_owned(),
                ]);
            }
        }
        let relations = self.relations();
        self.methods();

        let mut writer = RustWriter::new();
        writer.doc(format!("Converted from `{origin}` by lara2rust."));
        // The writer groups these into `laravel::model::{BelongsTo, model}`.
        // A relationship left out as a TODO needs no import.
        writer.import("laravel::model::model");
        let declared = relations.iter().filter(|relation| !relation.ty.is_empty()).map(|relation| relation.ty.as_str());
        let declared = declared.collect::<Vec<_>>().join("\n");
        for name in &self.relation_types {
            if mentions(&declared, name) {
                writer.import(format!("laravel::model::{name}"));
            }
        }
        // A cast can replace the column's type, so import only the types the
        // fields still use.
        let field_text = fields.iter().flatten().map(String::as_str).collect::<Vec<_>>().join("\n");
        for import in &self.imports {
            let name = import.rsplit("::").next().unwrap_or(import);
            if mentions(&field_text, name) {
                writer.import(import.clone());
            }
        }
        if !self.model_imports.is_empty() {
            let names: Vec<_> = self.model_imports.iter().cloned().collect();
            writer.import(if names.len() == 1 {
                format!("crate::models::{}", names[0])
            } else {
                format!("crate::models::{{{}}}", names.join(", "))
            });
        }

        writer.line(self.model_attribute());
        writer.block(format!("pub struct {} {{", self.info.name), "}", |w| {
            for field in &fields {
                for line in field {
                    w.line(line);
                }
            }
            if !relations.is_empty() {
                w.blank();
            }
            for relation in &relations {
                if !relation.attribute.is_empty() {
                    w.line(&relation.attribute);
                }
                if relation.ty.is_empty() {
                    w.line(&relation.field);
                } else {
                    w.line(format!("pub {}: {},", relation.field, relation.ty));
                }
            }
        });
        self.write_notes(&mut writer);
        writer.finish()
    }

    fn model_attribute(&mut self) -> String {
        let mut args = Vec::new();
        if self.info.table != table_for_model(&self.info.name) {
            args.push(format!("table = {}", string_literal(&self.info.table)));
        }
        if let Some(connection) = string_property(self.class, "connection") {
            args.push(format!("connection = {}", string_literal(&connection)));
        }
        if let Some(key) = self.class.method("getRouteKeyName").and_then(Method::single_return).and_then(Expr::as_str) {
            args.push(format!("route_key = {}", string_literal(key)));
        }
        if args.is_empty() { "#[model]".to_owned() } else { format!("#[model({})]", args.join(", ")) }
    }

    fn traits(&mut self, line: Option<usize>) {
        for name in &self.class.traits {
            match short_name(name) {
                "HasFactory" => self.diags.info("model-factory", line, "`HasFactory`: rewrite factories as described in the factories guide"),
                "Notifiable" => self.diags.info("model-notifiable", line, "`Notifiable`: send notifications with `laravel::notification`"),
                "SoftDeletes" => self.diags.todo(
                    "model-soft-deletes",
                    line,
                    "`SoftDeletes` has no built-in equivalent: filter `deleted_at` in your queries and set it instead of deleting",
                ),
                "HasUuids" | "HasUlids" => self.diags.info("model-uuid-key", line, "UUID and ULID keys are generated by `create` when the key field has that type"),
                "HasApiTokens" => self.diags.unsupported("model-api-tokens", line, "`HasApiTokens` (Sanctum/Passport) has no equivalent; authenticate API requests with a `RequestGuard`"),
                other => self.diags.todo("model-trait", line, format!("port the `{other}` trait's behavior by hand")),
            }
        }
    }

    fn properties(&mut self, line: Option<usize>) {
        for property in &self.class.properties {
            match property.name.as_str() {
                "fillable" | "guarded" => self.diags.info(
                    "model-mass-assignment",
                    line,
                    format!("`${}` was dropped: fill structs (`#[laravel::input(fills = {})]`) decide which columns a request may write", property.name, self.info.name),
                ),
                "table" | "primaryKey" | "connection" | "hidden" | "casts" | "keyType" | "incrementing" | "timestamps" => {}
                "appends" | "with" | "withCount" | "touches" | "dispatchesEvents" | "visible" | "attributes" | "dateFormat" | "perPage" => {
                    self.diags.todo("model-property", line, format!("`${}` has no direct translation", property.name));
                }
                _ => {}
            }
        }
    }

    fn field(
        &mut self,
        column: &Column,
        cast: Option<&str>,
        hidden: &BTreeSet<String>,
        primary_key: Option<&str>,
    ) -> Vec<String> {
        let mut attributes = Vec::new();
        let mut skip = hidden.contains(&column.name);
        let mut ty = self.base_type(column);

        if column.name == "password" || cast == Some("hashed") {
            ty = "PasswordHash".to_owned();
            self.imports.insert("laravel::hash::PasswordHash".to_owned());
            skip = true;
        } else if column.kind == ColumnKind::RememberToken {
            skip = true;
        } else if let Some(cast) = cast.filter(|_| primary_key.is_none_or(|key| key != column.name)) {
            // Casts on the key, such as `'id' => 'string'`, only change its JSON form.
            // Relationships need the column's own type.
            if let Some(cast_type) = self.cast_type(column, cast) {
                ty = cast_type;
            }
            if cast.starts_with("encrypted") {
                skip = true;
            }
        }

        let is_timestamp_pair =
            matches!(column.name.as_str(), "created_at" | "updated_at") && column.kind == ColumnKind::Timestamp;
        let is_key = primary_key.is_some_and(|key| key == column.name);
        // A model key is never optional, even if the column allows NULL.
        if column.nullable && !is_timestamp_pair && !is_key {
            ty = format!("Option<{ty}>");
        }
        if is_key && column.name != "id" {
            attributes.push("#[key]".to_owned());
        }
        if column.has_default && !column.auto_increment && !column.nullable {
            attributes.push("#[default]".to_owned());
        }
        if skip {
            attributes.push("#[serde(skip)]".to_owned());
        }
        let field_name = column_field_name(&column.name);
        if field_name != column.name {
            attributes.push(format!("#[column({})]", string_literal(&column.name)));
        }
        attributes.push(format!("pub {field_name}: {ty},"));
        attributes
    }

    fn base_type(&mut self, column: &Column) -> String {
        let rust = column.kind.rust_type();
        if let Some(import) = rust.import {
            self.imports.insert(import.to_owned());
        }
        if column.kind == ColumnKind::Spatial {
            self.diags.todo(
                "model-spatial-column",
                None,
                format!("check the Rust type of the spatial column `{}`", column.name),
            );
        }
        rust.name.to_owned()
    }

    /// The type an Eloquent cast asks for, when it differs from the column's.
    fn cast_type(&mut self, column: &Column, cast: &str) -> Option<String> {
        let (name, argument) = cast.split_once(':').map_or((cast, None), |(name, argument)| (name, Some(argument)));
        let ty = match name {
            "bool" | "boolean" => "bool".to_owned(),
            "int" | "integer" => "i64".to_owned(),
            "float" | "double" | "real" => "f64".to_owned(),
            "decimal" => {
                self.imports.insert("laravel::numeric::Decimal".to_owned());
                "Decimal".to_owned()
            }
            "string" => "String".to_owned(),
            "array" | "json" | "object" | "collection" => {
                if column.kind != ColumnKind::Json {
                    self.diags.todo(
                        "model-json-cast",
                        None,
                        format!(
                            "`{}` is cast to JSON but stored as text; change the column to `json` in a migration",
                            column.name
                        ),
                    );
                }
                "serde_json::Value".to_owned()
            }
            "date" | "datetime" | "immutable_date" | "immutable_datetime" | "timestamp" => return None,
            "encrypted" => {
                self.imports.insert("laravel::crypt::Encrypted".to_owned());
                match argument {
                    Some(_) => "Encrypted<serde_json::Value>".to_owned(),
                    None => "Encrypted<String>".to_owned(),
                }
            }
            "hashed" => return None,
            enum_class if enum_class.contains('\\') || enum_class.chars().next().is_some_and(char::is_uppercase) => {
                self.diags.todo(
                    "model-enum-cast",
                    None,
                    format!("`{}` is cast to `{}`: declare a Rust enum with `#[derive(Enum)]` and use it as the field's type", column.name, short_name(enum_class)),
                );
                return None;
            }
            other => {
                self.diags.todo(
                    "model-cast",
                    None,
                    format!("the `{other}` cast on `{}` has no direct translation", column.name),
                );
                return None;
            }
        };
        Some(ty)
    }

    fn relations(&mut self) -> Vec<Relation> {
        let mut relations = Vec::new();
        for method in &self.class.methods {
            let Some(expr) = method.single_return() else { continue };
            let (ChainRoot::Expr(Expr::Var(this)), calls) = expr.flatten_chain() else { continue };
            if this != "this" || calls.is_empty() {
                continue;
            }
            let kind = calls[0].name;
            if !is_relation(kind) {
                continue;
            }
            let mut field = ident(&snake(&method.name));
            // A relationship such as `ownedBy()` may share its name with the
            // `owned_by` column, or with a method `#[model]` generates.
            let taken = self
                .schema
                .table(&self.info.table)
                .is_some_and(|table| table.columns.iter().any(|column| column_field_name(&column.name) == field))
                || MODEL_METHODS.contains(&field.as_str());
            if taken {
                field = format!("{}_relation", field.trim_start_matches("r#"));
            }
            let line = Some(method.line);
            if !is_converted_relation(kind) {
                self.diags.todo(
                    "model-relation",
                    line,
                    format!("`{kind}` relationships are not converted yet; port `{}` by hand", method.name),
                );
                relations.push(todo_relation(&format!("port the `{kind}` relationship `{field}` by hand.")));
                continue;
            }
            let related_class = match calls[0].arg(0, "related") {
                Some(Expr::ClassName(class)) => Some(class.as_str()),
                _ => None,
            };
            let related = related_class.and_then(|class| self.registry.model(class).cloned());
            let Some(related) = related else {
                self.diags.todo(
                    "model-relation",
                    line,
                    format!("the `{}` relationship points at a class that is not a model of this project", method.name),
                );
                relations.push(todo_relation(&format!(
                    "port the `{field}` relationship by hand: its related model was not found."
                )));
                continue;
            };
            let extra: Vec<&str> = calls[1..].iter().map(|call| call.name).collect();
            let mut relation = match kind {
                "hasMany" | "hasOne" => self.has_relation(kind, &field, &related, &calls[0], &extra, line),
                "belongsTo" => self.belongs_to(&method.name, &field, &related, &calls[0], line),
                _ => self.belongs_to_many(&field, &related, &calls[0], &extra, line),
            };
            let cycle = self.class.fqcn.as_deref().and_then(|model| self.cycles.left_out(model, &method.name));
            if let Some(size) = cycle.filter(|_| !relation.ty.is_empty()) {
                self.diags.todo(
                    "model-relation-cycle",
                    line,
                    format!(
                        "the `{field}` relationship was left out: {size} models relate to each other in a cycle, \
                         which rustc cannot type-check in reasonable time"
                    ),
                );
                relation = todo_relation(&format!(
                    "`{field}` is left out because {size} models relate to each other in a cycle, which rustc \
                     cannot type-check in reasonable time. Query `{}` directly, or declare `{} pub {field}: {},` \
                     once fewer models are in the cycle.",
                    related.name, relation.attribute, relation.ty
                ));
            }
            // Import the related model only when its relationship is declared.
            if !relation.ty.is_empty()
                && related.name != self.info.name
                && !is_generated_type(&self.info.name, &related.name)
            {
                self.model_imports.insert(related.name.clone());
            }
            relations.push(relation);
        }
        relations
    }

    fn has_relation(
        &mut self,
        kind: &str,
        field: &str,
        related: &ModelInfo,
        call: &crate::php::ChainCall<'_>,
        extra: &[&str],
        line: Option<usize>,
    ) -> Relation {
        let mut args = Vec::new();
        let default_fk = format!("{}_id", snake(&self.info.name));
        let fk = call.arg(1, "foreignKey").and_then(Expr::as_str).unwrap_or(&default_fk).to_owned();
        // The key lives on the related model, which must declare it as a field.
        if self.schema.table(&related.table).and_then(|table| table.column(&fk)).is_none() {
            self.diags.todo(
                "model-relation-key",
                line,
                format!("the `{field}` relationship's key `{fk}` is not a known column of `{}`", related.table),
            );
            return todo_relation(&format!(
                "declare the `{field}` relationship once `{}` has a `{fk}` field",
                related.name
            ));
        }
        let local_key = call.arg(2, "localKey").and_then(Expr::as_str);
        if let Some(mismatch) =
            self.key_type_mismatch(field, (&related.table, &fk), (&self.info.table, local_key), line)
        {
            return mismatch;
        }
        if fk != default_fk {
            args.push(format!("foreign_key = {}", string_literal(&fk)));
        }
        if let Some(local) = local_key.filter(|key| *key != "id") {
            args.push(format!("local_key = {}", string_literal(local)));
        }
        for modifier in extra {
            match *modifier {
                "latestOfMany" if kind == "hasOne" => args.insert(0, "latest_of_many".to_owned()),
                other => self.diags.todo(
                    "model-relation-modifier",
                    line,
                    format!("`->{other}()` on the `{field}` relationship was dropped"),
                ),
            }
        }
        let (attribute, ty, rust) = if kind == "hasMany" {
            ("has_many", format!("HasMany<{}>", self.type_name(related)), "HasMany")
        } else {
            ("has_one", format!("HasOne<Option<{}>>", self.type_name(related)), "HasOne")
        };
        self.relation_types.insert(rust);
        Relation { attribute: relation_attribute(attribute, &args), field: field.to_owned(), ty }
    }

    /// How this model's file names a related model: by its imported name, or by
    /// its path when the name clashes with a type `#[model]` generates here.
    fn type_name(&self, related: &ModelInfo) -> String {
        if is_generated_type(&self.info.name, &related.name) {
            format!("crate::models::{}", related.name)
        } else {
            related.name.clone()
        }
    }

    /// A TODO in place of a relationship whose foreign key column and the key
    /// it references have different types, which the model would reject.
    fn key_type_mismatch(
        &mut self,
        field: &str,
        (fk_table, fk): (&str, &str),
        (key_table, key): (&str, Option<&str>),
        line: Option<usize>,
    ) -> Option<Relation> {
        let foreign = self.schema.table(fk_table)?.column(fk)?;
        let key_table = self.schema.table(key_table)?;
        let referenced = match key {
            Some(name) => {
                let Some(column) = key_table.column(name) else {
                    // An explicit local or owner key must be a field of its model.
                    self.diags.todo(
                        "model-relation-key",
                        line,
                        format!(
                            "the `{field}` relationship's key `{name}` is not a known column of `{}`",
                            key_table.name
                        ),
                    );
                    return Some(todo_relation(&format!(
                        "declare the `{field}` relationship once `{}` has a `{name}` field",
                        key_table.name
                    )));
                };
                column
            }
            None => key_table.key()?,
        };
        // A key the relationship joins on must have the same type, and a key other
        // than the model's own must not be NULL (the model key field is never `Option`).
        let is_model_key = key_table.key().is_some_and(|key| key.name == referenced.name);
        if foreign.kind == referenced.kind && (!referenced.nullable || is_model_key) {
            return None;
        }
        self.diags.todo(
            "model-relation-key",
            line,
            format!(
                "the `{field}` relationship joins `{fk_table}.{fk}` ({:?}) to `{}.{}` ({:?}); align the column types first",
                foreign.kind, key_table.name, referenced.name, referenced.kind
            ),
        );
        Some(todo_relation(&format!(
            "declare the `{field}` relationship once `{fk_table}.{fk}` and `{}.{}` have the same type",
            key_table.name, referenced.name
        )))
    }

    fn belongs_to(
        &mut self,
        method: &str,
        field: &str,
        related: &ModelInfo,
        call: &crate::php::ChainCall<'_>,
        line: Option<usize>,
    ) -> Relation {
        let mut args = Vec::new();
        let default_fk = format!("{}_id", snake(method));
        let fk = call.arg(1, "foreignKey").and_then(Expr::as_str).unwrap_or(&default_fk).to_owned();
        if fk != default_fk {
            args.push(format!("foreign_key = {}", string_literal(&fk)));
        }
        let owner_key = call.arg(2, "ownerKey").and_then(Expr::as_str);
        if let Some(owner) = owner_key.filter(|key| *key != "id") {
            args.push(format!("owner_key = {}", string_literal(owner)));
        }
        if let Some(mismatch) =
            self.key_type_mismatch(field, (&self.info.table, &fk), (&related.table, owner_key), line)
        {
            return mismatch;
        }
        let nullable =
            self.schema.table(&self.info.table).and_then(|table| table.column(&fk)).map(|column| column.nullable);
        if nullable.is_none() {
            // `#[belongs_to]` needs the key as a field, so the relationship cannot be declared.
            self.diags.todo(
                "model-relation-key",
                line,
                format!("the `{field}` relationship's key `{fk}` is not a known column of `{}`", self.info.table),
            );
            return todo_relation(&format!(
                "declare the `{field}` relationship once the `{fk}` column is a field: `#[belongs_to] pub {field}: BelongsTo<{}>`",
                related.name
            ));
        }
        self.relation_types.insert("BelongsTo");
        let ty = if nullable == Some(true) {
            format!("BelongsTo<Option<{}>>", self.type_name(related))
        } else {
            format!("BelongsTo<{}>", self.type_name(related))
        };
        Relation { attribute: relation_attribute("belongs_to", &args), field: field.to_owned(), ty }
    }

    fn belongs_to_many(
        &mut self,
        field: &str,
        related: &ModelInfo,
        call: &crate::php::ChainCall<'_>,
        extra: &[&str],
        line: Option<usize>,
    ) -> Relation {
        let mut args = Vec::new();
        let mut pair = [snake(&self.info.name), snake(&related.name)];
        pair.sort();
        let default_table = pair.join("_");
        if let Some(table) = call.arg(1, "table").and_then(Expr::as_str).filter(|table| *table != default_table) {
            args.push(format!("table = {}", string_literal(table)));
        }
        if let Some(key) = call
            .arg(2, "foreignPivotKey")
            .and_then(Expr::as_str)
            .filter(|key| *key != format!("{}_id", snake(&self.info.name)))
        {
            args.push(format!("foreign_join_key = {}", string_literal(key)));
        }
        if let Some(key) = call
            .arg(3, "relatedPivotKey")
            .and_then(Expr::as_str)
            .filter(|key| *key != format!("{}_id", snake(&related.name)))
        {
            args.push(format!("related_join_key = {}", string_literal(key)));
        }
        for modifier in extra {
            self.diags.todo(
                "model-relation-modifier",
                line,
                format!("`->{modifier}()` on `{field}`: declare a join-row model to read pivot columns"),
            );
        }
        self.relation_types.insert("BelongsToMany");
        Relation {
            attribute: relation_attribute("belongs_to_many", &args),
            field: field.to_owned(),
            ty: format!("BelongsToMany<{}>", self.type_name(related)),
        }
    }

    /// Records the methods that are not relationships, to quote them for porting.
    fn methods(&mut self) {
        let class = self.class;
        for method in &class.methods {
            let name = method.name.as_str();
            let line = Some(method.line);
            if name == "getRouteKeyName" && method.single_return().and_then(Expr::as_str).is_some() {
                continue;
            }
            if is_relation_method(method) && self.relation_is_converted(method) {
                continue;
            }
            if name == "casts" {
                continue;
            }
            let label = if is_relation_method(method) {
                format!("Relationship `{name}`:")
            } else if let Some(scope) = name.strip_prefix("scope").filter(|rest| rest.starts_with(char::is_uppercase)) {
                self.diags.todo(
                    "model-scope",
                    line,
                    format!("port the `{}` scope as a function returning `db::Condition`", snake(scope)),
                );
                format!(
                    "Scope `{}`: write `pub fn {}() -> laravel::db::Condition` in an `impl {}` block.",
                    snake(scope),
                    snake(scope),
                    self.info.name
                )
            } else if is_accessor(method) {
                self.diags.todo("model-accessor", line, format!("port the `{name}` accessor or mutator as a method"));
                format!("Accessor or mutator `{name}`: write it as a method in an `impl {}` block.", self.info.name)
            } else if matches!(name, "boot" | "booted") {
                self.diags.todo(
                    "model-hooks",
                    line,
                    "port model events as hooks; see the models guide's Hooks section",
                );
                format!("`{name}`: port model events as hooks (see the models guide).")
            } else if method.visibility == Visibility::Public || method.is_static {
                self.diags.todo("model-method", line, format!("port the `{name}` method"));
                format!("Method `{name}`: port it in an `impl {}` block.", self.info.name)
            } else {
                self.diags.todo("model-method", line, format!("port the `{name}` method"));
                format!("Method `{name}`.")
            };
            self.notes.push((label, method));
        }
    }

    fn relation_is_converted(&self, method: &Method) -> bool {
        let Some(expr) = method.single_return() else { return false };
        let (_, calls) = expr.flatten_chain();
        let Some(first) = calls.first() else { return false };
        is_converted_relation(first.name)
            && matches!(first.arg(0, "related"), Some(Expr::ClassName(class)) if self.registry.model(class).is_some())
    }

    fn write_notes(&self, writer: &mut RustWriter) {
        if self.notes.is_empty() {
            return;
        }
        writer.blank();
        writer.todo(format!("port the rest of `{}` by hand.", self.class.name.as_deref().unwrap_or_default()));
        for (label, method) in &self.notes {
            writer.line("//");
            writer.line(format!("// {label}"));
            writer.quote("", &method.source);
        }
    }
}

/// Methods that `#[model]` generates, which a field cannot be named.
const MODEL_METHODS: &[&str] = &[
    "query",
    "all",
    "find",
    "find_or_fail",
    "find_many",
    "first_where",
    "create",
    "destroy",
    "first_or_create",
    "update_or_create",
    "insert",
    "upsert",
    "update",
    "increment",
    "decrement",
    "delete",
    "fresh",
    "refresh",
    "is",
    "is_not",
    "load",
    "load_missing",
    "load_count",
    "load_exists",
    "load_sum",
    "load_max",
    "load_min",
    "load_avg",
    "without_relations",
    "replicate",
    "delete_quietly",
    "fill",
    "quietly",
    "factory",
];

/// The Rust field for a column: its name, unless that is a keyword or the name
/// of a method `#[model]` generates (`create` becomes `create_column`).
fn column_field_name(column: &str) -> String {
    // A `sharedInbox` column becomes a `shared_inbox` field with `#[column("sharedInbox")]`.
    let name = snake(column);
    if MODEL_METHODS.contains(&name.as_str()) { format!("{name}_column") } else { ident(&name) }
}

/// Types `#[model]` generates next to each model, such as `PostRow`.
fn is_generated_type(model: &str, other: &str) -> bool {
    other.strip_prefix(model).is_some_and(|suffix| matches!(suffix, "Row" | "Create" | "Update" | "MassUpdate"))
}

fn todo_relation(message: &str) -> Relation {
    Relation { attribute: String::new(), field: format!("// {TODO}: {message}"), ty: String::new() }
}

fn relation_attribute(name: &str, args: &[String]) -> String {
    if args.is_empty() { format!("#[{name}]") } else { format!("#[{name}({})]", args.join(", ")) }
}

/// The relationship kinds converted to fields. The relation-cycle check reads
/// this too, so it sees the same relationships the models declare.
pub(super) fn is_converted_relation(name: &str) -> bool {
    matches!(name, "hasMany" | "hasOne" | "belongsTo" | "belongsToMany")
}

fn is_relation(name: &str) -> bool {
    matches!(
        name,
        "hasMany"
            | "hasOne"
            | "belongsTo"
            | "belongsToMany"
            | "hasManyThrough"
            | "hasOneThrough"
            | "morphTo"
            | "morphOne"
            | "morphMany"
            | "morphToMany"
            | "morphedByMany"
    )
}

fn is_relation_method(method: &Method) -> bool {
    method.single_return().is_some_and(|expr| {
        let (root, calls) = expr.flatten_chain();
        matches!(root, ChainRoot::Expr(Expr::Var(var)) if var == "this")
            && calls.first().is_some_and(|call| is_relation(call.name))
    })
}

fn is_accessor(method: &Method) -> bool {
    let name = method.name.as_str();
    (name.starts_with("get") || name.starts_with("set"))
        && name.ends_with("Attribute")
        && name.len() > "getAttribute".len()
        || method.return_type.as_ref().and_then(|hint| hint.single()).is_some_and(|ty| short_name(ty) == "Attribute")
}

/// The model's casts, from `$casts` or a `casts()` method.
fn casts(class: &Class) -> BTreeMap<String, String> {
    let from_property = class.property("casts").and_then(|property| property.default.as_ref());
    let from_method = class.method("casts").and_then(Method::single_return);
    let Some(items) = from_property.or(from_method).and_then(Expr::as_array) else { return BTreeMap::new() };
    items
        .iter()
        .filter_map(|item| {
            let key = item.key.as_ref()?.as_str()?.to_owned();
            let value = match &item.value {
                Expr::String(value) => value.clone(),
                Expr::ClassName(class) => class.clone(),
                _ => return None,
            };
            Some((key, value))
        })
        .collect()
}

fn string_property(class: &Class, name: &str) -> Option<String> {
    class.property(name)?.default.as_ref()?.as_str().map(str::to_owned)
}

fn string_list_property(class: &Class, name: &str) -> Vec<String> {
    class
        .property(name)
        .and_then(|property| property.default.as_ref())
        .and_then(Expr::as_string_list)
        .unwrap_or_default()
}

/// The singular model name a table implies: `blog_posts` gives `BlogPost`.
pub fn model_for_table(table: &str) -> String {
    crate::codegen::naming::pascal(&singular(table))
}

/// Whether `text` uses `name` as a whole word.
fn mentions(text: &str, name: &str) -> bool {
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    text.match_indices(name).any(|(start, _)| {
        let before = text[..start].chars().next_back();
        let after = text[start + name.len()..].chars().next();
        !before.is_some_and(is_word) && !after.is_some_and(is_word)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::registry::ModelInfo;
    use crate::diagnostics::Diagnostics;
    use crate::php;
    use crate::project::FileKind;

    fn schema() -> Schema {
        let mut schema = Schema::new();
        let users = schema.create("users");
        let mut id = Column::new("id", ColumnKind::Integer);
        id.auto_increment = true;
        users.upsert(id.clone());
        users.upsert(Column::new("name", ColumnKind::Text));
        users.upsert(Column::new("email", ColumnKind::Text));
        users.upsert(Column::new("email_verified_at", ColumnKind::Timestamp).nullable());
        users.upsert(Column::new("password", ColumnKind::Text));
        users.upsert(Column::new("is_admin", ColumnKind::Integer));
        users.upsert(Column::new("remember_token", ColumnKind::RememberToken).nullable());
        users.upsert(Column::new("created_at", ColumnKind::Timestamp).nullable());
        users.upsert(Column::new("updated_at", ColumnKind::Timestamp).nullable());
        let posts = schema.create("posts");
        posts.upsert(id);
        posts.upsert(Column::new("user_id", ColumnKind::Integer));
        posts.upsert(Column::new("editor_id", ColumnKind::Integer).nullable());
        let mut views = Column::new("views", ColumnKind::Integer);
        views.has_default = true;
        posts.upsert(views);
        posts.upsert(Column::new("type", ColumnKind::Text));
        schema
    }

    fn registry() -> Registry {
        let mut registry = Registry::default();
        for name in ["User", "Post", "Tag"] {
            registry.models.insert(
                format!("App\\Models\\{name}"),
                ModelInfo { name: name.to_owned(), module: snake(name), table: table_for_model(name) },
            );
        }
        registry
    }

    fn run(source: &str) -> (OutputTree, Diagnostics) {
        let file = SourceFile {
            path: "app/Models/X.php".into(),
            relative: "app/Models/X.php".into(),
            kind: FileKind::Model,
            php: php::parse("x.php", source),
        };
        let mut output = OutputTree::new();
        let mut sink = Diagnostics::new();
        convert(
            &file,
            &schema(),
            &registry(),
            &RelationCycles::default(),
            &mut output,
            &mut FileDiagnostics::new("app/Models/X.php", &mut sink),
        );
        (output, sink)
    }

    #[test]
    fn names_fields_after_columns() {
        assert_eq!(column_field_name("sharedInbox"), "shared_inbox");
        assert_eq!(column_field_name("type"), "r#type");
        assert_eq!(column_field_name("create"), "create_column");
    }

    #[test]
    fn matches_whole_words_only() {
        assert!(mentions("pub amount: Option<Decimal>,", "Decimal"));
        assert!(!mentions("pub amount: DecimalString,", "Decimal"));
    }

    #[test]
    fn converts_a_user_model() {
        let (output, _) = run(r"<?php
namespace App\Models;

use Illuminate\Foundation\Auth\User as Authenticatable;

class User extends Authenticatable
{
    protected $fillable = ['name', 'email', 'password'];
    protected $hidden = ['password', 'remember_token'];

    protected function casts(): array
    {
        return ['email_verified_at' => 'datetime', 'password' => 'hashed', 'is_admin' => 'boolean'];
    }

    public function posts()
    {
        return $this->hasMany(Post::class);
    }
}
");
        assert_eq!(
            output.render("src/models/user.rs").unwrap(),
            r"//! Converted from `app/Models/X.php` by lara2rust.

use laravel::auth::RememberToken;
use laravel::hash::PasswordHash;
use laravel::model::{HasMany, model};
use laravel::time::Timestamp;

use crate::models::Post;

#[model]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub email_verified_at: Option<Timestamp>,
    #[serde(skip)]
    pub password: PasswordHash,
    pub is_admin: bool,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,

    #[has_many]
    pub posts: HasMany<Post>,
}
"
        );
        assert_eq!(output.render("src/models/mod.rs").unwrap(), "mod user;\npub use user::User;\n");
    }

    #[test]
    fn avoids_names_the_model_macro_reserves() {
        let mut schema = schema();
        let pages = schema.create("pages");
        let mut uuid = Column::new("uuid", ColumnKind::Uuid);
        uuid.primary = true;
        uuid.nullable = true;
        pages.upsert(uuid);
        pages.upsert(Column::new("create", ColumnKind::Boolean));
        pages.upsert(Column::new("owned_by", ColumnKind::Integer));
        let mut registry = registry();
        for name in ["Page", "PageRow"] {
            registry.models.insert(
                format!("App\\Models\\{name}"),
                ModelInfo { name: name.to_owned(), module: snake(name), table: table_for_model(name) },
            );
        }
        let rows = schema.create("page_rows");
        rows.upsert(Column::new("id", ColumnKind::Integer));
        rows.upsert(Column::new("page_id", ColumnKind::Uuid));

        let file = SourceFile {
            path: "app/Models/Page.php".into(),
            relative: "app/Models/Page.php".into(),
            kind: FileKind::Model,
            php: php::parse(
                "x.php",
                r"<?php
namespace App\Models;
class Page extends Model
{
    public function ownedBy() { return $this->belongsTo(User::class, 'owned_by'); }
    public function rows() { return $this->hasMany(PageRow::class, 'page_id', 'uuid'); }
}
",
            ),
        };
        let mut output = OutputTree::new();
        let mut sink = Diagnostics::new();
        convert(
            &file,
            &schema,
            &registry,
            &RelationCycles::default(),
            &mut output,
            &mut FileDiagnostics::new("app/Models/Page.php", &mut sink),
        );
        let rust = output.render("src/models/page.rs").unwrap();

        assert!(rust.contains("    #[key]\n    pub uuid: Uuid,"), "{rust}");
        assert!(rust.contains("    #[column(\"create\")]\n    pub create_column: bool,"), "{rust}");
        assert!(
            rust.contains("    #[belongs_to(foreign_key = \"owned_by\")]\n    pub owned_by_relation: BelongsTo<User>,")
        );
        assert!(rust.contains("pub rows: HasMany<crate::models::PageRow>,"), "{rust}");
        assert!(rust.contains("use crate::models::User;"), "{rust}");
    }

    #[test]
    fn leaves_out_relationships_that_close_a_large_cycle() {
        let file = SourceFile {
            path: "app/Models/Post.php".into(),
            relative: "app/Models/Post.php".into(),
            kind: FileKind::Model,
            php: php::parse(
                "x.php",
                r"<?php namespace App\Models; class Post extends Model {
                    public function user() { return $this->belongsTo(User::class); }
                    public function tags() { return $this->belongsToMany(Tag::class); }
                }",
            ),
        };
        let mut cycles = RelationCycles::default();
        cycles.leave_out(r"App\Models\Post", "tags", 40);
        let (mut output, mut sink) = (OutputTree::new(), Diagnostics::new());
        let mut diags = FileDiagnostics::new("app/Models/Post.php", &mut sink);
        convert(&file, &schema(), &registry(), &cycles, &mut output, &mut diags);
        let rust = output.render("src/models/post.rs").unwrap();
        assert!(rust.contains("use laravel::model::{BelongsTo, model};"), "{rust}");
        assert!(rust.contains("use crate::models::User;"), "{rust}");
        assert!(rust.contains("declare `#[belongs_to_many] pub tags: BelongsToMany<Tag>,` once"), "{rust}");
        assert!(sink.iter().any(|diag| diag.code == "model-relation-cycle"));
    }

    #[test]
    fn converts_relationships_and_quotes_the_rest() {
        let (output, diags) = run(r"<?php
namespace App\Models;

class Post extends Model
{
    use SoftDeletes;

    public function user() { return $this->belongsTo(User::class); }
    public function editor() { return $this->belongsTo(User::class); }
    public function tags() { return $this->belongsToMany(Tag::class)->withTimestamps(); }
    public function comments() { return $this->morphMany(Comment::class, 'commentable'); }

    public function scopePublished($query)
    {
        return $query->whereNotNull('published_at');
    }
}
");
        let rust = output.render("src/models/post.rs").unwrap();
        assert!(rust.contains("use laravel::model::{BelongsTo, BelongsToMany, model};"), "{rust}");
        assert!(rust.contains("use crate::models::{Tag, User};"));
        assert!(rust.contains("    #[default]\n    pub views: i64,"));
        assert!(rust.contains("    pub r#type: String,") || rust.contains("#[column(\"type\")]"), "{rust}");
        assert!(rust.contains("    #[belongs_to]\n    pub user: BelongsTo<User>,"));
        assert!(rust.contains("    #[belongs_to]\n    pub editor: BelongsTo<Option<User>>,"));
        assert!(rust.contains("    #[belongs_to_many]\n    pub tags: BelongsToMany<Tag>,"));
        assert!(rust.contains("// TODO(lara2rust): port the `morphMany` relationship `comments` by hand."), "{rust}");
        assert!(rust.contains("// Scope `published`: write `pub fn published() -> laravel::db::Condition` in an `impl Post` block.\n//     public function scopePublished($query)\n//     {\n//         return $query->whereNotNull('published_at');\n//     }"), "{rust}");
        let codes: Vec<_> = diags.iter().map(|diag| diag.code).collect();
        assert!(codes.contains(&"model-soft-deletes"));
        assert!(codes.contains(&"model-scope"));
        assert!(codes.contains(&"model-relation-modifier"));
    }
}
