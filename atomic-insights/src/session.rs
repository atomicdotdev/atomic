//! What an agent session did for an intent, node by node.
//!
//! Each turn of a session is recorded as a provenance graph: typed nodes (a
//! goal, an exploration, a commitment, a verification, an execution…) with
//! the time each happened, a one-line summary and, for a tool call, the tool
//! and how long it ran. Those graphs are pushed with the changes they
//! explain, so a server's copy of a repository holds them too.
//!
//! This report lists those nodes in the order the session produced them. It
//! reads the hashed skeleton of each graph only: a node's `detail` (the full
//! tool arguments and output) is never returned.
//!
//! A summary is returned as it was recorded, put on one line and cut when it
//! is long. It is free text the agent's tooling wrote: a command line, the
//! start of the prompt or of the model's answer, the first line of a tool's
//! error. It can name files and directories of the machine the session ran
//! on. This report does not filter it: the summary is part of the skeleton a
//! reader of the repository can already read, and a filter that caught some
//! paths and not others would promise more than it keeps.
//!
//! Nothing here costs money per node: what a session cost is recorded per
//! turn (see [`usage`](super::usage)), not per node.

use atomic_core::change::{ProvenanceGraph, ProvenanceNode};
use atomic_core::types::{Base32, Hash};
use atomic_repository::Repository;
use chrono::{DateTime, Utc};
use serde::Serialize;

use super::model::SessionWork;

/// The longest summary a node is listed with, in characters.
pub const MAX_SUMMARY_CHARS: usize = 240;
/// What a summary cut short ends with.
const CUT: &str = "…";

/// One node of a session's provenance graphs.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionNode {
    /// Hash of the provenance graph the node is in.
    pub graph: String,
    /// The node's id within that graph.
    pub id: String,
    /// What kind of thing was done, as the graph names it: `goal`,
    /// `exploration`, `commitment`, `verification`, `execution`, `error`…
    pub kind: String,
    /// When it happened, as the session recorded it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<DateTime<Utc>>,
    /// One line saying what was done, as recorded.
    pub summary: String,
    /// The tool that did it, for a tool call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// How long the tool call ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// The change the node produced, when it produced one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change: Option<String>,
}

/// A session's nodes for one intent, oldest first.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionProvenance {
    pub session: String,
    /// The agent as its graphs name it for display; absent when they do not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// How many provenance graphs the nodes come from: one per turn the
    /// session spent on the intent.
    pub graphs: u64,
    /// Turns the session spent on the intent whose graph this repository
    /// does not hold or could not read. Their nodes are not in the list.
    pub graphs_unavailable: u64,
    pub nodes: Vec<SessionNode>,
}

/// The turns of one session read for one intent: their provenance graphs in
/// the order the session produced them, and how many could not be read.
#[derive(Debug, Clone, Default)]
pub struct SessionGraphs {
    pub graphs: Vec<(Hash, ProvenanceGraph)>,
    pub unavailable: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("provenance graph '{0}' is not named by a hash")]
    BadHash(String),
}

/// The provenance graphs of the turns a session spent on an intent, read
/// from the repository in the order `work` names them. A graph the
/// repository does not hold, or holds but cannot read, is counted, not
/// passed over in silence.
pub fn session_graphs(
    repo: &Repository,
    work: &SessionWork,
) -> Result<SessionGraphs, SessionError> {
    let mut read = SessionGraphs {
        graphs: Vec::with_capacity(work.graphs.len()),
        unavailable: work.unavailable,
    };
    for text in &work.graphs {
        let hash = Hash::from_base32(text.as_bytes())
            .ok_or_else(|| SessionError::BadHash(text.clone()))?;
        match repo.load_provenance_graph(&hash) {
            Ok(graph) => read.graphs.push((hash, graph)),
            Err(_) => read.unavailable += 1,
        }
    }
    Ok(read)
}

/// The nodes of a session's graphs, graph after graph in the order given,
/// each graph's nodes in the order it stores them (which its hash covers).
pub fn session_provenance(session: &str, read: SessionGraphs) -> SessionProvenance {
    let SessionGraphs {
        graphs,
        unavailable,
    } = read;
    let agent = graphs
        .iter()
        .map(|(_, graph)| graph.agent_display_name.trim())
        .find(|name| !name.is_empty())
        .map(str::to_string);
    let nodes = graphs
        .iter()
        .flat_map(|(hash, graph)| {
            let graph_hash = hash.to_base32();
            graph
                .nodes
                .iter()
                .map(move |node| listed(&graph_hash, node))
        })
        .collect();
    SessionProvenance {
        session: session.to_string(),
        agent,
        graphs: graphs.len() as u64,
        graphs_unavailable: unavailable,
        nodes,
    }
}

