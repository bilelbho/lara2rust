//! Name conversions between PHP and Rust conventions.

use heck::{ToPascalCase, ToSnakeCase};

/// Rust keywords that cannot be used as plain identifiers.
const KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "false", "fn",
    "for", "gen", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "self",
    "Self", "static", "struct", "super", "trait", "true", "type", "unsafe", "use", "where", "while", "abstract",
    "become", "box", "do", "final", "macro", "override", "priv", "try", "typeof", "unsized", "virtual", "yield",
];

/// `PostComment` or `postComment` to `post_comment`.
pub fn snake(name: &str) -> String {
    name.to_snake_case()
}

/// `post_comment` to `PostComment`.
pub fn pascal(name: &str) -> String {
    name.to_pascal_case()
}

/// The plural of an English word, keeping the input's casing style.
pub fn plural(word: &str) -> String {
    pluralize_last_segment(word, true)
}

/// The singular of an English word, keeping the input's casing style.
pub fn singular(word: &str) -> String {
    pluralize_last_segment(word, false)
}

fn pluralize_last_segment(word: &str, plural: bool) -> String {
    // Only the last snake_case segment changes: `blog_post` -> `blog_posts`.
    let (head, last) = word.rsplit_once('_').map_or(("", word), |(head, last)| (head, last));
    let changed = pluralizer::pluralize(last, if plural { 2 } else { 1 }, false);
    if head.is_empty() { changed } else { format!("{head}_{changed}") }
}

/// The table Laravel infers for a model: `BlogPost` gives `blog_posts`.
pub fn table_for_model(model: &str) -> String {
    plural(&snake(model))
}

/// Turns any string into a valid Rust identifier: `first-name` gives
/// `first_name`, and `type` gives `r#type`.
pub fn ident(name: &str) -> String {
    let mut cleaned: String =
        name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect();
    if cleaned.is_empty() || cleaned.starts_with(|c: char| c.is_ascii_digit()) {
        cleaned.insert(0, '_');
    }
    if cleaned == "_" {
        // `_` alone is a reserved pattern, not an identifier.
        cleaned.push('_');
    } else if KEYWORDS.contains(&cleaned.as_str()) {
        if matches!(cleaned.as_str(), "self" | "Self" | "super" | "crate") {
            cleaned.push('_');
        } else {
            cleaned.insert_str(0, "r#");
        }
    }
    cleaned
}

/// The file name for a module: `r#box` lives in `box.rs`.
pub fn file_stem(module: &str) -> &str {
    module.strip_prefix("r#").unwrap_or(module)
}

/// Whether `name` is usable as a Rust identifier without changes.
pub fn is_plain_ident(name: &str) -> bool {
    ident(name) == name
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_cases() {
        assert_eq!(snake("PostComment"), "post_comment");
        assert_eq!(snake("bigIncrements"), "big_increments");
        assert_eq!(pascal("store_post"), "StorePost");
    }

    #[test]
    fn pluralizes_the_last_segment() {
        assert_eq!(plural("post"), "posts");
        assert_eq!(plural("category"), "categories");
        assert_eq!(plural("blog_post"), "blog_posts");
        assert_eq!(singular("photos"), "photo");
        assert_eq!(singular("categories"), "category");
        assert_eq!(table_for_model("BlogPost"), "blog_posts");
        assert_eq!(table_for_model("Person"), "people");
    }

    #[test]
    fn makes_valid_identifiers() {
        assert_eq!(ident("first-name"), "first_name");
        assert_eq!(ident("type"), "r#type");
        assert_eq!(ident("self"), "self_");
        assert_eq!(ident("2fa"), "_2fa");
        assert_eq!(ident("_"), "__");
        assert_eq!(file_stem("r#box"), "box");
        assert_eq!(file_stem("post"), "post");
        assert!(is_plain_ident("title"));
        assert!(!is_plain_ident("match"));
    }
}
