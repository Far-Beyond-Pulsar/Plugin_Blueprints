//! What a run of the editor's compile found and wrote, kept for whoever asked
//! about it (the toolbar shows it; `blueprint_compile` answers with it).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{mpsc, Arc};

use graphy_blueprint::GraphDescription;

use crate::core::subgraph_ref::SubGraphReference;
use crate::core::types::CompileMode;

/// A node as the person (and the node tools) know it. A node of a macro or
/// collapsed node is compiled under another id (`<call>__<node>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NodeAt {
    /// The node's id in its own graph.
    pub node: String,
    /// The macro or collapsed node it is in, as `(id, name)`. `None` in the
    /// main event graph.
    pub graph: Option<(String, String)>,
    /// The call nodes that lead to it, from the one in the main graph on.
    pub calls: Vec<String>,
}

/// The nodes of a class's graphs, by the id each is compiled under.
#[derive(Default, Debug)]
pub(crate) struct GraphNames(HashMap<String, NodeAt>);

impl GraphNames {
    /// `library` is what the macros are expanded from (by macro id), `titles`
    /// their names.
    pub(crate) fn of(
        main: &GraphDescription,
        library: &HashMap<String, GraphDescription>,
        titles: &HashMap<String, String>,
    ) -> Self {
        let mut names = Self::default();
        names.walk(main, "", None, &[], library, titles, &mut HashSet::new());
        names
    }

    #[allow(clippy::too_many_arguments)]
    fn walk(
        &mut self,
        graph: &GraphDescription,
        prefix: &str,
        inside: Option<(&str, &str)>,
        calls: &[String],
        library: &HashMap<String, GraphDescription>,
        titles: &HashMap<String, String>,
        open: &mut HashSet<String>,
    ) {
        for (id, node) in &graph.nodes {
            let compiled = format!("{prefix}{id}");
            // A graph that no tab holds has its calls as they are saved.
            if let Some(SubGraphReference { id: called, .. }) =
                SubGraphReference::decode(&node.node_type, &[])
            {
                // A macro that holds itself is refused by the expansion.
                if let Some(body) = library.get(&called) {
                    if open.insert(called.clone()) {
                        let title = titles.get(&called).map_or(called.as_str(), String::as_str);
                        let mut calls = calls.to_vec();
                        calls.push(id.clone());
                        self.walk(
                            body,
                            &format!("{compiled}__"),
                            Some((&called, title)),
                            &calls,
                            library,
                            titles,
                            open,
                        );
                        open.remove(&called);
                    }
                }
            }
            self.0.insert(
                compiled,
                NodeAt {
                    node: id.clone(),
                    graph: inside.map(|(id, name)| (id.to_owned(), name.to_owned())),
                    calls: calls.to_vec(),
                },
            );
        }
    }

    /// Every node, with the id it is compiled under.
    pub(crate) fn nodes(&self) -> impl Iterator<Item = (&str, &NodeAt)> {
        self.0.iter().map(|(id, at)| (id.as_str(), at))
    }

    /// The node compiled under `id`.
    pub(crate) fn get(&self, id: &str) -> Option<&NodeAt> {
        self.0.get(id)
    }

    /// An error or warning in the names a person knows: its node, and a
    /// message with every compiled id of a macro's node turned back.
    pub(crate) fn problem(&self, node: Option<&str>, message: &str) -> CompileProblem {
        let at = match node {
            Some(id) => Some(self.0.get(id).cloned().unwrap_or_else(|| NodeAt {
                node: id.to_owned(),
                graph: None,
                calls: Vec::new(),
            })),
            None => self
                .mentioned(message)
                .and_then(|id| self.0.get(id).cloned()),
        };
        CompileProblem {
            message: self.turn_back(message),
            at,
        }
    }

