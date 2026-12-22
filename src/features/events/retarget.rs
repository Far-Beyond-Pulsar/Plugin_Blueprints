//! A family node whose action or component is gone, and pointing it at another
//! (Pulsar-Native#2016).
//!
//! Such a node keeps its pins, wires and snapshot (reconcile leaves it as
//! saved). The node and its menu say what is missing and offer the actions the
//! family has now; the Problems panel lists the same with a button for each.
//! Retargeting is one batch of graph commands, so one undo step: wires on pins
//! that survive stay.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use engine_backend::EventFamily;
use graphy::{GraphCommand, GraphDescription, NodeInstance};
use pulsar_findings::{Action, Callback, Category, Finding, Location, Severity};

use super::asset_events::{family_node_title, family_of_node_type, primary_choice};
use crate::canvas_profile::{family_commands, family_values};

/// Buttons a Problems row carries at most; the node's menu lists every one.
const MAX_ACTIONS: usize = 8;

/// What a family node lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gone {
    /// The family is offered, but not the node's choice (an input action).
    Action,
    /// No component of the class offers the family.
    Component,
}

/// A family node that listens to something nothing offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Orphan {
    pub gone: Gone,
    pub family_id: String,
    /// The action (`IA_Move`) or component class that is gone.
    pub name: String,
    /// `(choice id, label)` the node can be pointed at.
    pub targets: Vec<(String, String)>,
}

impl Orphan {
    pub fn title(&self) -> String {
        match self.gone {
            Gone::Action => {
                rust_i18n::t!("Blueprint.Orphan.ActionGone", name = self.name).to_string()
            }
            Gone::Component => rust_i18n::t!(
                "Blueprint.Orphan.ComponentGone",
                name = self.name,
                family = self.family_id
            )
            .to_string(),
        }
    }

    pub fn detail(&self) -> String {
        match self.gone {
            Gone::Action => rust_i18n::t!(
                "Blueprint.Orphan.ActionDetail",
                family = self.family_id,
                name = self.name
            )
            .to_string(),
            Gone::Component => rust_i18n::t!(
                "Blueprint.Orphan.ComponentDetail",
                family = self.family_id,
                name = self.name
            )
            .to_string(),
        }
    }
}

/// What `node` lost, if it is a family node that lost something.
pub fn orphan(node: &NodeInstance, families: &HashMap<String, EventFamily>) -> Option<Orphan> {
    let family_id = family_of_node_type(&node.node_type)?;
    let text = |key: &str| {
        node.properties
            .get(key)
            .and_then(|value| value.as_str())
            .filter(|value| !value.is_empty())
    };
    let Some(family) = families.get(family_id) else {
        return Some(Orphan {
            gone: Gone::Component,
            family_id: family_id.to_owned(),
            name: text("component_type").unwrap_or(family_id).to_owned(),
            targets: Vec::new(),
        });
    };
    let param = primary_choice(family)?;
    let current = text(&param.name)?;
    if param.options.iter().any(|option| option.id == current) {
        return None;
    }
    let title = family_node_title(&node.properties);
    let targets = param
        .options
        .iter()
        .filter(|option| retarget_commands(family, node, &option.id).is_some())
        .map(|option| (option.id.clone(), option.label.clone()))
        .collect();
    Some(Orphan {
        gone: Gone::Action,
        family_id: family_id.to_owned(),
        name: title.strip_prefix("On ").unwrap_or(&title).to_owned(),
        targets,
    })
}

/// The edit that points `node` at `choice`: the choice, then its title,
/// snapshot and pins as [`family_commands`] shapes them. `None` when the family
/// has no such choice or it does not resolve.
pub fn retarget_commands(
    family: &EventFamily,
    node: &NodeInstance,
    choice: &str,
) -> Option<Vec<GraphCommand>> {
    let param = primary_choice(family)?;
    if !param.options.iter().any(|option| option.id == choice) {
        return None;
    }
    let mut edited = node.clone();
    edited.set_property(
        param.name.clone(),
        serde_json::Value::String(choice.to_owned()),
    );
    (family.resolve)(family, &family_values(family, &edited)).ok()?;
    let mut commands = vec![GraphCommand::SetProperty {
        node: node.id.clone(),
        key: param.name.clone(),
        value: Some(serde_json::Value::String(choice.to_owned())),
    }];
    commands.extend(family_commands(family, &edited));
    Some(commands)
}

/// What a Problems button asks of the canvas that published it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeRequest {
    Show { node: String },
    Retarget { node: String, choice: String },
}

