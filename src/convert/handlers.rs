//! Converts controllers into handler modules under `src/http/handlers`.
//!
//! Each controller action becomes an `async fn` with typed arguments:
//! route-bound models stay models, form requests become `Valid<T>`, and
//! scalar route parameters become `Params<T>`. Method bodies are business
//! logic that lara2rust does not translate: each handler quotes its PHP body
//! and ends in `todo!()`, so the application compiles and every unported
//! handler is easy to find.

use std::collections::{BTreeMap, BTreeSet};

use crate::codegen::naming::{file_stem, ident, pascal, singular, snake};
use crate::codegen::{OutputTree, RustWriter, string_literal};
use crate::convert::registry::Registry;
use crate::convert::routes::{CLOSURES_MODULE, ClosureHandler, RouteEntry, RouteTable, handler_function};
use crate::convert::validation::{Authorize, InputBuilder, write_struct};
use crate::diagnostics::{Diagnostics, FileDiagnostics};
use crate::php::{Expr, Method, Param, Stmt, StmtKind, Visibility, short_name};
use crate::project::Project;

const REQUEST_CLASS: &str = "Illuminate\\Http\\Request";

/// Generates a handler module for every controller the routes use or the
/// project declares, and the module for route closures.
pub fn convert(
    project: &Project,
    registry: &Registry,
    routes: &RouteTable,
    output: &mut OutputTree,
    sink: &mut Diagnostics,
) {
    let mut by_controller: BTreeMap<&str, Vec<&RouteEntry>> = BTreeMap::new();
    for entry in &routes.entries {
        by_controller.entry(entry.controller.as_str()).or_default().push(entry);
    }

    for (fqcn, path) in &registry.controllers {
        let file = project.class_file(fqcn);
        let class = file.and_then(|file| file.php.classes.iter().find(|class| class.fqcn.as_deref() == Some(fqcn)));
        let origin = file.map_or_else(|| fqcn.clone(), |file| file.relative.clone());
        let mut diags = FileDiagnostics::new(origin.clone(), sink);
        let entries = by_controller.get(fqcn.as_str()).map_or_default(Vec::as_slice);
        if class.is_none() && entries.is_empty() {
            continue;
        }
        if class.is_none() {
            diags.todo(
                "handler-controller-not-found",
                None,
                format!("`{fqcn}` is used by a route but its class was not found"),
            );
        }

        let mut module = HandlerModule::new(registry, short_name(fqcn));
        let mut actions: Vec<String> = Vec::new();
        if let Some(class) = class {
            if let Some(constructor) = class.method("__construct") {
                diags.todo(
                    "handler-constructor",
                    Some(constructor.line),
                    "the controller's constructor was not translated: take services as handler arguments with `Inject<T>`, and attach middleware in the route file",
                );
                module.notes.push(("Constructor".to_owned(), constructor.source.clone()));
            }
            for method in controller_methods(project, class) {
                if method.visibility != Visibility::Public
                    || method.is_static
                    || method.name.starts_with("__") && method.name != "__invoke"
                {
                    continue;
                }
                if method.name == "middleware" {
                    continue;
                }
                let routes: Vec<&RouteEntry> =
                    entries.iter().copied().filter(|entry| entry.action == method.name).collect();
                module.handler(method, &routes, &mut diags);
                actions.push(method.name.clone());
            }
        }
        for entry in entries {
            if entry.from_resource || actions.contains(&entry.action) {
                continue;
            }
            diags.todo(
                "handler-missing-action",
                None,
                format!("a route calls `{}@{}`, which does not exist", short_name(fqcn), entry.action),
            );
            let routes: Vec<&RouteEntry> =
                entries.iter().copied().filter(|other| other.action == entry.action).collect();
            module.missing(&entry.action, &routes);
            actions.push(entry.action.clone());
        }

        let rust_path = format!("src/http/handlers/{}.rs", file_path(path));
        output.source(
            rust_path,
            module.finish(&format!("Handlers converted from `{origin}` by lara2rust.")),
            Some(&origin),
        );
        register_module_path(output, path);
    }

    if !routes.closures.is_empty() {
        let mut module = HandlerModule::new(registry, "routes");
        for closure in &routes.closures {
            let mut diags = FileDiagnostics::new(closure.origin.clone(), sink);
            module.closure(closure, &mut diags);
        }
        output.source(
            format!("src/http/handlers/{CLOSURES_MODULE}.rs"),
            module.finish("Handlers for the route closures, converted by lara2rust."),
            None,
        );
        register_module_path(output, &[CLOSURES_MODULE.to_owned()]);
    }
}

