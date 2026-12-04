//! Converts route files (`routes/*.php`) into Laravel for Rust route files.
//!
//! Route registrations map almost one to one. The main differences:
//!
//! - Routes point at handler functions (`posts::index`) instead of
//!   `[PostController::class, 'index']`.
//! - Routes have no names: Rust code links to a route by its handler with
//!   `route!(posts::show, &post)`, so `->name(...)` is dropped and listed in
//!   the report.
//! - Closures that only render a view or an Inertia page become
//!   `route.view(...)` and `route.inertia(...)`. Other closures become stub
//!   handlers in `src/http/handlers/closures.rs`.

use std::collections::{BTreeSet, HashMap};

use serde::Serialize;

use crate::codegen::naming::{file_stem, ident, snake};
use crate::codegen::{OutputTree, RustWriter, TODO, string_literal};
use crate::convert::registry::{CONTROLLER_NAMESPACE, Registry};
use crate::diagnostics::FileDiagnostics;
use crate::php::{Arg, ChainCall, ChainRoot, Closure, Expr, Stmt, StmtKind, argument, short_name, single_return};
use crate::project::SourceFile;

/// The handler module for route closures that do more than render a page.
pub const CLOSURES_MODULE: &str = "closures";

/// A route registered with a controller action, for the handler converter.
#[derive(Debug, Clone, Serialize)]
pub struct RouteEntry {
    pub methods: Vec<String>,
    pub uri: String,
    pub controller: String,
    pub action: String,
    /// Whether the route comes from a resource registration, which only
    /// routes the actions the handler module defines.
    pub from_resource: bool,
}

/// A PHP route name and the Rust handler that replaces it in links.
#[derive(Debug, Clone, Serialize)]
pub struct RouteName {
    pub name: String,
    pub handler: String,
    pub file: String,
}

/// A route closure turned into a stub handler.
#[derive(Debug, Clone)]
pub struct ClosureHandler {
    pub function: String,
    pub methods: Vec<String>,
    pub uri: String,
    pub closure: Closure,
    pub origin: String,
    pub line: usize,
}

/// What converting the route files produced, beyond the files themselves.
#[derive(Debug, Default)]
pub struct RouteTable {
    pub entries: Vec<RouteEntry>,
    pub names: Vec<RouteName>,
    pub closures: Vec<ClosureHandler>,
}

const HTTP_METHODS: &[&str] = &["get", "post", "put", "patch", "delete", "options"];

/// Group attributes that may come before a registration: `Route::middleware(..)->get(..)`.
#[derive(Debug, Default, Clone)]
struct Attributes {
    prefix: Option<String>,
    domain: Option<String>,
    middleware: Vec<String>,
    without_middleware: Vec<String>,
    controller: Option<String>,
    name_prefix: String,
    /// The legacy `namespace` attribute that `'Controller@method'` actions resolve against.
    namespace: Option<String>,
}

/// Where the converter is: the URI prefix, controller, and namespace of enclosing groups.
#[derive(Debug, Default, Clone)]
struct Scope {
    prefix: String,
    controller: Option<String>,
    name_prefix: String,
    namespace: Option<String>,
}

impl Scope {
    /// The scope inside a group, or for a route, with these attributes.
    fn enter(&self, attributes: &Attributes) -> Self {
        let namespace = match attributes.namespace.as_deref() {
            Some(namespace) if namespace.starts_with('\\') => Some(namespace.trim_start_matches('\\').to_owned()),
            Some(namespace) => Some(match &self.namespace {
                Some(parent) => format!("{parent}\\{namespace}"),
                // An absolute namespace such as `Acme\Http\Controllers`, or
                // one relative to Laravel's default, such as `Admin`.
                None if namespace.contains('\\') => namespace.to_owned(),
                None => format!("{CONTROLLER_NAMESPACE}{namespace}"),
            }),
            None => self.namespace.clone(),
        };
        Self {
            prefix: format!("{}{}", self.prefix, attributes.prefix.as_deref().unwrap_or_default()),
            controller: attributes.controller.clone().or_else(|| self.controller.clone()),
            name_prefix: format!("{}{}", self.name_prefix, attributes.name_prefix),
            namespace,
        }
    }

    /// Resolves a controller named in a string action.
    fn controller_class(&self, name: &str) -> String {
        if let Some(absolute) = name.strip_prefix('\\') {
            return absolute.to_owned();
        }
        match &self.namespace {
            Some(namespace) => format!("{namespace}\\{name}"),
            None if name.starts_with(CONTROLLER_NAMESPACE) => name.to_owned(),
            None => format!("{CONTROLLER_NAMESPACE}{name}"),
        }
    }
}

pub fn convert(
    file: &SourceFile,
    registry: &mut Registry,
    table: &mut RouteTable,
    output: &mut OutputTree,
    diags: &mut FileDiagnostics<'_>,
) {
    let module = ident(&snake(file.stem()));
    registry.add_resource_hints(&file.php.statements);
    let mut converter = RouteConverter {
        registry,
        table,
        diags,
        origin: file.relative.clone(),
        imports: BTreeSet::new(),
        handler_modules: BTreeSet::new(),
        uses_closures: false,
        current_handler: None,
        variables: HashMap::new(),
        pending: Pending::default(),
    };
    let mut body = RustWriter::new();
    let scope = Scope { prefix: if module == "api" { "/api".to_owned() } else { String::new() }, ..Scope::default() };
    converter.statements(&file.php.statements, &scope, &mut body);

    let mut writer = RustWriter::new();
    writer.doc(format!("Converted from `{}` by lara2rust.", file.relative));
    writer.import("laravel::prelude::*");
    for import in &converter.imports {
        writer.import(import.clone());
    }
    let mut modules: Vec<_> = converter.handler_modules.iter().cloned().collect();
    if converter.uses_closures {
        modules.push(CLOSURES_MODULE.to_owned());
        modules.sort();
        modules.dedup();
    }
    match modules.as_slice() {
        [] => {}
        [single] => {
            writer.import(format!("crate::http::handlers::{single}"));
        }
        many => {
            writer.import(format!("crate::http::handlers::{{{}}}", many.join(", ")));
        }
    }
    let lines = body.finish();
    let signature =
        if has_code(&lines) { "pub fn routes(route: &mut Router) {" } else { "pub fn routes(_route: &mut Router) {" };
    writer.block(signature, "}", |w| {
        for line in lines.lines() {
            w.line(line);
        }
    });
    output.source(format!("src/routes/{}.rs", file_stem(&module)), writer.finish(), Some(&file.relative));
    output.ensure_line("src/routes/mod.rs", format!("pub mod {module};"));
    if !matches!(module.as_str(), "web" | "api") {
        converter.diags.todo(
            "routes-register-file",
            None,
            format!("register this route file in `src/app.rs`: `routing.web(routes::{module}::routes)`"),
        );
    }
}

