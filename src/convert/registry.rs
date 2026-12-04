//! Names shared between converters.
//!
//! A controller referenced from a route file, a model used as a handler
//! argument, and a form request used by a controller must all resolve to the
//! same Rust paths in every generated file. The registry decides those names
//! once, before any code is written.

use std::collections::BTreeMap;

use crate::codegen::naming::{ident, pascal, snake, table_for_model};
use crate::php::{Expr, Stmt, StmtKind};
use crate::project::{FileKind, Project};

/// The namespace Laravel's controllers live in, and the default for legacy
/// `'Controller@method'` route actions.
pub const CONTROLLER_NAMESPACE: &str = "App\\Http\\Controllers\\";

/// A model the project declares.
#[derive(Debug, Clone)]
pub struct ModelInfo {
    /// The Rust struct name, which is the PHP class's short name.
    pub name: String,
    /// The file under `src/models/`, without `.rs`.
    pub module: String,
    pub table: String,
}

/// A form request the project declares.
#[derive(Debug, Clone)]
pub struct RequestInfo {
    /// The Rust struct name: `StorePostRequest` becomes `StorePost`.
    pub name: String,
    /// The file under `src/http/requests/`, without `.rs`.
    pub module: String,
}

/// Rust names for the project's PHP classes.
#[derive(Debug, Default)]
pub struct Registry {
    pub models: BTreeMap<String, ModelInfo>,
    pub requests: BTreeMap<String, RequestInfo>,
    /// Controller class to handler module path, such as `["admin", "users"]`.
    pub controllers: BTreeMap<String, Vec<String>>,
}

impl Registry {
    pub fn build(project: &Project) -> Self {
        let mut registry = Self::default();

        for file in project.files_of(FileKind::Model) {
            for class in &file.php.classes {
                let (Some(fqcn), Some(name)) = (&class.fqcn, &class.name) else { continue };
                let table = class
                    .property("table")
                    .and_then(|property| property.default.as_ref())
                    .and_then(Expr::as_str)
                    .map_or_else(|| table_for_model(name), str::to_owned);
                registry
                    .models
                    .insert(fqcn.clone(), ModelInfo { name: name.clone(), module: ident(&snake(name)), table });
            }
        }

        for file in project.files_of(FileKind::FormRequest) {
            for class in &file.php.classes {
                let (Some(fqcn), Some(name)) = (&class.fqcn, &class.name) else { continue };
                let mut rust_name =
                    name.strip_suffix("Request").filter(|stripped| !stripped.is_empty()).unwrap_or(name).to_owned();
                if registry.models.values().any(|model| model.name == rust_name) {
                    rust_name = name.clone();
                }
                registry
                    .requests
                    .insert(fqcn.clone(), RequestInfo { module: ident(&snake(&rust_name)), name: pascal(&rust_name) });
            }
        }

        // Resource routes name their handler module after the resource, so
        // `Route::resource('photos', PhotoController::class)` needs a `photos` module.
        for file in project.files_of(FileKind::Routes) {
            registry.add_resource_hints(&file.php.statements);
        }
        for file in project.files_of(FileKind::Controller) {
            for class in &file.php.classes {
                let Some(fqcn) = &class.fqcn else { continue };
                if class.name.as_deref() == Some("Controller") && class.methods.is_empty() {
                    continue;
                }
                registry.controller_module(fqcn);
            }
        }
        registry
    }

    /// Records `candidate` as the controller's module path, qualifying it with
    /// more of the namespace if another controller already uses it, so two
    /// controllers never write the same file.
    fn assign_controller(&mut self, fqcn: &str, candidate: Vec<String>) -> Vec<String> {
        if let Some(existing) = self.controllers.get(fqcn) {
            return existing.clone();
        }
        let taken = |path: &Vec<String>| self.controllers.values().any(|other| other == path);
        let mut path = candidate;
        if taken(&path) {
            let qualified = qualified_module_path(fqcn);
            path = if taken(&qualified) {
                let last = qualified.last().cloned().unwrap_or_default();
                let mut numbered = qualified.clone();
                let mut n = 2;
                loop {
                    *numbered.last_mut().expect("a path has a last segment") = format!("{last}_{n}");
                    if !taken(&numbered) {
                        break numbered;
                    }
                    n += 1;
                }
            } else {
                qualified
            };
        }
        self.controllers.insert(fqcn.to_owned(), path.clone());
        path
    }

    pub fn model(&self, fqcn: &str) -> Option<&ModelInfo> {
        self.models.get(fqcn)
    }

    pub fn model_by_table(&self, table: &str) -> Option<&ModelInfo> {
        self.models.values().find(|model| model.table == table)
    }

    pub fn model_by_name(&self, name: &str) -> Option<&ModelInfo> {
        self.models.values().find(|model| model.name == name)
    }

    /// Each model class and its table.
    pub fn model_tables(&self) -> BTreeMap<String, String> {
        self.models.iter().map(|(fqcn, model)| (fqcn.clone(), model.table.clone())).collect()
    }

    pub fn request(&self, fqcn: &str) -> Option<&RequestInfo> {
        self.requests.get(fqcn)
    }

