//! Keeps the graph of model relationships small enough to type-check.
//!
//! A Laravel for Rust relationship field holds the related rows once they are
//! loaded, so `HasMany<Post>` contains `Vec<Post>` and a model's type contains
//! every model it relates to. Proving such a type `Send` walks every path
//! through the relationship graph. When many models relate to each other in
//! both directions, the paths number in the millions and `cargo check` never
//! finishes. Large real-world applications hit this.
//!
//! So the converter counts the paths through each cycle of related models,
//! and while a cycle has too many, leaves out one inverse relationship
//! (`has_many`, `has_one` or `belongs_to_many`), starting with the busiest
//! models. The `belongs_to` side always stays, because it holds the foreign key.

use std::collections::{BTreeMap, BTreeSet};

use crate::convert::registry::Registry;
use crate::php::{ChainRoot, Class, Expr};
use crate::project::{FileKind, Project};

/// The most paths a cycle of related models may have. Apps under it
/// type-check their models in seconds: a cycle of about 2,600 paths checks in
/// 16 seconds, while one of 12 million never finishes.
pub const PATH_BUDGET: u64 = 5_000;

/// The relationship kinds the converter declares as fields.
const CONVERTED: &[&str] = &["hasMany", "hasOne", "belongsTo", "belongsToMany"];

/// A relationship method, as an edge from its model to the related model.
#[derive(Debug, Clone)]
struct Edge {
    method: String,
    to: String,
    /// Whether the relationship may be left out: every kind but `belongsTo`.
    inverse: bool,
}

/// The relationships to leave out, by model class and method name, with the
/// number of models in the cycle each was part of.
#[derive(Debug, Default)]
pub struct RelationCycles {
    left_out: BTreeMap<(String, String), usize>,
}

impl RelationCycles {
    pub fn build(project: &Project, registry: &Registry) -> Self {
        let mut edges: BTreeMap<String, Vec<Edge>> = BTreeMap::new();
        for file in project.files_of(FileKind::Model) {
            for class in &file.php.classes {
                let Some(fqcn) = class.fqcn.as_ref().filter(|fqcn| registry.model(fqcn).is_some()) else { continue };
                let list = edges.entry(fqcn.clone()).or_default();
                for (kind, method, related) in relation_targets(class) {
                    if registry.model(&related).is_some() && related != *fqcn {
                        list.push(Edge { method, to: related, inverse: kind != "belongsTo" });
                    }
                }
            }
        }
        Self::from_edges(edges, PATH_BUDGET)
    }

    fn from_edges(mut edges: BTreeMap<String, Vec<Edge>>, budget: u64) -> Self {
        let mut cycles = Self::default();
        loop {
            let mut changed = false;
            for component in strongly_connected(&edges) {
                let members: BTreeSet<&str> = component.iter().map(String::as_str).collect();
                if component.len() < 2 || count_paths(&edges, &members, budget) <= budget {
                    continue;
                }
                let Some((model, index)) = busiest_inverse(&edges, &members) else { continue };
                let edge = edges.get_mut(&model).expect("the model has edges").remove(index);
                cycles.left_out.insert((model, edge.method), component.len());
                changed = true;
            }
            if !changed {
                return cycles;
            }
        }
    }

    /// Marks a relationship as left out, for tests of the converters that read this.
    #[cfg(test)]
    pub fn leave_out(&mut self, model: &str, method: &str, size: usize) {
        self.left_out.insert((model.to_owned(), method.to_owned()), size);
    }

    /// The size of the cycle a relationship was left out of, if it was.
    pub fn left_out(&self, model: &str, method: &str) -> Option<usize> {
        self.left_out.get(&(model.to_owned(), method.to_owned())).copied()
    }
}

/// Each converted relationship method of a class: its kind, name and related class.
fn relation_targets(class: &Class) -> Vec<(String, String, String)> {
    let mut targets = Vec::new();
    for method in &class.methods {
        let Some(expr) = method.single_return() else { continue };
        let (ChainRoot::Expr(Expr::Var(this)), calls) = expr.flatten_chain() else { continue };
        let Some(call) = calls.first().filter(|call| this == "this" && CONVERTED.contains(&call.name)) else {
            continue;
        };
        if let Some(Expr::ClassName(related)) = call.arg(0, "related") {
            targets.push((call.name.to_owned(), method.name.clone(), related.clone()));
        }
    }
    targets
}

/// The inverse edge inside the component whose two models have the most edges
/// in it, as its model and index.
fn busiest_inverse(edges: &BTreeMap<String, Vec<Edge>>, members: &BTreeSet<&str>) -> Option<(String, usize)> {
    let degree = |model: &str| {
        edges.get(model).map_or(0, |list| list.iter().filter(|edge| members.contains(edge.to.as_str())).count())
    };
    let mut best: Option<(usize, String, usize)> = None;
    for model in members {
        for (index, edge) in edges[*model].iter().enumerate() {
            if !edge.inverse || !members.contains(edge.to.as_str()) {
                continue;
            }
            let score = degree(model) + degree(&edge.to);
            if best.as_ref().is_none_or(|(top, _, _)| score > *top) {
                best = Some((score, (*model).to_owned(), index));
            }
        }
    }
    best.map(|(_, model, index)| (model, index))
}