struct RouteConverter<'a, 'd> {
    registry: &'a mut Registry,
    table: &'a mut RouteTable,
    diags: &'a mut FileDiagnostics<'d>,
    origin: String,
    imports: BTreeSet<String>,
    /// First segments of handler module paths, imported at the top of the file.
    handler_modules: BTreeSet<String>,
    uses_closures: bool,
    /// The handler of the registration being converted, for `->name()`.
    current_handler: Option<String>,
    /// Literal values assigned in the route file, such as `$middleware = ['auth'];`.
    variables: HashMap<String, Expr>,
    /// The name and middleware of a legacy array action, for its registration.
    pending: Pending,
}

#[derive(Debug, Default)]
struct Pending {
    name: Option<String>,
    middleware: Vec<String>,
}

impl RouteConverter<'_, '_> {
    fn statements(&mut self, statements: &[Stmt], scope: &Scope, w: &mut RustWriter) {
        for stmt in statements {
            self.statement(stmt, scope, w);
        }
    }

    fn statement(&mut self, stmt: &Stmt, scope: &Scope, w: &mut RustWriter) {
        let line = Some(stmt.line);
        let expr = match &stmt.kind {
            // `$middleware = ['auth:api', 'scope:read'];`, used by later routes.
            StmtKind::Expr(Expr::Assign { target, value })
                if matches!(target.as_ref(), Expr::Var(_))
                    && matches!(value.as_ref(), Expr::String(_) | Expr::Array(_)) =>
            {
                if let Expr::Var(name) = target.as_ref() {
                    self.variables.insert(name.clone(), value.as_ref().clone());
                }
                return;
            }
            StmtKind::Expr(expr) => expr,
            StmtKind::Other
                if stmt.source.trim_start().starts_with("require")
                    || stmt.source.trim_start().starts_with("include") =>
            {
                self.diags.info(
                    "routes-require",
                    line,
                    "included route files are converted on their own; register each one in `src/app.rs`",
                );
                w.line(format!(
                    "// {TODO}: `{}` is converted separately; register it in `src/app.rs`.",
                    stmt.source.trim()
                ));
                return;
            }
            _ => return self.untranslated(stmt, w, "this statement"),
        };
        if let Expr::Raw(raw) = expr
            && (raw.starts_with("require") || raw.starts_with("include"))
        {
            self.diags.info(
                "routes-require",
                line,
                "included route files are converted on their own; register each one in `src/app.rs`",
            );
            w.line(format!("// {TODO}: `{raw}` is converted separately; register it in `src/app.rs`."));
            return;
        }
        let (ChainRoot::Static(class), calls) = expr.flatten_chain() else {
            return self.untranslated(stmt, w, "this statement");
        };
        if short_name(class) != "Route" {
            return self.untranslated(stmt, w, "this statement");
        }
        let Some(index) = calls.iter().position(|call| is_registration(call.name)) else {
            return self.untranslated(stmt, w, "this route call");
        };
        let mut attributes = Attributes::default();
        for call in &calls[..index] {
            if let Err(message) = self.attribute(call, &mut attributes) {
                self.diags.todo("routes-attribute", line, message.clone());
                w.todo(message);
            }
        }
        let registration = calls[index];
        let modifiers = &calls[index + 1..];
        if registration.name == "group" {
            self.group(stmt, registration, attributes, scope, w);
        } else {
            self.registration(stmt, registration, modifiers, &attributes, scope, w);
        }
    }

    fn untranslated(&mut self, stmt: &Stmt, w: &mut RustWriter, what: &str) {
        self.diags.todo("routes-statement", Some(stmt.line), format!("port {what} by hand"));
        w.todo(format!("port {what} by hand."));
        w.quote("", &stmt.source);
    }

    fn attribute(&self, call: &ChainCall<'_>, attributes: &mut Attributes) -> Result<(), String> {
        match call.name {
            "prefix" => {
                attributes.prefix = Some(normalize_uri(
                    call.arg(0, "prefix").and_then(Expr::as_str).ok_or("the prefix is not a literal")?,
                ));
            }
            "domain" => {
                attributes.domain =
                    Some(call.arg(0, "value").and_then(Expr::as_str).ok_or("the domain is not a literal")?.to_owned());
            }
            "middleware" => attributes.middleware.extend(self.middleware_names(call.args)?),
            "withoutMiddleware" => attributes.without_middleware.extend(self.middleware_names(call.args)?),
            "controller" => match call.arg(0, "controller") {
                Some(Expr::ClassName(controller)) => attributes.controller = Some(controller.clone()),
                _ => return Err("the group's controller is not a `Controller::class` literal".to_owned()),
            },
            "name" | "as" => {
                attributes.name_prefix.push_str(call.arg(0, "value").and_then(Expr::as_str).unwrap_or_default());
            }
            "namespace" => {
                attributes.namespace = Some(
                    call.arg(0, "value").and_then(Expr::as_str).ok_or("the namespace is not a literal")?.to_owned(),
                );
            }
            "where" | "whereNumber" | "whereAlpha" | "whereAlphaNumeric" | "whereUuid" | "whereUlid" | "whereIn" => {
                return Err(format!(
                    "`{}` constraints became types: give the handler's `Params` a type that only parses valid values",
                    call.name
                ));
            }
            "scopeBindings" | "withoutScopedBindings" => {}
            other => return Err(format!("the route attribute `{other}` has no direct translation")),
        }
        Ok(())
    }

