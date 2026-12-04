//! Lowers mago's concrete syntax tree into the owned IR in [`super::ir`].
//!
//! This is the only module that depends on `mago-syntax`. When upgrading the
//! parser, this is the file to update.

use std::collections::BTreeMap;

use mago_allocator::LocalArena;
use mago_database::file::FileId;
use mago_span::HasSpan;
use mago_syntax::cst::{
    Access, AnonymousClass, Argument, ArgumentList, ArrayElement, Call, Class as CstClass, ClassLikeConstantSelector,
    ClassLikeMember, ClassLikeMemberSelector, Closure as CstClosure, Expression, FunctionLikeParameterList, Hint,
    Identifier, Literal, MagicConstant, Method as CstMethod, MethodBody, Modifier, NamespaceBody,
    Property as CstProperty, PropertyItem, Sequence, Statement, UseItems, Variable,
};
use mago_syntax::cst::{AssignmentOperator, BinaryOperator, If, IfBody, TokenSeparatedSequence, UnaryPrefixOperator};
use mago_syntax::parser::parse_file_content;

use super::ir::{
    Arg, ArrayItem, Class, Closure, Expr, Method, Param, PhpFile, Property, Stmt, StmtKind, TypeHint, Visibility,
};

/// Parses PHP source code into the IR.
///
/// Parsing never fails: syntax errors are collected in [`PhpFile::errors`] and
/// the parser recovers as much of the file as it can.
pub fn parse(name: &str, source: &str) -> PhpFile {
    let arena = LocalArena::new();
    let program = parse_file_content(&arena, FileId::new(name.as_bytes()), source.as_bytes());

    let mut lowerer = Lowerer { source, lines: LineIndex::new(source), namespace: None, imports: BTreeMap::new() };
    let mut file = PhpFile::default();
    lowerer.statements_into(program.statements.nodes, &mut file);

    file.namespace = lowerer.namespace.clone();
    file.imports = lowerer.imports.clone();
    file.errors = program
        .errors
        .iter()
        .map(|error| {
            let line = lowerer.lines.line(error.span().start.offset);
            format!("line {line}: {error}")
        })
        .collect();
    file
}

/// An `elseif` clause: its condition, body, line, and source.
type ElseIf = (Expr, Vec<Stmt>, usize, String);

/// Maps byte offsets to one-based line numbers.
struct LineIndex {
    starts: Vec<u32>,
}

impl LineIndex {
    fn new(source: &str) -> Self {
        let mut starts = vec![0];
        for (offset, byte) in source.bytes().enumerate() {
            if byte == b'\n' {
                starts.push(u32::try_from(offset + 1).unwrap_or(u32::MAX));
            }
        }
        Self { starts }
    }

    fn line(&self, offset: u32) -> usize {
        self.starts.partition_point(|&start| start <= offset)
    }
}

struct Lowerer<'s> {
    source: &'s str,
    lines: LineIndex,
    namespace: Option<String>,
    imports: BTreeMap<String, String>,
}