/// The file path of a handler module, relative to `src/http/handlers/`.
fn file_path(path: &[String]) -> String {
    path.iter().map(|segment| file_stem(segment)).collect::<Vec<_>>().join("/")
}

/// Declares each module of a handler path in its parent.
fn register_module_path(output: &mut OutputTree, path: &[String]) {
    output.ensure_line("src/http/mod.rs", "pub mod handlers;");
    output.ensure_line("src/http/handlers/mod.rs", format!("pub mod {};", path[0]));
    for depth in 1..path.len() {
        let parent = format!("src/http/handlers/{}.rs", file_path(&path[..depth]));
        output.ensure_line(parent, format!("pub mod {};", path[depth]));
    }
}

/// One generated handler module.
struct HandlerModule<'a> {
    registry: &'a Registry,
    /// The controller's short name, used to name inline input structs.
    controller: String,
    writer: RustWriter,
    builder: InputBuilder,
    imports: BTreeSet<String>,
    inputs: Vec<String>,
    notes: Vec<(String, String)>,
    binds_variables: bool,
}

/// A handler argument.
struct Argument {
    text: String,
    /// Arguments that read the request body must come last.
    reads_body: bool,
}

impl<'a> HandlerModule<'a> {
    fn new(registry: &'a Registry, controller: &str) -> Self {
        Self {
            registry,
            controller: controller.strip_suffix("Controller").unwrap_or(controller).to_owned(),
            writer: RustWriter::new(),
            builder: InputBuilder::with_model_tables(registry.model_tables()),
            imports: BTreeSet::new(),
            inputs: Vec::new(),
            notes: Vec::new(),
            binds_variables: false,
        }
    }

    fn handler(&mut self, method: &Method, routes: &[&RouteEntry], diags: &mut FileDiagnostics<'_>) {
        let function = handler_function(&method.name);
        let inline_rules = inline_validation(&method.body);
        let arguments = self.arguments(&method.params, &method.name, inline_rules, diags, method.line);
        self.writer.blank();
        self.doc_routes(routes, &format!("{}@{}", self.controller_class(), method.name));
        self.signature(&function, &arguments);
        self.writer.indent();
        if method.body_source.trim().is_empty() {
            self.writer.line("// The PHP method is empty.");
        } else {
            self.writer.quote("PHP:", &method.body_source);
        }
        self.writer.line(todo_call(&format!("port {}@{}", self.controller_class(), method.name)));
        self.writer.dedent();
        self.writer.line("}");
        diags.todo(
            "handler-body",
            Some(method.line),
            format!("port the body of `{}@{}`", self.controller_class(), method.name),
        );
    }

    fn missing(&mut self, action: &str, routes: &[&RouteEntry]) {
        let function = handler_function(action);
        self.writer.blank();
        self.doc_routes(routes, &format!("{}@{action}", self.controller_class()));
        self.writer.block(format!("pub async fn {function}() -> laravel::Result<Response> {{"), "}", |w| {
            w.line(format!("// The route calls `{action}`, which the PHP controller does not define."));
            w.line(todo_call(&format!("write the `{action}` handler")));
        });
    }

    fn closure(&mut self, closure: &ClosureHandler, diags: &mut FileDiagnostics<'_>) {
        let inline_rules = inline_validation(&closure.closure.body);
        let arguments = self.arguments(&closure.closure.params, &closure.function, inline_rules, diags, closure.line);
        self.writer.blank();
        self.writer.line(format!(
            "/// `{} {}`, from the closure in `{}` (line {}).",
            closure.methods.join("|"),
            closure.uri,
            closure.origin,
            closure.line
        ));
        self.signature(&closure.function, &arguments);
        self.writer.indent();
        self.writer.quote("PHP:", &closure.closure.source);
        self.writer.line(todo_call(&format!("port the closure for {}", closure.uri)));
        self.writer.dedent();
        self.writer.line("}");
    }

    fn controller_class(&self) -> String {
        if self.controller == "routes" { "routes".to_owned() } else { format!("{}Controller", self.controller) }
    }