    /// Translates `Route::...->group(function () { ... })`.
    fn group(
        &mut self,
        stmt: &Stmt,
        call: ChainCall<'_>,
        mut attributes: Attributes,
        scope: &Scope,
        w: &mut RustWriter,
    ) {
        // `Route::group(['prefix' => ..., 'middleware' => ...], function () { ... })`
        let (legacy, callback) = match (call.arg(0, "attributes"), call.arg(1, "routes")) {
            (Some(Expr::Array(items)), Some(callback)) => (Some(items.as_slice()), callback),
            (Some(callback), None) => (None, callback),
            _ => return self.untranslated(stmt, w, "this route group"),
        };
        if let Some(items) = legacy {
            for item in items {
                let key = item.key.as_ref().and_then(Expr::as_str).unwrap_or_default();
                let fake_args = [Arg { name: None, value: item.value.clone() }];
                let fake = ChainCall { name: key, args: &fake_args };
                if let Err(message) = self.attribute(&fake, &mut attributes) {
                    self.diags.todo("routes-attribute", Some(stmt.line), message.clone());
                    w.todo(message);
                }
            }
        }
        let Expr::Closure(closure) = callback else {
            return self.untranslated(stmt, w, "this route group (its routes are not a closure)");
        };

        let inner = scope.enter(&attributes);
        let mut chain = String::from("route");
        if let Some(prefix) = &attributes.prefix {
            chain.push_str(&format!(".prefix({})", string_literal(prefix)));
        }
        if let Some(domain) = &attributes.domain {
            chain.push_str(&format!(".domain({})", string_literal(domain)));
        }
        let middleware =
            self.middleware_chain(&attributes.middleware, &attributes.without_middleware, Some(stmt.line), w);
        chain.push_str(&middleware);

        if chain == "route" {
            // Only a controller or a name prefix: Rust needs no group for those.
            self.statements(&closure.body, &inner, w);
            return;
        }
        let mut body = RustWriter::new();
        self.statements(&closure.body, &inner, &mut body);
        let body = body.finish();
        let param = if has_code(&body) { "route" } else { "_route" };
        w.block(format!("{chain}.group(|{param}| {{"), "});", |w| {
            for line in body.lines() {
                w.line(line);
            }
        });
    }

