//! The tools that place nodes, and change what a node or a comment holds.
//! Placing goes through the editor's canvas, the picker's way, so a tool can
//! place what a person can.

use super::*;
use crate::editor::graph_canvas_panel::GraphCanvasPanel;
use crate::features::events::asset_events::family_of_node_type;
use gpui::Context;
use graphy::Position;

type Work = dyn FnOnce(&mut GraphCanvasPanel, &mut Context<GraphCanvasPanel>) -> Result<Value, String>
    + Send;

/// What a tool does on the canvas of the graph it works in.
pub(crate) struct NodeWork(Box<Work>);

impl NodeWork {
    fn new(
        work: impl FnOnce(&mut GraphCanvasPanel, &mut Context<GraphCanvasPanel>) -> Result<Value, String>
            + Send
            + 'static,
    ) -> Self {
        Self(Box::new(work))
    }

    pub(crate) fn run(
        self,
        canvas: &mut GraphCanvasPanel,
        cx: &mut Context<GraphCanvasPanel>,
    ) -> Result<Value, String> {
        (self.0)(canvas, cx)
    }
}

/// One edit made on the canvas itself, in turn with the other editing calls.
fn edit_on_canvas(graph: Option<String>, work: NodeWork) -> Result<Value> {
    let _edit = EDITS.try_lock_for(limits().editor).ok_or_else(|| {
        anyhow!(
            "Another edit of a Blueprint is still running. Nothing was changed; retry the call."
        )
    })?;
    let (key, route) = live_route()?;
    let answer = ask(&route, move |canvas| {
        canvas.on_canvas(graph.as_deref(), work)
    })?;
    let mut guard = state()
        .lock()
        .map_err(|_| anyhow!("AI session state lock poisoned"))?;
    if let Some(session) = guard.sessions.get_mut(&key) {
        session.dirty = true;
    }
    Ok(answer)
}

fn node_answer(graph: &GraphDescription, id: &str) -> Result<Value, String> {
    let scene = laid_out(graph);
    let node = graph
        .nodes
        .get(id)
        .ok_or_else(|| format!("The node {id} was not added to the graph."))?;
    Ok(json!({
        "ok": true,
        "node_id": id,
        "node": node_to_json(node, &scene),
        "counts": {
            "nodes": graph.nodes.len(),
            "connections": graph.connections.len(),
            "comments": graph.comments.len(),
        }
    }))
}

/// What this Blueprint offers besides the library.
#[derive(Default)]
struct Own {
    /// The definition id of every match.
    ids: Vec<String>,
    /// The first `limit` of them, with their pins.
    items: Vec<Value>,
}

/// The nodes only this Blueprint's editor offers that match `words`.
fn own_items(words: Vec<String>, limit: usize) -> Result<Own> {
    let (_, route) = live_route()?;
    let work = NodeWork::new(move |canvas, cx| {
        let found = canvas.own_nodes(&words, cx);
        let ids: Vec<String> = found.iter().map(|node| node.definition.clone()).collect();
        // Cut first: this runs on the interface thread.
        let items: Vec<Value> = found
            .into_iter()
            .take(limit)
            .map(|node| {
                let pins = canvas
                    .palette_node(&node.definition, Position::new(0.0, 0.0), cx)
                    .ok()
                    .map(|instance| pin_summary(&instance));
                json!({
                    "definition_id": node.definition,
                    "name": node.name,
                    "category": "This Blueprint",
                    "description": node.description,
                    "pins": pins,
                })
            })
            .collect();
        Ok(json!({ "ids": ids, "items": items }))
    });
    let mut answer = ask(&route, move |canvas| canvas.on_canvas(None, work))?;
    Ok(Own {
        ids: serde_json::from_value(answer["ids"].take())?,
        items: serde_json::from_value(answer["items"].take())?,
    })
}

