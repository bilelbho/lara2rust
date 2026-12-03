//! Names shared between converters.
//!
//! A controller referenced from a route file, a model used as a handler
//! argument, and a form request used by a controller must all resolve to the
//! same Rust paths in every generated file. The registry decides those names
//! once, before any code is written.

use std::collections::BTreeMap;

use crate::codegen::naming::{ident, pascal, snake, table_for_model};
use crate::php::{Expr, Stmt, StmtKind, short_name};
use crate::project::{FileKind, Project};

/// The namespace Laravel's controllers live in.
const CONTROLLER_NAMESPACE: &str = "App\\Http\\Controllers\\";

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
                registry.models.insert(fqcn.clone(), ModelInfo { name: name.clone(), module: snake(name), table });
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
                    .insert(fqcn.clone(), RequestInfo { module: snake(&rust_name), name: pascal(&rust_name) });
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
                registry.controllers.entry(fqcn.clone()).or_insert_with(|| default_module_path(fqcn));
            }
        }
        registry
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
        collect_resource_hints(statements, &mut self.controllers);
    }

    /// The handler module path for a controller, registering a default one if
    /// the controller was not seen before.
    pub fn controller_module(&mut self, fqcn: &str) -> Vec<String> {
        self.controllers.entry(fqcn.to_owned()).or_insert_with(|| default_module_path(fqcn)).clone()
    }
}

/// `App\Http\Controllers\Admin\UserController` gives `["admin", "user"]`.
pub fn default_module_path(fqcn: &str) -> Vec<String> {
    let relative = fqcn.strip_prefix(CONTROLLER_NAMESPACE).unwrap_or_else(|| short_name(fqcn));
    let mut segments: Vec<String> = relative.split('\\').map(|segment| ident(&snake(segment))).collect();
    if let Some(last) = segments.last_mut() {
        let short = short_name(relative);
        let base = short.strip_suffix("Controller").filter(|base| !base.is_empty()).unwrap_or(short);
        *last = ident(&snake(base));
    }
    segments
}

/// Records the module path each resource route implies for its controller.
fn collect_resource_hints(statements: &[Stmt], hints: &mut BTreeMap<String, Vec<String>>) {
    for stmt in statements {
        if let StmtKind::Expr(expr) = &stmt.kind {
            collect_from_expr(expr, hints);
        }
    }
}

fn collect_from_expr(expr: &Expr, hints: &mut BTreeMap<String, Vec<String>>) {
    let (_, calls) = expr.flatten_chain();
    for call in &calls {
        match call.name {
            "resource" | "apiResource" | "singleton" | "apiSingleton" => {
                if let (Some(name), Some(Expr::ClassName(controller))) =
                    (call.arg(0, "name").and_then(Expr::as_str), call.arg(1, "controller"))
                {
                    hints.entry(controller.clone()).or_insert_with(|| resource_module_path(controller, name));
                }
            }
            "resources" | "apiResources" => {
                for item in call.arg(0, "resources").and_then(Expr::as_array).unwrap_or_default() {
                    if let (Some(Expr::String(name)), Expr::ClassName(controller)) = (&item.key, &item.value) {
                        hints.entry(controller.clone()).or_insert_with(|| resource_module_path(controller, name));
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
    }
}