    fn registration(
        &mut self,
        stmt: &Stmt,
        call: ChainCall<'_>,
        modifiers: &[ChainCall<'_>],
        attributes: &Attributes,
        scope: &Scope,
        w: &mut RustWriter,
    ) {
        let line = Some(stmt.line);
        let scope = scope.enter(attributes);
        if attributes.domain.is_some() {
            self.diags.todo("routes-domain", line, "wrap this route in `route.domain(\"...\").group(...)`");
            w.todo("wrap this route in `route.domain(\"...\").group(...)`.");
        }
        let local_prefix = attributes.prefix.clone().unwrap_or_default();
        self.current_handler = None;
        self.pending = Pending::default();

        let registered = match call.name {
            name if HTTP_METHODS.contains(&name) || name == "any" => {
                let methods = if name == "any" { vec!["ANY".to_owned()] } else { vec![name.to_ascii_uppercase()] };
                self.handler_route(stmt, call, 0, &methods, &local_prefix, &scope)
            }
            "match" => {
                let Some(methods) = call.arg(0, "methods").and_then(Expr::as_string_or_list) else {
                    self.untranslated(stmt, w, "this route");
                    return;
                };
                let methods: Vec<String> = methods.iter().map(|method| method.to_ascii_uppercase()).collect();
                if !methods.iter().all(|method| is_http_token(method)) {
                    self.untranslated(stmt, w, "this route, whose HTTP method is not a valid method name,");
                    return;
                }
                self.handler_route(stmt, call, 1, &methods, &local_prefix, &scope)
            }
            "redirect" | "permanentRedirect" => {
                let (Some(from), Some(to)) =
                    (call.arg(0, "uri").and_then(Expr::as_str), call.arg(1, "destination").and_then(Expr::as_str))
                else {
                    self.untranslated(stmt, w, "this redirect");
                    return;
                };
                let permanent =
                    call.name == "permanentRedirect" || call.arg(2, "status").and_then(Expr::as_int) == Some(301);
                let method = if permanent { "permanent_redirect" } else { "redirect" };
                Some(format!(
                    "route.{method}({}, {})",
                    string_literal(&join_uri(&local_prefix, from)),
                    string_literal(to)
                ))
            }
            "view" => match (call.arg(0, "uri").and_then(Expr::as_str), call.arg(1, "view").and_then(Expr::as_str)) {
                (Some(uri), Some(view)) => {
                    if call.arg(2, "data").is_some() {
                        self.diags.todo(
                            "routes-view-data",
                            line,
                            "the view's data was dropped: `route.view` passes only shared data; write a handler",
                        );
                        w.todo("the view's data was dropped; write a handler if the view needs it.");
                    }
                    Some(format!(
                        "route.view({}, {})",
                        string_literal(&join_uri(&local_prefix, uri)),
                        string_literal(view)
                    ))
                }
                _ => None,
            },
            "inertia" => {
                match (call.arg(0, "uri").and_then(Expr::as_str), call.arg(1, "component").and_then(Expr::as_str)) {
                    (Some(uri), Some(component)) => {
                        if call.arg(2, "props").is_some() {
                            self.diags.todo("routes-inertia-props", line, "the page's props were dropped: `route.inertia` passes only shared props; write a handler");
                            w.todo("the page's props were dropped; write a handler if the page needs them.");
                        }
                        Some(format!(
                            "route.inertia({}, {})",
                            string_literal(&join_uri(&local_prefix, uri)),
                            string_literal(component)
                        ))
                    }
                    _ => None,
                }
            }
            "fallback" => {
                let handler = call
                    .arg(0, "action")
                    .and_then(|action| self.handler(action, &["ANY".to_owned()], "{fallback}", &scope, stmt));
                handler.map(|handler| format!("route.fallback({handler})"))
            }
            "resource" | "apiResource" | "singleton" | "apiSingleton" => {
                self.resource(stmt, call, modifiers, attributes, &scope, w);
                return;
            }
            "resources" | "apiResources" => {
                let Some(items) = call.arg(0, "resources").and_then(Expr::as_array) else {
                    self.untranslated(stmt, w, "these resources");
                    return;
                };
                let single = if call.name == "resources" { "resource" } else { "apiResource" };
                for item in items {
                    let (Some(name), controller) = (item.key.as_ref(), &item.value) else { continue };
                    let args = [Arg { name: None, value: name.clone() }, Arg { name: None, value: controller.clone() }];
                    let one = ChainCall { name: single, args: &args };
                    self.resource(stmt, one, &[], attributes, &scope, w);
                }
                return;
            }
            _ => None,
        };
        let Some(mut registered) = registered else {
            self.untranslated(stmt, w, "this route");
            return;
        };
        registered.push_str(&self.middleware_chain(&attributes.middleware, &attributes.without_middleware, line, w));
        let pending = std::mem::take(&mut self.pending);
        registered.push_str(&self.middleware_chain(&pending.middleware, &[], line, w));
        if let Some(name) = pending.name {
            self.record_name(&name, &registered, &scope);
        }
        for modifier in modifiers {
            match modifier.name {
                "name" => {
                    let name = modifier.arg(0, "name").and_then(Expr::as_str).unwrap_or_default();
                    self.record_name(name, &registered, &scope);
                }
                "middleware" => match self.middleware_names(modifier.args) {
                    Ok(names) => {
                        let chain = self.middleware_chain(&names, &[], line, w);
                        registered.push_str(&chain);
                    }
                    Err(message) => {
                        self.diags.todo("routes-middleware", line, message.clone());
                        w.todo(message);
                    }
                },
                "withoutMiddleware" => match self.middleware_names(modifier.args) {
                    Ok(names) => {
                        let chain = self.middleware_chain(&[], &names, line, w);
                        registered.push_str(&chain);
                    }
                    Err(message) => {
                        self.diags.todo("routes-middleware", line, message.clone());
                        w.todo(message);
                    }
                },
                "where" | "whereNumber" | "whereAlpha" | "whereAlphaNumeric" | "whereUuid" | "whereUlid"
                | "whereIn" => {
                    self.diags.info(
                        "routes-where",
                        line,
                        format!("`{}` was dropped: give the handler's `Params` a type that only parses valid values (such as `u64`)", modifier.name),
                    );
                }
                other => {
                    let message = format!("the route modifier `->{other}()` has no direct translation");
                    self.diags.todo("routes-modifier", line, message.clone());
                    w.todo(message);
                }
            }
        }
        w.line(format!("{registered};"));
    }

    /// A `route.get(uri, handler)` style registration.
    fn handler_route(
        &mut self,
        stmt: &Stmt,
        call: ChainCall<'_>,
        uri_index: usize,
        methods: &[String],
        local_prefix: &str,
        scope: &Scope,
    ) -> Option<String> {
        let uri = call.arg(uri_index, "uri").and_then(Expr::as_str)?;
        let uri = join_uri(local_prefix, uri);
        let action = self.legacy_action(call.arg(uri_index + 1, "action")?, stmt);
        let full_uri = format!(
            "{}{}",
            scope.prefix.trim_end_matches('/'),
            if uri == "/" && !scope.prefix.is_empty() { "" } else { &uri }
        );
        let full_uri = if full_uri.is_empty() { "/".to_owned() } else { full_uri };

        if let Expr::Closure(closure) = action
            && methods == ["GET"]
            && let Some(shortcut) = page_shortcut(closure)
        {
            return Some(match shortcut {
                Page::View(view) => format!("route.view({}, {})", string_literal(&uri), string_literal(&view)),
                Page::Inertia(component) => {
                    format!("route.inertia({}, {})", string_literal(&uri), string_literal(&component))
                }
            });
        }
        let handler = self.handler(action, methods, &full_uri, scope, stmt)?;
        Some(match (methods, call.name) {
            (_, "any") => format!("route.any({}, {handler})", string_literal(&uri)),
            ([single], _) if HTTP_METHODS.contains(&single.to_ascii_lowercase().as_str()) => {
                format!("route.{}({}, {handler})", single.to_ascii_lowercase(), string_literal(&uri))
            }
            (many, _) => {
                self.imports.insert("laravel::http::Method".to_owned());
                let list: Vec<String> = many.iter().map(|method| method_value(method)).collect();
                format!("route.on(&[{}], {}, {handler})", list.join(", "), string_literal(&uri))
            }
        })
    }

    /// Records a PHP route name and the handler that replaces it in links.
    fn record_name(&mut self, name: &str, registered: &str, scope: &Scope) {
        // View, Inertia, and redirect routes have no handler to link to.
        let handler = self.current_handler.clone().unwrap_or_else(|| {
            let uri = registered.split('"').nth(1).unwrap_or_default();
            format!("{}{uri} (link by URI)", scope.prefix.trim_end_matches('/'))
        });
        self.table.names.push(RouteName {
            name: format!("{}{name}", scope.name_prefix),
            handler,
            file: self.origin.clone(),
        });
    }

    /// Unpacks a legacy array action, `['uses' => 'PostController@index',
    /// 'as' => 'posts', 'middleware' => 'auth']`, into the action itself. Its
    /// name and middleware are applied when the registration is written.
    fn legacy_action<'e>(&mut self, action: &'e Expr, stmt: &Stmt) -> &'e Expr {
        let Expr::Array(items) = action else { return action };
        let keyed = |key: &str| items.iter().find(|item| item.key.as_ref().and_then(Expr::as_str) == Some(key));
        let Some(uses) = keyed("uses").map(|item| &item.value).or_else(|| {
            items
                .iter()
                .find(|item| item.key.is_none() && matches!(item.value, Expr::Closure(_)))
                .map(|item| &item.value)
        }) else {
            return action;
        };
        if let Some(name) = keyed("as").and_then(|item| item.value.as_str()) {
            self.pending.name = Some(name.to_owned());
        }
        if let Some(middleware) = keyed("middleware") {
            match self.middleware_names(std::slice::from_ref(&Arg { name: None, value: middleware.value.clone() })) {
                Ok(names) => self.pending.middleware = names,
                Err(message) => self.diags.todo("routes-middleware", Some(stmt.line), message),
            }
        }
        uses
    }

    /// The Rust path of a route action, registering what the handler
    /// converter needs to generate it.
    fn handler(
        &mut self,
        action: &Expr,
        methods: &[String],
        full_uri: &str,
        scope: &Scope,
        stmt: &Stmt,
    ) -> Option<String> {
        let (controller, method) = match action {
            Expr::Array(items) if items.len() == 2 => match (&items[0].value, &items[1].value) {
                (Expr::ClassName(controller), Expr::String(method)) => (controller.clone(), method.clone()),
                _ => return None,
            },
            Expr::ClassName(controller) => (controller.clone(), "__invoke".to_owned()),
            Expr::String(text) => match (text.split_once('@'), &scope.controller) {
                (Some((controller, method)), _) => (scope.controller_class(controller), method.to_owned()),
                // A method of the group's `Route::controller(...)`.
                (None, Some(controller)) => (controller.clone(), text.clone()),
                // An invokable controller named as a string.
                (None, None) => (scope.controller_class(text), "__invoke".to_owned()),
            },
            Expr::Closure(closure) => {
                self.uses_closures = true;
                let function = self.closure_name(methods, full_uri);
                self.table.closures.push(ClosureHandler {
                    function: function.clone(),
                    methods: methods.to_vec(),
                    uri: full_uri.to_owned(),
                    closure: closure.as_ref().clone(),
                    origin: self.origin.clone(),
                    line: stmt.line,
                });
                self.diags.todo(
                    "routes-closure",
                    Some(stmt.line),
                    format!("port the route closure for `{full_uri}` in `handlers::{CLOSURES_MODULE}::{function}`"),
                );
                let path = format!("{CLOSURES_MODULE}::{function}");
                self.current_handler = Some(path.clone());
                return Some(path);
            }
            _ => return None,
        };
        let path = self.registry.controller_module(&controller);
        self.handler_modules.insert(path[0].clone());
        self.table.entries.push(RouteEntry {
            methods: methods.to_vec(),
            uri: full_uri.to_owned(),
            controller,
            action: method.clone(),
            from_resource: false,
        });
        let rust_path = format!("{}::{}", path.join("::"), handler_function(&method));
        self.current_handler = Some(rust_path.clone());
        Some(rust_path)
    }

    fn closure_name(&self, methods: &[String], uri: &str) -> String {
        let slug: Vec<String> = uri
            .split('/')
            .filter(|segment| !segment.is_empty())
            .map(|segment| segment.trim_matches(|c| c == '{' || c == '}' || c == '?').trim_start_matches('*'))
            .map(snake)
            .filter(|segment| !segment.is_empty())
            .collect();
        let mut base = if slug.is_empty() { "home".to_owned() } else { slug.join("_") };
        if base == "fallback" || methods.first().is_some_and(|method| method != "GET") {
            base = format!("{}_{base}", methods.first().map_or("any", |method| method.as_str()).to_ascii_lowercase());
        }
        let base = ident(&base);
        let taken = |name: &str| self.table.closures.iter().any(|closure| closure.function == name);
        if !taken(&base) {
            return base;
        }
        let mut n = 2;
        loop {
            let candidate = format!("{base}_{n}");
            if !taken(&candidate) {
                return candidate;
            }
            n += 1;
        }
    }

    fn resource(
        &mut self,
        stmt: &Stmt,
        call: ChainCall<'_>,
        modifiers: &[ChainCall<'_>],
        attributes: &Attributes,
        scope: &Scope,
        w: &mut RustWriter,
    ) {
        let line = Some(stmt.line);
        let (Some(name), Some(Expr::ClassName(controller))) =
            (call.arg(0, "name").and_then(Expr::as_str), call.arg(1, "controller"))
        else {
            self.untranslated(stmt, w, "this resource");
            return;
        };
        let path = self.registry.controller_module(controller);
        let resource_segments: Vec<String> = name.split('.').map(|segment| ident(&snake(segment))).collect();
        // The controller's module is named after another resource it serves, such
        // as `users` for `Route::resource('user', ...)`. `resource!` takes the
        // URI from the module's name, so import the module under this one's.
        let aliased = !path.ends_with(&resource_segments);
        if aliased && resource_segments.len() > 1 {
            let message = format!(
                "register the nested resource `{name}` by hand: its controller's module is `{}`",
                path.join("::")
            );
            self.diags.todo("routes-resource-module", line, message.clone());
            w.todo(message);
            return;
        }
        let namespace_depth = if aliased { path.len() } else { path.len() - resource_segments.len() };
        let macro_path = resource_segments.join("::");

        let single = matches!(call.name, "singleton" | "apiSingleton");
        let mut only: Option<Vec<String>> = None;
        let mut except: Vec<String> =
            if call.name == "apiResource" { vec!["create".into(), "edit".into()] } else { Vec::new() };
        let mut chain = String::new();
        for modifier in modifiers {
            match modifier.name {
                "only" => {
                    only = modifier
                        .args
                        .iter()
                        .flat_map(|arg| arg.value.as_string_or_list().unwrap_or_default())
                        .collect::<Vec<_>>()
                        .into();
                }
                "except" => except
                    .extend(modifier.args.iter().flat_map(|arg| arg.value.as_string_or_list().unwrap_or_default())),
                "shallow" => chain.push_str(".shallow()"),
                "middleware" => match self.middleware_names(modifier.args) {
                    Ok(names) => chain.push_str(&self.middleware_chain(&names, &[], line, w)),
                    Err(message) => {
                        self.diags.todo("routes-middleware", line, message.clone());
                        w.todo(message);
                    }
                },
                "names" | "name" => self.diags.info(
                    "routes-name-dropped",
                    line,
                    "resource route names were dropped; link with `route!(handler, ...)`",
                ),
                "parameters" | "parameter" => {
                    let message = "custom resource parameter names have no translation; Rust uses the singular of the resource name";
                    self.diags.todo("routes-resource-parameters", line, message);
                    w.todo(message);
                }
                other => {
                    let message = format!("`->{other}()` on a resource has no direct translation");
                    self.diags.todo("routes-modifier", line, message.clone());
                    w.todo(message);
                }
            }
        }
        chain.push_str(&self.middleware_chain(&attributes.middleware, &attributes.without_middleware, line, w));

        let mut actions: Vec<&str> = if single {
            vec!["show", "create", "store", "edit", "update", "destroy"]
        } else {
            vec!["index", "create", "store", "show", "edit", "update", "destroy"]
        };
        if single && call.name == "apiSingleton" {
            actions.retain(|action| !matches!(*action, "create" | "edit"));
        }
        let invocation = if let Some(only) = &only {
            let listed: Vec<String> =
                only.iter().filter(|action| !except.contains(action)).map(|action| ident(action)).collect();
            actions.retain(|action| listed.iter().any(|listed| listed == action));
            format!("resource!({macro_path}::{{{}}})", listed.join(", "))
        } else {
            actions.retain(|action| !except.contains(&(*action).to_owned()));
            let mut text = format!("resource!({macro_path})");
            if !except.is_empty() {
                self.imports.insert("laravel::routing::Action".to_owned());
                let listed: Vec<String> =
                    except.iter().map(|action| format!("Action::{}", crate::codegen::naming::pascal(action))).collect();
                text.push_str(&format!(".except([{}])", listed.join(", ")));
            }
            text
        };
        let invocation = if single { format!("{invocation}.single()") } else { invocation };
        self.imports.insert("laravel::routing::resource".to_owned());

        // Record the routes for the handler converter.
        let base_uri = format!("{}/{}", scope.prefix.trim_end_matches('/'), name.replace('.', "/{parent}/"));
        let singular = crate::codegen::naming::singular(name.rsplit('.').next().unwrap_or(name));
        for action in &actions {
            let (method, uri) = match *action {
                "index" => ("GET", base_uri.clone()),
                "create" => ("GET", format!("{base_uri}/create")),
                "store" => ("POST", base_uri.clone()),
                "show" if single => ("GET", base_uri.clone()),
                "show" => ("GET", format!("{base_uri}/{{{singular}}}")),
                "edit" if single => ("GET", format!("{base_uri}/edit")),
                "edit" => ("GET", format!("{base_uri}/{{{singular}}}/edit")),
                "update" if single => ("PUT", base_uri.clone()),
                "update" => ("PUT", format!("{base_uri}/{{{singular}}}")),
                _ if single => ("DELETE", base_uri.clone()),
                _ => ("DELETE", format!("{base_uri}/{{{singular}}}")),
            };
            self.table.entries.push(RouteEntry {
                methods: vec![method.to_owned()],
                uri,
                controller: controller.clone(),
                action: (*action).to_owned(),
                from_resource: true,
            });
        }

        if namespace_depth == 0 {
            self.handler_modules.insert(path[0].clone());
            w.line(format!("{invocation}{chain};"));
        } else {
            // `resource!(admin::users)` would nest `users` under an `admin`
            // resource, so import the module under its own name instead.
            let first = &resource_segments[0];
            let import = if aliased {
                format!("use crate::http::handlers::{} as {first};", path.join("::"))
            } else {
                format!("use crate::http::handlers::{}::{first};", path[..namespace_depth].join("::"))
            };
            w.block("{", "}", |w| {
                w.line(&import);
                w.line(format!("{invocation}{chain};"));
            });
        }
    }

    fn middleware_chain(
        &mut self,
        names: &[String],
        without: &[String],
        line: Option<usize>,
        w: &mut RustWriter,
    ) -> String {
        let mut chain = String::new();
        for name in names {
            match self.middleware(name, line) {
                Ok(Some(expr)) => chain.push_str(&format!(".middleware({expr})")),
                Ok(None) => {}
                Err(message) => {
                    self.diags.todo("routes-middleware", line, message.clone());
                    w.todo(message);
                }
            }
        }
        for name in without {
            match self.middleware(name, line) {
                Ok(Some(expr)) if !expr.contains('(') => {
                    chain.push_str(&format!(".without_middleware::<{expr}>()"));
                }
                _ => {
                    let message = format!("exclude the `{name}` middleware by hand with `.without_middleware::<T>()`");
                    self.diags.todo("routes-middleware", line, message.clone());
                    w.todo(message);
                }
            }
        }
        chain
    }

    /// The middleware in `->middleware('auth')`, `->middleware(['auth', Foo::class])`,
    /// or `->middleware($middleware)`, as aliases. Classes become `class:Name`.
    fn middleware_names(&self, args: &[Arg]) -> Result<Vec<String>, String> {
        let mut names = Vec::new();
        for arg in args {
            self.collect_middleware(&arg.value, &mut names)?;
        }
        Ok(names)
    }

    fn collect_middleware(&self, value: &Expr, names: &mut Vec<String>) -> Result<(), String> {
        match value {
            Expr::String(name) => names.push(name.clone()),
            Expr::ClassName(class) => names.push(format!("class:{}", short_name(class))),
            Expr::Array(items) => {
                for item in items {
                    self.collect_middleware(&item.value, names)?;
                }
            }
            Expr::Var(name) => {
                let value =
                    self.variables.get(name).ok_or_else(|| format!("`${name}` is not a literal middleware list"))?;
                self.collect_middleware(value, names)?;
            }
            _ => return Err("the middleware list is not literal".to_owned()),
        }
        Ok(())
    }

    /// Translates a middleware alias such as `auth` or `throttle:60,1`. Returns
    /// `None` for middleware Laravel for Rust already applies.
    fn middleware(&mut self, name: &str, line: Option<usize>) -> Result<Option<String>, String> {
        let (alias, params) = name.split_once(':').map_or((name, ""), |(alias, params)| (alias, params));
        let alias = match alias {
            "class" => match params {
                "Authenticate" => "auth",
                "EnsureEmailIsVerified" => "verified",
                "RedirectIfAuthenticated" => "guest",
                class => {
                    return Err(format!(
                        "the `{class}` middleware class has no direct translation; port it as a `#[middleware]` function"
                    ));
                }
            },
            other => other,
        };
        let (expr, import) = match alias {
            // Route files registered with `web` or `api` already run those groups.
            "web" | "api" => return Ok(None),
            "auth" => {
                if !params.is_empty() && params != "web" {
                    self.diags.info(
                        "routes-auth-guard",
                        line,
                        format!("the `{params}` guard became `Authenticate`; API tokens need a `RequestGuard`"),
                    );
                }
                ("Authenticate".to_owned(), "laravel::auth::Authenticate")
            }
            "verified" => ("RequireVerifiedEmail".to_owned(), "laravel::auth::RequireVerifiedEmail"),
            "guest" => ("RedirectIfAuthenticated".to_owned(), "laravel::auth::RedirectIfAuthenticated"),
            "throttle" => {
                let parts: Vec<&str> = params.split(',').collect();
                if parts.len() == 3 {
                    self.diags.info(
                        "routes-throttle-prefix",
                        line,
                        format!("the `{}` key prefix of `{name}` was dropped", parts[2]),
                    );
                }
                let expr = match parts.as_slice() {
                    [max] | [max, "1"] | [max, "1", _] if max.parse::<u32>().is_ok() => {
                        format!("Throttle::per_minute({max})")
                    }
                    [max, "60"] | [max, "60", _] if max.parse::<u32>().is_ok() => format!("Throttle::per_hour({max})"),
                    _ => {
                        return Err(format!(
                            "the `{name}` rate limit has no direct translation; see the rate limiting guide"
                        ));
                    }
                };
                (expr, "laravel::http::middleware::Throttle")
            }
            other => {
                return Err(format!(
                    "the `{other}` middleware has no direct translation; port it as a `#[middleware]` function"
                ));
            }
        };
        self.imports.insert(import.to_owned());
        Ok(Some(expr))
    }
}