/// The number of simple paths inside the component, counting up to `budget + 1`.
fn count_paths(edges: &BTreeMap<String, Vec<Edge>>, members: &BTreeSet<&str>, budget: u64) -> u64 {
    fn walk<'a>(
        edges: &'a BTreeMap<String, Vec<Edge>>,
        members: &BTreeSet<&str>,
        path: &mut Vec<&'a str>,
        total: &mut u64,
        cap: u64,
    ) {
        let node = *path.last().expect("a path has a node");
        for edge in &edges[node] {
            if *total >= cap {
                return;
            }
            let to = edge.to.as_str();
            if members.contains(to) && !path.contains(&to) {
                *total += 1;
                path.push(to);
                walk(edges, members, path, total, cap);
                path.pop();
            }
        }
    }

    let mut total = 0;
    for start in members {
        let Some((key, _)) = edges.get_key_value(*start) else { continue };
        walk(edges, members, &mut vec![key.as_str()], &mut total, budget + 1);
    }
    total
}

/// Tarjan's algorithm: the graph's strongly connected components.
fn strongly_connected(edges: &BTreeMap<String, Vec<Edge>>) -> Vec<Vec<String>> {
    struct State<'a> {
        edges: &'a BTreeMap<String, Vec<Edge>>,
        index: BTreeMap<&'a str, usize>,
        low: BTreeMap<&'a str, usize>,
        stack: Vec<&'a str>,
        on_stack: BTreeSet<&'a str>,
        components: Vec<Vec<String>>,
    }

    fn visit<'a>(state: &mut State<'a>, node: &'a str) {
        let next = state.index.len();
        state.index.insert(node, next);
        state.low.insert(node, next);
        state.stack.push(node);
        state.on_stack.insert(node);
        for edge in state.edges.get(node).into_iter().flatten() {
            // Edges to classes without their own entry lead nowhere.
            let Some((target, _)) = state.edges.get_key_value(edge.to.as_str()) else { continue };
            let target = target.as_str();
            if !state.index.contains_key(target) {
                visit(state, target);
                let low = state.low[node].min(state.low[target]);
                state.low.insert(node, low);
            } else if state.on_stack.contains(target) {
                let low = state.low[node].min(state.index[target]);
                state.low.insert(node, low);
            }
        }
        if state.low[node] == state.index[node] {
            let mut component = Vec::new();
            while let Some(member) = state.stack.pop() {
                state.on_stack.remove(member);
                component.push(member.to_owned());
                if member == node {
                    break;
                }
            }
            component.sort();
            state.components.push(component);
        }
    }

    let mut state = State {
        edges,
        index: BTreeMap::new(),
        low: BTreeMap::new(),
        stack: Vec::new(),
        on_stack: BTreeSet::new(),
        components: Vec::new(),
    };
    for node in edges.keys() {
        if !state.index.contains_key(node.as_str()) {
            visit(&mut state, node);
        }
    }
    state.components
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Edges written `a>b` for a `belongs_to`, or `a<b` for an inverse
    /// relationship, both from `a` to `b`. Methods are named `m0`, `m1`, ...
    fn graph(spec: &[&str]) -> BTreeMap<String, Vec<Edge>> {
        let mut edges: BTreeMap<String, Vec<Edge>> = BTreeMap::new();
        for (n, item) in spec.iter().enumerate() {
            let inverse = item.contains('<');
            let (from, to) = item.split_once(['>', '<']).expect("an edge");
            edges.entry(from.to_owned()).or_default().push(Edge {
                method: format!("m{n}"),
                to: to.to_owned(),
                inverse,
            });
            edges.entry(to.to_owned()).or_default();
        }
        edges
    }

    #[test]
    fn finds_strongly_connected_components() {
        let edges = graph(&["a>b", "b<a", "b>c", "c>d", "d<c", "e>a"]);
        let mut components = strongly_connected(&edges);
        components.sort();
        assert_eq!(components, [vec!["a", "b"], vec!["c", "d"], vec!["e"]]);
    }

    #[test]
    fn counts_simple_paths_up_to_the_budget() {
        let edges = graph(&["a>b", "b<a", "b>c", "c<b"]);
        let members = BTreeSet::from(["a", "b", "c"]);
        // a-b, a-b-c, b-a, b-c, c-b, c-b-a
        assert_eq!(count_paths(&edges, &members, 100), 6);
        assert_eq!(count_paths(&edges, &members, 3), 4);
    }

    #[test]
    fn leaves_out_inverse_relations_until_the_cycle_is_small() {
        let edges = graph(&["post>user", "user<post", "comment>post", "post<comment", "comment>user", "user<comment"]);
        assert!(RelationCycles::from_edges(edges.clone(), 100).left_out.is_empty());

        let cycles = RelationCycles::from_edges(edges, 4);
        assert!(!cycles.left_out.is_empty());
        // `belongs_to` relationships are never left out.
        assert!(cycles.left_out.keys().all(|(_, method)| ["m1", "m3", "m5"].contains(&method.as_str())));
        assert!(cycles.left_out.values().all(|&size| size == 3));
    }
}
