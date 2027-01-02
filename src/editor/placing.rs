//! Making the nodes a canvas can place. The picker and the AI tools both come
//! through [`GraphCanvasPanel::place_node`], so a node placed by either is the
//! same node.

use std::collections::BTreeSet;

use engine_backend::{EventFamily, ParamKind};
use gpui::{App, Context};
use graphy::{DataType, GraphCommand, NodeInstance, PinRef, Position};
use graphy_gpui::GraphProfile as _;
use serde_json::Value;

use crate::canvas_profile::{family_commands, family_values, ADD_CUSTOM_EVENT};
use crate::core::definitions::NodeDefinitions;
use crate::core::subgraph_ref::SubGraphReference;
use crate::editor::graph_canvas_panel::GraphCanvasPanel;
use crate::editor::panel::BlueprintEditorPanel;
use crate::features::events::asset_events::family_of_node_type;
use crate::features::prefabs::{component_getter_node, component_getter_type};
use crate::features::variables::nodes;

const DISPATCH_PREFIX: &str = "custom_event_dispatch:";
const GETTER_PREFIX: &str = "get_component_ref::";

/// A node the picker offers that only this class has.
pub(crate) struct OwnNode {
    pub definition: String,
    pub name: String,
    pub category: String,
    pub description: String,
}

impl GraphCanvasPanel {
    /// The node a palette entry `definition` stands for, with an id of its
    /// own, or why there is none.
    pub(crate) fn palette_node(
        &self,
        definition: &str,
        pos: Position,
        cx: &App,
    ) -> Result<NodeInstance, String> {
        let id = uuid::Uuid::new_v4().to_string();
        if definition == ADD_CUSTOM_EVENT {
            return Err("This entry creates a new custom event, which is no node.".to_owned());
        }
        if definition == "reroute" {
            return Ok(self
                .bp_profile
                .create_reroute(&id, pos, &DataType::typed("?")));
        }
        if let Some(uid) = definition.strip_prefix(DISPATCH_PREFIX) {
            let panel = self.open_panel()?;
            let panel = panel.read(cx);
            let Some(event) = panel.find_event_def(uid) else {
                let have: Vec<String> = panel
                    .local_event_defs
                    .iter()
                    .map(|e| format!("{DISPATCH_PREFIX}{} ({})", e.uid, e.name))
                    .collect();
                return Err(format!(
                    "This class has no custom event `{uid}`. It can send: [{}].",
                    have.join(", ")
                ));
            };
            let mut node = NodeInstance::new(id, definition, pos);
            node.inputs = BlueprintEditorPanel::event_dispatch_input_pins(event);
            node.set_property("event_uid", uid.to_string());
            return Ok(node);
        }
        if definition.starts_with(GETTER_PREFIX) {
            let panel = self.open_panel()?;
            let components = &panel.read(cx).prefab_asset.components;
            let found = components
                .iter()
                .enumerate()
                .find(|(index, c)| component_getter_type(&c.class_name, *index) == definition);
            let Some((index, component)) = found else {
                let have: Vec<String> = components
                    .iter()
                    .enumerate()
                    .map(|(index, c)| component_getter_type(&c.class_name, index))
                    .collect();
                return Err(format!(
                    "No such component: {definition}. This class has: [{}].",
                    have.join(", ")
                ));
            };
            return Ok(component_getter_node(
                id,
                index,
                component.slot_id.clone(),
                &component.class_name,
                pos,
            ));
        }
        let macro_def = {
            let data = self.profile_data.read().unwrap_or_else(|e| e.into_inner());
            SubGraphReference::decode(definition, &data.subgraphs).and_then(|reference| {
                data.subgraphs
                    .iter()
                    .find(|s| {
                        s.id == reference.id && s.kind == graphy_blueprint::SubGraphKind::Macro
                    })
                    .cloned()
            })
        };
        if let Some(macro_def) = macro_def {
            if self.would_nest_macro(&macro_def.id, cx) {
                return Err(format!(
                    "The macro `{}` would then contain itself.",
                    macro_def.name
                ));
            }
            let (inputs, outputs) = crate::features::macros::operations::call_node_pins(&macro_def);
            let reference =
                SubGraphReference::new(macro_def.id, graphy_blueprint::SubGraphKind::Macro);
            let mut node = NodeInstance::new(id, reference.encode(), pos);
            node.inputs = inputs;
            node.outputs = outputs;
            return Ok(node);
        }
        if let Some(node) = self.bp_profile.create_node(definition, &id, pos) {
            return Ok(node);
        }
        let parent = self
            .panel
            .upgrade()
            .and_then(|panel| panel.read(cx).blueprint_metadata.parent_class.clone());
        let data = self.profile_data.read().unwrap_or_else(|e| e.into_inner());
        Err(
            nodes::refusal(&data, definition, parent.as_deref()).unwrap_or_else(|| {
                let loading = if data.catalog_loading {
                    " The editor is still reading the project's events and types: retry the \
                     call in a moment."
                } else {
                    ""
                };
                format!("Unknown node definition_id: {definition}.{loading}")
            }),
        )
    }