fn is_registration(name: &str) -> bool {
    HTTP_METHODS.contains(&name)
        || matches!(
            name,
            "any"
                | "match"
                | "redirect"
                | "permanentRedirect"
                | "view"
                | "inertia"
                | "fallback"
                | "group"
                | "resource"
                | "apiResource"
                | "resources"
                | "apiResources"
                | "singleton"
                | "apiSingleton"
        )
}

/// The Rust handler name for a controller method.
pub fn handler_function(method: &str) -> String {
    if method == "__invoke" { "handle".to_owned() } else { ident(&snake(method)) }
}

fn normalize_uri(uri: &str) -> String {
    let trimmed = uri.trim_matches('/');
    if trimmed.is_empty() { "/".to_owned() } else { format!("/{trimmed}") }
}

fn join_uri(prefix: &str, uri: &str) -> String {
    let uri = normalize_uri(uri);
    match (prefix.trim_end_matches('/'), uri.as_str()) {
        ("", uri) => uri.to_owned(),
        (prefix, "/") => prefix.to_owned(),
        (prefix, uri) => format!("{prefix}{uri}"),
    }
}

enum Page {
    View(String),
    Inertia(String),
}

/// `function () { return view('welcome'); }` or `fn () => Inertia::render('Home')`.
fn page_shortcut(closure: &Closure) -> Option<Page> {
    if !closure.params.is_empty() {
        return None;
    }
    match single_return(&closure.body)? {
        Expr::FuncCall { name, args } if name == "view" && args.len() == 1 => {
            Some(Page::View(argument(args, 0, "view")?.as_str()?.to_owned()))
        }
        Expr::FuncCall { name, args } if name == "inertia" && args.len() == 1 => {
            Some(Page::Inertia(argument(args, 0, "component")?.as_str()?.to_owned()))
        }
        Expr::StaticCall { class, method, args }
            if short_name(class) == "Inertia" && method == "render" && args.len() == 1 =>
        {
            Some(Page::Inertia(argument(args, 0, "component")?.as_str()?.to_owned()))
        }
        _ => None,
    }
}

