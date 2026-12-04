//! Translates Laravel validation rules into `#[laravel::input]` structs.
//!
//! Laravel validates a loosely typed array against rule strings. Laravel for
//! Rust validates a typed struct, so each field's Rust type is inferred from
//! its rules (`integer` gives `i64`, `nullable` gives `Option<T>`, ...), and
//! the rest of the rules become `#[validate(...)]` attributes.

use std::collections::BTreeMap;

use crate::codegen::naming::{ident, snake};
use crate::codegen::{RustWriter, TODO, string_literal};
use crate::diagnostics::FileDiagnostics;
use crate::php::{ArrayItem, ChainRoot, Expr, Method, short_name};
use crate::schema::{ColumnKind, Table};

/// Who may submit an input struct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Authorize {
    Anyone,
    Authenticated,
    /// The PHP `authorize` logic could not be translated; it is quoted, and
    /// the struct requires an authenticated user until it is ported.
    Todo(String),
}

/// An input struct ready to be written.
#[derive(Debug, Clone)]
pub struct InputStruct {
    pub name: String,
    pub authorize: Authorize,
    /// The model the struct fills, if it is a fill struct.
    pub fills: Option<String>,
    pub fields: Vec<InputField>,
    /// Notes written above the struct.
    pub notes: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct InputField {
    /// The input key, such as `first_name`.
    pub key: String,
    pub ty: String,
    pub rules: Vec<String>,
    pub attributes: Vec<String>,
    pub todos: Vec<String>,
    /// Whether the field maps onto a column of the filled model.
    pub column: bool,
    is_password: bool,
    is_file: bool,
    wrapper: Wrapper,
    base: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wrapper {
    Plain,
    Option,
    Sometimes,
    SometimesOption,
    /// A `bool` that defaults to `false`, for an optional checkbox.
    DefaultBool,
}

/// The kind of value a field holds, which decides how `min`, `max`, and
/// `size` are translated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ValueKind {
    Text,
    Number,
    List,
    File,
}

/// A rule as written in PHP: a string such as `max:255`, or a rule object.
enum RuleSpec<'a> {
    Text { name: String, params: Vec<String> },
    Object(&'a Expr),
}

/// Builds input structs, collecting the imports they need.
#[derive(Debug, Default)]
pub struct InputBuilder {
    pub imports: std::collections::BTreeSet<String>,
    /// Model classes and their tables, so `Rule::unique(User::class)` can name `users`.
    pub model_tables: BTreeMap<String, String>,
}

impl InputBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_model_tables(model_tables: BTreeMap<String, String>) -> Self {
        Self { model_tables, ..Self::default() }
    }