    fn open_panel(&self) -> Result<gpui::Entity<BlueprintEditorPanel>, String> {
        self.panel
            .upgrade()
            .ok_or_else(|| "The Blueprint editor is closing.".to_owned())
    }

    /// Place the node of palette entry `definition` at `at`, with `properties`
    /// set on it, wired to the pin a connection was dragged from if there is
    /// one. One undo step. Returns its id.
    pub(crate) fn place_node(
        &mut self,
        definition: &str,
        at: Position,
        source: Option<PinRef>,
        properties: Vec<(String, Value)>,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let mut node = self.palette_node(definition, at, cx)?;
        let family =
            family_of_node_type(&node.node_type).and_then(|id| self.bp_profile.event_family(id));
        if !properties.is_empty() {
            let keys = properties.iter().map(|(key, _)| key.as_str());
            match &family {
                Some(family) => check_event_keys(family, keys)?,
                None => check_node_keys(&node, None, keys)?,
            }
        }
        let set_any = !properties.is_empty();
        for (key, value) in properties {
            node.properties.insert(key, value);
        }
        if let Some(family) = family.filter(|_| set_any) {
            check_event_params(&family, &node)?;
            let mut one = graphy::GraphDescription::new("node");
            one.add_node(node.clone());
            for command in family_commands(&family, &node) {
                command.apply(&mut one).map_err(|error| error.to_string())?;
            }
            node = one.nodes.remove(&node.id).unwrap_or(node);
        }
        let id = node.id.clone();
        let mut commands = vec![GraphCommand::AddNode(node.clone())];
        commands.extend(self.comment_commands(&node, cx));
        if let Some(source) = source {
            let mut wiring = graphy_gpui::connect_new_node_commands(
                &*self.bp_profile,
                self.graph(cx),
                &source,
                &node,
            );
            for command in &mut wiring {
                if let GraphCommand::Connect(conn) = command {
                    conn.id = Some(uuid::Uuid::new_v4().to_string());
                }
            }
            commands.extend(wiring);
        }
        self.apply("Add node", commands, cx)
            .map_err(|error| error.to_string())?;
        Ok(id)
    }

    /// Whether every one of `keys` names something the node `node_id` reads,
    /// taken from the node as the palette makes it now and as it is. An input
    /// event node is checked by its family instead.
    pub(crate) fn check_property_keys(
        &self,
        node_id: &str,
        keys: &[String],
        cx: &App,
    ) -> Result<(), String> {
        let node = self
            .graph(cx)
            .nodes
            .get(node_id)
            .ok_or_else(|| format!("Node not found: {node_id}"))?;
        // None for a node the palette no longer offers: it keeps what it has.
        let offered = self
            .palette_node(&node.node_type, Position::zero(), cx)
            .ok();
        check_node_keys(node, offered.as_ref(), keys.iter().map(String::as_str))
    }

    /// The comment boxes the new `node` lies in take it in.
    fn comment_commands(&self, node: &NodeInstance, cx: &App) -> Vec<GraphCommand> {
        let mut with_node = self.graph(cx).clone();
        if with_node.comments.is_empty() {
            return Vec::new();
        }
        with_node.add_node(node.clone());
        crate::ai_tools::update_comment_containment(&mut with_node);
        let comments = with_node.comments.into_iter().enumerate();
        comments
            .filter(|(_, comment)| comment.contained_node_ids.contains(&node.id))
            .map(|(index, comment)| GraphCommand::EditComment {
                index,
                text: None,
                color: None,
                contained_node_ids: Some(comment.contained_node_ids),
            })
            .collect()
    }