impl Lowerer<'_> {
    fn text(&self, node: &impl HasSpan) -> String {
        let span = node.span();
        self.source.get(span.start.offset as usize..span.end.offset as usize).unwrap_or_default().to_owned()
    }

    /// The node's source text as a dedented block. Continuation lines lose the
    /// indentation of the line the node starts on, even when the node starts
    /// mid-line, as a closure passed to a call does.
    fn block_text(&self, node: &impl HasSpan) -> String {
        let span = node.span();
        let start = span.start.offset as usize;
        let text = self.source.get(start..span.end.offset as usize).unwrap_or_default();
        let line_start = self.source[..start].rfind('\n').map_or(0, |index| index + 1);
        let line = &self.source[line_start..];
        let indent = line.len() - line.trim_start_matches([' ', '\t']).len();

        let mut lines = text.lines();
        let mut out = String::from(lines.next().unwrap_or_default());
        for rest in lines {
            out.push('\n');
            let removable = rest.len() - rest.trim_start_matches([' ', '\t']).len();
            out.push_str(&rest[removable.min(indent)..]);
        }
        out
    }

    fn line_of(&self, node: &impl HasSpan) -> usize {
        self.lines.line(node.span().start.offset)
    }

    fn statements_into(&mut self, statements: &[Statement<'_>], file: &mut PhpFile) {
        for statement in statements {
            match statement {
                Statement::Namespace(namespace) => {
                    self.namespace =
                        namespace.name.as_ref().map(|name| identifier_text(name).trim_start_matches('\\').to_owned());
                    self.imports.clear();
                    match &namespace.body {
                        NamespaceBody::Implicit(body) => self.statements_into(body.statements.nodes, file),
                        NamespaceBody::BraceDelimited(block) => self.statements_into(block.statements.nodes, file),
                    }
                }
                Statement::Use(r#use) => self.record_use(&r#use.items),
                Statement::Class(class) => {
                    let lowered = self.class(class);
                    file.classes.push(lowered);
                }
                Statement::OpeningTag(_) | Statement::ClosingTag(_) | Statement::Declare(_) | Statement::Noop(_) => {}
                Statement::Inline(_) => {}
                other => file.statements.push(self.statement(other)),
            }
        }
    }

    fn record_use(&mut self, items: &UseItems<'_>) {
        match items {
            UseItems::Sequence(sequence) => {
                for item in sequence.items.nodes {
                    let name = identifier_text(&item.name).trim_start_matches('\\').to_owned();
                    let alias = item
                        .alias
                        .as_ref()
                        .map_or_else(|| super::ir::short_name(&name).to_owned(), |alias| bytes(alias.identifier.value));
                    self.imports.insert(alias, name);
                }
            }
            UseItems::MixedList(list) => {
                let prefix = identifier_text(&list.namespace).trim_start_matches('\\').to_owned();
                for maybe_typed in list.items.nodes {
                    if maybe_typed.r#type.is_some() {
                        continue;
                    }
                    let item = &maybe_typed.item;
                    let name = format!("{prefix}\\{}", identifier_text(&item.name));
                    let alias = item
                        .alias
                        .as_ref()
                        .map_or_else(|| super::ir::short_name(&name).to_owned(), |alias| bytes(alias.identifier.value));
                    self.imports.insert(alias, name);
                }
            }
            // `use function ...` and `use const ...` never name classes.
            UseItems::TypedSequence(_) | UseItems::TypedList(_) => {}
        }
    }

    /// Resolves a class name as PHP would at compile time.
    fn resolve(&self, raw: &str) -> String {
        if let Some(absolute) = raw.strip_prefix('\\') {
            return absolute.to_owned();
        }
        let lower = raw.to_ascii_lowercase();
        if matches!(lower.as_str(), "self" | "static" | "parent") {
            return lower;
        }
        let (first, rest) = raw.split_once('\\').map_or((raw, None), |(first, rest)| (first, Some(rest)));
        if let Some(imported) = self.imports.get(first) {
            return match rest {
                Some(rest) => format!("{imported}\\{rest}"),
                None => imported.clone(),
            };
        }
        match &self.namespace {
            Some(namespace) => format!("{namespace}\\{raw}"),
            None => raw.to_owned(),
        }
    }

    fn class(&self, class: &CstClass<'_>) -> Class {
        let name = bytes(class.name.value);
        let fqcn = match &self.namespace {
            Some(namespace) => format!("{namespace}\\{name}"),
            None => name.clone(),
        };
        let mut lowered = Class {
            name: Some(name),
            fqcn: Some(fqcn),
            extends: class.extends.as_ref().and_then(|extends| self.first_type(&extends.types)),
            implements: class
                .implements
                .as_ref()
                .map(|implements| implements.types.nodes.iter().map(|id| self.resolve(&identifier_text(id))).collect())
                .unwrap_or_default(),
            line: self.line_of(class),
            ..Class::default()
        };
        self.members_into(class.members.nodes, &mut lowered);
        lowered
    }

    fn anonymous_class(&self, class: &AnonymousClass<'_>) -> Class {
        let mut lowered = Class {
            extends: class.extends.as_ref().and_then(|extends| self.first_type(&extends.types)),
            line: self.line_of(class),
            ..Class::default()
        };
        self.members_into(class.members.nodes, &mut lowered);
        lowered
    }

    fn first_type(&self, types: &TokenSeparatedSequence<'_, Identifier<'_>>) -> Option<String> {
        types.nodes.first().map(|id| self.resolve(&identifier_text(id)))
    }

    fn members_into(&self, members: &[ClassLikeMember<'_>], class: &mut Class) {
        for member in members {
            match member {
                ClassLikeMember::TraitUse(trait_use) => {
                    class
                        .traits
                        .extend(trait_use.trait_names.nodes.iter().map(|id| self.resolve(&identifier_text(id))));
                }
                ClassLikeMember::Property(property) => self.property_into(property, class),
                ClassLikeMember::Method(method) => class.methods.push(self.method(method)),
                ClassLikeMember::Constant(_) | ClassLikeMember::EnumCase(_) => {}
            }
        }
    }

    fn property_into(&self, property: &CstProperty<'_>, class: &mut Class) {
        let (modifiers, items): (&Sequence<'_, Modifier<'_>>, Vec<&PropertyItem<'_>>) = match property {
            CstProperty::Plain(plain) => (&plain.modifiers, plain.items.nodes.iter().collect()),
            CstProperty::Hooked(hooked) => (&hooked.modifiers, vec![&hooked.item]),
        };
        let is_static = modifiers.nodes.iter().any(|modifier| matches!(modifier, Modifier::Static(_)));
        for item in items {
            let (variable, default) = match item {
                PropertyItem::Abstract(item) => (&item.variable, None),
                PropertyItem::Concrete(item) => (&item.variable, Some(self.expr(item.value))),
            };
            class.properties.push(Property {
                name: bytes(variable.name).trim_start_matches('$').to_owned(),
                is_static,
                default,
            });
        }
    }

    fn method(&self, method: &CstMethod<'_>) -> Method {
        let mut visibility = Visibility::Public;
        let mut is_static = false;
        for modifier in method.modifiers.nodes {
            match modifier {
                Modifier::Protected(_) => visibility = Visibility::Protected,
                Modifier::Private(_) => visibility = Visibility::Private,
                Modifier::Static(_) => is_static = true,
                _ => {}
            }
        }
        let (body, body_source) = match &method.body {
            MethodBody::Concrete(block) => {
                let inner = self
                    .source
                    .get(block.left_brace.end.offset as usize..block.right_brace.start.offset as usize)
                    .unwrap_or_default();
                (self.statements(block.statements.nodes), dedent(inner))
            }
            MethodBody::Abstract(_) => (Vec::new(), String::new()),
        };
        Method {
            name: bytes(method.name.value),
            visibility,
            is_static,
            params: self.params(&method.parameter_list),
            return_type: method.return_type_hint.as_ref().map(|hint| self.hint(&hint.hint)),
            body,
            source: self.block_text(method),
            body_source,
            line: self.line_of(method),
        }
    }

    fn params(&self, list: &FunctionLikeParameterList<'_>) -> Vec<Param> {
        list.parameters
            .nodes
            .iter()
            .map(|param| Param {
                name: bytes(param.variable.name).trim_start_matches('$').to_owned(),
                ty: param.hint.as_ref().map(|hint| self.hint(hint)),
                default: param.default_value.as_ref().map(|default| self.expr(default.value)),
                variadic: param.ellipsis.is_some(),
            })
            .collect()
    }

    fn hint(&self, hint: &Hint<'_>) -> TypeHint {
        let mut lowered = TypeHint { names: Vec::new(), nullable: false };
        self.hint_into(hint, &mut lowered);
        lowered
    }

    fn hint_into(&self, hint: &Hint<'_>, out: &mut TypeHint) {
        match hint {
            Hint::Identifier(id) => out.names.push(self.resolve(&identifier_text(id))),
            Hint::Nullable(nullable) => {
                out.nullable = true;
                self.hint_into(nullable.hint, out);
            }
            Hint::Union(union) => {
                self.hint_into(union.left, out);
                self.hint_into(union.right, out);
            }
            Hint::Parenthesized(inner) => self.hint_into(inner.hint, out),
            Hint::Null(_) => out.nullable = true,
            other => out.names.push(self.text(other).to_ascii_lowercase()),
        }
    }

    fn statements(&self, statements: &[Statement<'_>]) -> Vec<Stmt> {
        statements
            .iter()
            .filter(|statement| {
                !matches!(statement, Statement::Noop(_) | Statement::OpeningTag(_) | Statement::ClosingTag(_))
            })
            .map(|statement| self.statement(statement))
            .collect()
    }

    fn statement(&self, statement: &Statement<'_>) -> Stmt {
        let kind = match statement {
            Statement::Expression(expression) => StmtKind::Expr(self.expr(expression.expression)),
            Statement::Return(r#return) => StmtKind::Return(r#return.value.map(|value| self.expr(value))),
            Statement::Block(block) => StmtKind::Block(self.statements(block.statements.nodes)),
            Statement::Try(r#try) => StmtKind::Try {
                body: self.statements(r#try.block.statements.nodes),
                has_finally: r#try.finally_clause.is_some(),
            },
            Statement::If(r#if) => self.if_statement(r#if),
            _ => StmtKind::Other,
        };
        Stmt { kind, line: self.line_of(statement), source: self.block_text(statement) }
    }

    /// The statements of a branch that is either a block or a single statement.
    fn branch(&self, statement: &Statement<'_>) -> Vec<Stmt> {
        match statement {
            Statement::Block(block) => self.statements(block.statements.nodes),
            other => vec![self.statement(other)],
        }
    }

    fn if_statement(&self, r#if: &If<'_>) -> StmtKind {
        let condition = self.expr(r#if.condition);
        // Each `elseif` becomes an `If` nested in the previous branch's `otherwise`.
        let (then, mut clauses, mut otherwise): (Vec<Stmt>, Vec<ElseIf>, Vec<Stmt>) = match &r#if.body {
            IfBody::Statement(body) => (
                self.branch(body.statement),
                body.else_if_clauses
                    .nodes
                    .iter()
                    .map(|clause| {
                        (
                            self.expr(clause.condition),
                            self.branch(clause.statement),
                            self.line_of(clause),
                            self.block_text(clause),
                        )
                    })
                    .collect(),
                body.else_clause.as_ref().map(|clause| self.branch(clause.statement)).unwrap_or_default(),
            ),
            IfBody::ColonDelimited(body) => (
                self.statements(body.statements.nodes),
                body.else_if_clauses
                    .nodes
                    .iter()
                    .map(|clause| {
                        (
                            self.expr(clause.condition),
                            self.statements(clause.statements.nodes),
                            self.line_of(clause),
                            self.block_text(clause),
                        )
                    })
                    .collect(),
                body.else_clause.as_ref().map(|clause| self.statements(clause.statements.nodes)).unwrap_or_default(),
            ),
        };
        while let Some((condition, then, line, source)) = clauses.pop() {
            otherwise = vec![Stmt { kind: StmtKind::If { condition, then, otherwise }, line, source }];
        }
        StmtKind::If { condition, then, otherwise }
    }

    fn args(&self, list: &ArgumentList<'_>) -> Vec<Arg> {
        list.arguments
            .nodes
            .iter()
            .map(|argument| match argument {
                Argument::Positional(positional) if positional.ellipsis.is_some() => {
                    Arg { name: None, value: Expr::Raw(self.text(argument)) }
                }
                Argument::Positional(positional) => Arg { name: None, value: self.expr(positional.value) },
                Argument::Named(named) => Arg { name: Some(bytes(named.name.value)), value: self.expr(named.value) },
            })
            .collect()
    }

    fn array(&self, elements: &[ArrayElement<'_>]) -> Expr {
        let items = elements
            .iter()
            .filter_map(|element| match element {
                ArrayElement::KeyValue(pair) => {
                    Some(ArrayItem { key: Some(self.expr(pair.key)), value: self.expr(pair.value), spread: false })
                }
                ArrayElement::Value(value) => {
                    Some(ArrayItem { key: None, value: self.expr(value.value), spread: false })
                }
                ArrayElement::Variadic(variadic) => {
                    Some(ArrayItem { key: None, value: self.expr(variadic.value), spread: true })
                }
                ArrayElement::Missing(_) => None,
            })
            .collect();
        Expr::Array(items)
    }

    /// The class named on the left of `::`, resolved, or `None` when it is
    /// dynamic (such as `$class::method()`).
    fn class_operand(&self, expression: &Expression<'_>) -> Option<String> {
        match expression {
            Expression::Identifier(id) => Some(self.resolve(&identifier_text(id))),
            Expression::Static(_) => Some("static".to_owned()),
            Expression::Parent(_) => Some("parent".to_owned()),
            other => {
                let text = self.text(other);
                (text == "self").then(|| "self".to_owned())
            }
        }
    }

    fn closure(&self, closure: &CstClosure<'_>) -> Expr {
        Expr::Closure(Box::new(Closure {
            params: self.params(&closure.parameter_list),
            body: self.statements(closure.body.statements.nodes),
            source: self.block_text(closure),
        }))
    }

    fn expr(&self, expression: &Expression<'_>) -> Expr {
        let raw = || Expr::Raw(self.text(expression));
        match expression {
            Expression::Literal(literal) => match literal {
                Literal::String(string) => {
                    let value = string.value.map_or_else(|| strip_quotes(&bytes(string.raw)), bytes);
                    Expr::String(value)
                }
                Literal::Integer(integer) => {
                    integer.value.and_then(|value| i64::try_from(value).ok()).map_or_else(raw, Expr::Int)
                }
                Literal::Float(float) => Expr::Float(float.value.into_inner()),
                Literal::True(_) => Expr::Bool(true),
                Literal::False(_) => Expr::Bool(false),
                Literal::Null(_) => Expr::Null,
            },
            Expression::Parenthesized(inner) => self.expr(inner.expression),
            Expression::Array(array) => self.array(array.elements.nodes),
            Expression::LegacyArray(array) => self.array(array.elements.nodes),
            Expression::Variable(Variable::Direct(variable)) => {
                Expr::Var(bytes(variable.name).trim_start_matches('$').to_owned())
            }
            Expression::Access(access) => match access {
                Access::ClassConstant(constant) => {
                    let Some(class) = self.class_operand(constant.class) else { return raw() };
                    match &constant.constant {
                        ClassLikeConstantSelector::Identifier(id) => {
                            let name = bytes(id.value);
                            if name.eq_ignore_ascii_case("class") {
                                Expr::ClassName(class)
                            } else {
                                Expr::ClassConst { class, name }
                            }
                        }
                        _ => raw(),
                    }
                }
                Access::Property(property) => match &property.property {
                    ClassLikeMemberSelector::Identifier(id) => {
                        Expr::Prop { object: Box::new(self.expr(property.object)), name: bytes(id.value) }
                    }
                    _ => raw(),
                },
                Access::NullSafeProperty(property) => match &property.property {
                    ClassLikeMemberSelector::Identifier(id) => {
                        Expr::Prop { object: Box::new(self.expr(property.object)), name: bytes(id.value) }
                    }
                    _ => raw(),
                },
                Access::StaticProperty(_) => raw(),
            },
            Expression::Call(call) => match call {
                Call::Function(function) => match function.function {
                    Expression::Identifier(id) => Expr::FuncCall {
                        name: identifier_text(id).trim_start_matches('\\').to_owned(),
                        args: self.args(&function.argument_list),
                    },
                    _ => raw(),
                },
                Call::Method(method) => match &method.method {
                    ClassLikeMemberSelector::Identifier(id) => Expr::MethodCall {
                        object: Box::new(self.expr(method.object)),
                        method: bytes(id.value),
                        args: self.args(&method.argument_list),
                    },
                    _ => raw(),
                },
                Call::NullSafeMethod(method) => match &method.method {
                    ClassLikeMemberSelector::Identifier(id) => Expr::MethodCall {
                        object: Box::new(self.expr(method.object)),
                        method: bytes(id.value),
                        args: self.args(&method.argument_list),
                    },
                    _ => raw(),
                },
                Call::StaticMethod(call) => {
                    let (Some(class), ClassLikeMemberSelector::Identifier(id)) =
                        (self.class_operand(call.class), &call.method)
                    else {
                        return raw();
                    };
                    Expr::StaticCall { class, method: bytes(id.value), args: self.args(&call.argument_list) }
                }
            },
            Expression::Instantiation(instantiation) => match instantiation.class {
                Expression::Identifier(id) => Expr::New {
                    class: self.resolve(&identifier_text(id)),
                    args: instantiation.argument_list.as_ref().map(|list| self.args(list)).unwrap_or_default(),
                },
                Expression::AnonymousClass(class) => Expr::AnonymousClass(Box::new(self.anonymous_class(class))),
                _ => raw(),
            },
            Expression::AnonymousClass(class) => Expr::AnonymousClass(Box::new(self.anonymous_class(class))),
            Expression::Closure(closure) => self.closure(closure),
            Expression::ArrowFunction(arrow) => {
                let value = self.expr(arrow.expression);
                Expr::Closure(Box::new(Closure {
                    params: self.params(&arrow.parameter_list),
                    body: vec![Stmt {
                        kind: StmtKind::Return(Some(value)),
                        line: self.line_of(arrow.expression),
                        source: format!("return {};", self.text(arrow.expression)),
                    }],
                    source: self.text(arrow),
                }))
            }
            Expression::Binary(binary) if matches!(binary.operator, BinaryOperator::StringConcat(_)) => {
                Expr::Concat(Box::new(self.expr(binary.lhs)), Box::new(self.expr(binary.rhs)))
            }
            Expression::Binary(binary)
                if matches!(binary.operator, BinaryOperator::And(_) | BinaryOperator::LowAnd(_)) =>
            {
                Expr::And(Box::new(self.expr(binary.lhs)), Box::new(self.expr(binary.rhs)))
            }
            Expression::UnaryPrefix(prefix) if matches!(prefix.operator, UnaryPrefixOperator::Not(_)) => {
                Expr::Not(Box::new(self.expr(prefix.operand)))
            }
            Expression::Assignment(assignment) if matches!(assignment.operator, AssignmentOperator::Assign(_)) => {
                Expr::Assign { target: Box::new(self.expr(assignment.lhs)), value: Box::new(self.expr(assignment.rhs)) }
            }
            Expression::MagicConstant(MagicConstant::Directory(_)) => Expr::Dir,
            Expression::ConstantAccess(constant) => Expr::Const(identifier_text(&constant.name)),
            Expression::Identifier(id) => Expr::Const(identifier_text(id)),
            _ => raw(),
        }
    }
}

fn identifier_text(identifier: &Identifier<'_>) -> String {
    match identifier {
        Identifier::Local(id) => bytes(id.value),
        Identifier::Qualified(id) => bytes(id.value),
        Identifier::FullyQualified(id) => bytes(id.value),
    }
}

fn bytes(value: &[u8]) -> String {
    String::from_utf8_lossy(value).into_owned()
}

fn strip_quotes(raw: &str) -> String {
    raw.trim_matches(|c| c == '\'' || c == '"').to_owned()
}

/// Removes the common leading indentation from a block of code, and blank
/// lines at its start and end.
pub(crate) fn dedent(code: &str) -> String {
    let lines: Vec<&str> = code.lines().collect();
    let start = lines.iter().position(|line| !line.trim().is_empty()).unwrap_or(lines.len());
    let end = lines.iter().rposition(|line| !line.trim().is_empty()).map_or(start, |index| index + 1);
    let lines = &lines[start..end];
    let indent = lines
        .iter()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.len() - line.trim_start().len())
        .min()
        .unwrap_or(0);
    lines
        .iter()
        .map(|line| if line.len() >= indent { &line[indent..] } else { line.trim_start() })
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::php::ir::ChainRoot;

    #[test]
    fn resolves_imported_and_namespaced_names() {
        let file = parse(
            "test.php",
            r"<?php
namespace App\Http\Controllers;

use App\Models\Post;
use Illuminate\Support\Facades\{Route, DB as Database};

class PostController extends Controller
{
    public function show(Post $post, ?int $page = null) {}
}
",
        );
        assert!(file.errors.is_empty(), "{:?}", file.errors);
        assert_eq!(file.imports.get("Database").map(String::as_str), Some("Illuminate\\Support\\Facades\\DB"));
        let class = file.primary_class().unwrap();
        assert_eq!(class.fqcn.as_deref(), Some("App\\Http\\Controllers\\PostController"));
        assert_eq!(class.extends.as_deref(), Some("App\\Http\\Controllers\\Controller"));
        let method = class.method("show").unwrap();
        assert_eq!(method.params[0].ty.as_ref().unwrap().names, vec!["App\\Models\\Post".to_owned()]);
        let page = method.params[1].ty.as_ref().unwrap();
        assert!(page.nullable);
        assert_eq!(page.names, vec!["int".to_owned()]);
    }

    #[test]
    fn lowers_fluent_chains() {
        let file = parse(
            "routes.php",
            r"<?php
use Illuminate\Support\Facades\Route;
Route::get('/posts/{post}', [PostController::class, 'show'])->name('posts.show');
",
        );
        let StmtKind::Expr(expr) = &file.statements[0].kind else { panic!("expected an expression") };
        let (root, calls) = expr.flatten_chain();
        assert!(matches!(root, ChainRoot::Static("Illuminate\\Support\\Facades\\Route")));
        assert_eq!(calls.iter().map(|call| call.name).collect::<Vec<_>>(), ["get", "name"]);
        assert_eq!(calls[0].arg(0, "uri").and_then(Expr::as_str), Some("/posts/{post}"));
    }

    #[test]
    fn keeps_anonymous_migration_classes() {
        let file = parse(
            "migration.php",
            r"<?php
use Illuminate\Database\Migrations\Migration;
return new class extends Migration {
    public function up(): void { Schema::dropIfExists('x'); }
};
",
        );
        let StmtKind::Return(Some(Expr::AnonymousClass(class))) = &file.statements[0].kind else {
            panic!("expected an anonymous class")
        };
        assert_eq!(class.extends.as_deref(), Some("Illuminate\\Database\\Migrations\\Migration"));
        assert_eq!(class.method("up").unwrap().body.len(), 1);
    }

    #[test]
    fn reports_line_numbers() {
        let file = parse("x.php", "<?php\n\n$a = 1;\nfoo();\n");
        assert_eq!(file.statements.iter().map(|stmt| stmt.line).collect::<Vec<_>>(), [3, 4]);
    }

    #[test]
    fn dedents_bodies() {
        assert_eq!(dedent("\n        $a = 1;\n            $b = 2;\n    "), "$a = 1;\n    $b = 2;");
    }
}