    /// The node the message names first.
    fn mentioned<'a>(&'a self, message: &str) -> Option<&'a str> {
        self.0
            .keys()
            .filter_map(|id| find_id(message, id).map(|at| (at, id.len(), id.as_str())))
            .min_by_key(|(at, length, _)| (*at, usize::MAX - *length))
            .map(|(_, _, id)| id)
    }

    /// `message` with the compiled id of each node of a macro replaced by its
    /// own id and the macro's name.
    pub(crate) fn turn_back(&self, message: &str) -> String {
        let mut inner: Vec<(&String, &NodeAt)> = self
            .0
            .iter()
            .filter(|(id, at)| at.graph.is_some() && message.contains(id.as_str()))
            .collect();
        // Longest first: a nested node's id holds its call's.
        inner.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(b.0)));
        let mut text = message.to_owned();
        for (compiled, at) in inner {
            let Some((_, name)) = &at.graph else { continue };
            let quoted = format!("`{compiled}`");
            text = text.replace(&quoted, &format!("`{}` in macro `{name}`", at.node));
            let mut from = 0;
            while let Some(found) = find_word(&text, compiled, from) {
                let readable = format!("{} (macro {name})", at.node);
                text.replace_range(found..found + compiled.len(), &readable);
                from = found + readable.len();
            }
        }
        text
    }
}

/// Where `message` names the node `id`. An id can be an ordinary word
/// (`print`, `begin`), so a short one counts only where it is set off as an id:
/// quoted, or followed by `:`. Generated ids (a UUID, or a macro node's
/// `<call>__<node>`) count anywhere.
fn find_id(message: &str, id: &str) -> Option<usize> {
    let generated = id.len() >= 12 || id.contains("__");
    let mut from = 0;
    while let Some(at) = find_word(message, id, from) {
        let before = message[..at].chars().next_back();
        let after = message[at + id.len()..].chars().next();
        let quoted = matches!(before, Some('`' | '\'' | '"')) && before == after;
        if generated || quoted || after == Some(':') {
            return Some(at);
        }
        from = at + id.len();
    }
    None
}