    /// Names the handler modules of controllers registered as resources in
    /// these route statements. Controllers that already have a module keep it.
    pub fn add_resource_hints(&mut self, statements: &[Stmt]) {
        let mut hints = Vec::new();
        collect_resource_hints(statements, &mut hints);
        for (controller, path) in hints {
            self.assign_controller(&controller, path);
        }
    }

    /// The handler module path for a controller, registering a default one if
    /// the controller was not seen before.
    pub fn controller_module(&mut self, fqcn: &str) -> Vec<String> {
        self.assign_controller(fqcn, default_module_path(fqcn))
    }
}

/// The module path for a controller, relative to the nearest `Controllers`
/// namespace: `App\Http\Controllers\Admin\UserController` gives
/// `["admin", "user"]`, and `Acme\Api\V1\Controllers\TagController` gives `["tag"]`.
pub fn default_module_path(fqcn: &str) -> Vec<String> {
    let segments: Vec<&str> = fqcn.split('\\').collect();
    let start =
        segments.iter().rposition(|segment| *segment == "Controllers").map_or(segments.len() - 1, |index| index + 1);
    module_segments(&segments[start.min(segments.len() - 1)..])
}

/// The module path from the whole namespace, for controllers whose short path
/// collides with another's: `Acme\Api\V1\Controllers\TagController` gives
/// `["api", "v1", "tag"]`.
fn qualified_module_path(fqcn: &str) -> Vec<String> {
    let segments: Vec<&str> =
        fqcn.split('\\').skip(1).filter(|segment| !matches!(*segment, "Http" | "Controllers")).collect();
    if segments.is_empty() { default_module_path(fqcn) } else { module_segments(&segments) }
}

fn module_segments(segments: &[&str]) -> Vec<String> {
    let mut path: Vec<String> = segments.iter().map(|segment| ident(&snake(segment))).collect();
    if let (Some(last), Some(short)) = (path.last_mut(), segments.last()) {
        let base = short.strip_suffix("Controller").filter(|base| !base.is_empty()).unwrap_or(short);
        *last = ident(&snake(base));
    }
    path
}

/// Records the module path each resource route implies for its controller.
fn collect_resource_hints(statements: &[Stmt], hints: &mut Vec<(String, Vec<String>)>) {
    for stmt in statements {
        if let StmtKind::Expr(expr) = &stmt.kind {
            collect_from_expr(expr, hints);
        }
    }
}

fn collect_from_expr(expr: &Expr, hints: &mut Vec<(String, Vec<String>)>) {
    let (_, calls) = expr.flatten_chain();
    for call in &calls {
        match call.name {
            "resource" | "apiResource" | "singleton" | "apiSingleton" => {
                if let (Some(name), Some(Expr::ClassName(controller))) =
                    (call.arg(0, "name").and_then(Expr::as_str), call.arg(1, "controller"))
                {
                    hints.push((controller.clone(), resource_module_path(controller, name)));
                }
            }
            "resources" | "apiResources" => {
                for item in call.arg(0, "resources").and_then(Expr::as_array).unwrap_or_default() {
                    if let (Some(Expr::String(name)), Expr::ClassName(controller)) = (&item.key, &item.value) {
                        hints.push((controller.clone(), resource_module_path(controller, name)));
                    }
                }
            }
            _ => {}
        }
        for arg in call.args {
            if let Expr::Closure(closure) = &arg.value {
                collect_resource_hints(&closure.body, hints);
            }
        }
    }
}

/// The module path for a resource controller: the controller's namespace
/// under `App\Http\Controllers`, then the resource name. `photos.comments`
/// nests `comments` under `photos`.
fn resource_module_path(controller: &str, resource: &str) -> Vec<String> {
    let mut path = default_module_path(controller);
    path.pop();
    path.extend(resource.split('.').map(|segment| ident(&snake(segment))));
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_controller_modules() {
        assert_eq!(default_module_path("App\\Http\\Controllers\\PostController"), ["post"]);
        assert_eq!(default_module_path("App\\Http\\Controllers\\Admin\\UserController"), ["admin", "user"]);
        assert_eq!(default_module_path("App\\Http\\Controllers\\ShowDashboard"), ["show_dashboard"]);
        assert_eq!(resource_module_path("App\\Http\\Controllers\\PhotoController", "photos"), ["photos"]);
        assert_eq!(
            resource_module_path("App\\Http\\Controllers\\CommentController", "photos.comments"),
            ["photos", "comments"]
        );
        assert_eq!(resource_module_path("App\\Http\\Controllers\\Admin\\UserController", "users"), ["admin", "users"]);
        assert_eq!(default_module_path("Acme\\Api\\V1\\Controllers\\Models\\TagController"), ["models", "tag"]);
    }

    #[test]
    fn never_gives_two_controllers_the_same_module() {
        let mut registry = Registry::default();
        let web = registry.controller_module("Acme\\Http\\Controllers\\TagController");
        let api = registry.controller_module("Acme\\Api\\V1\\Controllers\\TagController");
        let other = registry.controller_module("Acme\\Api\\V1\\Controllers\\Tag");
        assert_eq!(web, ["tag"]);
        assert_eq!(api, ["api", "v1", "tag"]);
        assert_eq!(other, ["api", "v1", "tag_2"]);
        assert_eq!(registry.controller_module("Acme\\Api\\V1\\Controllers\\TagController"), api);
    }
}
