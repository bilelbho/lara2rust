//! An owned, simplified view of a PHP file.
//!
//! The converters never touch the parser's CST directly. They work on this
//! small IR instead, which keeps them independent from the parser crate (whose
//! tree changes between releases) and lets tests build inputs by hand.
//!
//! Anything the lowering pass does not model is kept as [`Expr::Raw`] or
//! [`StmtKind::Other`] with its original source text, so converters can always
//! fall back to quoting the PHP they could not translate.

use std::collections::BTreeMap;

/// A parsed PHP source file.
#[derive(Debug, Clone, Default)]
pub struct PhpFile {
    /// The file's namespace, without a leading backslash.
    pub namespace: Option<String>,
    /// `use` imports, keyed by alias (`Post`) and mapped to the fully
    /// qualified name (`App\Models\Post`).
    pub imports: BTreeMap<String, String>,
    /// Named classes declared in the file.
    pub classes: Vec<Class>,
    /// Top-level statements that are not class declarations or imports, such
    /// as the calls in a route file or the `return new class ...` of a
    /// migration.
    pub statements: Vec<Stmt>,
    /// Syntax errors reported by the parser, as human-readable messages.
    pub errors: Vec<String>,
}

impl PhpFile {
    /// Returns the first named class in the file.
    pub fn primary_class(&self) -> Option<&Class> {
        self.classes.first()
    }
}

/// A class declaration, named or anonymous.
#[derive(Debug, Clone, Default)]
pub struct Class {
    /// The short class name, or `None` for an anonymous class.
    pub name: Option<String>,
    /// The fully qualified class name, or `None` for an anonymous class.
    pub fqcn: Option<String>,
    /// The fully qualified parent class.
    pub extends: Option<String>,
    /// Fully qualified interfaces.
    pub implements: Vec<String>,
    /// Fully qualified traits pulled in with `use`.
    pub traits: Vec<String>,
    pub properties: Vec<Property>,
    pub methods: Vec<Method>,
    /// One-based line of the `class` keyword.
    pub line: usize,
}

impl Class {
    pub fn method(&self, name: &str) -> Option<&Method> {
        self.methods.iter().find(|method| method.name.eq_ignore_ascii_case(name))
    }

    pub fn property(&self, name: &str) -> Option<&Property> {
        self.properties.iter().find(|property| property.name == name)
    }

    /// Whether the class uses a trait with the given short name.
    pub fn uses_trait(&self, short: &str) -> bool {
        self.traits.iter().any(|name| short_name(name) == short)
    }

    pub fn implements_short(&self, short: &str) -> bool {
        self.implements.iter().any(|name| short_name(name) == short)
    }
}

/// A class property such as `protected $fillable = [...]`.
#[derive(Debug, Clone)]
pub struct Property {
    /// The name without the `$`.
    pub name: String,
    pub is_static: bool,
    pub default: Option<Expr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    Public,
    Protected,
    Private,
}

/// A class method.
#[derive(Debug, Clone)]
pub struct Method {
    pub name: String,
    pub visibility: Visibility,
    pub is_static: bool,
    pub params: Vec<Param>,
    pub return_type: Option<TypeHint>,
    pub body: Vec<Stmt>,
    /// The method's full source text, used when a converter needs to quote it.
    pub source: String,
    /// The source text of the body only, without the surrounding braces.
    pub body_source: String,
    pub line: usize,
}

impl Method {
    /// If the body is a single `return <expr>;`, returns that expression.
    pub fn single_return(&self) -> Option<&Expr> {
        single_return(&self.body)
    }
}

/// Returns the expression of a body made of a single `return <expr>;`.
pub fn single_return(body: &[Stmt]) -> Option<&Expr> {
    match body {
        [Stmt { kind: StmtKind::Return(Some(expr)), .. }] => Some(expr),
        _ => None,
    }
}

/// A function or method parameter.
#[derive(Debug, Clone)]
pub struct Param {
    /// The name without the `$`.
    pub name: String,
    pub ty: Option<TypeHint>,
    pub default: Option<Expr>,
    pub variadic: bool,
}

/// A parameter or return type, flattened to the names it mentions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeHint {
    /// Fully qualified class names and lowercase scalar names (`int`,
    /// `string`, ...), in source order.
    pub names: Vec<String>,
    /// Whether `null` is accepted (`?Foo` or `Foo|null`).
    pub nullable: bool,
}

impl TypeHint {
    /// The single non-null type, if the hint names exactly one.
    pub fn single(&self) -> Option<&str> {
        match self.names.as_slice() {
            [name] => Some(name),
            _ => None,
        }
    }
}

/// A statement with its location and original source.
#[derive(Debug, Clone)]
pub struct Stmt {
    pub kind: StmtKind,
    pub line: usize,
    pub source: String,
}

#[derive(Debug, Clone)]
pub enum StmtKind {
    Expr(Expr),
    Return(Option<Expr>),
    /// `if (...) { ... } else { ... }`. An `elseif` is an `If` inside `otherwise`.
    If {
        condition: Expr,
        then: Vec<Stmt>,
        otherwise: Vec<Stmt>,
    },
    /// `try { ... } catch (...) { ... }`, keeping only the `try` body.
    Try {
        body: Vec<Stmt>,
        has_finally: bool,
    },
    /// A bare `{ ... }` block.
    Block(Vec<Stmt>),
    /// Any statement the IR does not model, such as `foreach`.
    Other,
}