fn listed(graph: &str, node: &ProvenanceNode) -> SessionNode {
    SessionNode {
        graph: graph.to_string(),
        id: node.id.clone(),
        kind: node.kind.label().to_string(),
        at: (node.timestamp > 0)
            .then(|| DateTime::<Utc>::from_timestamp_millis(node.timestamp))
            .flatten(),
        summary: one_line(&node.summary),
        tool: node.tool_name.clone().filter(|tool| !tool.is_empty()),
        duration_ms: node.duration_ms,
        change: node.change_hash.as_ref().map(Base32::to_base32),
    }
}

/// A summary as recorded, on one line (a prompt can run over several) and
/// cut to [`MAX_SUMMARY_CHARS`]. Nothing in it is rewritten.
fn one_line(summary: &str) -> String {
    let text = summary.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= MAX_SUMMARY_CHARS {
        return text;
    }
    let kept: String = text
        .chars()
        .take(MAX_SUMMARY_CHARS - CUT.chars().count())
        .collect();
    format!("{}{CUT}", kept.trim_end())
}

#[cfg(test)]
mod tests {
    use atomic_core::change::ProvenanceNodeKind;

    use super::*;

    const REPO: &str = "/Users/someone/work/notes-cli";

    fn node(id: &str, kind: ProvenanceNodeKind, at: i64, summary: &str) -> ProvenanceNode {
        ProvenanceNode {
            id: id.into(),
            kind,
            timestamp: at,
            summary: summary.into(),
            detail: Some("{\"command\":\"secret\",\"output_summary\":\"secret\"}".into()),
            change_hash: None,
            tool_name: None,
            tool_call_id: None,
            duration_ms: None,
            classified: false,
            confidence: None,
            consolidated_from: Vec::new(),
        }
    }

    fn tool(mut node: ProvenanceNode, name: &str, ms: u64) -> ProvenanceNode {
        node.tool_name = Some(name.into());
        node.duration_ms = Some(ms);
        node
    }

    /// The report of graphs that were all read, in the order given.
    fn list(session: &str, graphs: Vec<(Hash, ProvenanceGraph)>) -> SessionProvenance {
        session_provenance(
            session,
            SessionGraphs {
                graphs,
                unavailable: 0,
            },
        )
    }

    fn graph(session: &str, at: i64, nodes: Vec<ProvenanceNode>) -> (Hash, ProvenanceGraph) {
        let graph = ProvenanceGraph::builder(session, "opencode")
            .agent_display_name("OpenCode")
            .timestamp_millis(at)
            .nodes(nodes)
            .build();
        let hash = Hash::of(&graph.serialize().expect("graph serializes"));
        (hash, graph)
    }

    fn turn() -> Vec<ProvenanceNode> {
        vec![
            node(
                "s-1",
                ProvenanceNodeKind::Goal,
                1_000,
                "\"Add a search command\"",
            ),
            tool(
                node(
                    "s-2",
                    ProvenanceNodeKind::Execution,
                    2_000,
                    &format!("cd {REPO} && pwd"),
                ),
                "bash",
                202,
            ),
            tool(
                node(
                    "s-3",
                    ProvenanceNodeKind::Exploration,
                    3_000,
                    "Examine notes-cli/notes.py",
                ),
                "read",
                134,
            ),
            tool(
                node(
                    "s-4",
                    ProvenanceNodeKind::Commitment,
                    4_000,
                    &format!("Edit {REPO}/notes.py"),
                ),
                "edit",
                174,
            ),
            tool(
                node(
                    "s-5",
                    ProvenanceNodeKind::Execution,
                    5_000,
                    &format!("cd {REPO} && python3 -m unittest"),
                ),
                "bash",
                272,
            ),
        ]
    }

    #[test]
    fn nodes_are_listed_in_stored_order_with_kind_time_tool_and_duration() {
        let report = list("ses-1", vec![graph("ses-1", 1_000, turn())]);
        assert_eq!(report.session, "ses-1");
        assert_eq!(report.agent.as_deref(), Some("OpenCode"));
        assert_eq!(report.graphs, 1);
        let kinds: Vec<&str> = report.nodes.iter().map(|n| n.kind.as_str()).collect();
        assert_eq!(
            kinds,
            [
                "goal",
                "execution",
                "exploration",
                "commitment",
                "execution"
            ]
        );
        let edit = &report.nodes[3];
        assert_eq!(edit.id, "s-4");
        assert_eq!(edit.tool.as_deref(), Some("edit"));
        assert_eq!(edit.duration_ms, Some(174));
        assert_eq!(edit.at, DateTime::<Utc>::from_timestamp_millis(4_000));
        assert_eq!(report.nodes[0].tool, None);
        assert_eq!(report.nodes[0].duration_ms, None);
    }