    /// Give an input event node other parameters (an action, the phases to
    /// hear), with the pins that belong to them, and move it if `position` is
    /// given. Checked first; one undo step.
    pub(crate) fn edit_event_node(
        &mut self,
        node_id: &str,
        changes: Vec<(String, Value)>,
        position: Option<(Option<f64>, Option<f64>)>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let node = self
            .graph(cx)
            .nodes
            .get(node_id)
            .cloned()
            .ok_or_else(|| format!("Node not found: {node_id}"))?;
        let family_id = family_of_node_type(&node.node_type)
            .ok_or_else(|| format!("{node_id} is no input event node."))?;
        let family = self.bp_profile.event_family(family_id).ok_or_else(|| {
            if self.bp_profile.catalog_loading() {
                "The editor is still reading the events of the class's components: retry the \
                 call in a moment. Nothing was changed."
                    .to_owned()
            } else {
                format!(
                    "No component of the class offers `{family_id}` now, so the node keeps what \
                     it had. Nothing was changed."
                )
            }
        })?;
        check_event_keys(&family, changes.iter().map(|(key, _)| key.as_str()))?;
        let mut edited = node.clone();
        for (key, value) in &changes {
            edited.properties.insert(key.clone(), value.clone());
        }
        check_event_params(&family, &edited)?;
        let mut commands = Vec::new();
        if let Some((x, y)) = position {
            let (x, y) = (x.unwrap_or(node.position.x), y.unwrap_or(node.position.y));
            if (x, y) != (node.position.x, node.position.y) {
                commands.push(GraphCommand::MoveNode {
                    id: node_id.to_owned(),
                    x,
                    y,
                });
            }
        }
        commands.extend(self.event_param_commands(&family, &node, changes, cx));
        self.apply("Blueprint.Undo.EditEvent", commands, cx)
            .map_err(|error| error.to_string())
    }

    /// The commands that set `changes` on the event node `node` and bring its
    /// snapshot and pins in line with them.
    pub(crate) fn event_param_commands(
        &self,
        family: &EventFamily,
        node: &NodeInstance,
        changes: Vec<(String, Value)>,
        cx: &App,
    ) -> Vec<GraphCommand> {
        let mut commands: Vec<GraphCommand> = changes
            .into_iter()
            .map(|(key, value)| GraphCommand::SetProperty {
                node: node.id.clone(),
                key,
                value: Some(value),
            })
            .collect();
        // The node sees its parameters as they will be after the edit.
        let mut after = self.graph(cx).clone();
        let applied = commands
            .iter()
            .all(|command| command.apply(&mut after).is_ok());
        if let Some(edited) = after.nodes.get(&node.id).filter(|_| applied) {
            commands.extend(family_commands(family, edited));
        }
        commands
    }

    /// The picker's entries that only this class has (its variables, events,
    /// macros, components), whose text holds every word of `words`.
    pub(crate) fn own_nodes(&self, words: &[String], cx: &App) -> Vec<OwnNode> {
        let catalog = self.bp_profile.catalog();
        let library = NodeDefinitions::load();
        let mut found: Vec<OwnNode> = {
            let data = self.profile_data.read().unwrap_or_else(|e| e.into_inner());
            catalog
                .into_iter()
                .filter(|e| e.definition != ADD_CUSTOM_EVENT)
                .filter(|e| {
                    library.get_node_definition(&e.definition).is_none()
                        || nodes::definition(&data, &e.definition).is_some()
                })
                .map(|e| OwnNode {
                    definition: e.definition,
                    name: e.title,
                    category: e.category,
                    description: e.description,
                })
                .collect()
        };
        if let Some(panel) = self.panel.upgrade() {
            let components = &panel.read(cx).prefab_asset.components;
            found.extend(components.iter().enumerate().map(|(index, c)| OwnNode {
                definition: component_getter_type(&c.class_name, index),
                name: format!("Get {}", c.class_name),
                category: "Components".to_owned(),
                description: format!(
                    "A reference to the class's component {index}, a {}.",
                    c.class_name
                ),
            }));
        }
        found.retain(|node| {
            let text = format!(
                "{} {} {} {}",
                node.definition, node.name, node.category, node.description
            )
            .to_lowercase();
            words.iter().all(|word| text.contains(word.as_str()))
        });
        found
    }
}