/// A PHP expression.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    String(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Null,
    Array(Vec<ArrayItem>),
    /// `Foo::class`, resolved to a fully qualified name.
    ClassName(String),
    /// `Foo::BAR`, with the class resolved to a fully qualified name.
    ClassConst {
        class: String,
        name: String,
    },
    /// A bare constant or identifier, such as `PHP_EOL`.
    Const(String),
    /// `$name`, without the `$`.
    Var(String),
    /// `$object->name` (or `?->`).
    Prop {
        object: Box<Expr>,
        name: String,
    },
    /// `Class::method(...)`, with the class resolved to a fully qualified
    /// name (or `static`, `self`, `parent`).
    StaticCall {
        class: String,
        method: String,
        args: Vec<Arg>,
    },
    /// `$object->method(...)` (or `?->`).
    MethodCall {
        object: Box<Expr>,
        method: String,
        args: Vec<Arg>,
    },
    /// `function_name(...)`.
    FuncCall {
        name: String,
        args: Vec<Arg>,
    },
    /// `new Class(...)`, with the class resolved to a fully qualified name.
    New {
        class: String,
        args: Vec<Arg>,
    },
    /// `new class extends Foo { ... }`.
    AnonymousClass(Box<Class>),
    /// A closure or arrow function.
    Closure(Box<Closure>),
    /// `$a . $b`.
    Concat(Box<Expr>, Box<Expr>),
    /// `!$value`.
    Not(Box<Expr>),
    /// `$a && $b` (or `and`).
    And(Box<Expr>, Box<Expr>),
    /// `$target = $value` (plain assignment only).
    Assign {
        target: Box<Expr>,
        value: Box<Expr>,
    },
    /// `__DIR__`.
    Dir,
    /// Anything else, kept as source text.
    Raw(String),
}

impl Expr {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[ArrayItem]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    /// The list of strings in an array of string literals, such as
    /// `['draft', 'published']`.
    pub fn as_string_list(&self) -> Option<Vec<String>> {
        self.as_array()?
            .iter()
            .map(|item| match item.key {
                None => item.value.as_str().map(str::to_owned),
                Some(_) => None,
            })
            .collect()
    }

    /// Either a single string or a list of strings, as Laravel accepts for
    /// arguments such as index columns or middleware.
    pub fn as_string_or_list(&self) -> Option<Vec<String>> {
        match self {
            Self::String(value) => Some(vec![value.clone()]),
            _ => self.as_string_list(),
        }
    }

    /// Flattens a fluent call chain such as `Route::get(...)->name(...)` into
    /// its root and the calls made on it, in source order.
    ///
    /// A static call root counts as the first call, so `Route::get('/')->name('home')`
    /// gives the root `ChainRoot::Static("...\\Route")` with calls `get` and `name`.
    pub fn flatten_chain(&self) -> (ChainRoot<'_>, Vec<ChainCall<'_>>) {
        let mut calls = Vec::new();
        let mut current = self;
        loop {
            match current {
                Self::MethodCall { object, method, args } => {
                    calls.push(ChainCall { name: method, args });
                    current = object;
                }
                Self::StaticCall { class, method, args } => {
                    calls.push(ChainCall { name: method, args });
                    calls.reverse();
                    return (ChainRoot::Static(class), calls);
                }
                Self::FuncCall { name, args } => {
                    calls.push(ChainCall { name, args });
                    calls.reverse();
                    return (ChainRoot::Function, calls);
                }
                other => {
                    calls.reverse();
                    return (ChainRoot::Expr(other), calls);
                }
            }
        }
    }
}

/// The start of a call chain returned by [`Expr::flatten_chain`].
#[derive(Debug, Clone, Copy)]
pub enum ChainRoot<'a> {
    /// The chain starts with a static call on this class.
    Static(&'a str),
    /// The chain starts with a function call, which is the first call.
    Function,
    /// The chain starts with an expression, such as `$table`.
    Expr(&'a Expr),
}

/// One call in a flattened chain.
#[derive(Debug, Clone, Copy)]
pub struct ChainCall<'a> {
    pub name: &'a str,
    pub args: &'a [Arg],
}

impl ChainCall<'_> {
    /// The positional argument at `index`, or a named argument called `name`.
    pub fn arg(&self, index: usize, name: &str) -> Option<&Expr> {
        argument(self.args, index, name)
    }
}

/// Finds the positional argument at `index`, or the named argument `name`.
pub fn argument<'a>(args: &'a [Arg], index: usize, name: &str) -> Option<&'a Expr> {
    if let Some(named) = args.iter().find(|arg| arg.name.as_deref() == Some(name)) {
        return Some(&named.value);
    }
    args.iter().filter(|arg| arg.name.is_none()).nth(index).map(|arg| &arg.value)
}

/// An element of an array literal.
#[derive(Debug, Clone, PartialEq)]
pub struct ArrayItem {
    pub key: Option<Expr>,
    pub value: Expr,
    /// `...$items`.
    pub spread: bool,
}

/// A call argument.
#[derive(Debug, Clone, PartialEq)]
pub struct Arg {
    /// The name of a named argument (`column: 'id'`).
    pub name: Option<String>,
    pub value: Expr,
}

/// A closure (`function () use ($x) { ... }`) or arrow function (`fn () => ...`).
#[derive(Debug, Clone, PartialEq)]
pub struct Closure {
    pub params: Vec<Param>,
    /// For an arrow function, a single `return` of its expression.
    pub body: Vec<Stmt>,
    pub source: String,
}

impl PartialEq for Param {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.ty == other.ty && self.variadic == other.variadic
    }
}

impl PartialEq for Stmt {
    fn eq(&self, other: &Self) -> bool {
        self.source == other.source
    }
}

impl PartialEq for Class {
    fn eq(&self, other: &Self) -> bool {
        self.fqcn == other.fqcn && self.line == other.line
    }
}

/// The last segment of a fully qualified name: `App\Models\Post` gives `Post`.
pub fn short_name(fqcn: &str) -> &str {
    fqcn.rsplit('\\').next().unwrap_or(fqcn)
}