/// The event nodes the editor published, for a Blueprint no canvas answers for.
fn published_items(words: &[String]) -> Vec<Value> {
    let published = published_data();
    let events = published
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .extra_definitions
        .values()
        .filter(|node| {
            let haystack = format!("{} {} {}", node.id, node.name, node.description).to_lowercase();
            words.iter().all(|word| haystack.contains(word.as_str()))
        })
        .cloned()
        .collect::<Vec<_>>();
    let profile = BlueprintProfile::blueprint(published);
    events
        .into_iter()
        .map(|node| {
            let pins = profile
                .create_node(&node.id, "preview", Position::new(0.0, 0.0))
                .map(|instance| pin_summary(&instance));
            json!({
                "definition_id": node.id,
                "name": node.name,
                "category": "This Blueprint",
                "description": node.description,
                "pins": pins,
            })
        })
        .collect()
}

/// Search the node catalogue for definition ids usable with blueprint_add_node.
/// Every word of the query must appear in the id, name, category or description.
/// Needs no open Blueprint. With one open and a query, what its editor offers
/// besides the library is listed first: its variables' get and set nodes, its
/// events and the calls that send them, its macros and its components.
///
/// # Arguments
/// * `query` - Words to search for, e.g. "distance vec3". Omit to list all.
/// * `limit` - Most results to return (default 40, at most 200).
#[tool(category = "blueprint", effect = "read_only")]
pub fn blueprint_search_node_definitions(
    query: Option<String>,
    limit: Option<i64>,
) -> Result<Value> {
    let words: Vec<String> = query
        .unwrap_or_default()
        .to_lowercase()
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let limit = limit.unwrap_or(40).clamp(1, 200) as usize;
    // With words to narrow it, what this Blueprint offers is listed first.
    let mut note = None;
    let Own { ids, mut items } = if words.is_empty() {
        Own::default()
    } else {
        own_items(words.clone(), limit).unwrap_or_else(|error| {
            note = Some(format!(
                "This Blueprint's variables, macros, custom event calls and component \
                 getters are not listed, only its events and the library: {error}"
            ));
            let items = published_items(&words);
            let ids = items
                .iter()
                .filter_map(|item| item["definition_id"].as_str().map(str::to_owned))
                .collect();
            Own { ids, items }
        })
    };
    let own_total = ids.len();
    let own: HashSet<String> = ids.into_iter().collect();
    let matched: Vec<_> = NodeDefinitions::load()
        .categories
        .iter()
        .flat_map(|category| category.nodes.iter().map(move |node| (category, node)))
        .filter(|(category, node)| {
            let haystack = format!(
                "{} {} {} {}",
                node.id, node.name, category.name, node.description
            )
            .to_lowercase();
            !own.contains(&node.id) && words.iter().all(|word| haystack.contains(word.as_str()))
        })
        .collect();
    let total = matched.len() + own_total;
    let profile = blueprint_profile();
    items.extend(matched.iter().take(limit).map(|(category, node)| {
        let pins = profile
            .create_node(&node.id, "preview", Position::new(0.0, 0.0))
            .map(|instance| pin_summary(&instance));
        json!({
            "definition_id": node.id,
            "name": node.name,
            "category": category.name,
            "description": node.description,
            "pins": pins,
        })
    }));
    items.truncate(limit);
    let mut answer = json!({ "ok": true, "total_matches": total, "items": items });
    if let Some(note) = note {
        answer["note"] = json!(note);
    }
    Ok(answer)
}

/// Add a node to the Blueprint's main graph or to the one `graph` names, as the editor's node picker
/// does: a library node, a variable's `get_<name>` or `set_<name>`, an event, the
/// call that sends a custom event (`custom_event_dispatch:<uid>`), a macro, the
/// getter of a component (`get_component_ref::<Class>::<index>`) or `reroute`.
/// Answers with the new node's id, pins and their types. One undo step.
///
/// # Arguments
/// * `definition_id` - Definition id of the node, from blueprint_search_node_definitions.
/// * `x` - Horizontal position on the graph.
/// * `y` - Vertical position on the graph.
/// * `title` - Ignored: a node's title comes from its definition.
/// * `properties` - JSON object of property names and values to set on the new node: the value of a data input pin under the pin's id. An input event node takes its parameters (such as the action and the phases). Any other name is refused.
/// * `graph` - A macro or collapsed node of the Blueprint to work in: a `graph` value that blueprint_query_graph lists or that a call node carries. Omit for the main graph.
#[tool(category = "blueprint", effect = "writes")]
pub fn blueprint_add_node(
    definition_id: String,
    x: f64,
    y: f64,
    title: Option<String>,
    properties: Option<Value>,
    graph: Option<String>,
) -> Result<Value> {
    // Titles are derived from the node's type and are not stored.
    let _ = title;
    let properties: Vec<(String, Value)> = parse_properties(properties)?
        .into_iter()
        .map(|(key, value)| (key, property_value(&value)))
        .collect();
    edit_on_canvas(
        graph,
        NodeWork::new(move |canvas, cx| {
            let at = Position::new(x, y);
            let id = canvas.place_node(&definition_id, at, None, properties, cx)?;
            node_answer(canvas.graph(cx), &id)
        }),
    )
}