/// A node reads a value under the id of a data input pin, and the properties
/// it was made with. A value under another name would be silently unused.
fn check_node_keys<'a>(
    node: &NodeInstance,
    offered: Option<&NodeInstance>,
    keys: impl Iterator<Item = &'a str>,
) -> Result<(), String> {
    let mut pins: Vec<&str> = Vec::new();
    let mut properties: BTreeSet<&str> = BTreeSet::new();
    for node in std::iter::once(node).chain(offered) {
        for pin in &node.inputs {
            if !matches!(pin.pin.data_type, DataType::Exec) && !pins.contains(&pin.id.as_str()) {
                pins.push(&pin.id);
            }
        }
        properties.extend(node.properties.keys().map(String::as_str));
    }
    for key in keys {
        if !pins.contains(&key) && !properties.contains(key) {
            let mut message = format!(
                "`{key}` is no input pin of this node and no property it reads. Its input \
                 pins: [{}].",
                pins.join(", ")
            );
            if !properties.is_empty() {
                let properties: Vec<&str> = properties.iter().copied().collect();
                message.push_str(&format!(" Its properties: [{}].", properties.join(", ")));
            }
            return Err(format!("{message} Nothing was changed."));
        }
    }
    Ok(())
}

/// An input event node takes its family's parameters and `scope`.
fn check_event_keys<'a>(
    family: &EventFamily,
    keys: impl Iterator<Item = &'a str>,
) -> Result<(), String> {
    let params: Vec<&str> = family.params.iter().map(|p| p.name.as_str()).collect();
    for key in keys {
        if key != "scope" && !params.contains(&key) {
            return Err(format!(
                "`{key}` is no parameter of this event node. Its parameters: [{}].",
                params.join(", ")
            ));
        }
    }
    Ok(())
}

/// Whether every parameter of `node` is one of the choices its family offers.
fn check_event_params(family: &EventFamily, node: &NodeInstance) -> Result<(), String> {
    let values = family_values(family, node);
    for param in &family.params {
        let value = values.get(&param.name).map_or("", String::as_str);
        let chosen: Vec<&str> = match param.kind {
            ParamKind::Choice => vec![value],
            ParamKind::Multi => value
                .split(',')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .collect(),
        };
        for choice in chosen {
            if !param.options.iter().any(|option| option.id == choice) {
                let have: Vec<&str> = param.options.iter().map(|o| o.id.as_str()).collect();
                return Err(format!(
                    "`{choice}` is no choice of `{}`. Choose from: [{}].",
                    param.name,
                    have.join(", ")
                ));
            }
        }
    }
    check_scope(node)?;
    (family.resolve)(family, &values).map(|_| ())
}

/// A `scope` that is set must be one the compiler reads.
fn check_scope(node: &NodeInstance) -> Result<(), String> {
    let Some(scope) = node.properties.get("scope") else {
        return Ok(());
    };
    let text = scope
        .as_str()
        .map_or_else(|| scope.to_string(), str::to_owned);
    if text.trim().is_empty() || blueprint_compiler::parse_scope(&text).is_some() {
        return Ok(());
    }
    Err(format!(
        "`{text}` is no choice of `scope`. Choose from: [self, global, class]."
    ))
}

#[cfg(test)]
mod tests {
    // Named one by one: a glob would bring in gpui's own `test` attribute.
    use crate::editor::graph_canvas_panel::GraphCanvasPanel;
    use crate::editor::panel::BlueprintEditorPanel;
    use gpui::{AppContext as _, Entity, VisualTestContext};
    use graphy::Position;