/// The Problems entries for the orphaned nodes of `graph`, the tab `canvas` of
/// the class at `class_dir`. `send` receives a pressed button's request.
pub fn findings(
    graph: &GraphDescription,
    families: &HashMap<String, EventFamily>,
    class_dir: &Path,
    canvas: &str,
    send: &Arc<dyn Fn(NodeRequest) + Send + Sync>,
) -> Vec<Finding> {
    let class = crate::features::class_dirs::class_name_of(class_dir).unwrap_or_default();
    let mut nodes: Vec<&NodeInstance> = graph.nodes.values().collect();
    nodes.sort_by(|a, b| a.id.cmp(&b.id));
    nodes
        .into_iter()
        .filter_map(|node| Some((node, orphan(node, families)?)))
        .map(|(node, orphan)| {
            let key = format!("{}|{canvas}|{}", class_dir.display(), node.id);
            let action = |what: &str, request: NodeRequest| {
                let send = send.clone();
                Action::Run(Callback::new(format!("{key}|{what}"), move || {
                    send(request.clone())
                }))
            };
            let severity = match orphan.gone {
                Gone::Action => Severity::Error,
                Gone::Component => Severity::Warning,
            };
            let mut finding =
                Finding::new(key.clone(), Category::Project, severity, orphan.title())
                    .detail(orphan.detail())
                    .subject(class.clone())
                    .location(Location::File {
                        path: class_dir.join(blueprint_compiler::GRAPH_FILE),
                        line: 0,
                        column: 0,
                    })
                    .action(
                        rust_i18n::t!("Blueprint.Orphan.ShowNode").to_string(),
                        action(
                            "show",
                            NodeRequest::Show {
                                node: node.id.clone(),
                            },
                        ),
                    );
            for (choice, label) in orphan.targets.iter().take(MAX_ACTIONS) {
                let request = NodeRequest::Retarget {
                    node: node.id.clone(),
                    choice: choice.clone(),
                };
                finding = finding.action(
                    rust_i18n::t!("Blueprint.Orphan.RetargetTo", target = label).to_string(),
                    action(choice, request),
                );
            }
            finding
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_backend::{
        FamilyOption, FamilyParam, ParamKind, ParamValues, ResolvedFamily, ResolvedOutput,
    };
    use graphy::{ChangeSet, Connection, DataType, Position};
    use std::sync::Mutex;

    /// "look" has a second data pin that "jump" has not.
    fn resolve(family: &EventFamily, values: &ParamValues) -> Result<ResolvedFamily, String> {
        let action = values.get("action").map(String::as_str).unwrap_or_default();
        let options = &family.param("action").unwrap().options;
        if !options.iter().any(|option| option.id == action) {
            return Err("that action is gone".into());
        }
        let output = |pin: &str| ResolvedOutput {
            pin: pin.into(),
            type_name: "f64".into(),
            lowering: "f64:x".into(),
        };
        let mut outputs = vec![output("Value")];
        if action == "look" {
            outputs.push(output("Delta"));
        }
        Ok(ResolvedFamily {
            arms: vec![("Triggered".into(), format!("input::{action}.triggered"))],
            outputs,
        })
    }

    fn families() -> HashMap<String, EventFamily> {
        let option = |id: &str, label: &str| FamilyOption {
            id: id.into(),
            label: label.into(),
            detail: String::new(),
        };
        let family = EventFamily {
            id: "input.action".into(),
            label: "Input Action".into(),
            group: "Input".into(),
            description: String::new(),
            documentation: String::new(),
            params: vec![FamilyParam {
                name: "action".into(),
                label: "Action".into(),
                kind: ParamKind::Choice,
                options: vec![option("jump", "IA_Jump"), option("look", "IA_Look")],
                default: "jump".into(),
            }],
            events: Vec::new(),
            resolve,
        };
        HashMap::from([(family.id.clone(), family)])
    }

    /// A node saved for `IA_Move`, which had `Value` and `Speed` pins; each
    /// output is wired to a sink.
    fn graph() -> GraphDescription {
        let mut graph = GraphDescription::new("t");
        let mut node = NodeInstance::new(
            "on",
            "event::family::input.action:move",
            Position::new(0.0, 0.0),
        );
        for (key, value) in [
            ("action", "move"),
            ("title", "On IA_Move"),
            ("events", "Triggered=input::IA_Move.triggered"),
            ("lowering", "Value=f64:x;Speed=f64:y"),
            ("component_type", "PlayerInput"),
            ("scope", "global"),
        ] {
            node.set_property(key, serde_json::Value::String(value.into()));
        }
        node.add_output_pin("Triggered", DataType::Exec);
        node.add_output_pin("Value", DataType::typed("f64"));
        node.add_output_pin("Speed", DataType::typed("f64"));
        let mut sink = NodeInstance::new("sink", "sink", Position::new(0.0, 0.0));
        sink.add_input_pin("exec", DataType::Exec);
        sink.add_input_pin("a", DataType::typed("f64"));
        sink.add_input_pin("b", DataType::typed("f64"));
        graph.add_node(node);
        graph.add_node(sink);
        for (from, to) in [("Triggered", "exec"), ("Value", "a"), ("Speed", "b")] {
            let mut wire = Connection::data("on", from, "sink", to);
            if from == "Triggered" {
                wire.connection_type = graphy::ConnectionType::Execution;
            }
            graph.add_connection(wire);
        }
        graph
    }

    fn wires(graph: &GraphDescription) -> Vec<&str> {
        let mut from: Vec<&str> = graph
            .connections
            .iter()
            .map(|wire| wire.source_pin.as_str())
            .collect();
        from.sort_unstable();
        from
    }

    #[test]
    fn a_gone_action_is_named_and_offers_the_others() {
        let found = orphan(&graph().nodes["on"], &families()).expect("IA_Move is gone");
        assert_eq!(found.gone, Gone::Action);
        assert_eq!(found.name, "IA_Move");
        let labels: Vec<_> = found
            .targets
            .iter()
            .map(|(_, label)| label.as_str())
            .collect();
        assert_eq!(labels, ["IA_Jump", "IA_Look"]);
    }

    #[test]
    fn a_gone_component_is_named_and_offers_nothing() {
        let found = orphan(&graph().nodes["on"], &HashMap::new()).expect("no family");
        assert_eq!(found.gone, Gone::Component);
        assert_eq!(found.name, "PlayerInput");
        assert!(found.targets.is_empty());
    }

    #[test]
    fn retargeting_is_one_edit_that_keeps_the_wires_of_surviving_pins() {
        let families = families();
        let mut graph = graph();
        let commands =
            retarget_commands(&families["input.action"], &graph.nodes["on"], "look").unwrap();
        // Applied as the canvas applies a transaction: one change set.
        let mut edit = ChangeSet::default();
        for command in &commands {
            edit.changes
                .extend(command.apply(&mut graph).unwrap().changes);
        }

        let node = &graph.nodes["on"];
        let property = |key: &str| node.properties.get(key).and_then(|v| v.as_str());
        assert_eq!(property("action"), Some("look"));
        assert_eq!(property("title"), Some("On IA_Look"));
        assert_eq!(property("events"), Some("Triggered=input::look.triggered"));
        assert_eq!(
            property("scope"),
            Some("global"),
            "not reset by retargeting"
        );
        let pins: Vec<_> = node.outputs.iter().map(|pin| pin.id.as_str()).collect();
        assert_eq!(pins, ["Triggered", "Value", "Delta"]);
        assert_eq!(
            wires(&graph),
            ["Triggered", "Value"],
            "only `Speed` is gone"
        );
        assert!(orphan(&graph.nodes["on"], &families).is_none());

        edit.undo(&mut graph);
        assert_eq!(wires(&graph), ["Speed", "Triggered", "Value"]);
        assert_eq!(
            graph.nodes["on"]
                .properties
                .get("action")
                .and_then(|v| v.as_str()),
            Some("move")
        );
    }

    /// A parameter edit and a reconcile both refresh a node through
    /// `family_commands`.
    #[test]
    fn refreshing_a_family_node_keeps_its_scope() {
        let families = families();
        let mut graph = graph();
        let node = graph.nodes.get_mut("on").unwrap();
        node.set_property("action", serde_json::Value::String("jump".into()));
        let changed =
            crate::features::events::asset_events::reconcile_family_nodes(&mut graph, &families);
        assert_eq!(changed, 1);
        let node = &graph.nodes["on"];
        let property = |key: &str| node.properties.get(key).and_then(|v| v.as_str());
        assert_eq!(property("title"), Some("On IA_Jump"), "refreshed");
        assert_eq!(property("scope"), Some("global"));
    }

    #[test]
    fn an_unknown_choice_is_no_edit() {
        let families = families();
        let graph = graph();
        assert!(retarget_commands(&families["input.action"], &graph.nodes["on"], "move").is_none());
    }

    #[test]
    fn a_problem_has_a_button_per_target_that_sends_the_request() {
        let sent: Arc<Mutex<Vec<NodeRequest>>> = Arc::default();
        let sink = sent.clone();
        let send: Arc<dyn Fn(NodeRequest) + Send + Sync> =
            Arc::new(move |request| sink.lock().unwrap().push(request));
        let found = findings(
            &graph(),
            &families(),
            Path::new("/p/src/classes/Hero.class"),
            "main",
            &send,
        );
        assert_eq!(found.len(), 1);
        let labels: Vec<_> = found[0].actions.iter().map(|a| a.label.as_str()).collect();
        assert_eq!(
            labels,
            ["Show node", "Retarget to IA_Jump", "Retarget to IA_Look"]
        );
        let Action::Run(callback) = &found[0].actions[2].action else {
            panic!("a run action");
        };
        callback.run();
        assert_eq!(
            *sent.lock().unwrap(),
            [NodeRequest::Retarget {
                node: "on".into(),
                choice: "look".into()
            }]
        );
    }
}