    /// Builds a struct from a PHP rules array such as the one `rules()` returns.
    #[expect(
        clippy::too_many_arguments,
        reason = "each argument is a distinct input from the request class or the handler"
    )]
    pub fn build(
        &mut self,
        name: &str,
        rules: &[ArrayItem],
        authorize: Authorize,
        fills: Option<(&str, &Table)>,
        labels: &BTreeMap<String, String>,
        diags: &mut FileDiagnostics<'_>,
        line: Option<usize>,
    ) -> InputStruct {
        let mut grouped: Vec<(String, Vec<RuleSpec<'_>>, Vec<RuleSpec<'_>>)> = Vec::new();
        let mut notes = Vec::new();

        for item in rules {
            let Some(key) = item.key.as_ref().and_then(Expr::as_str) else {
                diags.todo("validation-dynamic-key", line, "a rules array entry without a literal key was skipped");
                notes.push("A rule without a literal field name was skipped.".to_owned());
                continue;
            };
            if key == "*" || key.starts_with("*.") {
                diags.todo(
                    "validation-root-wildcard",
                    line,
                    format!("the rule for `{key}` validates the request body as a list or map, not as named fields"),
                );
                notes.push(format!(
                    "`{key}`: the body is a list or map, so accept it as `Json<…>` and validate each entry by hand."
                ));
                continue;
            }
            let specs = rule_specs(&item.value);
            let (base, element) = match key.split_once('.') {
                Some((base, "*")) => (base, true),
                Some(_) => {
                    diags.todo(
                        "validation-nested-field",
                        line,
                        format!("the nested field `{key}` needs a nested input struct"),
                    );
                    notes.push(format!("`{key}`: declare a nested `#[laravel::input]` struct for this field."));
                    continue;
                }
                None => (key, false),
            };
            let index = grouped.iter().position(|(existing, _, _)| existing == base).unwrap_or_else(|| {
                grouped.push((base.to_owned(), Vec::new(), Vec::new()));
                grouped.len() - 1
            });
            if element {
                grouped[index].2.extend(specs);
            } else {
                grouped[index].1.extend(specs);
            }
        }

        let mut fields: Vec<InputField> = grouped
            .iter()
            .map(|(key, specs, element_specs)| self.field(key, specs, element_specs, labels.get(key), diags, line))
            .collect();

        let fills = fills.and_then(|(model, table)| self.apply_fills(model, table, &mut fields, &mut notes));
        for field in &mut fields {
            field.ty = wrap(field.wrapper, &field.base);
            if field.wrapper == Wrapper::DefaultBool {
                field.attributes.push("#[serde(default)]".to_owned());
            }
            if matches!(field.wrapper, Wrapper::Sometimes | Wrapper::SometimesOption) {
                self.imports.insert("laravel::validation::Sometimes".to_owned());
            }
        }
        if let Authorize::Todo(_) = &authorize {
            diags.todo(
                "validation-authorize",
                line,
                "the `authorize` logic was not translated; the input requires a logged-in user until you port it",
            );
        }
        InputStruct { name: name.to_owned(), authorize, fills, fields, notes }
    }

    fn field(
        &mut self,
        key: &str,
        specs: &[RuleSpec<'_>],
        element_specs: &[RuleSpec<'_>],
        label: Option<&String>,
        diags: &mut FileDiagnostics<'_>,
        line: Option<usize>,
    ) -> InputField {
        let has = |name: &str| specs.iter().any(|spec| matches!(spec, RuleSpec::Text { name: n, .. } if n == name));
        let has_object = |class: &str| {
            specs.iter().any(|spec| matches!(spec, RuleSpec::Object(expr) if object_class(expr) == Some(class)))
        };

        let is_file = ["file", "image", "mimes", "mimetypes", "extensions", "dimensions"].iter().any(|name| has(name))
            || has_object("File");
        let is_password =
            has_object("Password") || has("current_password") || (key.contains("password") && has("confirmed"));
        let kind = if is_file {
            ValueKind::File
        } else if has("array") || has("list") || !element_specs.is_empty() {
            ValueKind::List
        } else if has("integer") || has("int") || has("numeric") || has("decimal") {
            ValueKind::Number
        } else {
            ValueKind::Text
        };

        let base = if is_file {
            self.imports.insert("laravel::http::UploadedFile".to_owned());
            "UploadedFile".to_owned()
        } else if is_password {
            self.imports.insert("laravel::hash::Password".to_owned());
            "Password".to_owned()
        } else if kind == ValueKind::List {
            format!("Vec<{}>", Self::element_type(element_specs))
        } else if has("integer") || has("int") {
            "i64".to_owned()
        } else if has("decimal") {
            self.imports.insert("laravel::numeric::Decimal".to_owned());
            "Decimal".to_owned()
        } else if has("numeric") {
            "f64".to_owned()
        } else if has("boolean") || has("bool") || has("accepted") || has("declined") {
            "bool".to_owned()
        } else if has("date") && !has("date_format") {
            self.imports.insert("laravel::time::civil::Date".to_owned());
            "Date".to_owned()
        } else {
            "String".to_owned()
        };

        let required = has("required") || has("accepted") || has("present");
        let nullable = has("nullable");
        let wrapper = if has("sometimes") {
            if nullable { Wrapper::SometimesOption } else { Wrapper::Sometimes }
        } else if required && !nullable {
            Wrapper::Plain
        } else if base == "bool" && !nullable {
            Wrapper::DefaultBool
        } else {
            Wrapper::Option
        };

        let mut field = InputField {
            key: key.to_owned(),
            ty: String::new(),
            rules: Vec::new(),
            attributes: Vec::new(),
            todos: Vec::new(),
            column: false,
            is_password,
            is_file,
            wrapper,
            base,
        };
        for spec in specs {
            self.translate(spec, kind, &mut field, diags, line);
        }
        let element_rules = self.element_rules(element_specs, &mut field, diags, line);
        if !element_rules.is_empty() {
            field.rules.push(format!("each({})", element_rules.join(", ")));
        }
        if let Some(label) = label {
            field.rules.push(format!("label = {}", string_literal(label)));
        }
        let rust_name = field_name(key);
        if rust_name.trim_start_matches("r#") != key {
            field.attributes.push(format!("#[serde(rename = {})]", string_literal(key)));
        }
        field
    }

    fn element_type(specs: &[RuleSpec<'_>]) -> &'static str {
        let has = |name: &str| specs.iter().any(|spec| matches!(spec, RuleSpec::Text { name: n, .. } if n == name));
        if has("integer") || has("int") {
            "i64"
        } else if has("numeric") {
            "f64"
        } else if has("boolean") {
            "bool"
        } else if has("array") {
            "serde_json::Value"
        } else {
            "String"
        }
    }

    fn element_rules(
        &mut self,
        specs: &[RuleSpec<'_>],
        field: &mut InputField,
        diags: &mut FileDiagnostics<'_>,
        line: Option<usize>,
    ) -> Vec<String> {
        if specs.is_empty() {
            return Vec::new();
        }
        let has = |name: &str| specs.iter().any(|spec| matches!(spec, RuleSpec::Text { name: n, .. } if n == name));
        let kind = if has("integer") || has("int") || has("numeric") { ValueKind::Number } else { ValueKind::Text };
        let mut element = InputField { rules: Vec::new(), todos: Vec::new(), ..field.clone() };
        for spec in specs {
            self.translate(spec, kind, &mut element, diags, line);
        }
        field.todos.extend(element.todos);
        element.rules
    }

    /// Translates one rule, adding Rust rules (or a TODO) to the field.
    fn translate(
        &mut self,
        spec: &RuleSpec<'_>,
        kind: ValueKind,
        field: &mut InputField,
        diags: &mut FileDiagnostics<'_>,
        line: Option<usize>,
    ) {
        let result = match spec {
            RuleSpec::Text { name, params } => text_rule(name, params, kind, &field.base, &self.model_tables),
            RuleSpec::Object(expr) => object_rule(expr, &field.key, &self.model_tables),
        };
        match result {
            Ok(rules) => {
                for rule in rules {
                    // Laravel checks each element of an array against `exists`/`unique`.
                    let rule =
                        if kind == ValueKind::List && (rule.starts_with("exists(") || rule.starts_with("unique(")) {
                            format!("each({rule})")
                        } else {
                            rule
                        };
                    let this_rule = rule_name(&rule);
                    if field.rules.iter().any(|existing| rule_name(existing) == this_rule) {
                        let message = format!(
                            "a second `{this_rule}` rule cannot be declared on one field; check `{rule}` in the handler"
                        );
                        diags.todo("validation-duplicate-rule", line, format!("`{}`: {message}", field.key));
                        field.todos.push(message);
                        continue;
                    }
                    field.rules.push(self.shorten_model_paths(rule));
                }
            }
            Err(message) => {
                diags.todo("validation-rule", line, format!("`{}`: {message}", field.key));
                field.todos.push(message);
            }
        }
    }

    /// Replaces `crate::models::Post` in a rule with `Post`, importing it.
    fn shorten_model_paths(&mut self, mut rule: String) -> String {
        const PREFIX: &str = "crate::models::";
        while let Some(start) = rule.find(PREFIX) {
            let rest = &rule[start + PREFIX.len()..];
            let end = rest.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(rest.len());
            let model = rest[..end].to_owned();
            self.imports.insert(format!("{PREFIX}{model}"));
            rule.replace_range(start..start + PREFIX.len() + end, &model);
        }
        rule
    }

    /// Makes the struct a fill struct for `model` when its fields fit the
    /// table's columns, typing those fields like the columns.
    fn apply_fills(
        &mut self,
        model: &str,
        table: &Table,
        fields: &mut [InputField],
        notes: &mut Vec<String>,
    ) -> Option<String> {
        let mut any_column = false;
        for field in fields.iter() {
            let Some(column) = table.column(&field.key) else { continue };
            if field.is_password || field.is_file {
                continue;
            }
            if !column.nullable && matches!(field.wrapper, Wrapper::Option) && !column.has_default {
                notes.push(format!(
                    "Not a fill struct for `{model}`: `{}` is optional here but required by the `{}` table.",
                    field.key, table.name
                ));
                return None;
            }
            any_column = true;
        }
        if !any_column {
            return None;
        }
        for field in fields.iter_mut() {
            match table.column(&field.key) {
                Some(column) if !field.is_password && !field.is_file => {
                    field.column = true;
                    let rust = column.kind.rust_type();
                    if column.kind != ColumnKind::RememberToken {
                        if let Some(import) = rust.import {
                            self.imports.insert(import.to_owned());
                        }
                        field.base = rust.name.to_owned();
                    }
                    if column.nullable && field.wrapper == Wrapper::Plain {
                        field.wrapper = Wrapper::Option;
                    }
                    // An optional checkbox decoded as `false` would overwrite the
                    // column on every update; `Sometimes` leaves it untouched
                    // when the request omits it, as Laravel does.
                    if field.wrapper == Wrapper::DefaultBool {
                        field.wrapper = if column.nullable { Wrapper::SometimesOption } else { Wrapper::Sometimes };
                    }
                }
                _ => field.attributes.push("#[fill(skip)]".to_owned()),
            }
        }
        Some(model.to_owned())
    }
}

fn wrap(wrapper: Wrapper, base: &str) -> String {
    match wrapper {
        Wrapper::Plain | Wrapper::DefaultBool => base.to_owned(),
        Wrapper::Option => format!("Option<{base}>"),
        Wrapper::Sometimes => format!("Sometimes<{base}>"),
        Wrapper::SometimesOption => format!("Sometimes<Option<{base}>>"),
    }
}

/// Splits a field's rules into specs: `'required|max:255'` or `['required', Rule::unique(...)]`.
fn rule_specs(value: &Expr) -> Vec<RuleSpec<'_>> {
    match value {
        Expr::String(text) => text.split('|').filter(|part| !part.is_empty()).map(parse_text_rule).collect(),
        // Laravel does not split the strings of a rules array on `|`, which is
        // how a regex containing `|` is written.
        Expr::Array(items) => items
            .iter()
            .map(|item| match &item.value {
                Expr::String(text) => parse_text_rule(text),
                other => fluent_rule(other).unwrap_or(RuleSpec::Object(other)),
            })
            .collect(),
        other => vec![fluent_rule(other).unwrap_or(RuleSpec::Object(other))],
    }
}

/// `Rule::required()`, `Rule::string()`, and other fluent rules without
/// arguments or chained calls are the text rule of the same name.
fn fluent_rule(expr: &Expr) -> Option<RuleSpec<'static>> {
    let Expr::StaticCall { class, method, args } = expr else { return None };
    let handled = matches!(
        method.as_str(),
        "unique"
            | "exists"
            | "in"
            | "notIn"
            | "enum"
            | "requiredIf"
            | "prohibitedIf"
            | "excludeIf"
            | "when"
            | "dimensions"
    );
    (short_name(class) == "Rule" && args.is_empty() && !handled)
        .then(|| RuleSpec::Text { name: crate::codegen::naming::snake(method), params: Vec::new() })
}

fn parse_text_rule(text: &str) -> RuleSpec<'static> {
    let (name, params) = text.split_once(':').map_or((text, ""), |(name, params)| (name, params));
    let params = if name == "regex" || name == "not_regex" {
        vec![params.to_owned()]
    } else if params.is_empty() {
        Vec::new()
    } else {
        params.split(',').map(|param| param.trim().to_owned()).collect()
    };
    RuleSpec::Text { name: name.trim().to_owned(), params }
}

/// The short class a rule object starts from: `Rule`, `Password`, `File`, ...
fn object_class(expr: &Expr) -> Option<&str> {
    match expr.flatten_chain().0 {
        ChainRoot::Static(class) => Some(short_name(class)),
        ChainRoot::Expr(Expr::New { class, .. }) => Some(short_name(class)),
        _ => None,
    }
}

fn quoted(values: &[String]) -> String {
    values.iter().map(|value| string_literal(value)).collect::<Vec<_>>().join(", ")
}

fn field_ref(name: &str) -> Result<String, String> {
    if name.contains('.') {
        Err(format!("rules that compare with the nested field `{name}` need a nested struct"))
    } else {
        Ok(ident(name))
    }
}

fn number(param: &str) -> Result<String, String> {
    param.parse::<f64>().map(|_| param.to_owned()).map_err(|_| format!("`{param}` is not a number"))
}

fn float(param: &str) -> Result<String, String> {
    let value: f64 = param.parse().map_err(|_| format!("`{param}` is not a number"))?;
    let text = value.to_string();
    Ok(if text.contains('.') { text } else { format!("{text}.0") })
}

/// Translates a rule written as text, such as `max:255`.
fn text_rule(
    name: &str,
    params: &[String],
    kind: ValueKind,
    base: &str,
    tables: &BTreeMap<String, String>,
) -> Result<Vec<String>, String> {
    let param =
        |index: usize| params.get(index).map(String::as_str).ok_or_else(|| format!("`{name}` is missing a parameter"));
    let one = |rule: String| Ok(vec![rule]);
    match name {
        // Type rules are expressed by the field's Rust type.
        "string" | "integer" | "int" | "numeric" | "boolean" | "bool" | "array" | "list" | "nullable" | "sometimes" => {
            Ok(Vec::new())
        }
        "date" if base == "Date" => Ok(Vec::new()),
        "required" | "filled" | "present" | "missing" | "prohibited" | "accepted" | "declined" | "confirmed"
        | "email" | "alpha" | "alpha_num" | "alpha_dash" | "ascii" | "lowercase" | "uppercase" | "uuid" | "ulid"
        | "ip" | "ipv4" | "ipv6" | "mac_address" | "json" | "timezone" | "hex_color" | "distinct" | "bail" | "date"
        | "file" | "image" | "current_password" => {
            if name == "email" && !params.is_empty() {
                return Ok(vec!["email".to_owned()]);
            }
            if matches!(name, "alpha" | "alpha_num" | "alpha_dash") && params.iter().any(|param| param == "ascii") {
                return Ok(vec![name.to_owned(), "ascii".to_owned()]);
            }
            if name == "uuid" && !params.is_empty() {
                return one(format!("uuid({})", number(param(0)?)?));
            }
            if name == "distinct" && !params.is_empty() {
                return Ok(vec!["distinct".to_owned()]);
            }
            one(name.to_owned())
        }
        "url" | "active_url" => {
            if params.is_empty() {
                one("url".to_owned())
            } else {
                one(format!("url({})", quoted(params)))
            }
        }
        "max" | "min" => {
            let value = number(param(0)?)?;
            let rule = match (kind, name) {
                (ValueKind::Text, "max") => "max_length",
                (ValueKind::Text, _) => "min_length",
                (ValueKind::Number, "max") => "max_value",
                (ValueKind::Number, _) => "min_value",
                (ValueKind::List, "max") => "max_items",
                (ValueKind::List, _) => "min_items",
                (ValueKind::File, "max") => "max_kilobytes",
                (ValueKind::File, _) => "min_kilobytes",
            };
            one(format!("{rule}({value})"))
        }
        "between" => {
            let (low, high) = (param(0)?, param(1)?);
            match kind {
                ValueKind::Number => one(format!("between({}, {})", float(low)?, float(high)?)),
                ValueKind::Text => {
                    Ok(vec![format!("min_length({})", number(low)?), format!("max_length({})", number(high)?)])
                }
                ValueKind::List => {
                    Ok(vec![format!("min_items({})", number(low)?), format!("max_items({})", number(high)?)])
                }
                ValueKind::File => {
                    Ok(vec![format!("min_kilobytes({})", number(low)?), format!("max_kilobytes({})", number(high)?)])
                }
            }
        }
        "size" => {
            let value = number(param(0)?)?;
            match kind {
                ValueKind::Number => Ok(vec![format!("min_value({value})"), format!("max_value({value})")]),
                ValueKind::Text => Ok(vec![format!("min_length({value})"), format!("max_length({value})")]),
                ValueKind::List => Ok(vec![format!("min_items({value})"), format!("max_items({value})")]),
                ValueKind::File => Ok(vec![format!("min_kilobytes({value})"), format!("max_kilobytes({value})")]),
            }
        }
        "in" => one(format!("one_of({})", quoted(params))),
        "not_in" => one(format!("not_one_of({})", quoted(params))),
        "starts_with" | "ends_with" | "doesnt_start_with" | "doesnt_end_with" | "mimes" | "extensions" => {
            one(format!("{name}({})", quoted(params)))
        }
        "mimetypes" => one(format!("mimes({})", quoted(params))),
        "digits" | "min_digits" | "max_digits" | "multiple_of" => one(format!("{name}({})", number(param(0)?)?)),
        "digits_between" => one(format!("digits_between({}, {})", number(param(0)?)?, number(param(1)?)?)),
        "decimal" => match params {
            [places] => one(format!("decimal({})", number(places)?)),
            [low, high] => one(format!("decimal({}, {})", number(low)?, number(high)?)),
            _ => Err("`decimal` needs one or two parameters".to_owned()),
        },
        "same" | "different" => one(format!("{name}({})", field_ref(param(0)?)?)),
        "gt" | "gte" | "lt" | "lte" => {
            let other = param(0)?;
            if other.parse::<f64>().is_ok() {
                let rule = match name {
                    "gte" => "min_value",
                    "lte" => "max_value",
                    _ => {
                        return Err(format!(
                            "`{name}:{other}` compares with a number; use `min_value` or `max_value` with the exact bound"
                        ));
                    }
                };
                return one(format!("{rule}({other})"));
            }
            one(format!("{name}({})", field_ref(other)?))
        }
        "after" | "after_or_equal" | "before" | "before_or_equal" | "date_equals" => {
            let other = param(0)?;
            let special = match (name, other) {
                ("after", "today") => Some("after_today"),
                ("after_or_equal", "today") => Some("today_or_after"),
                ("before", "today") => Some("before_today"),
                ("before_or_equal", "today") => Some("today_or_before"),
                (_, "today" | "tomorrow" | "yesterday" | "now") => {
                    return Err(format!(
                        "`{name}:{other}` has no direct equivalent; use `after_today`, `today_or_after`, `before_today`, or `today_or_before`"
                    ));
                }
                _ => None,
            };
            match special {
                Some(rule) => one(rule.to_owned()),
                None if other.chars().any(|c| c.is_ascii_digit()) => {
                    Err(format!("`{name}:{other}` compares with a fixed date; check it in the handler"))
                }
                None => one(format!("{name}({})", field_ref(other)?)),
            }
        }
        "date_format" => {
            let formats: Result<Vec<String>, String> = params.iter().map(|format| php_date_format(format)).collect();
            one(format!("date_format({})", quoted(&formats?)))
        }
        "regex" | "not_regex" => one(format!("{name}({})", rust_regex(param(0)?)?)),
        "required_if" | "required_unless" | "prohibited_if" | "prohibited_unless" | "accepted_if" | "declined_if" => {
            let other = field_ref(param(0)?)?;
            let values = &params[1..];
            if values.is_empty() {
                return Err(format!("`{name}` is missing the value to compare with"));
            }
            one(format!("{name}({other}, {})", quoted(values)))
        }
        "required_with" | "required_with_all" | "required_without" | "required_without_all" | "prohibits" => {
            let fields: Result<Vec<String>, String> = params.iter().map(|field| field_ref(field)).collect();
            one(format!("{name}({})", fields?.join(", ")))
        }
        "required_if_accepted" | "required_if_declined" | "prohibited_if_accepted" | "prohibited_if_declined" => {
            one(format!("{name}({})", field_ref(param(0)?)?))
        }
        "exists" | "unique" => {
            let table = param(0)?;
            let resolved;
            let table = if table.contains('\\') {
                resolved = table_of_model(table.trim_start_matches('\\'), tables);
                resolved.as_str()
            } else {
                table.rsplit('.').next().unwrap_or(table)
            };
            if name == "unique" && params.len() > 2 {
                return Err("`unique` with an ignored ID: use `unique(\"table\", \"column\", ignore = route(\"...\"))` or a `rules` function".to_owned());
            }
            match params.get(1).filter(|column| !column.is_empty() && column.as_str() != "NULL") {
                Some(column) => one(format!("{name}({}, {})", string_literal(table), string_literal(column))),
                None => one(format!("{name}({})", string_literal(table))),
            }
        }
        "password" => one("current_password".to_owned()),
        other => Err(format!("the `{other}` rule has no direct translation")),
    }
}

/// The name of a translated rule: `unique("posts")` gives `unique`, and
/// `each(exists("tags"))` gives `each`.
fn rule_name(rule: &str) -> &str {
    rule.split(['(', ' ', '=']).next().unwrap_or(rule)
}

/// The table of a model class: from the project when known, otherwise by
/// Laravel's naming convention.
fn table_of_model(model: &str, tables: &BTreeMap<String, String>) -> String {
    tables.get(model).cloned().unwrap_or_else(|| crate::codegen::naming::table_for_model(short_name(model)))
}

/// Translates a rule object such as `Rule::unique('users')->ignore(...)`.
fn object_rule(expr: &Expr, field: &str, tables: &BTreeMap<String, String>) -> Result<Vec<String>, String> {
    let (root, calls) = expr.flatten_chain();
    let class = match root {
        ChainRoot::Static(class) => short_name(class),
        ChainRoot::Expr(Expr::New { class, .. }) => {
            let class = short_name(class);
            return match class {
                "Enum" => Err("validate the enum by declaring the field as a Rust enum that derives `Enum`".to_owned()),
                other => Err(format!("the custom rule `{other}` needs a `ValidationRule` implementation")),
            };
        }
        _ => return Err("closure rules need a custom `ValidationRule`".to_owned()),
    };
    let Some(first) = calls.first() else { return Err("this rule object has no direct translation".to_owned()) };
    match (class, first.name) {
        ("Rule", "in" | "notIn") => {
            let values =
                first.arg(0, "values").and_then(Expr::as_string_list).ok_or("`Rule::in` needs a literal list")?;
            let rule = if first.name == "in" { "one_of" } else { "not_one_of" };
            Ok(vec![format!("{rule}({})", quoted(&values))])
        }
        ("Rule", "unique" | "exists") => {
            let table = match first.arg(0, "table") {
                Some(Expr::String(table)) => table.clone(),
                Some(Expr::ClassName(model)) => table_of_model(model, tables),
                _ => return Err("the table is not a literal".to_owned()),
            };
            let column = first.arg(1, "column").and_then(Expr::as_str).unwrap_or(field);
            let mut args = vec![string_literal(&table), string_literal(column)];
            for call in &calls[1..] {
                match call.name {
                    "ignore" if first.name == "unique" => {
                        args.push(ignore_target(call.arg(0, "id"), model_of_table(&table, tables).as_deref())?);
                    }
                    other => return Err(format!("`->{other}()` on `Rule::{}` has no direct translation", first.name)),
                }
            }
            Ok(vec![format!("{}({})", first.name, args.join(", "))])
        }
        ("Rule", "enum") => {
            Err("validate the enum by declaring the field as a Rust enum that derives `Enum`".to_owned())
        }
        ("Password", "defaults" | "default" | "min") => {
            let mut options = Vec::new();
            if first.name == "min" {
                options.push(format!(
                    "min = {}",
                    first.arg(0, "size").and_then(Expr::as_int).ok_or("`Password::min` needs a number")?
                ));
            }
            for call in &calls[1..] {
                match call.name {
                    "letters" | "numbers" | "symbols" => options.push(call.name.to_owned()),
                    "mixedCase" => options.push("mixed_case".to_owned()),
                    "max" => options.push(format!(
                        "max = {}",
                        call.arg(0, "size").and_then(Expr::as_int).ok_or("`max` needs a number")?
                    )),
                    "uncompromised" => {
                        return Err(
                            "`uncompromised()` has no equivalent; drop it or check breached passwords yourself"
                                .to_owned(),
                        );
                    }
                    other => return Err(format!("`Password::{other}()` has no direct translation")),
                }
            }
            Ok(vec![if options.is_empty() {
                "password".to_owned()
            } else {
                format!("password({})", options.join(", "))
            }])
        }
        ("File", "image" | "types") => {
            let mut rules = vec![if first.name == "image" {
                "image".to_owned()
            } else {
                let types = first
                    .arg(0, "mimetypes")
                    .and_then(Expr::as_string_or_list)
                    .ok_or("`File::types` needs literal types")?;
                format!("mimes({})", quoted(&types))
            }];
            for call in &calls[1..] {
                match call.name {
                    "max" | "min" => {
                        let size = call.arg(0, "size").and_then(Expr::as_int).ok_or("the size is not a number")?;
                        rules.push(format!("{}_kilobytes({size})", call.name));
                    }
                    other => return Err(format!("`File::{other}()` has no direct translation")),
                }
            }
            Ok(rules)
        }
        _ => Err(format!("`{class}::{}()` has no direct translation", first.name)),
    }
}

/// `->ignore($this->user()->id)` gives `ignore = user`, and
/// `->ignore($this->route('team'))` gives `ignore = route::<Team>("team")`.
///
/// With a table name rather than a typed column, the rule needs the model the
/// route parameter binds, which is the model of the checked table. It is
/// written as `crate::models::Team`; [`InputBuilder`] shortens it to an import.
fn ignore_target(arg: Option<&Expr>, model: Option<&str>) -> Result<String, String> {
    let arg = arg.ok_or("`ignore` needs an argument")?;
    let is_user = matches!(arg, Expr::Prop { object, .. } if is_current_user(object)) || is_current_user(arg);
    if is_user {
        return Ok("ignore = user".to_owned());
    }
    let parameter = match arg {
        Expr::MethodCall { object, method, args }
            if matches!(object.as_ref(), Expr::Var(var) if var == "this") && method == "route" =>
        {
            args.first().and_then(|arg| arg.value.as_str()).map(str::to_owned)
        }
        Expr::Prop { object, name } if matches!(object.as_ref(), Expr::Var(var) if var == "this") => Some(name.clone()),
        _ => None,
    };
    match (parameter, model) {
        (Some(parameter), Some(model)) => Ok(format!("ignore = route::<crate::models::{model}>({})", string_literal(&parameter))),
        (Some(parameter), None) => Err(format!(
            "`ignore` needs the model that `{{{parameter}}}` binds: write `ignore = route::<Model>(\"{parameter}\")`"
        )),
        (None, _) => Err("`ignore` names a record lara2rust cannot resolve; use `ignore = route::<Model>(\"...\")` or a `rules` function".to_owned()),
    }
}

/// The model class whose table is `table`, by its short name.
fn model_of_table(table: &str, tables: &BTreeMap<String, String>) -> Option<String> {
    tables.iter().find(|(_, model_table)| model_table.as_str() == table).map(|(fqcn, _)| short_name(fqcn).to_owned())
}

/// `$this->user()`, `auth()->user()`, `Auth::user()`, `auth()->id()`, ...
pub fn is_current_user(expr: &Expr) -> bool {
    match expr {
        Expr::MethodCall { object, method, .. } => {
            (method == "user" && matches!(object.as_ref(), Expr::Var(var) if var == "this" || var == "request"))
                || (matches!(method.as_str(), "user" | "id")
                    && matches!(object.as_ref(), Expr::FuncCall { name, .. } if name == "auth"))
        }
        Expr::StaticCall { class, method, .. } => {
            short_name(class) == "Auth" && matches!(method.as_str(), "user" | "id")
        }
        _ => false,
    }
}

/// Translates a PHP date format to the strftime format Rust's rule expects.
fn php_date_format(format: &str) -> Result<String, String> {
    let mut out = String::new();
    for c in format.chars() {
        let piece = match c {
            'd' => "%d",
            'j' => "%-d",
            'm' => "%m",
            'n' => "%-m",
            'Y' => "%Y",
            'y' => "%y",
            'H' => "%H",
            'G' => "%-H",
            'h' => "%I",
            'g' => "%-I",
            'i' => "%M",
            's' => "%S",
            'A' => "%p",
            'a' => "%P",
            'D' => "%a",
            'l' => "%A",
            'M' => "%b",
            'F' => "%B",
            'T' => "%Z",
            'P' => "%:z",
            'O' => "%z",
            other if other.is_ascii_alphabetic() => {
                return Err(format!("the date format character `{other}` has no strftime equivalent"));
            }
            '%' => "%%",
            other => {
                out.push(other);
                continue;
            }
        };
        out.push_str(piece);
    }
    Ok(out)
}

/// Translates a PHP regex (`/pattern/flags`) into a Rust raw string literal.
fn rust_regex(php: &str) -> Result<String, String> {
    let delimiter = php.chars().next().ok_or("the regex is empty")?;
    let closing = match delimiter {
        '(' => ')',
        '{' => '}',
        '[' => ']',
        '<' => '>',
        other => other,
    };
    let end = php.rfind(closing).filter(|&end| end > 0).ok_or("the regex has no closing delimiter")?;
    let pattern = &php[delimiter.len_utf8()..end];
    let flags = &php[end + closing.len_utf8()..];
    if ["(?=", "(?!", "(?<=", "(?<!"].iter().any(|look| pattern.contains(look))
        || (1..=9).any(|n| pattern.contains(&format!("\\{n}")))
    {
        return Err(
            "the pattern uses look-around or backreferences, which Rust's regex syntax does not support".to_owned()
        );
    }
    let mut inline = String::new();
    for flag in flags.chars() {
        match flag {
            'i' | 'm' | 's' | 'x' => inline.push(flag),
            'u' | 'D' => {}
            other => return Err(format!("the regex flag `{other}` has no Rust equivalent")),
        }
    }
    let pattern = if inline.is_empty() { pattern.to_owned() } else { format!("(?{inline}){pattern}") };
    if pattern.contains("\"#") {
        return Err("the pattern contains `\"#`, which cannot appear in a raw string".to_owned());
    }
    Ok(if pattern.contains('"') { format!("r#\"{pattern}\"#") } else { format!("r\"{pattern}\"") })
}

/// Reads the authorization rule from a form request's `authorize` method.
pub fn authorize_from(method: Option<&Method>) -> Authorize {
    let Some(method) = method else { return Authorize::Anyone };
    match method.single_return() {
        Some(Expr::Bool(true)) => Authorize::Anyone,
        Some(expr) if checks_login(expr) => Authorize::Authenticated,
        _ => Authorize::Todo(method.source.clone()),
    }
}

/// `auth()->check()`, `Auth::check()`, `$this->user() !== null`, ...
fn checks_login(expr: &Expr) -> bool {
    match expr {
        Expr::MethodCall { object, method, .. } if method == "check" => {
            matches!(object.as_ref(), Expr::FuncCall { name, .. } if name == "auth")
        }
        Expr::StaticCall { class, method, .. } => short_name(class) == "Auth" && method == "check",
        Expr::Raw(text) => {
            let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
            ["$this->user()!==null", "$this->user()!=null", "!is_null($this->user())", "(bool)$this->user()"]
                .contains(&compact.as_str())
        }
        _ => false,
    }
}

/// Reads custom field labels from an `attributes()` method.
pub fn labels_from(method: Option<&Method>) -> BTreeMap<String, String> {
    let Some(items) = method.and_then(Method::single_return).and_then(Expr::as_array) else { return BTreeMap::new() };
    items
        .iter()
        .filter_map(|item| Some((item.key.as_ref()?.as_str()?.to_owned(), item.value.as_str()?.to_owned())))
        .collect()
}

/// Writes an input struct.
pub fn write_struct(writer: &mut RustWriter, input: &InputStruct) {
    for note in &input.notes {
        writer.todo(note);
    }
    if let Authorize::Todo(source) = &input.authorize {
        writer.todo("port this authorization. Until then, any logged-in user may submit the form.");
        writer.quote("", source);
    }
    match &input.fills {
        Some(model) => writer.line(format!("#[laravel::input(fills = {model})]")),
        None => writer.line("#[laravel::input]"),
    };
    writer.line(match &input.authorize {
        Authorize::Anyone => "#[validate(anyone)]",
        Authorize::Authenticated | Authorize::Todo(_) => "#[validate(authenticated)]",
    });
    writer.block(format!("pub struct {} {{", input.name), "}", |w| {
        for field in &input.fields {
            for todo in &field.todos {
                w.line(format!("// {TODO}: {todo}"));
            }
            for attribute in &field.attributes {
                w.line(attribute);
            }
            if !field.rules.is_empty() {
                w.line(format!("#[validate({})]", field.rules.join(", ")));
            }
            w.line(format!("pub {}: {},", field_name(&field.key), field.ty));
        }
    });
}

/// The Rust field for an input key: `songId` and `song-id` both give `song_id`.
fn field_name(key: &str) -> String {
    ident(&snake(key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::Diagnostics;
    use crate::php::{self, StmtKind};

    fn rules(source: &str) -> (String, Diagnostics) {
        let file = php::parse("x.php", &format!("<?php return {source};"));
        let StmtKind::Return(Some(Expr::Array(items))) = &file.statements[0].kind else { panic!("expected an array") };
        let mut sink = Diagnostics::new();
        let mut diags = FileDiagnostics::new("x.php", &mut sink);
        let mut builder =
            InputBuilder::with_model_tables(BTreeMap::from([(r"App\Models\Post".to_owned(), "posts".to_owned())]));
        let input = builder.build("StorePost", items, Authorize::Anyone, None, &BTreeMap::new(), &mut diags, None);
        let mut writer = RustWriter::new();
        write_struct(&mut writer, &input);
        (writer.finish(), sink)
    }

    #[test]
    fn infers_types_and_translates_rules() {
        let (rust, diags) = rules(
            r"[
                'title' => 'required|string|max:255',
                'slug' => ['required', 'alpha_dash', Rule::unique('posts', 'slug')->ignore($this->post)],
                'status' => 'required|in:draft,published',
                'views' => 'nullable|integer|min:0',
                'rating' => 'sometimes|numeric|between:0,5',
                'published_on' => 'nullable|date|after_or_equal:today',
                'notify' => 'boolean',
                'tags' => 'array|max:5',
                'tags.*' => 'string|max:30',
                'cover' => 'nullable|image|max:2048',
                'code' => ['required', 'regex:/^[A-Z]{3}$/i'],
                'first-name' => 'required',
                'songId' => 'integer',
            ]",
        );
        assert_eq!(
            rust,
            r#"#[laravel::input]
#[validate(anyone)]
pub struct StorePost {
    #[validate(required, max_length(255))]
    pub title: String,
    #[validate(required, alpha_dash, unique("posts", "slug", ignore = route::<Post>("post")))]
    pub slug: String,
    #[validate(required, one_of("draft", "published"))]
    pub status: String,
    #[validate(min_value(0))]
    pub views: Option<i64>,
    #[validate(between(0.0, 5.0))]
    pub rating: Sometimes<f64>,
    #[validate(today_or_after)]
    pub published_on: Option<Date>,
    #[serde(default)]
    pub notify: bool,
    #[validate(max_items(5), each(max_length(30)))]
    pub tags: Option<Vec<String>>,
    #[validate(image, max_kilobytes(2048))]
    pub cover: Option<UploadedFile>,
    #[validate(required, regex(r"(?i)^[A-Z]{3}$"))]
    pub code: String,
    #[serde(rename = "first-name")]
    #[validate(required)]
    pub first_name: String,
    #[serde(rename = "songId")]
    pub song_id: Option<i64>,
}
"#
        );
        assert!(diags.is_empty(), "{:?}", diags.iter().collect::<Vec<_>>());
    }

    #[test]
    fn reads_fluent_rules_and_unsplit_array_strings() {
        let (rust, diags) = rules(
            r"[
                'name' => [Rule::required(), Rule::string(), 'max:50'],
                'code' => ['required', 'regex:/^(foo|bar)$/'],
                'age' => [Rule::nullable(), Rule::integer()],
            ]",
        );
        assert!(rust.contains("    #[validate(required, max_length(50))]\n    pub name: String,"), "{rust}");
        assert!(rust.contains(r#"    #[validate(required, regex(r"^(foo|bar)$"))]"#), "{rust}");
        assert!(rust.contains("    pub age: Option<i64>,"), "{rust}");
        assert!(diags.is_empty(), "{:?}", diags.iter().collect::<Vec<_>>());
    }

    #[test]
    fn leaves_todos_for_untranslatable_rules() {
        let (rust, diags) = rules(
            r"[
                'email' => ['required', 'email', new NotDisposable],
                'role' => ['required', Rule::enum(Role::class)],
                'starts_at' => 'required|date|after:tomorrow',
                'address.city' => 'required',
            ]",
        );
        assert!(
            rust.contains(
                "// TODO(lara2rust): the custom rule `NotDisposable` needs a `ValidationRule` implementation"
            ),
            "{rust}"
        );
        assert!(rust.contains(
            "// TODO(lara2rust): validate the enum by declaring the field as a Rust enum that derives `Enum`"
        ));
        assert!(rust.contains(
            "// TODO(lara2rust): `address.city`: declare a nested `#[laravel::input]` struct for this field."
        ));
        assert_eq!(diags.len(), 4);
    }

    #[test]
    fn skips_rules_for_the_whole_body() {
        let (rust, diags) = rules("['*' => ['required', 'numeric']]");
        assert!(!rust.contains("pub _"), "{rust}");
        assert!(rust.contains("accept it as `Json<…>`"), "{rust}");
        assert_eq!(diags.len(), 1);
    }

    #[test]
    fn translates_passwords_and_date_formats() {
        assert_eq!(php_date_format("d/m/Y H:i").unwrap(), "%d/%m/%Y %H:%M");
        let (rust, _) = rules(
            r"[
                'password' => ['required', 'confirmed', Password::min(12)->letters()->mixedCase()],
                'birthday' => 'required|date_format:d/m/Y',
            ]",
        );
        assert!(rust.contains("    #[validate(required, confirmed, password(min = 12, letters, mixed_case))]\n    pub password: Password,"), "{rust}");
        assert!(rust.contains("    #[validate(required, date_format(\"%d/%m/%Y\"))]\n    pub birthday: String,"));
    }

    #[test]
    fn reads_authorization() {
        let file = php::parse(
            "x.php",
            "<?php class A { public function authorize(): bool { return auth()->check(); } } class B { public function authorize() { return $this->user()->can('update', $this->post); } }",
        );
        assert_eq!(authorize_from(file.classes[0].method("authorize")), Authorize::Authenticated);
        assert!(matches!(authorize_from(file.classes[1].method("authorize")), Authorize::Todo(_)));
        assert_eq!(authorize_from(None), Authorize::Anyone);
    }
}