/// Where `word` stands on its own in `text`, at or after `from`.
fn find_word(text: &str, word: &str, mut from: usize) -> Option<usize> {
    let part_of_id = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    if word.is_empty() {
        return None;
    }
    while let Some(found) = text.get(from..)?.find(word).map(|at| at + from) {
        let end = found + word.len();
        if !text[..found].chars().next_back().is_some_and(part_of_id)
            && !text[end..].chars().next().is_some_and(part_of_id)
        {
            return Some(found);
        }
        from = found + word.chars().next().map_or(1, char::len_utf8);
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CompileProblem {
    pub message: String,
    pub at: Option<NodeAt>,
}

/// Why a compile failed.
#[derive(Debug)]
pub(crate) struct CompileFailure {
    /// The text the editor shows.
    pub message: String,
    pub errors: Vec<CompileProblem>,
}

/// A failure that names no node.
impl From<String> for CompileFailure {
    fn from(message: String) -> Self {
        Self {
            errors: vec![CompileProblem {
                message: message.clone(),
                at: None,
            }],
            message,
        }
    }
}

/// What one compile run did.
#[derive(Debug)]
pub(crate) struct CompileReport {
    /// Which run of this editor it is (set by [`CompileRuns::finish`]).
    pub run: u64,
    pub target: CompileMode,
    pub compiled: bool,
    pub errors: Vec<CompileProblem>,
    pub warnings: Vec<CompileProblem>,
    /// The files the run wrote, or left as they were because they already
    /// held what it had to write.
    pub files: Vec<PathBuf>,
    /// A failed run took the class's earlier compiled module away.
    pub module_removed: bool,
    /// The editor held changes that the class's files did not, when the run
    /// read the class.
    pub unsaved_changes: bool,
}

/// The compile runs of one editor: at most one at a time, and the result of
/// the latest that ended.
#[derive(Default)]
pub(crate) struct CompileRuns {
    started: u64,
    running: bool,
    last: Option<Arc<CompileReport>>,
    waiters: Vec<mpsc::Sender<Arc<CompileReport>>>,
}

impl CompileRuns {
    pub(crate) fn running(&self) -> bool {
        self.running
    }

    /// The number of the run in progress, or of the last that started.
    pub(crate) fn run(&self) -> u64 {
        self.started
    }

    pub(crate) fn last(&self) -> Option<Arc<CompileReport>> {
        self.last.clone()
    }

    pub(crate) fn begin(&mut self) {
        self.started += 1;
        self.running = true;
    }

    /// Where the result of the run in progress arrives.
    pub(crate) fn wait(&mut self) -> mpsc::Receiver<Arc<CompileReport>> {
        let (report, outcome) = mpsc::channel();
        self.waiters.push(report);
        outcome
    }

    pub(crate) fn finish(&mut self, mut report: CompileReport) {
        report.run = self.started;
        let report = Arc::new(report);
        self.running = false;
        self.last = Some(report.clone());
        for waiter in self.waiters.drain(..) {
            // A caller that stopped waiting has dropped its end.
            let _ = waiter.send(report.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(nodes: &[(&str, &str)]) -> GraphDescription {
        let nodes: serde_json::Map<String, serde_json::Value> = nodes
            .iter()
            .map(|(id, node_type)| {
                let node = serde_json::json!({
                    "id": id, "node_type": node_type, "position": {"x": 0.0, "y": 0.0},
                    "inputs": [], "outputs": [], "properties": {}
                });
                ((*id).to_owned(), node)
            })
            .collect();
        serde_json::from_value(serde_json::json!({
            "nodes": nodes, "connections": [], "comments": [],
            "metadata": {"name": "g", "description": "", "version": "1.0.0",
                         "created_at": "", "modified_at": ""}
        }))
        .unwrap()
    }

    #[test]
    fn a_node_of_a_nested_macro_is_named_as_the_person_finds_it() {
        let main = graph(&[("c1", "macro:outer"), ("n", "print")]);
        let library = HashMap::from([
            ("outer".to_owned(), graph(&[("c2", "subgraph:inner")])),
            ("inner".to_owned(), graph(&[("n", "print")])),
        ]);
        let titles = HashMap::from([
            ("outer".to_owned(), "Open Door".to_owned()),
            ("inner".to_owned(), "Beep".to_owned()),
        ]);
        let names = GraphNames::of(&main, &library, &titles);

        let problem = names.problem(Some("c1__c2__n"), "no value for `c1__c2__n`");
        assert_eq!(
            problem.at,
            Some(NodeAt {
                node: "n".into(),
                graph: Some(("inner".into(), "Beep".into())),
                calls: vec!["c1".into(), "c2".into()],
            })
        );
        assert_eq!(problem.message, "no value for `n` in macro `Beep`");

        // A message that only mentions the node, unquoted.
        let problem = names.problem(None, "Unresolved nodes: c1__c2__n, other");
        assert_eq!(problem.at.unwrap().node, "n");
        assert_eq!(problem.message, "Unresolved nodes: n (macro Beep), other");

        // A node of the main graph keeps its name; a part of a word is no node.
        assert_eq!(
            names.problem(None, "node `n` is wrong").at.unwrap().node,
            "n"
        );
        assert_eq!(names.problem(None, "nothing").at, None);
        // A short id as a word of the sentence is not that node.
        assert_eq!(names.problem(None, "n is not a number").at, None);
        assert_eq!(names.problem(None, "n: no value").at.unwrap().node, "n");
    }

    #[test]
    fn a_node_is_named_however_its_graph_is_called() {
        let main = graph(&[("c1", "subgraph:collapsed:outer")]);
        let library = HashMap::from([
            ("outer".to_owned(), graph(&[("c2", "subgraph:macro:inner")])),
            ("inner".to_owned(), graph(&[("n", "print")])),
        ]);
        let names = GraphNames::of(&main, &library, &HashMap::new());
        let at = names.get("c1__c2__n").unwrap();
        assert_eq!(at.node, "n");
        assert_eq!(at.calls, ["c1", "c2"]);
    }

    #[test]
    fn every_waiter_of_a_run_gets_its_result() {
        let mut runs = CompileRuns::default();
        runs.begin();
        let (first, second) = (runs.wait(), runs.wait());
        assert!(runs.running());
        runs.finish(CompileReport {
            run: 0,
            target: CompileMode::BytecodeVm,
            compiled: true,
            errors: Vec::new(),
            warnings: Vec::new(),
            files: Vec::new(),
            module_removed: false,
            unsaved_changes: false,
        });
        assert!(!runs.running());
        assert_eq!(first.try_recv().unwrap().run, 1);
        assert_eq!(second.try_recv().unwrap().run, 1);
        assert_eq!(runs.last().unwrap().run, 1);
    }
}