    fn doc_routes(&mut self, routes: &[&RouteEntry], origin: &str) {
        for route in routes {
            self.writer.line(format!("/// `{} {}`", route.methods.join("|"), route.uri));
        }
        if !routes.is_empty() {
            self.writer.line("///");
        }
        self.writer.line(format!("/// Converted from `{origin}`."));
    }

    fn signature(&mut self, function: &str, arguments: &[Argument]) {
        let mut ordered: Vec<&Argument> = arguments.iter().filter(|argument| !argument.reads_body).collect();
        ordered.extend(arguments.iter().filter(|argument| argument.reads_body));
        let list = ordered.iter().map(|argument| argument.text.as_str()).collect::<Vec<_>>().join(", ");
        if !ordered.is_empty() {
            self.binds_variables = true;
        }
        self.writer.line(format!("pub async fn {function}({list}) -> laravel::Result<Response> {{"));
    }

    /// Translates the PHP parameters into handler arguments.
    fn arguments(
        &mut self,
        params: &[Param],
        method: &str,
        inline_rules: Option<&[crate::php::ArrayItem]>,
        diags: &mut FileDiagnostics<'_>,
        line: usize,
    ) -> Vec<Argument> {
        let line = Some(line);
        let mut arguments = Vec::new();
        let mut scalars: Vec<(String, String)> = Vec::new();
        let mut has_models = false;
        let mut body_reader: Option<String> = None;
        let mut wants_request = false;

        for param in params {
            let hint = param.ty.as_ref().and_then(|hint| hint.single()).unwrap_or("");
            if let Some(model) = self.registry.model(hint) {
                self.imports.insert(format!("crate::models::{}", model.name));
                arguments.push(Argument {
                    text: format!("{}: {}", ident(&snake(&param.name)), model.name),
                    reads_body: false,
                });
                has_models = true;
            } else if let Some(request) = self.registry.request(hint) {
                self.imports.insert(format!("crate::http::requests::{}", request.name));
                body_reader = Some(request.name.clone());
            } else if hint == REQUEST_CLASS || short_name(hint) == "Request" && !hint.contains("Requests\\") {
                wants_request = true;
            } else if let Some(scalar) = scalar_type(hint) {
                let ty = if param.default.is_some() || param.ty.as_ref().is_some_and(|hint| hint.nullable) {
                    format!("Option<{scalar}>")
                } else {
                    scalar.to_owned()
                };
                scalars.push((ident(&snake(&param.name)), ty));
            } else {
                diags.todo(
                    "handler-dependency",
                    line,
                    format!(
                        "the `${}` argument (`{}`) was dropped: take services with `Inject<T>`",
                        param.name,
                        short_name(hint)
                    ),
                );
            }
        }

        if body_reader.is_none()
            && let Some(rules) = inline_rules
        {
            let name = format!("{}{}Input", pascal(method), pascal(&singular(&snake(&self.controller))));
            let input = self.builder.build(&name, rules, Authorize::Anyone, None, &BTreeMap::new(), diags, line);
            let mut writer = RustWriter::new();
            write_struct(&mut writer, &input);
            self.inputs.push(writer.finish());
            diags.info(
                "handler-inline-validation",
                line,
                format!("the inline validation became the `{name}` input struct"),
            );
            body_reader = Some(name);
        }

        match (body_reader, wants_request) {
            (Some(input), true) => {
                self.imports.insert("laravel::validation::ValidRequest".to_owned());
                arguments.push(Argument { text: format!("input: ValidRequest<{input}>"), reads_body: true });
            }
            (Some(input), false) => {
                arguments.push(Argument { text: format!("Valid(input): Valid<{input}>"), reads_body: true });
            }
            (None, true) => arguments.push(Argument { text: "request: Request".to_owned(), reads_body: true }),
            (None, false) => {}
        }

        match scalars.as_slice() {
            [] => {}
            [(name, ty)] if !has_models => {
                arguments.push(Argument { text: format!("Params({name}): Params<{ty}>"), reads_body: false });
            }
            _ if !has_models => {
                let names: Vec<&str> = scalars.iter().map(|(name, _)| name.as_str()).collect();
                let types: Vec<&str> = scalars.iter().map(|(_, ty)| ty.as_str()).collect();
                arguments.push(Argument {
                    text: format!("Params(({})): Params<({})>", names.join(", "), types.join(", ")),
                    reads_body: false,
                });
            }
            _ => {
                // With models in the URI too, name the other parameters in a struct.
                let name = format!("{}Params", pascal(method));
                self.imports.insert("serde::Deserialize".to_owned());
                let mut writer = RustWriter::new();
                writer.line("#[derive(Deserialize)]");
                writer.block(format!("pub struct {name} {{"), "}", |w| {
                    for (field, ty) in &scalars {
                        w.line(format!("pub {field}: {ty},"));
                    }
                });
                self.inputs.push(writer.finish());
                arguments.push(Argument { text: format!("Params(params): Params<{name}>"), reads_body: false });
            }
        }
        arguments
    }