/// Whether generated route statements contain code, rather than only TODO
/// comments. Without code, a `route` parameter is unused.
fn has_code(lines: &str) -> bool {
    lines.lines().any(|line| !line.trim().is_empty() && !line.trim_start().starts_with("//"))
}

/// Whether `method` is a valid HTTP method name (an RFC 9110 token), so that
/// `Method::from_bytes` accepts it.
fn is_http_token(method: &str) -> bool {
    !method.is_empty() && method.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
}

/// An HTTP method as a Rust value: `Method::GET` for the methods `http`
/// names, and `from_bytes` for extensions such as `PROPFIND`. The method must
/// pass [`is_http_token`].
fn method_value(method: &str) -> String {
    const NAMED: &[&str] = &["GET", "POST", "PUT", "DELETE", "HEAD", "OPTIONS", "CONNECT", "PATCH", "TRACE"];
    if NAMED.contains(&method) {
        format!("Method::{method}")
    } else {
        format!("Method::from_bytes(b{}).expect(\"a valid method\")", string_literal(method))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::Diagnostics;

    #[test]
    fn writes_extension_methods_from_bytes() {
        assert_eq!(method_value("GET"), "Method::GET");
        assert_eq!(method_value("PROPFIND"), r#"Method::from_bytes(b"PROPFIND").expect("a valid method")"#);
        assert!(is_http_token("PROPFIND"));
        assert!(!is_http_token("GET POST"));
        assert!(!is_http_token(""));
    }

    #[test]
    fn registers_extension_methods_with_on_and_rejects_invalid_ones() {
        let (rust, _, diags) = run(
            "dav",
            r"<?php

use App\Http\Controllers\DavController;
use Illuminate\Support\Facades\Route;

Route::match(['propfind'], '/dav', [DavController::class, 'show']);
Route::match(['get post'], '/broken', [DavController::class, 'show']);
",
        );
        assert!(
            rust.contains(
                r#"route.on(&[Method::from_bytes(b"PROPFIND").expect("a valid method")], "/dav", dav::show);"#
            ),
            "{rust}"
        );
        assert!(!rust.contains("\"/broken\", dav::show"), "{rust}");
        assert!(diags.iter().any(|diagnostic| diagnostic.code == "routes-statement"));
    }
    use crate::php;
    use crate::project::FileKind;

    fn run(name: &str, source: &str) -> (String, RouteTable, Diagnostics) {
        let file = SourceFile {
            path: format!("routes/{name}.php").into(),
            relative: format!("routes/{name}.php"),
            kind: FileKind::Routes,
            php: php::parse(name, source),
        };
        let mut registry = Registry::default();
        let mut table = RouteTable::default();
        let mut output = OutputTree::new();
        let mut sink = Diagnostics::new();
        convert(
            &file,
            &mut registry,
            &mut table,
            &mut output,
            &mut FileDiagnostics::new(file.relative.clone(), &mut sink),
        );
        (output.render(&format!("src/routes/{name}.rs")).unwrap(), table, sink)
    }

    #[test]
    fn converts_a_web_route_file() {
        let (rust, table, diags) = run(
            "web",
            r"<?php

use App\Http\Controllers\DashboardController;
use App\Http\Controllers\PostController;
use App\Http\Controllers\ProfileController;
use Illuminate\Support\Facades\Route;

Route::get('/', function () {
    return view('welcome');
});

Route::get('/dashboard', DashboardController::class)->middleware(['auth', 'verified'])->name('dashboard');

Route::middleware('auth')->group(function () {
    Route::get('/profile', [ProfileController::class, 'edit'])->name('profile.edit');
    Route::patch('/profile', [ProfileController::class, 'update'])->name('profile.update');
});

Route::resource('posts', PostController::class)->only(['index', 'show']);
Route::redirect('/home', '/dashboard', 301);
Route::get('/about', fn () => 'About us');

require __DIR__.'/auth.php';
",
        );
        assert_eq!(
            rust,
            r#"//! Converted from `routes/web.php` by lara2rust.

use laravel::auth::{Authenticate, RequireVerifiedEmail};
use laravel::prelude::*;
use laravel::routing::resource;

use crate::http::handlers::{closures, dashboard, posts, profile};

pub fn routes(route: &mut Router) {
    route.view("/", "welcome");
    route.get("/dashboard", dashboard::handle).middleware(Authenticate).middleware(RequireVerifiedEmail);
    route.middleware(Authenticate).group(|route| {
        route.get("/profile", profile::edit);
        route.patch("/profile", profile::update);
    });
    resource!(posts::{index, show});
    route.permanent_redirect("/home", "/dashboard");
    route.get("/about", closures::about);
    // TODO(lara2rust): `require __DIR__.'/auth.php'` is converted separately; register it in `src/app.rs`.
}
"#
        );
        assert_eq!(
            table.names.iter().map(|name| name.name.as_str()).collect::<Vec<_>>(),
            ["dashboard", "profile.edit", "profile.update"]
        );
        assert_eq!(table.names[0].handler, "dashboard::handle");
        assert_eq!(table.closures[0].function, "about");
        let posts: Vec<_> =
            table.entries.iter().filter(|entry| entry.action == "show").map(|entry| entry.uri.as_str()).collect();
        assert_eq!(posts, ["/posts/{post}"]);
        assert!(diags.iter().any(|diag| diag.code == "routes-closure"));
    }

    #[test]
    fn converts_api_resources_prefixes_and_throttles() {
        let (rust, table, _) = run(
            "api",
            r"<?php
use App\Http\Controllers\Api\PostController;
use Illuminate\Support\Facades\Route;

Route::prefix('v1')->middleware('throttle:60,1')->group(function () {
    Route::apiResource('posts', PostController::class);
    Route::match(['get', 'post'], '/search', [PostController::class, 'search'])->whereNumber('id');
});
",
        );
        assert!(rust.contains(r#"route.prefix("/v1").middleware(Throttle::per_minute(60)).group(|route| {"#), "{rust}");
        assert!(rust.contains("        {\n            use crate::http::handlers::api::posts;\n            resource!(posts).except([Action::Create, Action::Edit]);\n        }"), "{rust}");
        assert!(rust.contains(r#"route.on(&[Method::GET, Method::POST], "/search", api::posts::search);"#), "{rust}");
        assert!(table.entries.iter().any(|entry| entry.uri == "/api/v1/posts/{post}" && entry.action == "update"));
    }

    #[test]
    fn converts_legacy_array_actions_namespaces_and_variables() {
        let (rust, table, diags) = run(
            "web",
            r"<?php
$middleware = ['auth', Illuminate\Auth\Middleware\EnsureEmailIsVerified::class];

Route::group(['namespace' => 'Acme\Http\Controllers', 'prefix' => 'accounts', 'as' => 'accounts.', 'middleware' => 'web'], function () {
    Route::get('/', ['uses' => 'AccountController@index', 'as' => 'index', 'middleware' => $middleware]);
    Route::post('store', 'AccountController@store');
});

Route::group(['namespace' => 'Admin'], function () {
    Route::get('admin', 'DashboardController');
});
",
        );
        assert!(diags.iter().all(|diag| diag.code != "routes-statement"), "{rust}");
        assert!(rust.contains("route.prefix(\"/accounts\").group(|route| {"), "{rust}");
        assert!(
            rust.contains(
                "route.get(\"/\", account::index).middleware(Authenticate).middleware(RequireVerifiedEmail);"
            ),
            "{rust}"
        );
        assert!(rust.contains("route.post(\"/store\", account::store);"));
        assert!(rust.contains("route.get(\"/admin\", admin::dashboard::handle);"), "{rust}");
        assert!(table.entries.iter().any(|entry| entry.controller == "Acme\\Http\\Controllers\\AccountController"));
        assert!(
            table.entries.iter().any(|entry| entry.controller == "App\\Http\\Controllers\\Admin\\DashboardController")
        );
        assert_eq!(table.names[0].name, "accounts.index");
        assert_eq!(table.names[0].handler, "account::index");
    }

    #[test]
    fn flags_unknown_middleware_and_constraints() {
        let (rust, _, diags) = run(
            "web",
            r"<?php
Route::get('/admin', [AdminController::class, 'index'])->middleware('can:admin')->where('id', '[0-9]+');
",
        );
        assert!(rust.contains("// TODO(lara2rust): the `can` middleware has no direct translation"), "{rust}");
        assert!(rust.contains(r#"route.get("/admin", admin::index);"#));
        assert!(diags.iter().any(|diag| diag.code == "routes-where"));
    }
}