    /// An editor of a class that has the variable `count`.
    fn open(
        cx: &mut gpui::TestAppContext,
    ) -> (
        Entity<BlueprintEditorPanel>,
        Entity<GraphCanvasPanel>,
        &mut VisualTestContext,
    ) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            ui::init(cx);
            ui::themes::init(cx);
        });
        let mut panel = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let editor = cx.new(|cx| BlueprintEditorPanel::new(window, cx));
            editor.update(cx, |panel, cx| panel.initialize_workspace(window, cx));
            panel = Some(editor.clone());
            ui::Root::new(editor.into(), window, cx)
        });
        cx.run_until_parked();
        let panel = panel.unwrap();
        let folder =
            crate::features::class_dirs::test_project(&format!("placing_{}", uuid::Uuid::new_v4()))
                .join("Lift.class");
        std::fs::create_dir_all(&folder).unwrap();
        panel.update(cx, |panel, cx| {
            panel.current_class_path = Some(folder);
            let variable = BlueprintEditorPanel::new_variable("count".into(), "i64".into());
            panel.add_variable(variable, cx);
        });
        cx.run_until_parked();
        let canvas = panel.read_with(cx, |panel, _| panel.main_canvas().expect("a graph").clone());
        (panel, canvas, cx)
    }

    fn nodes(canvas: &Entity<GraphCanvasPanel>, cx: &VisualTestContext) -> usize {
        canvas.read_with(cx, |canvas, cx| canvas.graph(cx).nodes.len())
    }

    #[gpui::test]
    fn nodes_placed_in_a_row_each_get_an_id_and_an_undo_step(cx: &mut gpui::TestAppContext) {
        let (_, canvas, cx) = open(cx);
        let before = nodes(&canvas, cx);
        let ids: Vec<String> = canvas.update(cx, |canvas, cx| {
            ["get_count", "set_count", "get_count"]
                .into_iter()
                .map(|definition| {
                    canvas
                        .place_node(definition, Position::zero(), None, Vec::new(), cx)
                        .unwrap()
                })
                .collect()
        });
        cx.run_until_parked();
        assert_eq!(
            ids.iter().collect::<std::collections::HashSet<_>>().len(),
            3
        );
        assert_eq!(nodes(&canvas, cx), before + 3);
        canvas.update(cx, |canvas, cx| canvas.undo(cx));
        cx.run_until_parked();
        assert_eq!(nodes(&canvas, cx), before + 2);
    }

    #[gpui::test]
    fn what_cannot_be_placed_is_refused_and_changes_nothing(cx: &mut gpui::TestAppContext) {
        let (_, canvas, cx) = open(cx);
        let before = nodes(&canvas, cx);
        for (definition, says) in [
            ("set_missing", "no variable `missing`"),
            ("custom_event_dispatch:nope", "no custom event"),
            ("get_component_ref::Lamp::0", "No such component"),
            ("not_a_node", "Unknown node definition_id"),
        ] {
            let error = canvas
                .update(cx, |canvas, cx| {
                    canvas.place_node(definition, Position::zero(), None, Vec::new(), cx)
                })
                .unwrap_err();
            assert!(error.contains(says), "{definition}: {error}");
        }
        assert_eq!(nodes(&canvas, cx), before);
    }

    /// A family with one choice parameter, `thing`.
    fn family() -> engine_backend::EventFamily {
        let option = |id: &str| engine_backend::FamilyOption {
            id: id.into(),
            label: id.into(),
            detail: String::new(),
        };
        engine_backend::EventFamily {
            id: "thing.pick".into(),
            label: "Pick".into(),
            group: "Pickers".into(),
            description: String::new(),
            documentation: String::new(),
            params: vec![engine_backend::FamilyParam {
                name: "thing".into(),
                label: "Thing".into(),
                kind: engine_backend::ParamKind::Choice,
                options: vec![option("narrow"), option("wide")],
                default: "narrow".into(),
            }],
            events: Vec::new(),
            resolve: |_, _| Ok(Default::default()),
        }
    }

    fn event_node(properties: &[(&str, &str)]) -> graphy::NodeInstance {
        let mut node =
            graphy::NodeInstance::new("on", "event::family::thing.pick", Position::zero());
        for (key, value) in properties {
            node.set_property(*key, value.to_string());
        }
        node
    }

    #[test]
    fn an_event_node_takes_only_its_parameters_and_their_choices() {
        use super::{check_event_keys, check_event_params};
        let family = family();
        assert!(check_event_keys(&family, ["thing", "scope"].into_iter()).is_ok());
        let error = check_event_keys(&family, ["colour"].into_iter()).unwrap_err();
        assert!(error.contains("`colour`"), "{error}");

        for scope in ["self", "Global", "class", ""] {
            let node = event_node(&[("thing", "wide"), ("scope", scope)]);
            assert!(check_event_params(&family, &node).is_ok(), "{scope}");
        }
        let node = event_node(&[("scope", "bananas")]);
        let error = check_event_params(&family, &node).unwrap_err();
        assert!(error.contains("bananas"), "{error}");
        let node = event_node(&[("thing", "huge")]);
        let error = check_event_params(&family, &node).unwrap_err();
        assert!(error.contains("huge"), "{error}");
    }

    #[gpui::test]
    fn a_macro_is_not_placed_inside_itself(cx: &mut gpui::TestAppContext) {
        let (panel, _, cx) = open(cx);
        let definition: graphy_blueprint::SubGraph = serde_json::from_value(serde_json::json!({
            "id": "mine",
            "kind": "macro",
            "name": "Blink",
            "description": "",
            "graph": graphy_blueprint::GraphDescription::new("Blink"),
            "interface": { "inputs": [], "outputs": [] },
            "metadata": { "created_at": "", "modified_at": "" },
            "macro_config": graphy_blueprint::MacroConfiguration::default(),
        }))
        .expect("a definition");
        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.subgraphs.push(definition);
                panel.open_macro_tab("mine", window, cx);
            });
        });
        cx.run_until_parked();
        let canvas = panel.read_with(cx, |panel, _| {
            let found = panel.graph_panels.iter().find(|(id, _)| id == "mine");
            found.expect("the macro's graph").1.clone()
        });
        let before = nodes(&canvas, cx);
        let call = crate::core::subgraph_ref::SubGraphReference::new(
            "mine",
            graphy_blueprint::SubGraphKind::Macro,
        )
        .encode();
        let error = canvas
            .update(cx, |canvas, cx| {
                canvas.place_node(&call, Position::zero(), None, Vec::new(), cx)
            })
            .unwrap_err();
        assert!(error.contains("contain itself"), "{error}");
        assert_eq!(nodes(&canvas, cx), before);
    }

    /// Run a tool while the editor in `cx` answers it.
    fn call(
        class: &std::path::Path,
        cx: &mut VisualTestContext,
        tool: &'static str,
        args: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let file = class.to_path_buf();
        let worker = std::thread::spawn(move || {
            crate::ai_tools::execute_compiled_tool(&file, tool, args)
                .map_err(|error| error.to_string())
        });
        while !worker.is_finished() {
            cx.run_until_parked();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        cx.run_until_parked();
        worker.join().expect("the call")
    }

    #[gpui::test]
    fn the_tools_place_search_and_change_what_the_editor_holds(cx: &mut gpui::TestAppContext) {
        use serde_json::json;
        let (panel, canvas, cx) = open(cx);
        let class = cx.update(|window, cx| {
            let handle = window.window_handle();
            panel.update(cx, |panel, cx| {
                let folder = panel.current_class_path.as_deref().expect("a class");
                // Spelled as a tool call's path is, also where TEMP is a link.
                let class = std::fs::canonicalize(folder).expect("the folder");
                panel.attach_ai_graph_updates(class.clone(), handle, cx);
                class
            })
        });
        cx.run_until_parked();

        let found = call(
            &class,
            cx,
            "blueprint_search_node_definitions",
            json!({ "query": "count", "limit": 1 }),
        )
        .unwrap();
        assert_eq!(found["items"].as_array().map(Vec::len), Some(1));
        assert!(found["total_matches"].as_u64() >= Some(2), "{found}");
        assert!(found.get("note").is_none(), "{found}");

        let added = call(
            &class,
            cx,
            "blueprint_add_node",
            json!({ "definition_id": "set_count", "x": 0.0, "y": 0.0 }),
        )
        .unwrap();
        let id = added["node_id"].as_str().expect("an id").to_owned();
        assert!(canvas.read_with(cx, |canvas, cx| canvas.graph(cx).nodes.contains_key(&id)));

        // An input event node, as if a component offered its family.
        canvas.update(cx, |canvas, cx| {
            {
                let mut data = canvas
                    .profile_data
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                // A catalogue still being read would replace the family.
                data.catalog_generation += 1;
                data.catalog_loading = false;
                data.event_families.insert("thing.pick".into(), family());
            }
            let node = event_node(&[("thing", "narrow")]);
            canvas
                .apply("Add node", vec![graphy::GraphCommand::AddNode(node)], cx)
                .unwrap();
        });
        cx.run_until_parked();
        let thing = |cx: &VisualTestContext| {
            canvas.read_with(cx, |canvas, cx| {
                let value = canvas.graph(cx).nodes["on"].properties.get("thing");
                value.and_then(|v| v.as_str()).map(str::to_owned)
            })
        };
        let error = call(
            &class,
            cx,
            "blueprint_update_node",
            json!({ "id": "on", "properties_merge": { "scope": "bananas" } }),
        )
        .unwrap_err();
        assert!(error.contains("bananas"), "{error}");
        call(
            &class,
            cx,
            "blueprint_update_node",
            json!({ "id": "on", "properties_merge": { "thing": "wide" } }),
        )
        .unwrap();
        assert_eq!(thing(cx).as_deref(), Some("wide"));
        canvas.update(cx, |canvas, cx| canvas.undo(cx));
        cx.run_until_parked();
        assert_eq!(thing(cx).as_deref(), Some("narrow"));

        let comment = call(
            &class,
            cx,
            "blueprint_add_comment",
            json!({ "text": "before", "x": 500.0, "y": 500.0 }),
        )
        .unwrap();
        let changed = call(
            &class,
            cx,
            "blueprint_update_comment",
            json!({ "comment_id": comment["comment_id"], "text": "after" }),
        )
        .unwrap();
        assert_eq!(changed["comment"]["text"], "after");
    }

    #[gpui::test]
    fn the_tools_refuse_a_value_under_a_name_the_node_does_not_read(cx: &mut gpui::TestAppContext) {
        use serde_json::json;
        let (panel, canvas, cx) = open(cx);
        let class = cx.update(|window, cx| {
            let handle = window.window_handle();
            panel.update(cx, |panel, cx| {
                let folder = panel.current_class_path.as_deref().expect("a class");
                let class = std::fs::canonicalize(folder).expect("the folder");
                panel.attach_ai_graph_updates(class.clone(), handle, cx);
                class
            })
        });
        cx.run_until_parked();
        let before = nodes(&canvas, cx);

        let error = call(
            &class,
            cx,
            "blueprint_add_node",
            json!({ "definition_id": "set_count", "x": 0.0, "y": 0.0,
                    "properties": { "valeu": 3 } }),
        )
        .unwrap_err();
        assert!(
            error.contains("`valeu`") && error.contains("value"),
            "{error}"
        );
        assert_eq!(nodes(&canvas, cx), before);

        let added = call(
            &class,
            cx,
            "blueprint_add_node",
            json!({ "definition_id": "set_count", "x": 0.0, "y": 0.0,
                    "properties": { "value": 3 } }),
        )
        .unwrap();
        let id = added["node_id"].as_str().expect("an id").to_owned();
        let held = |cx: &VisualTestContext| {
            canvas.read_with(cx, |canvas, cx| canvas.graph(cx).nodes[&id].clone())
        };
        let placed = held(cx);

        let error = call(
            &class,
            cx,
            "blueprint_update_node",
            json!({ "id": id, "x": 900.0, "properties_merge": { "value": 4, "valeu": 5 } }),
        )
        .unwrap_err();
        assert!(error.contains("`valeu`"), "{error}");
        assert_eq!(held(cx).position.x, placed.position.x);
        assert_eq!(held(cx).properties, placed.properties);

        // A pin, and a property the node was made with.
        let mut names = vec!["value".to_owned()];
        names.extend(placed.properties.keys().cloned());
        for name in names {
            let value = placed.properties.get(&name).cloned().unwrap_or(json!(7));
            let mut merge = serde_json::Map::new();
            merge.insert(name, value);
            call(
                &class,
                cx,
                "blueprint_update_node",
                json!({ "id": id, "properties_merge": merge }),
            )
            .unwrap();
        }
    }

    #[gpui::test]
    fn a_node_follows_its_variable_and_stays_when_it_is_gone(cx: &mut gpui::TestAppContext) {
        let (panel, canvas, cx) = open(cx);
        let before = nodes(&canvas, cx);
        let id = canvas.update(cx, |canvas, cx| {
            canvas
                .place_node("get_count", Position::zero(), None, Vec::new(), cx)
                .unwrap()
        });
        let pin = |cx: &VisualTestContext| {
            canvas.read_with(cx, |canvas, cx| {
                let node = &canvas.graph(cx).nodes[&id];
                node.outputs[0].data_type().type_string().map(str::to_owned)
            })
        };
        panel.update(cx, |panel, cx| {
            let id = panel.class_variables[0].id.clone();
            panel.edit_variable(&id, |v| v.var_type = "String".into(), cx);
        });
        canvas.update(cx, |canvas, cx| canvas.reconcile_family_nodes(cx));
        cx.run_until_parked();
        assert_eq!(pin(cx).as_deref(), Some("String"));

        panel.update(cx, |panel, cx| panel.remove_variable("count", cx));
        canvas.update(cx, |canvas, cx| canvas.reconcile_family_nodes(cx));
        cx.run_until_parked();
        assert_eq!(pin(cx).as_deref(), Some("String"));
        assert_eq!(nodes(&canvas, cx), before + 1);
    }
}