    fn finish(mut self, doc: &str) -> String {
        let mut file = RustWriter::new();
        file.doc(doc);
        file.doc("");
        file.doc("Each handler quotes the PHP it came from and ends in `todo!()`. Port the");
        file.doc("logic, then delete the quote. Search for `todo!(` to find what is left.");
        if self.binds_variables {
            file.inner_attribute("#![allow(unused_variables)]");
        }
        let body = self.writer.finish();
        // A controller with no routed actions only keeps notes, which need no imports.
        if !body.trim().is_empty() || !self.inputs.is_empty() {
            file.import("laravel::prelude::*");
        }
        for import in self.imports.iter().chain(self.builder.imports.iter()) {
            file.import(import.clone());
        }
        for input in &self.inputs {
            for line in input.lines() {
                file.line(line);
            }
            file.blank();
        }
        let notes = std::mem::take(&mut self.notes);
        for (label, source) in &notes {
            file.todo(format!("port the controller's {} by hand.", label.to_ascii_lowercase()));
            file.quote("", source);
            file.blank();
        }
        for line in body.lines() {
            file.line(line);
        }
        file.finish()
    }
}

/// A controller's methods, including those it inherits from the project's
/// other controllers. A method the class overrides is listed once.
fn controller_methods<'a>(project: &'a Project, class: &'a crate::php::Class) -> Vec<&'a Method> {
    let mut methods: Vec<&Method> = class.methods.iter().collect();
    let mut parent = class.extends.as_deref();
    for _ in 0..8 {
        let Some(parent_class) = parent.and_then(|fqcn| {
            project.class_file(fqcn)?.php.classes.iter().find(|class| class.fqcn.as_deref() == Some(fqcn))
        }) else {
            break;
        };
        for method in &parent_class.methods {
            if !methods.iter().any(|existing| existing.name.eq_ignore_ascii_case(&method.name)) {
                methods.push(method);
            }
        }
        parent = parent_class.extends.as_deref();
    }
    methods
}

/// `todo!("message")`, with the braces of URIs such as `/posts/{post}`
/// escaped, because `todo!` reads its message as a format string.
fn todo_call(message: &str) -> String {
    format!("todo!({})", string_literal(&message.replace('{', "{{").replace('}', "}}")))
}

/// The Rust type for a scalar route parameter's PHP type hint.
fn scalar_type(hint: &str) -> Option<&'static str> {
    Some(match hint {
        "" | "string" | "mixed" => "String",
        "int" => "i64",
        "float" => "f64",
        "bool" => "bool",
        _ => return None,
    })
}

/// The rules of the first `$request->validate([...])`, `request()->validate([...])`,
/// or `$this->validate($request, [...])` in a body.
fn inline_validation(body: &[Stmt]) -> Option<&[crate::php::ArrayItem]> {
    body.iter().find_map(|stmt| {
        match &stmt.kind {
            StmtKind::Expr(expr) | StmtKind::Return(Some(expr)) => validation_call(expr),
            StmtKind::Try { body, .. } | StmtKind::Block(body) => inline_validation(body),
            // Validation inside a branch only runs sometimes; leave it to the port.
            StmtKind::If { .. } | StmtKind::Other | StmtKind::Return(None) => None,
        }
    })
}

