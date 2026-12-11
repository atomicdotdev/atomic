//! Lookups over one [`WorkflowSnapshot`]'s nodes and edges.
//!
//! [`WorkflowSnapshot`]: atomic_repository::WorkflowSnapshot

use std::collections::BTreeMap;

use atomic_core::kg::ontology::{Class, ClassRef, Predicate};
use atomic_core::{KgEdge, KgNode};

type Adjacency<'a> = BTreeMap<&'a str, BTreeMap<Predicate, Vec<&'a str>>>;

/// An indexed, read-only view of a snapshot.
pub struct Graph<'a> {
    nodes: BTreeMap<&'a str, &'a KgNode>,
    forward: Adjacency<'a>,
    backward: Adjacency<'a>,
}

impl<'a> Graph<'a> {
    pub fn new(nodes: &'a [KgNode], edges: &'a [KgEdge]) -> Self {
        let mut forward = Adjacency::new();
        let mut backward = Adjacency::new();
        for edge in edges {
            forward
                .entry(edge.from_id.as_str())
                .or_default()
                .entry(edge.kind)
                .or_default()
                .push(edge.to_id.as_str());
            backward
                .entry(edge.to_id.as_str())
                .or_default()
                .entry(edge.kind)
                .or_default()
                .push(edge.from_id.as_str());
        }
        Self {
            nodes: nodes.iter().map(|node| (node.id.as_str(), node)).collect(),
            forward,
            backward,
        }
    }

    pub fn node(&self, id: &str) -> Option<&'a KgNode> {
        self.nodes.get(id).copied()
    }

    /// Every node that is a `class` or one of its subclasses, in id order.
    pub fn nodes_of(&self, class: Class) -> impl Iterator<Item = &'a KgNode> + '_ {
        self.nodes
            .values()
            .copied()
            .filter(move |node| is_a(node, class))
    }

    /// Ids that `from` points at through `kind`.
    pub fn targets(&self, from: &str, kind: Predicate) -> &[&'a str] {
        Self::neighbors(&self.forward, from, kind)
    }

    /// Ids that point at `to` through `kind`.
    pub fn sources(&self, to: &str, kind: Predicate) -> &[&'a str] {
        Self::neighbors(&self.backward, to, kind)
    }

    fn neighbors<'s>(index: &'s Adjacency<'a>, id: &str, kind: Predicate) -> &'s [&'a str] {
        index
            .get(id)
            .and_then(|by_kind| by_kind.get(&kind))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

/// Whether `node` is typed `class`, directly or through a subclass.
pub fn is_a(node: &KgNode, class: Class) -> bool {
    node.types
        .iter()
        .filter_map(|iri| Class::from_iri(iri))
        .any(|kind| kind == class || descends_from(kind, class))
}

fn descends_from(kind: Class, ancestor: Class) -> bool {
    kind.parents().iter().any(|parent| match parent {
        ClassRef::Atomic(parent) => *parent == ancestor || descends_from(*parent, ancestor),
        ClassRef::External(_) => false,
    })
}

/// A string field of a node's metadata, when present and not empty.
pub fn meta_str<'a>(node: &'a KgNode, key: &str) -> Option<&'a str> {
    node.metadata
        .as_ref()?
        .get(key)?
        .as_str()
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, class: Class) -> KgNode {
        KgNode::new(id, class, id, "test")
    }

    #[test]
    fn follows_edges_in_both_directions_by_kind() {
        let nodes = vec![
            node("change", Class::Change),
            node("intent", Class::FeatureIntent),
        ];
        let edges = vec![
            KgEdge::new("change", "intent", Predicate::Implements),
            KgEdge::new("change", "file", Predicate::ModifiesFile),
        ];
        let graph = Graph::new(&nodes, &edges);

        assert_eq!(graph.targets("change", Predicate::Implements), ["intent"]);
        assert_eq!(graph.sources("intent", Predicate::Implements), ["change"]);
        assert!(graph.targets("intent", Predicate::Implements).is_empty());
        assert!(graph.targets("nobody", Predicate::Implements).is_empty());
    }

    #[test]
    fn a_subclass_counts_as_its_parent() {
        let feature = node("intent", Class::FeatureIntent);
        let nodes = vec![feature.clone(), node("change", Class::Change)];
        let graph = Graph::new(&nodes, &[]);

        assert!(is_a(&feature, Class::WorkIntent));
        assert!(!is_a(&feature, Class::Change));
        let intents: Vec<&str> = graph
            .nodes_of(Class::WorkIntent)
            .map(|n| n.id.as_str())
            .collect();
        assert_eq!(intents, ["intent"]);
    }
}
