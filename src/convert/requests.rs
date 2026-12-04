//! Converts form requests (`app/Http/Requests`) into input structs under
//! `src/http/requests`.

use crate::codegen::naming::file_stem;
use crate::codegen::{OutputTree, RustWriter};
use crate::convert::registry::Registry;
use crate::convert::validation::{InputBuilder, authorize_from, labels_from, write_struct};
use crate::diagnostics::FileDiagnostics;
use crate::php::{Class, Expr, Method};
use crate::project::SourceFile;
use crate::schema::Schema;

/// Form request hooks that have no direct translation.
const UNSUPPORTED_HOOKS: &[(&str, &str)] = &[
    ("prepareForValidation", "transform input with `#[transform(..)]` or a middleware using `transform_input`"),
    ("withValidator", "add the extra checks in a `rules` function or in the handler with `invalid!`"),
    ("after", "add the extra checks in a `rules` function or in the handler with `invalid!`"),
    ("passedValidation", "run this logic in the handler"),
    ("failedValidation", "customize the response with the errors guide"),
    ("messages", "add custom messages with `.message(\"...\")` on each rule"),
];

pub fn convert(
    file: &SourceFile,
    schema: &Schema,
    registry: &Registry,
    output: &mut OutputTree,
    diags: &mut FileDiagnostics<'_>,
) {
    for class in &file.php.classes {
        let Some(info) = class.fqcn.as_deref().and_then(|fqcn| registry.request(fqcn)) else { continue };
        let mut writer = RustWriter::new();
        writer.doc(format!("Converted from `{}` by lara2rust.", file.relative));
        let mut builder = InputBuilder::with_model_tables(registry.model_tables());

        let Some(rules) = rules_array(class) else {
            diags.todo(
                "request-dynamic-rules",
                Some(class.line),
                "`rules()` does not return a literal array; write the input struct by hand",
            );
            writer.todo("`rules()` does not return a literal array. Declare the fields by hand.");
            if let Some(method) = class.method("rules") {
                writer.quote("", &method.source);
            }
            writer.line("#[laravel::input]");
            writer.line("#[validate(authenticated)]");
            writer.line(format!("pub struct {} {{}}", info.name));
            output.source(
                format!("src/http/requests/{}.rs", file_stem(&info.module)),
                writer.finish(),
                Some(&file.relative),
            );
            register(output, &info.module, &info.name);
            continue;
        };

        let fills = fills_target(&info.name, registry, schema);
        let input = builder.build(
            &info.name,
            rules,
            authorize_from(class.method("authorize")),
            fills.as_ref().map(|(model, table)| (model.as_str(), *table)),
            &labels_from(class.method("attributes")),
            diags,
            class.method("rules").map(|method| method.line),
        );
        if let Some(model) = &input.fills {
            writer.import(format!("crate::models::{model}"));
        }
        for import in &builder.imports {
            writer.import(import.clone());
        }
        for (hook, advice) in UNSUPPORTED_HOOKS {
            if let Some(method) = class.method(hook) {
                diags.todo("request-hook", Some(method.line), format!("`{hook}()` was not translated: {advice}"));
                writer.todo(format!("`{hook}()` was not translated: {advice}."));
                writer.quote("", &method.source);
                writer.blank();
            }
        }
        write_struct(&mut writer, &input);
        output.source(
            format!("src/http/requests/{}.rs", file_stem(&info.module)),
            writer.finish(),
            Some(&file.relative),
        );
        register(output, &info.module, &info.name);
    }
}

fn register(output: &mut OutputTree, module: &str, name: &str) {
    output.ensure_module("src/http/requests/mod.rs", module, Some(name), false);
    output.ensure_line("src/http/mod.rs", "pub mod requests;");
}

fn rules_array(class: &Class) -> Option<&[crate::php::ArrayItem]> {
    class.method("rules").and_then(Method::single_return).and_then(Expr::as_array)
}

/// The model a request fills, guessed from its name: `StorePost` and
/// `UpdatePost` fill `Post`.
fn fills_target<'s>(name: &str, registry: &Registry, schema: &'s Schema) -> Option<(String, &'s crate::schema::Table)> {
    const VERBS: &[&str] = &["Store", "Update", "Create", "Edit", "Save", "Upsert", ""];
    VERBS.iter().find_map(|verb| {
        let model = registry.model_by_name(name.strip_prefix(verb)?)?;
        Some((model.name.clone(), schema.table(&model.table)?))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::registry::{ModelInfo, RequestInfo};
    use crate::diagnostics::Diagnostics;
    use crate::php;
    use crate::project::FileKind;
    use crate::schema::{Column, ColumnKind};

    #[test]
    fn converts_a_form_request_into_a_fill_struct() {
        let mut schema = Schema::new();
        let posts = schema.create("posts");
        posts.upsert(Column::new("title", ColumnKind::Text));
        posts.upsert(Column::new("body", ColumnKind::Text).nullable());
        let mut registry = Registry::default();
        registry.models.insert(
            "App\\Models\\Post".into(),
            ModelInfo { name: "Post".into(), module: "post".into(), table: "posts".into() },
        );
        registry.requests.insert(
            "App\\Http\\Requests\\StorePostRequest".into(),
            RequestInfo { name: "StorePost".into(), module: "store_post".into() },
        );
        let file = SourceFile {
            path: "app/Http/Requests/StorePostRequest.php".into(),
            relative: "app/Http/Requests/StorePostRequest.php".into(),
            kind: FileKind::FormRequest,
            php: php::parse(
                "x.php",
                r"<?php
namespace App\Http\Requests;

class StorePostRequest extends FormRequest
{
    public function authorize(): bool { return true; }

    public function rules(): array
    {
        return [
            'title' => 'required|max:255',
            'body' => 'nullable|string',
            'tag_ids' => 'array',
            'tag_ids.*' => 'integer|exists:tags,id',
        ];
    }

    public function attributes(): array { return ['tag_ids' => 'tags']; }
}
",
            ),
        };
        let mut output = OutputTree::new();
        let mut sink = Diagnostics::new();
        convert(&file, &schema, &registry, &mut output, &mut FileDiagnostics::new(file.relative.clone(), &mut sink));

        assert_eq!(
            output.render("src/http/requests/store_post.rs").unwrap(),
            r#"//! Converted from `app/Http/Requests/StorePostRequest.php` by lara2rust.

use crate::models::Post;

#[laravel::input(fills = Post)]
#[validate(anyone)]
pub struct StorePost {
    #[validate(required, max_length(255))]
    pub title: String,
    pub body: Option<String>,
    #[fill(skip)]
    #[validate(each(exists("tags", "id")), label = "tags")]
    pub tag_ids: Option<Vec<i64>>,
}
"#
        );
        assert_eq!(
            output.render("src/http/requests/mod.rs").unwrap(),
            "mod store_post;\npub use store_post::StorePost;\n"
        );
        assert_eq!(output.render("src/http/mod.rs").unwrap(), "pub mod requests;\n");
        assert!(sink.is_empty());
    }
}