/// Whether `id` is an input event node of the Blueprint the call is for.
pub(super) fn is_event_node(graph: Option<&str>, id: &str) -> Result<bool> {
    with_session(graph, |session| {
        Ok(session
            .graph
            .nodes
            .get(id)
            .is_some_and(|node| family_of_node_type(&node.node_type).is_some()))
    })
}

/// Refuse property names that the node `id` would not read.
pub(super) fn check_property_keys(graph: Option<&str>, id: &str, properties: Value) -> Result<()> {
    let keys: Vec<String> = parse_properties(Some(properties))?.into_keys().collect();
    if keys.is_empty() {
        return Ok(());
    }
    let (_, route) = live_route()?;
    let id = id.to_owned();
    let work = NodeWork::new(move |canvas, cx| {
        canvas.check_property_keys(&id, &keys, cx)?;
        Ok(Value::Null)
    });
    let graph = graph.map(str::to_owned);
    ask(&route, move |canvas| {
        canvas.on_canvas(graph.as_deref(), work)
    })?;
    Ok(())
}

/// `blueprint_update_node` for an input event node: its pins follow its
/// parameters, so the editor makes the change, checked.
pub(super) fn update_event_node(
    id: String,
    x: Option<f64>,
    y: Option<f64>,
    properties: Value,
    replace: bool,
    graph: Option<String>,
) -> Result<Value> {
    if replace {
        return Err(anyhow!(
            "An event node keeps its other properties: give only those to change, without \
             replace_properties."
        ));
    }
    let changes: Vec<(String, Value)> = parse_properties(Some(properties))?
        .into_iter()
        .map(|(key, value)| (key, property_value(&value)))
        .collect();
    edit_on_canvas(
        graph,
        NodeWork::new(move |canvas, cx| {
            canvas.edit_event_node(&id, changes, Some((x, y)), cx)?;
            node_answer(canvas.graph(cx), &id)
        }),
    )
}

/// Change the text or the colour of a comment box. One undo step.
///
/// # Arguments
/// * `comment_id` - Id of the comment box.
/// * `text` - New text. Omit to keep it.
/// * `color` - New colour as [red, green, blue] or [red, green, blue, alpha], each from 0 to 1. Without alpha the box keeps the one it has. Omit to keep the colour.
/// * `graph` - A macro or collapsed node of the Blueprint to work in: a `graph` value that blueprint_query_graph lists or that a call node carries. Omit for the main graph.
#[tool(category = "blueprint", effect = "writes")]
pub fn blueprint_update_comment(
    comment_id: String,
    text: Option<String>,
    color: Option<Vec<f64>>,
    graph: Option<String>,
) -> Result<Value> {
    if text.is_none() && color.is_none() {
        return Err(anyhow!("Give the comment's new text, colour or both."));
    }
    if let Some(color) = &color {
        if !(3..=4).contains(&color.len()) || !color.iter().all(|c| (0.0..=1.0).contains(c)) {
            return Err(anyhow!("color must be 3 or 4 numbers from 0 to 1"));
        }
    }
    with_session_mut(graph.as_deref(), |session| {
        let comment = session
            .graph
            .comments
            .iter_mut()
            .find(|comment| comment.id == comment_id)
            .ok_or_else(|| anyhow!("Comment not found: {comment_id}"))?;
        if let Some(text) = text {
            comment.text = text;
        }
        for (channel, value) in comment.color.iter_mut().zip(color.into_iter().flatten()) {
            *channel = value as f32;
        }
        let answer = json!({
            "ok": true,
            "comment": comment_to_json(comment),
            "color": comment.color,
        });
        session.dirty = true;
        Ok(answer)
    })
}
