//! The database schema, rebuilt by replaying the project's migrations.
//!
//! Models in Laravel for Rust declare every column as a typed field, while
//! Eloquent models leave columns implicit. Replaying the migrations in order
//! recovers each table's final columns, so the model converter can write the
//! fields, and the form request converter can type input fields to match.

use std::collections::BTreeMap;

use serde::Serialize;

/// Every table the migrations create, by name.
#[derive(Debug, Default, Clone, Serialize)]
pub struct Schema {
    tables: BTreeMap<String, Table>,
}

impl Schema {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn table(&self, name: &str) -> Option<&Table> {
        self.tables.get(name)
    }

    pub fn table_mut(&mut self, name: &str) -> Option<&mut Table> {
        self.tables.get_mut(name)
    }

    /// Starts a new table, replacing any table with the same name.
    pub fn create(&mut self, name: &str) -> &mut Table {
        self.tables.insert(name.to_owned(), Table { name: name.to_owned(), columns: Vec::new(), created: true });
        self.tables.get_mut(name).expect("table was just inserted")
    }

    /// Returns the table, creating an empty one if the migrations alter a
    /// table they never created (such as one from a package).
    pub fn alter(&mut self, name: &str) -> &mut Table {
        self.tables.entry(name.to_owned()).or_insert_with(|| Table {
            name: name.to_owned(),
            columns: Vec::new(),
            created: false,
        })
    }

    pub fn drop(&mut self, name: &str) {
        self.tables.remove(name);
    }

    pub fn rename(&mut self, from: &str, to: &str) {
        if let Some(mut table) = self.tables.remove(from) {
            table.name = to.to_owned();
            self.tables.insert(to.to_owned(), table);
        }
    }

    pub fn tables(&self) -> impl Iterator<Item = &Table> {
        self.tables.values()
    }

    pub fn len(&self) -> usize {
        self.tables.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tables.is_empty()
    }
}

/// A table and its columns, in creation order.
#[derive(Debug, Clone, Serialize)]
pub struct Table {
    pub name: String,
    pub columns: Vec<Column>,
    /// Whether a migration creates the table. A table that is only altered was
    /// created elsewhere, such as in a squashed schema dump, so its columns are
    /// incomplete.
    pub created: bool,
}

impl Table {
    /// The primary key column: the one marked primary, or else `id`.
    pub fn key(&self) -> Option<&Column> {
        self.columns.iter().find(|column| column.primary).or_else(|| self.column("id"))
    }

    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.iter().find(|column| column.name == name)
    }

    pub fn column_mut(&mut self, name: &str) -> Option<&mut Column> {
        self.columns.iter_mut().find(|column| column.name == name)
    }

    /// Adds a column, or replaces the column with the same name (as
    /// `->change()` does).
    pub fn upsert(&mut self, column: Column) {
        match self.column_mut(&column.name) {
            Some(existing) => *existing = column,
            None => self.columns.push(column),
        }
    }

    pub fn drop_column(&mut self, name: &str) {
        self.columns.retain(|column| column.name != name);
    }

    pub fn rename_column(&mut self, from: &str, to: &str) {
        if let Some(column) = self.column_mut(from) {
            column.name = to.to_owned();
        }
    }
}

/// A column, with what a model field needs to know about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Column {
    pub name: String,
    pub kind: ColumnKind,
    pub nullable: bool,
    /// Whether the database fills the column when an insert omits it.
    pub has_default: bool,
    /// Whether the database assigns the column, such as an auto-incrementing key.
    pub auto_increment: bool,
    /// Whether the column is the primary key on its own.
    pub primary: bool,
}

impl Column {
    pub fn new(name: impl Into<String>, kind: ColumnKind) -> Self {
        Self { name: name.into(), kind, nullable: false, has_default: false, auto_increment: false, primary: false }
    }

    #[must_use]
    pub fn nullable(mut self) -> Self {
        self.nullable = true;
        self
    }
}

/// The kinds of column the schema builder creates, grouped by the Rust type
/// they decode into.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ColumnKind {
    Integer,
    Float,
    Decimal,
    Boolean,
    Text,
    Json,
    Date,
    Time,
    DateTime,
    Timestamp,
    Year,
    Binary,
    Uuid,
    Ulid,
    IpAddress,
    Vector,
    Spatial,
    RememberToken,
}

impl ColumnKind {
    /// The Rust type a model field of this kind uses, with the import it
    /// needs, as listed in the schema builder guide.
    pub fn rust_type(&self) -> RustType {
        let (name, import) = match self {
            Self::Integer => ("i64", None),
            Self::Float => ("f64", None),
            Self::Decimal => ("Decimal", Some("laravel::numeric::Decimal")),
            Self::Boolean => ("bool", None),
            Self::Text => ("String", None),
            Self::Json => ("serde_json::Value", None),
            Self::Date => ("Date", Some("laravel::time::civil::Date")),
            Self::Time => ("Time", Some("laravel::time::civil::Time")),
            Self::DateTime => ("DateTime", Some("laravel::time::civil::DateTime")),
            Self::Timestamp => ("Timestamp", Some("laravel::time::Timestamp")),
            Self::Year => ("i32", None),
            Self::Binary => ("Vec<u8>", None),
            Self::Uuid => ("Uuid", Some("laravel::str::Uuid")),
            Self::Ulid => ("Ulid", Some("laravel::str::Ulid")),
            Self::IpAddress => ("IpAddr", Some("std::net::IpAddr")),
            Self::Vector => ("Vector", Some("laravel::db::Vector")),
            Self::Spatial => ("Vec<u8>", None),
            Self::RememberToken => ("RememberToken", Some("laravel::auth::RememberToken")),
        };
        RustType { name, import }
    }
}

/// A Rust type name and the `use` path it needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RustType {
    pub name: &'static str,
    pub import: Option<&'static str>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_table_changes() {
        let mut schema = Schema::new();
        let posts = schema.create("posts");
        posts.upsert(Column::new("id", ColumnKind::Integer));
        posts.upsert(Column::new("title", ColumnKind::Text));
        schema.alter("posts").rename_column("title", "headline");
        schema.alter("posts").upsert(Column::new("headline", ColumnKind::Text).nullable());
        schema.rename("posts", "articles");

        let articles = schema.table("articles").unwrap();
        assert!(schema.table("posts").is_none());
        assert_eq!(articles.columns.len(), 2);
        assert!(articles.column("headline").unwrap().nullable);
    }
}