fn validation_call(expr: &Expr) -> Option<&[crate::php::ArrayItem]> {
    match expr {
        Expr::MethodCall { object, method, args } if method == "validate" => {
            let is_request = matches!(object.as_ref(), Expr::Var(var) if var == "request")
                || matches!(object.as_ref(), Expr::FuncCall { name, args } if name == "request" && args.is_empty());
            let is_this = matches!(object.as_ref(), Expr::Var(var) if var == "this");
            if is_request {
                args.first()?.value.as_array()
            } else if is_this {
                args.get(1)?.value.as_array()
            } else {
                None
            }
        }
        // `$validated = $request->validate([...]);`
        Expr::Assign { value, .. } => validation_call(value),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::php;
    use crate::project::{Composer, FileKind, FrontendSummary, SourceFile};

    #[test]
    fn writes_handler_stubs_with_typed_arguments() {
        let controller = php::parse(
            "PostController.php",
            r"<?php
namespace App\Http\Controllers;

use App\Http\Requests\StorePostRequest;
use App\Models\Post;
use Illuminate\Http\Request;

class PostController extends Controller
{
    public function index(Request $request)
    {
        return view('posts.index', ['posts' => Post::latest()->paginate()]);
    }

    public function store(StorePostRequest $request)
    {
        $post = $request->user()->posts()->create($request->validated());
        return redirect()->route('posts.show', $post);
    }

    public function show(Post $post, int $page = 1) {}

    public function search(Request $request)
    {
        $validated = $request->validate(['q' => 'required|string|min:2']);
        return Post::search($request->q)->get();
    }
}
",
        );
        let project = Project {
            root: ".".into(),
            composer: Composer::default(),
            files: vec![SourceFile {
                path: "app/Http/Controllers/PostController.php".into(),
                relative: "app/Http/Controllers/PostController.php".into(),
                kind: FileKind::Controller,
                php: controller,
            }],
            frontend: FrontendSummary::default(),
            test_files: 0,
            diagnostics: Vec::new(),
        };
        let mut registry = Registry::default();
        registry.models.insert(
            "App\\Models\\Post".into(),
            crate::convert::registry::ModelInfo { name: "Post".into(), module: "post".into(), table: "posts".into() },
        );
        registry.requests.insert(
            "App\\Http\\Requests\\StorePostRequest".into(),
            crate::convert::registry::RequestInfo { name: "StorePost".into(), module: "store_post".into() },
        );
        registry.controllers.insert("App\\Http\\Controllers\\PostController".into(), vec!["posts".into()]);
        let routes = RouteTable {
            entries: vec![RouteEntry {
                methods: vec!["GET".into()],
                uri: "/posts".into(),
                controller: "App\\Http\\Controllers\\PostController".into(),
                action: "index".into(),
                from_resource: true,
            }],
            ..RouteTable::default()
        };
        let mut output = OutputTree::new();
        let mut sink = Diagnostics::new();
        convert(&project, &registry, &routes, &mut output, &mut sink);

        let rust = output.render("src/http/handlers/posts.rs").unwrap();
        assert!(
            rust.starts_with("//! Handlers converted from `app/Http/Controllers/PostController.php` by lara2rust.\n"),
            "{rust}"
        );
        assert!(rust.contains("#![allow(unused_variables)]"));
        assert!(rust.contains("use crate::http::requests::StorePost;\nuse crate::models::Post;"), "{rust}");
        assert!(rust.contains(
            "/// `GET /posts`\n///\n/// Converted from `PostController@index`.\npub async fn index(request: Request) -> laravel::Result<Response> {\n    // PHP:\n    //     return view('posts.index', ['posts' => Post::latest()->paginate()]);\n    todo!(\"port PostController@index\")\n}"
        ), "{rust}");
        assert!(rust.contains("pub async fn store(Valid(input): Valid<StorePost>) -> laravel::Result<Response> {"));
        assert!(
            rust.contains("#[derive(Deserialize)]\npub struct ShowParams {\n    pub page: Option<i64>,\n}"),
            "{rust}"
        );
        assert!(rust.contains("pub async fn show(post: Post, Params(params): Params<ShowParams>) -> laravel::Result<Response> {\n    // The PHP method is empty."));
        assert!(rust.contains("#[laravel::input]\n#[validate(anyone)]\npub struct SearchPostInput {\n    #[validate(required, min_length(2))]\n    pub q: String,\n}"), "{rust}");
        assert!(
            rust.contains("pub async fn search(input: ValidRequest<SearchPostInput>) -> laravel::Result<Response> {")
        );
        assert_eq!(output.render("src/http/handlers/mod.rs").unwrap(), "pub mod posts;\n");
    }
}