    #[test]
    fn a_summary_is_listed_as_recorded_on_one_line() {
        let mut nodes = turn();
        nodes.push(node(
            "s-6",
            ProvenanceNodeKind::Goal,
            6_000,
            "Read this first:\n\t/Users/someone/Desktop/spec.txt   then  fix it",
        ));
        nodes.push(node(
            "s-7",
            ProvenanceNodeKind::Error,
            7_000,
            "bash failed: cat: '/Users/someone/x': No such file",
        ));
        let report = list("ses-1", vec![graph("ses-1", 1_000, nodes)]);
        let summaries: Vec<&str> = report.nodes.iter().map(|n| n.summary.as_str()).collect();
        // Nothing is rewritten: a command keeps its `cd`, a path stays whole,
        // an error keeps the line the tool gave. Only the line breaks go.
        assert_eq!(
            summaries,
            [
                "\"Add a search command\"".to_string(),
                format!("cd {REPO} && pwd"),
                "Examine notes-cli/notes.py".to_string(),
                format!("Edit {REPO}/notes.py"),
                format!("cd {REPO} && python3 -m unittest"),
                "Read this first: /Users/someone/Desktop/spec.txt then fix it".to_string(),
                "bash failed: cat: '/Users/someone/x': No such file".to_string(),
            ]
        );
        for node in &report.nodes {
            assert!(!node.summary.contains('\n'), "{}", node.summary);
        }
    }

    #[test]
    fn a_command_that_enters_the_root_directory_changes_no_other_summary() {
        let nodes = vec![
            node("s-1", ProvenanceNodeKind::Execution, 1, "cd / && ls"),
            node(
                "s-2",
                ProvenanceNodeKind::Commitment,
                2,
                "Edit /srv/app/src/lib.rs",
            ),
            node(
                "s-3",
                ProvenanceNodeKind::Exploration,
                3,
                "Fetch https://example.com/a/b",
            ),
        ];
        let report = list("s", vec![graph("s", 1, nodes)]);
        let summaries: Vec<&str> = report.nodes.iter().map(|n| n.summary.as_str()).collect();
        assert_eq!(
            summaries,
            [
                "cd / && ls",
                "Edit /srv/app/src/lib.rs",
                "Fetch https://example.com/a/b"
            ]
        );
    }

    #[test]
    fn a_node_s_detail_is_never_listed() {
        let report = list("ses-1", vec![graph("ses-1", 1_000, turn())]);
        let json = serde_json::to_string(&report).expect("report serializes");
        assert!(!json.contains("secret"));
        assert!(!json.contains("detail"));
    }

    #[test]
    fn a_long_summary_is_cut() {
        let long = "x".repeat(MAX_SUMMARY_CHARS * 2);
        let report = list(
            "s",
            vec![graph(
                "s",
                1,
                vec![node("s-1", ProvenanceNodeKind::Goal, 1, &long)],
            )],
        );
        let summary = &report.nodes[0].summary;
        assert_eq!(summary.chars().count(), MAX_SUMMARY_CHARS);
        assert!(summary.ends_with(CUT));
    }

    #[test]
    fn a_node_with_no_recorded_time_has_none() {
        let report = list(
            "s",
            vec![graph(
                "s",
                1,
                vec![node("s-1", ProvenanceNodeKind::Goal, 0, "Do it")],
            )],
        );
        assert_eq!(report.nodes[0].at, None);
    }

    #[test]
    fn graphs_are_listed_in_the_order_given_and_what_is_not_held_is_counted() {
        let first = graph(
            "s",
            5_000,
            vec![node("a-1", ProvenanceNodeKind::Goal, 5_000, "First turn")],
        );
        let second = graph(
            "s",
            1_000,
            vec![node("b-1", ProvenanceNodeKind::Goal, 1_000, "Second turn")],
        );
        let report = session_provenance(
            "s",
            SessionGraphs {
                graphs: vec![first.clone(), second],
                unavailable: 2,
            },
        );
        let ids: Vec<&str> = report.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, ["a-1", "b-1"]);
        assert_eq!(report.nodes[0].graph, first.0.to_base32());
        assert_eq!((report.graphs, report.graphs_unavailable), (2, 2));
    }

    #[test]
    fn no_graphs_is_an_empty_list_not_an_error() {
        let report = session_provenance("s", SessionGraphs::default());
        assert_eq!(report.graphs, 0);
        assert!(report.nodes.is_empty());
        assert_eq!(report.agent, None);
    }
}
