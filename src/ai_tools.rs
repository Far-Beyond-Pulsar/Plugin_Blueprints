use anyhow::{anyhow, Result};
use graphy::core::GraphComment;
use graphy::{Connection, ConnectionType, DataType, GraphDescription, NodeInstance};
use graphy_gpui::GraphProfile as _;
use graphy_render::{FixedAdvance, LayoutMetrics, Scene};
use plugin_editor_api::{AiToolDefinition, PluginError};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tool_registry::{PluginToolRegistry, ToolContext, ToolRegistry};
use tool_registry_macros::tool;
use tracing::debug;
use ui_common::ui_call::Job;

mod compile;
mod debug;

use crate::canvas_profile::{BlueprintProfile, SharedProfileData};
use crate::core::definitions::NodeDefinitions;
use crate::core::subgraph_ref::SubGraphReference;
use crate::core::types::NodeType;
use crate::features::macros::operations::type_string;
use crate::features::prefabs::{component_getter_node, component_getter_type};
use crate::io::canvas_doc::{connection_id as edge_id, property_string, property_value};

mod graphs;

pub(crate) use graphs::{CanvasRead, GraphRef};

mod class_steps;
mod class_tools;
mod macro_steps;
#[cfg(test)]
mod macro_tests;
#[cfg(test)]
mod class_tests;
mod event_steps;
#[cfg(test)]
mod event_tests;
mod trait_steps;
#[cfg(test)]
mod trait_tests;
pub(crate) use class_tools::{EditorAnswer, EditorWork};

#[derive(Clone)]
struct BlueprintAiSession {
    file_key: PathBuf,
    graph: GraphDescription,
    dirty: bool,
    /// What the editor publishes to its node palette: the class's own events
    /// and its components' (`On Input Action`), which the static library does
    /// not have.
    published: SharedProfileData,
    /// The macros and collapsed nodes `graph` can name, as last read.
    graphs: Vec<GraphRef>,
}

pub(crate) struct AiGraphUpdateAck {
    pub graph: GraphDescription,
    pub applied: bool,
}

/// What a finished save left: the file holds the graph, and `unsaved_changes`
/// says whether the editor holds changes that the file does not.
#[derive(Clone, Debug)]
pub(crate) struct Saved {
    pub unsaved_changes: bool,
}

/// How a save ended, or why it did not save.
pub(crate) type SaveOutcome = Result<Saved, String>;

/// Where the outcome of a save that has begun arrives.
pub(crate) type SaveWait = mpsc::Receiver<SaveOutcome>;

/// What a tool asks of the editor showing a Blueprint. Called on the UI thread.
pub(crate) trait LiveCanvas {
    /// The main graph, or the macro or collapsed node `graph` names. With
    /// `edit` it is opened in a canvas, so that [`Self::apply`] can follow.
    fn read(&mut self, graph: Option<&str>, edit: bool) -> Result<CanvasRead, String>;
    /// Make the canvas's graph `after`, as one undo step, if it still shows
    /// `before`, the graph the edit was made on. `graph` is as for
    /// [`Self::read`].
    fn apply(
        &mut self,
        graph: Option<&str>,
        before: &GraphDescription,
        after: &GraphDescription,
    ) -> Result<AiGraphUpdateAck, String>;
    /// Start the editor's own Save.
    fn save(&mut self) -> Result<SaveWait, String>;
    /// Do `work` on the editor itself, for what is not in the graph.
    fn on_editor(&mut self, _work: EditorWork) -> EditorAnswer {
        Err("There is no Blueprint editor behind this session.".to_owned())
    }
    /// The toolbar's Compile: join the run in progress or start one, or with
    /// `start` false hand over the latest run.
    fn compile(
        &mut self,
        start: bool,
    ) -> Result<crate::features::compilation::compiler::CompileAsk, String>;
    /// Run `work` on the editor itself, as a person's click does.
    fn with_panel(&mut self, work: PanelWork) -> Result<(), String>;
}

/// Work on the editor, on the UI thread.
pub(crate) type PanelWork = Box<
    dyn FnOnce(
            &mut crate::editor::panel::BlueprintEditorPanel,
            &mut gpui::Window,
            &mut gpui::Context<crate::editor::panel::BlueprintEditorPanel>,
        ) + Send,
>;

/// A tool's request in the editor's queue. A call that gives up takes it back,
/// so that it does nothing later ([`ui_common::ui_call::request`]).
pub(crate) type LiveJob = Job<Box<dyn LiveCanvas>>;

/// How long a tool waits: for the editor to take and answer a request (or for
/// the edit before it), and for a save to end.
#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub editor: Duration,
    pub save: Duration,
}

thread_local! {
    static LIMITS: Cell<Limits> = const {
        Cell::new(Limits {
            editor: Duration::from_secs(10),
            save: Duration::from_secs(60),
        })
    };
}

fn limits() -> Limits {
    LIMITS.with(Cell::get)
}

/// Shorter limits for the calls made on this thread.
#[cfg(test)]
pub(crate) fn set_limits(limits: Limits) {
    LIMITS.with(|slot| slot.set(limits));
}

/// Have the editor behind `route` do `work`, within the editor limit.
fn ask<R: Send + 'static>(
    route: &smol::channel::Sender<LiveJob>,
    work: impl FnOnce(&mut dyn LiveCanvas) -> Result<R, String> + Send + 'static,
) -> Result<R> {
    let (job, request) =
        ui_common::ui_call::request(move |canvas: &mut Box<dyn LiveCanvas>| work(canvas.as_mut()));
    // Unbounded, so this never waits.
    route
        .send_blocking(job)
        .map_err(|_| anyhow!("Live Blueprint editor is no longer available"))?;
    request
        .wait(limits().editor)
        .map_err(|error| anyhow!("The Blueprint editor did not answer: {error}"))?
        .map_err(|error| anyhow!("{error}"))
}

#[derive(Default)]
struct RuntimeState {
    active_file: Option<PathBuf>,
    sessions: HashMap<PathBuf, BlueprintAiSession>,
    live_editors: HashMap<PathBuf, smol::channel::Sender<LiveJob>>,
}

static STATE: OnceLock<Mutex<RuntimeState>> = OnceLock::new();
thread_local! {
    static REQUESTED_FILE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

struct RequestedFileScope(Option<PathBuf>);

impl RequestedFileScope {
    fn enter(file_path: &Path) -> Self {
        let requested = normalize_file_key(file_path);
        let previous = REQUESTED_FILE.with(|slot| slot.replace(Some(requested)));
        Self(previous)
    }
}

impl Drop for RequestedFileScope {
    fn drop(&mut self) {
        REQUESTED_FILE.with(|slot| {
            slot.replace(self.0.take());
        });
    }
}

fn state() -> &'static Mutex<RuntimeState> {
    STATE.get_or_init(|| Mutex::new(RuntimeState::default()))
}

/// The key a Blueprint's session is held by. Asks the file system
/// (`canonicalize`): an editor computes it in its read task.
pub(crate) fn normalize_file_key(file_path: &Path) -> PathBuf {
    let candidate = if file_path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n == "graph_save.json")
    {
        file_path.parent().unwrap_or(file_path).to_path_buf()
    } else {
        file_path.to_path_buf()
    };

    engine_fs::virtual_fs::canonicalize(&candidate).unwrap_or_else(|_| candidate.to_path_buf())
}

pub fn upsert_session(file_path: PathBuf, graph: GraphDescription) {
    let key = normalize_file_key(&file_path);
    if let Ok(mut guard) = state().lock() {
        guard.active_file = Some(key.clone());
        guard.sessions.insert(
            key.clone(),
            BlueprintAiSession {
                file_key: key,
                graph,
                dirty: false,
                published: Default::default(),
                graphs: Vec::new(),
            },
        );
    }
}

/// Register the UI-thread bridge used to apply AI edits to the live canvas.
pub(crate) fn register_live_editor(
    key: PathBuf,
    graph: GraphDescription,
    published: SharedProfileData,
) -> smol::channel::Receiver<LiveJob> {
    let (sender, receiver) = smol::channel::unbounded();
    if let Ok(mut guard) = state().lock() {
        guard.active_file = Some(key.clone());
        guard.sessions.insert(
            key.clone(),
            BlueprintAiSession {
                file_key: key.clone(),
                graph,
                dirty: false,
                published,
                graphs: Vec::new(),
            },
        );
        guard.live_editors.insert(key, sender);
    }
    receiver
}

fn set_active_file(file_path: &Path) {
    if let Ok(mut guard) = state().lock() {
        // A call that names no open Blueprint (the MCP server's placeholder
        // path) must not replace the editor the user last worked in.
        if let Some(key) = resolve_session_key(&guard, file_path) {
            guard.active_file = Some(key);
        }
    }
}

fn resolve_session_key(guard: &RuntimeState, requested: &Path) -> Option<PathBuf> {
    let requested = normalize_file_key(requested);
    if guard.sessions.contains_key(&requested) {
        return Some(requested);
    }
    // The same folder spelled differently (verbatim prefix, separators, case).
    let wanted = comparable(&requested);
    if let Some(key) = guard.sessions.keys().find(|key| comparable(key) == wanted) {
        return Some(key.clone());
    }
    if names_a_blueprint(&requested) {
        return None;
    }
    // No Blueprint named: the last one opened or used, or the only one.
    if let Some(active) = guard
        .active_file
        .as_ref()
        .filter(|active| guard.sessions.contains_key(*active))
    {
        return Some(active.clone());
    }
    if guard.sessions.len() == 1 {
        return guard.sessions.keys().next().cloned();
    }
    None
}

fn comparable(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let text = text.strip_prefix("//?/").unwrap_or(&text);
    let text = text.trim_end_matches('/');
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text.to_string()
    }
}

fn names_a_blueprint(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "class")
        || path
            .file_name()
            .is_some_and(|name| name == "graph_save.json")
}

fn not_open(guard: &RuntimeState, requested: &Path) -> anyhow::Error {
    let open = guard
        .sessions
        .keys()
        .map(|key| key.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    anyhow!(
        "Blueprint is not open in editor: {}. Open Blueprints: [{}]. Open it with editor_open_file first.",
        requested.display(),
        open
    )
}

/// A Blueprint an editor is still reading, or could not read.
struct PendingRead {
    id: u64,
    /// As the editor was given it: listing it must not ask the disk.
    folder: PathBuf,
    failed: Option<String>,
}

fn pending_reads() -> std::sync::MutexGuard<'static, Vec<PendingRead>> {
    static PENDING: Mutex<Vec<PendingRead>> = Mutex::new(Vec::new());
    PENDING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Held by an editor from the moment it starts reading its Blueprint until the
/// tools can reach its canvas. Tool calls made meanwhile are refused: they
/// would see an empty graph, and the read would replace what they changed.
/// Dropped with the editor, so a closed one refuses nothing.
pub(crate) struct PendingLoad(u64);

impl PendingLoad {
    pub(crate) fn begin(folder: PathBuf) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        pending_reads().push(PendingRead {
            id,
            folder,
            failed: None,
        });
        Self(id)
    }

    /// The read ended without a Blueprint: calls stay refused, saying why.
    pub(crate) fn failed(&self, error: &str) {
        if let Some(read) = pending_reads().iter_mut().find(|read| read.id == self.0) {
            read.failed = Some(error.to_owned());
        }
    }
}

impl Drop for PendingLoad {
    fn drop(&mut self) {
        pending_reads().retain(|read| read.id != self.0);
    }
}

/// Refuse a call for a Blueprint whose files are still being read, or could
/// not be. A call that names no Blueprint would go to whichever one is open,
/// which need not be the one being opened, so any load in progress refuses it.
/// Takes the state lock, so the caller must not hold it.
fn refuse_while_loading(requested: &Path) -> Result<()> {
    // Copied out: the UI thread takes this lock, and the keys ask the disk.
    let pending: Vec<(PathBuf, Option<String>)> = pending_reads()
        .iter()
        .map(|read| (read.folder.clone(), read.failed.clone()))
        .collect();
    let named = names_a_blueprint(requested);
    for (folder, failed) in pending {
        if named && comparable(&normalize_file_key(&folder)) != comparable(requested) {
            continue;
        }
        match failed {
            None => {
                return Err(anyhow!(
                    "The Blueprint {} is still loading. Nothing was read or changed; retry the call in a moment.",
                    folder.display()
                ))
            }
            // Another editor of the same Blueprint may have read it.
            Some(error) if named => {
                let guard = state()
                    .lock()
                    .map_err(|_| anyhow!("AI session state lock poisoned"))?;
                let read_elsewhere = resolve_session_key(&guard, requested)
                    .and_then(|key| guard.live_editors.get(&key))
                    .is_some_and(|route| !route.is_closed());
                if !read_elsewhere {
                    return Err(anyhow!(
                        "The Blueprint {} could not be loaded: {error}. Nothing was read or changed; fix the file, then close and reopen its editor.",
                        folder.display()
                    ));
                }
            }
            Some(_) => {}
        }
    }
    Ok(())
}

/// Copy the live canvas into the session, so a call sees what the editor
/// shows (the user's edits too). The canvas is built by the editor's first
/// frame, so a Blueprint that has not drawn yet is an error, not an empty graph.
///
/// A named `graph` is returned instead: the session keeps the main graph.
/// `edit` is as for [`LiveCanvas::read`].
fn refresh_session(graph: Option<&str>, edit: bool) -> Result<Option<GraphDescription>> {
    let requested = {
        let guard = state()
            .lock()
            .map_err(|_| anyhow!("AI session state lock poisoned"))?;
        requested_file(&guard)?
    };
    refuse_while_loading(&requested)?;
    let (key, route) = {
        let guard = state()
            .lock()
            .map_err(|_| anyhow!("AI session state lock poisoned"))?;
        let key =
            resolve_session_key(&guard, &requested).ok_or_else(|| not_open(&guard, &requested))?;
        match guard.live_editors.get(&key) {
            Some(route) => (key, route.clone()),
            // A session without a live editor (an upserted snapshot).
            None if graph.is_none() => return Ok(None),
            None => {
                return Err(anyhow!(
                    "No live Blueprint editor is attached to {}",
                    key.display()
                ))
            }
        }
    };
    // The lock is not held while the UI thread answers.
    let name = graph.map(str::to_owned);
    let read = ask(&route, move |canvas| canvas.read(name.as_deref(), edit))?;
    let mut guard = state()
        .lock()
        .map_err(|_| anyhow!("AI session state lock poisoned"))?;
    if let Some(session) = guard.sessions.get_mut(&key) {
        session.graphs = read.graphs;
        if graph.is_none() {
            session.graph = read.graph;
            return Ok(None);
        }
    }
    Ok(graph.map(|_| read.graph))
}

/// `graph` is the tool's argument: the main graph without it.
fn with_session<R>(
    graph: Option<&str>,
    f: impl FnOnce(&BlueprintAiSession) -> Result<R>,
) -> Result<R> {
    let named = refresh_session(graph, false)?;
    let guard = state()
        .lock()
        .map_err(|_| anyhow!("AI session state lock poisoned"))?;
    let requested = requested_file(&guard)?;
    let key =
        resolve_session_key(&guard, &requested).ok_or_else(|| not_open(&guard, &requested))?;
    let session = guard
        .sessions
        .get(&key)
        .ok_or_else(|| anyhow!("Blueprint is not open in editor: {}", key.display()))?;
    match named {
        Some(graph) => f(&BlueprintAiSession {
            graph,
            ..session.clone()
        }),
        None => f(session),
    }
}

/// One editing call at a time, from its read of the canvas to the editor's
/// answer: two at once would start from the same graph. The UI thread never
/// takes this, so waiting for it under this lock cannot stop both.
static EDITS: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

fn with_session_mut<R>(
    graph: Option<&str>,
    f: impl FnOnce(&mut BlueprintAiSession) -> Result<R>,
) -> Result<R> {
    let _edit = EDITS.try_lock_for(limits().editor).ok_or_else(|| {
        anyhow!(
            "Another edit of a Blueprint is still running. Nothing was changed; retry the call."
        )
    })?;
    let named = refresh_session(graph, true)?;
    // The edit is made on a copy and the state lock released: the UI thread
    // takes it too (an editor opening or reloading), so waiting for that thread
    // while holding it would stop both.
    let (key, route, mut session) = {
        let guard = state()
            .lock()
            .map_err(|_| anyhow!("AI session state lock poisoned"))?;
        let requested = requested_file(&guard)?;
        let key =
            resolve_session_key(&guard, &requested).ok_or_else(|| not_open(&guard, &requested))?;
        let route =
            guard.live_editors.get(&key).cloned().ok_or_else(|| {
                anyhow!("No live Blueprint editor is attached to {}", key.display())
            })?;
        let session = guard
            .sessions
            .get(&key)
            .cloned()
            .ok_or_else(|| anyhow!("Blueprint is not open in editor: {}", key.display()))?;
        (key, route, session)
    };
    if let Some(named) = named {
        session.graph = named;
    }
    // Only the main graph is kept in the session.
    let kept = |graph_now: GraphDescription| graph.is_none().then_some(graph_now);
    let before = session.graph.clone();
    // A call that fails here or below leaves the stored session as it was.
    let result = f(&mut session)?;
    if graphs_match(&session.graph, &before) {
        store_session(&key, kept(session.graph), session.dirty)?;
        return Ok(result);
    }
    let after = session.graph;
    let name = graph.map(str::to_owned);
    let ack = ask(&route, move |canvas| {
        canvas
            .apply(name.as_deref(), &before, &after)
            .map_err(|error| format!("Could not apply AI edit to live Blueprint: {error}"))
    })?;
    if ack.applied {
        store_session(&key, kept(ack.graph), session.dirty)?;
        Ok(result)
    } else {
        store_session(&key, kept(ack.graph), true)?;
        Err(anyhow!(
            "The live graph changed since the AI snapshot. The session was refreshed; retry the edit."
        ))
    }
}

/// Keep what a call made of the session `key`: its main graph, if the call
/// worked on that. Takes the state lock.
fn store_session(key: &Path, graph: Option<GraphDescription>, dirty: bool) -> Result<()> {
    let mut guard = state()
        .lock()
        .map_err(|_| anyhow!("AI session state lock poisoned"))?;
    if let Some(session) = guard.sessions.get_mut(key) {
        if let Some(graph) = graph {
            session.graph = graph;
        }
        session.dirty = dirty;
    }
    Ok(())
}

fn requested_file(guard: &RuntimeState) -> Result<PathBuf> {
    REQUESTED_FILE
        .with(|slot| slot.borrow().clone().or_else(|| guard.active_file.clone()))
        .ok_or_else(|| anyhow!("No active blueprint file in AI session"))
}

/// Everything the AI snapshot compares: nodes, wires and comments in a stable
/// order, independent of hash-map iteration order.
fn graph_content_fingerprint(graph: &GraphDescription) -> String {
    let mut ids: Vec<&String> = graph.nodes.keys().collect();
    ids.sort();
    let nodes = ids
        .into_iter()
        .map(|id| {
            let node = &graph.nodes[id];
            let pins = |pins: &[graphy::PinInstance]| {
                pins.iter()
                    .map(|p| format!("{}:{}:{}", p.id, p.pin.name, type_string(p.data_type())))
                    .collect::<Vec<_>>()
                    .join(",")
            };
            let mut props: Vec<String> = node
                .properties
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect();
            props.sort();
            format!(
                "{}|{}|{:?}|{}|{}|{}",
                node.id,
                node.node_type,
                (node.position.x, node.position.y),
                pins(&node.inputs),
                pins(&node.outputs),
                props.join(";")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let connections = graph
        .connections
        .iter()
        .map(|c| {
            format!(
                "{}|{}|{}|{}|{}|{:?}",
                edge_id(c),
                c.source_node,
                c.source_pin,
                c.target_node,
                c.target_pin,
                c.connection_type
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let comments = graph
        .comments
        .iter()
        .map(|c| {
            format!(
                "{}|{}|{:?}|{:?}|{:?}|{:?}",
                c.id,
                c.text,
                (c.position.x, c.position.y),
                c.size,
                c.color,
                c.contained_node_ids
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("{nodes}\n--connections--\n{connections}\n--comments--\n{comments}")
}

pub(crate) fn graphs_match(left: &GraphDescription, right: &GraphDescription) -> bool {
    graph_content_fingerprint(left) == graph_content_fingerprint(right)
}

fn is_blueprint_file(file_path: &Path) -> bool {
    if engine_fs::virtual_fs::is_dir(file_path) {
        return true;
    }

    file_path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext == "class")
        || file_path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "graph_save.json")
}

fn blueprint_profile() -> BlueprintProfile {
    BlueprintProfile::blueprint(Default::default())
}

/// The title a node shows: an event's, its catalogue name, or the title of a
/// node the catalogue does not list.
fn node_title(node: &NodeInstance) -> String {
    crate::features::events::engine_events::describe_node_type(&node.node_type)
        .map(|(title, _)| title)
        .or_else(|| {
            NodeDefinitions::load()
                .get_node_definition(&node.node_type)
                .map(|d| d.name.clone())
        })
        .unwrap_or_else(|| crate::core::definitions::uncatalogued_title(&node.node_type))
}

fn properties_as_text(node: &NodeInstance) -> HashMap<String, String> {
    node.properties
        .iter()
        .map(|(k, v)| (k.clone(), property_string(v)))
        .collect()
}

/// Laid-out rectangles of the graph's nodes and comments, with text measured
/// by a fixed advance (tools have no GPU fonts).
fn laid_out(graph: &GraphDescription) -> Scene {
    let profile = blueprint_profile();
    let mut scene = Scene::new(LayoutMetrics::default());
    scene.rebuild(graph, profile.presenter(), &FixedAdvance::default());
    scene
}

fn node_size(scene: &Scene, id: &str) -> (f32, f32) {
    scene
        .node(id)
        .map_or((0.0, 0.0), |n| (n.layout.size.x, n.layout.size.y))
}

fn node_to_json(node: &NodeInstance, scene: &Scene) -> Value {
    let (width, height) = node_size(scene, &node.id);
    let pin = |pin: &graphy::PinInstance, kind: &str| {
        json!({
            "id": pin.id,
            "name": pin.pin.name,
            "pin_type": kind,
            "data_type": type_string(pin.data_type()),
        })
    };
    let mut value = json!({
        "id": node.id,
        "definition_id": node.node_type,
        "title": node_title(node),
        "node_type": format!("{:?}", NodeType::of(&node.node_type)),
        "position": { "x": node.position.x, "y": node.position.y },
        "size": { "width": width, "height": height },
        "inputs": node.inputs.iter().map(|p| pin(p, "Input")).collect::<Vec<_>>(),
        "outputs": node.outputs.iter().map(|p| pin(p, "Output")).collect::<Vec<_>>(),
        "properties": properties_as_text(node),
        "description": NodeDefinitions::load()
            .get_node_definition(&node.node_type)
            .map(|d| d.description.clone())
            .unwrap_or_default(),
    });
    // A call of a macro, or a collapsed node: what `graph` takes to go into it.
    if let Some(called) = SubGraphReference::decode(&node.node_type, &[]) {
        value["graph"] = json!(called.id);
    }
    value
}

fn comment_to_json(comment: &GraphComment) -> Value {
    json!({
        "id": comment.id,
        "text": comment.text,
        "position": { "x": comment.position.x, "y": comment.position.y },
        "size": { "width": comment.size.0, "height": comment.size.1 },
        "contained_node_ids": comment.contained_node_ids,
    })
}

fn connection_to_json(connection: &Connection) -> Value {
    json!({
        "id": edge_id(connection),
        "source_node": connection.source_node,
        "source_pin": connection.source_pin,
        "target_node": connection.target_node,
        "target_pin": connection.target_pin,
        "connection_type": format!("{:?}", connection.connection_type),
    })
}

/// Recomputes which nodes each comment box fully contains.
fn update_comment_containment(graph: &mut GraphDescription) {
    if graph.comments.is_empty() {
        return;
    }
    let scene = laid_out(graph);
    let mut contained: Vec<Vec<String>> = Vec::with_capacity(graph.comments.len());
    for placed in &scene.comments {
        let mut ids: Vec<String> = scene
            .nodes
            .iter()
            .filter(|n| {
                let r = n.rect();
                r.min.x >= placed.rect.min.x
                    && r.min.y >= placed.rect.min.y
                    && r.max.x <= placed.rect.max.x
                    && r.max.y <= placed.rect.max.y
            })
            .map(|n| n.id.clone())
            .collect();
        ids.sort();
        contained.push(ids);
    }
    for (comment, ids) in graph.comments.iter_mut().zip(contained) {
        comment.contained_node_ids = ids;
    }
}

fn is_reroute(graph: &GraphDescription, id: &str) -> bool {
    graph.nodes.get(id).is_some_and(NodeInstance::is_reroute)
}

fn propagate_reroute_types(graph: &mut GraphDescription, start_node_id: &str, data_type: DataType) {
    let mut visited = HashSet::new();
    let mut queue = VecDeque::from([start_node_id.to_owned()]);

    while let Some(node_id) = queue.pop_front() {
        if !visited.insert(node_id.clone()) {
            continue;
        }
        if !is_reroute(graph, &node_id) {
            continue;
        }
        if let Some(node) = graph.nodes.get_mut(&node_id) {
            for pin in node.inputs.iter_mut().chain(node.outputs.iter_mut()) {
                pin.pin.data_type = data_type.clone();
            }
        }
        for connection in &graph.connections {
            let neighbor = if connection.source_node == node_id {
                Some(&connection.target_node)
            } else if connection.target_node == node_id {
                Some(&connection.source_node)
            } else {
                None
            };
            if let Some(neighbor) = neighbor {
                if is_reroute(graph, neighbor) {
                    queue.push_back(neighbor.clone());
                }
            }
        }
    }
}

fn parse_properties(value: Option<Value>) -> Result<HashMap<String, String>> {
    let Some(value) = value else {
        return Ok(HashMap::new());
    };

    let obj = value
        .as_object()
        .ok_or_else(|| anyhow!("properties must be a JSON object"))?;
    let mut map = HashMap::new();
    for (key, val) in obj {
        if let Some(s) = val.as_str() {
            map.insert(key.clone(), s.to_string());
        } else {
            map.insert(key.clone(), val.to_string());
        }
    }
    Ok(map)
}

fn parse_connection_type(
    kind: Option<String>,
    source_type: &DataType,
    target_type: &DataType,
) -> Result<ConnectionType> {
    if source_type.is_execution() != target_type.is_execution() {
        return Err(anyhow!("Execution pins can only connect to execution pins"));
    }

    let expected = if target_type.is_execution() {
        ConnectionType::Execution
    } else {
        ConnectionType::Data
    };
    let Some(kind) = kind else {
        return Ok(expected);
    };

    let requested = match kind.trim().to_ascii_lowercase().as_str() {
        "execution" | "exec" => ConnectionType::Execution,
        "data" => ConnectionType::Data,
        _ => return Err(anyhow!("connection_type must be `execution` or `data`")),
    };
    if requested != expected {
        return Err(anyhow!(
            "connection_type does not match the connected pin types (expected {:?})",
            expected
        ));
    }
    Ok(requested)
}

fn tool_registry() -> &'static ToolRegistry {
    static REGISTRY: OnceLock<ToolRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut registry = ToolRegistry::new();
        registry.merge_plugin(&PluginToolRegistry::from_namespace(module_path!()));
        registry
    })
}

fn sorted_nodes(graph: &GraphDescription) -> Vec<&NodeInstance> {
    let mut nodes: Vec<&NodeInstance> = graph.nodes.values().collect();
    nodes.sort_by(|a, b| a.id.cmp(&b.id));
    nodes
}

/// The Blueprint the call is for, and the way to its editor.
fn live_route() -> Result<(PathBuf, smol::channel::Sender<LiveJob>)> {
    let requested = {
        let guard = state()
            .lock()
            .map_err(|_| anyhow!("AI session state lock poisoned"))?;
        requested_file(&guard)?
    };
    refuse_while_loading(&requested)?;
    let guard = state()
        .lock()
        .map_err(|_| anyhow!("AI session state lock poisoned"))?;
    let key =
        resolve_session_key(&guard, &requested).ok_or_else(|| not_open(&guard, &requested))?;
    let route = guard
        .live_editors
        .get(&key)
        .cloned()
        .ok_or_else(|| anyhow!("No live Blueprint editor is attached to {}", key.display()))?;
    Ok((key, route))
}

/// Save the open Blueprint to its class folder, like the editor's Save button,
/// and wait for the result. `saved` is true only if the file holds what the
/// editor holds; otherwise `message` says why, or the call fails with the reason.
#[tool(category = "blueprint", effect = "destructive")]
pub fn blueprint_save() -> Result<Value> {
    let (key, route) = live_route()?;
    let saving = ask(&route, |canvas| canvas.save())?;
    let file = key.display().to_string();
    match saving.recv_timeout(limits().save) {
        Ok(Ok(Saved {
            unsaved_changes: false,
        })) => Ok(json!({ "ok": true, "saved": true, "file": file })),
        Ok(Ok(Saved {
            unsaved_changes: true,
        })) => Ok(json!({
            "ok": false,
            "saved": false,
            "unsaved_changes": true,
            "file": file,
            "message": "The file was written with what the Blueprint held when the save began. \
                        Changes made since are not in it: call blueprint_save again.",
        })),
        Ok(Err(error)) => Err(anyhow!("Save failed: {error}")),
        Err(mpsc::RecvTimeoutError::Timeout) => Ok(json!({
            "ok": false,
            "saved": false,
            "still_saving": true,
            "file": file,
            "message": format!(
                "The save had not ended after {:?}. It may still finish: follow it with \
                 tasks_list and logs_query, then call blueprint_save again to confirm.",
                limits().save
            ),
        })),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(anyhow!(
            "The Blueprint editor closed before the save reported its result. It may still \
             finish: check the file."
        )),
    }
}

fn pin_summary(instance: &NodeInstance) -> Value {
    let list = |pins: &[graphy::PinInstance]| {
        pins.iter()
            .map(|p| format!("{}: {}", p.id, type_string(p.data_type())))
            .collect::<Vec<_>>()
    };
    json!({ "inputs": list(&instance.inputs), "outputs": list(&instance.outputs) })
}

/// The published palette of the Blueprint the call is for, or an empty one.
fn published_data() -> SharedProfileData {
    let Ok(guard) = state().lock() else {
        return Default::default();
    };
    requested_file(&guard)
        .ok()
        .and_then(|requested| resolve_session_key(&guard, &requested))
        .and_then(|key| guard.sessions.get(&key))
        .map(|session| session.published.clone())
        .unwrap_or_default()
}

/// The prefab components of the class in folder `class_dir`, as
/// `(index, class name, slot id)`. Empty without a readable prefab.
fn prefab_components(class_dir: &Path) -> Vec<(usize, String, String)> {
    pulsar_class::prefab::PrefabAsset::load_from_dir(class_dir)
        .map(|prefab| {
            prefab
                .components
                .into_iter()
                .enumerate()
                .map(|(index, c)| (index, c.class_name, c.slot_id))
                .collect()
        })
        .unwrap_or_default()
}

/// The getter node `get_component_ref::<Class>::<index>` of the class in
/// `class_dir`, as dragging the component onto the graph makes it.
fn component_getter(
    class_dir: &Path,
    definition_id: &str,
    position: graphy::Position,
) -> Result<NodeInstance> {
    let components = prefab_components(class_dir);
    let found = components
        .iter()
        .find(|(index, class, _)| component_getter_type(class, *index) == definition_id);
    let Some((index, class, slot_id)) = found else {
        let have = components
            .iter()
            .map(|(index, class, _)| component_getter_type(class, *index))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(anyhow!(
            "No such component: {definition_id}. This Blueprint's saved prefab has: {have}"
        ));
    };
    Ok(component_getter_node(
        uuid::Uuid::new_v4().to_string(),
        *index,
        slot_id.clone(),
        class,
        position,
    ))
}

/// The folder of the Blueprint the call is for.
fn requested_class_dir() -> Option<PathBuf> {
    let guard = state().lock().ok()?;
    let requested = requested_file(&guard).ok()?;
    resolve_session_key(&guard, &requested)
}

/// Find where a node type, a variable or an asset is used in every class of
/// the open Blueprint's project. Searches what is saved on disk.
///
/// # Arguments
/// * `by` - "node" (part of a node type), "variable" (the exact name; finds its
///   get and set nodes) or "asset" (part of an asset path, also in components).
/// * `query` - What to look for.
#[tool(category = "blueprint", effect = "read_only")]
pub fn blueprint_find_uses(by: String, query: String) -> Result<Value> {
    use crate::features::class_dirs::project_root_of;
    use crate::features::find_uses::{find_in_project, FindBy};

    let by = FindBy::parse(&by)
        .ok_or_else(|| anyhow!("by must be \"node\", \"variable\" or \"asset\""))?;
    let root = requested_class_dir()
        .and_then(|dir| project_root_of(&dir))
        .ok_or_else(|| anyhow!("Open a Blueprint of the project first"))?;
    let found = find_in_project(&root, by, &query);
    Ok(json!({ "ok": true, "uses": found.uses, "unreadable": found.unreadable }))
}

/// Search the node catalogue for definition ids usable with blueprint_add_node.
/// Every word of the query must appear in the id, name, category or description.
/// Needs no open Blueprint. With one open and a query, the event nodes its
/// editor offers (component, input and trait events) are listed first.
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
            words.iter().all(|word| haystack.contains(word.as_str()))
        })
        .collect();
    // The nodes only this Blueprint's editor has, after the library's.
    let published = published_data();
    let extra = published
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
    let profile = BlueprintProfile::blueprint(published.clone());
    // The getters of this Blueprint's own components.
    let getters = requested_class_dir()
        .map(|dir| prefab_components(&dir))
        .unwrap_or_default()
        .into_iter()
        .map(|(index, class, slot_id)| {
            let id = component_getter_type(&class, index);
            (id, index, class, slot_id)
        })
        .filter(|(id, ..)| {
            let haystack = format!("{id} get component").to_lowercase();
            words.iter().all(|word| haystack.contains(word.as_str()))
        })
        .collect::<Vec<_>>();
    let total = matched.len() + extra.len() + getters.len();
    let mut extra_items = extra
        .iter()
        .map(|node| {
            let pins = profile
                .create_node(&node.id, "preview", graphy::Position::new(0.0, 0.0))
                .map(|instance| pin_summary(&instance));
            json!({
                "definition_id": node.id,
                "name": node.name,
                "category": "This Blueprint",
                "description": node.description,
                "pins": pins,
            })
        })
        .collect::<Vec<_>>();
    extra_items.extend(getters.into_iter().map(|(id, index, class, slot_id)| {
        let node = component_getter_node(
            "preview".into(),
            index,
            slot_id,
            &class,
            graphy::Position::new(0.0, 0.0),
        );
        json!({
            "definition_id": id,
            "name": format!("Get {class}"),
            "category": "This Blueprint",
            "description": format!("A reference to the prefab's component {index}, a {class}."),
            "pins": pin_summary(&node),
        })
    }));
    // With words to narrow it, what this Blueprint offers is listed first.
    if words.is_empty() {
        extra_items.clear();
    }
    let items = matched
        .iter()
        .take(limit)
        .map(|(category, node)| {
            let pins = profile
                .create_node(&node.id, "preview", graphy::Position::new(0.0, 0.0))
                .map(|instance| pin_summary(&instance));
            json!({
                "definition_id": node.id,
                "name": node.name,
                "category": category.name,
                "description": node.description,
                "pins": pins,
            })
        })
        .collect::<Vec<_>>();
    extra_items.extend(items);
    extra_items.truncate(limit);
    Ok(json!({ "ok": true, "total_matches": total, "items": extra_items }))
}

/// Summarize graph-wide structure and counts, and list the macros and collapsed
/// nodes that the `graph` argument of the node tools can name.
///
/// # Arguments
/// * `graph` - A macro or collapsed node of the Blueprint to work in: a `graph` value that blueprint_query_graph lists or that a call node carries. Omit for the main graph.
#[tool(category = "blueprint", effect = "read_only")]
pub fn blueprint_query_graph(graph: Option<String>) -> Result<Value> {
    with_session(graph.as_deref(), |session| {
        let graphs = session
            .graphs
            .iter()
            .map(GraphRef::to_json)
            .collect::<Vec<_>>();
        let graph = &session.graph;
        Ok(json!({
            "ok": true,
            "apply_mode": "editor_state",
            "open_file": session.file_key.display().to_string(),
            "dirty": session.dirty,
            "graphs": graphs,
            "counts": {
                "nodes": graph.nodes.len(),
                "connections": graph.connections.len(),
                "comments": graph.comments.len(),
            },
        }))
    })
}

/// List nodes with optional filtering and pagination.
///
/// # Arguments
/// * `query` - Text to look for in a node's id, title, definition id or properties. Omit for all.
/// * `definition_id` - Only nodes with this definition id.
/// * `offset` - Matches to skip, for paging (default 0).
/// * `limit` - Most nodes to return (default 200, at most 1000).
/// * `graph` - A macro or collapsed node of the Blueprint to work in: a `graph` value that blueprint_query_graph lists or that a call node carries. Omit for the main graph.
#[tool(category = "blueprint", effect = "read_only")]
pub fn blueprint_list_nodes(
    query: Option<String>,
    definition_id: Option<String>,
    offset: Option<i64>,
    limit: Option<i64>,
    graph: Option<String>,
) -> Result<Value> {
    with_session(graph.as_deref(), |session| {
        let offset = offset.unwrap_or(0).max(0) as usize;
        let limit = limit.unwrap_or(200).clamp(1, 1000) as usize;
        let query_norm = query.as_ref().map(|q| q.to_ascii_lowercase());
        let scene = laid_out(&session.graph);

        let matched = sorted_nodes(&session.graph)
            .into_iter()
            .filter(|node| {
                if let Some(def) = definition_id.as_ref() {
                    if &node.node_type != def {
                        return false;
                    }
                }

                if let Some(q) = query_norm.as_ref() {
                    let haystack = format!(
                        "{} {} {} {}",
                        node.id,
                        node_title(node),
                        node.node_type,
                        properties_as_text(node)
                            .iter()
                            .map(|(k, v)| format!("{}:{}", k, v))
                            .collect::<Vec<_>>()
                            .join(" ")
                    )
                    .to_ascii_lowercase();
                    haystack.contains(q)
                } else {
                    true
                }
            })
            .collect::<Vec<_>>();

        let items = matched
            .iter()
            .skip(offset)
            .take(limit)
            .map(|node| node_to_json(node, &scene))
            .collect::<Vec<_>>();

        Ok(json!({
            "ok": true,
            "total_matches": matched.len(),
            "offset": offset,
            "limit": limit,
            "items": items,
        }))
    })
}

/// Get one node by id.
///
/// # Arguments
/// * `id` - Id of the node.
/// * `graph` - A macro or collapsed node of the Blueprint to work in: a `graph` value that blueprint_query_graph lists or that a call node carries. Omit for the main graph.
#[tool(category = "blueprint", effect = "read_only")]
pub fn blueprint_get_node(id: String, graph: Option<String>) -> Result<Value> {
    with_session(graph.as_deref(), |session| {
        let node = session.graph.nodes.get(&id);
        let scene = laid_out(&session.graph);
        Ok(json!({
            "ok": true,
            "found": node.is_some(),
            "node": node.map(|n| node_to_json(n, &scene)),
        }))
    })
}

/// Add a node from node definitions to the current graph.
/// `get_component_ref::<Class>::<index>` adds the getter of the prefab's
/// component at that index (from the saved prefab).
///
/// # Arguments
/// * `definition_id` - Definition id of the node to add.
/// * `x` - Horizontal position on the graph.
/// * `y` - Vertical position on the graph.
/// * `title` - Ignored: a node's title comes from its definition.
/// * `properties` - JSON object of property names and values to set on the new node.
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
    with_session_mut(graph.as_deref(), |session| {
        let position = graphy::Position::new(x, y);
        let mut node = if definition_id.starts_with("get_component_ref::") {
            component_getter(&session.file_key, &definition_id, position)?
        } else {
            BlueprintProfile::blueprint(session.published.clone())
                .create_node(&definition_id, &uuid::Uuid::new_v4().to_string(), position)
                .ok_or_else(|| anyhow!("Unknown node definition_id: {}", definition_id))?
        };

        for (key, value) in parse_properties(properties)? {
            node.properties.insert(key, property_value(&value));
        }

        let node_id = node.id.clone();
        session.graph.add_node(node);
        update_comment_containment(&mut session.graph);
        session.dirty = true;

        let scene = laid_out(&session.graph);
        let node = &session.graph.nodes[&node_id];
        Ok(json!({
            "ok": true,
            "node_id": node_id,
            "node": node_to_json(node, &scene),
            "counts": {
                "nodes": session.graph.nodes.len(),
                "connections": session.graph.connections.len(),
                "comments": session.graph.comments.len(),
            }
        }))
    })
}

/// Update node position/properties.
///
/// # Arguments
/// * `id` - Id of the node.
/// * `title` - Ignored: a node's title comes from its definition.
/// * `x` - New horizontal position. Omit to keep it.
/// * `y` - New vertical position. Omit to keep it.
/// * `properties_merge` - JSON object of property names and values to set on the node.
/// * `replace_properties` - True to drop the node's other properties when `properties_merge` is given (default false).
/// * `graph` - A macro or collapsed node of the Blueprint to work in: a `graph` value that blueprint_query_graph lists or that a call node carries. Omit for the main graph.
#[tool(category = "blueprint", effect = "writes")]
pub fn blueprint_update_node(
    id: String,
    title: Option<String>,
    x: Option<f64>,
    y: Option<f64>,
    properties_merge: Option<Value>,
    replace_properties: Option<bool>,
    graph: Option<String>,
) -> Result<Value> {
    // Titles are derived from the node's type and are not stored.
    let _ = title;
    with_session_mut(graph.as_deref(), |session| {
        {
            let node = session
                .graph
                .nodes
                .get_mut(&id)
                .ok_or_else(|| anyhow!("Node not found: {}", id))?;

            if let Some(x) = x {
                node.position.x = x;
            }
            if let Some(y) = y {
                node.position.y = y;
            }

            if let Some(props) = properties_merge {
                let parsed = parse_properties(Some(props))?;
                if replace_properties.unwrap_or(false) {
                    node.properties.clear();
                }
                for (k, v) in parsed {
                    node.properties.insert(k, property_value(&v));
                }
            }
        }

        update_comment_containment(&mut session.graph);
        session.dirty = true;

        let scene = laid_out(&session.graph);
        Ok(json!({
            "ok": true,
            "node": node_to_json(&session.graph.nodes[&id], &scene),
        }))
    })
}

/// Remove a node and all attached connections.
///
/// # Arguments
/// * `id` - Id of the node.
/// * `graph` - A macro or collapsed node of the Blueprint to work in: a `graph` value that blueprint_query_graph lists or that a call node carries. Omit for the main graph.
#[tool(category = "blueprint", effect = "destructive")]
pub fn blueprint_remove_node(id: String, graph: Option<String>) -> Result<Value> {
    with_session_mut(graph.as_deref(), |session| {
        // Macro entry/exit nodes are structural — never allow deletion.
        if let Some(node) = session.graph.nodes.get(&id) {
            if matches!(
                NodeType::of(&node.node_type),
                NodeType::MacroEntry | NodeType::MacroExit
            ) {
                return Ok(json!({
                    "ok": false,
                    "error": "Cannot delete macro entry or return nodes",
                    "removed": false,
                }));
            }
        }

        let before_connections = session.graph.connections.len();
        let removed = session.graph.remove_node(&id);
        update_comment_containment(&mut session.graph);
        if removed {
            session.dirty = true;
        }

        Ok(json!({
            "ok": true,
            "removed": removed,
            "removed_connections": before_connections.saturating_sub(session.graph.connections.len()),
            "counts": {
                "nodes": session.graph.nodes.len(),
                "connections": session.graph.connections.len(),
                "comments": session.graph.comments.len(),
            }
        }))
    })
}

/// List comments and their contained node counts.
///
/// # Arguments
/// * `graph` - A macro or collapsed node of the Blueprint to work in: a `graph` value that blueprint_query_graph lists or that a call node carries. Omit for the main graph.
#[tool(category = "blueprint", effect = "read_only")]
pub fn blueprint_list_comments(graph: Option<String>) -> Result<Value> {
    with_session(graph.as_deref(), |session| {
        let items = session
            .graph
            .comments
            .iter()
            .map(|comment| {
                let mut value = comment_to_json(comment);
                if let Some(obj) = value.as_object_mut() {
                    obj.insert(
                        "contained_node_count".to_string(),
                        json!(comment.contained_node_ids.len()),
                    );
                }
                value
            })
            .collect::<Vec<_>>();

        Ok(json!({ "ok": true, "items": items, "total": items.len() }))
    })
}

/// List node details contained by a comment box.
///
/// # Arguments
/// * `comment_id` - Id of the comment box.
/// * `graph` - A macro or collapsed node of the Blueprint to work in: a `graph` value that blueprint_query_graph lists or that a call node carries. Omit for the main graph.
#[tool(category = "blueprint", effect = "read_only")]
pub fn blueprint_nodes_in_comment(comment_id: String, graph: Option<String>) -> Result<Value> {
    with_session(graph.as_deref(), |session| {
        let comment = session
            .graph
            .comments
            .iter()
            .find(|c| c.id == comment_id)
            .ok_or_else(|| anyhow!("Comment not found: {}", comment_id))?;

        let scene = laid_out(&session.graph);
        let items = sorted_nodes(&session.graph)
            .into_iter()
            .filter(|node| comment.contained_node_ids.contains(&node.id))
            .map(|node| node_to_json(node, &scene))
            .collect::<Vec<_>>();

        Ok(json!({
            "ok": true,
            "comment": comment_to_json(comment),
            "nodes": items,
            "count": items.len(),
        }))
    })
}

/// Add a new comment box.
///
/// # Arguments
/// * `text` - Text of the comment.
/// * `x` - Horizontal position on the graph.
/// * `y` - Vertical position on the graph.
/// * `width` - Width of the box (default 300).
/// * `height` - Height of the box (default 200).
/// * `graph` - A macro or collapsed node of the Blueprint to work in: a `graph` value that blueprint_query_graph lists or that a call node carries. Omit for the main graph.
#[tool(category = "blueprint", effect = "writes")]
pub fn blueprint_add_comment(
    text: String,
    x: f64,
    y: f64,
    width: Option<f64>,
    height: Option<f64>,
    graph: Option<String>,
) -> Result<Value> {
    with_session_mut(graph.as_deref(), |session| {
        let mut comment = GraphComment::new(
            text,
            graphy::Position::new(x, y),
            (width.unwrap_or(300.0), height.unwrap_or(200.0)),
        );
        comment.id = uuid::Uuid::new_v4().to_string();
        comment.color = [0.5, 0.3, 0.2, 0.3];

        let id = comment.id.clone();
        session.graph.comments.push(comment);
        update_comment_containment(&mut session.graph);
        session.dirty = true;

        let comment = session.graph.comments.last().expect("just pushed");
        Ok(json!({ "ok": true, "comment_id": id, "comment": comment_to_json(comment) }))
    })
}

/// Remove a comment box.
///
/// # Arguments
/// * `comment_id` - Id of the comment box.
/// * `graph` - A macro or collapsed node of the Blueprint to work in: a `graph` value that blueprint_query_graph lists or that a call node carries. Omit for the main graph.
#[tool(category = "blueprint", effect = "destructive")]
pub fn blueprint_remove_comment(comment_id: String, graph: Option<String>) -> Result<Value> {
    with_session_mut(graph.as_deref(), |session| {
        let before = session.graph.comments.len();
        session.graph.comments.retain(|c| c.id != comment_id);
        let removed = before != session.graph.comments.len();
        if removed {
            session.dirty = true;
        }

        Ok(json!({
            "ok": true,
            "removed": removed,
            "comments": session.graph.comments.len(),
        }))
    })
}

/// List connections with optional node filter.
///
/// # Arguments
/// * `node_id` - Only the connections of this node. Omit for all.
/// * `graph` - A macro or collapsed node of the Blueprint to work in: a `graph` value that blueprint_query_graph lists or that a call node carries. Omit for the main graph.
#[tool(category = "blueprint", effect = "read_only")]
pub fn blueprint_list_connections(node_id: Option<String>, graph: Option<String>) -> Result<Value> {
    with_session(graph.as_deref(), |session| {
        let items = session
            .graph
            .connections
            .iter()
            .filter(|conn| {
                if let Some(id) = node_id.as_ref() {
                    &conn.source_node == id || &conn.target_node == id
                } else {
                    true
                }
            })
            .map(connection_to_json)
            .collect::<Vec<_>>();

        Ok(json!({ "ok": true, "total": items.len(), "items": items }))
    })
}

/// Add a connection between two node pins.
///
/// # Arguments
/// * `source_node` - Id of the node the connection starts at.
/// * `source_pin` - Id of the output pin on the source node.
/// * `target_node` - Id of the node the connection ends at.
/// * `target_pin` - Id of the input pin on the target node.
/// * `connection_type` - `data` or `execution`. Omit to take it from the pins.
/// * `graph` - A macro or collapsed node of the Blueprint to work in: a `graph` value that blueprint_query_graph lists or that a call node carries. Omit for the main graph.
#[tool(category = "blueprint", effect = "writes")]
pub fn blueprint_add_connection(
    source_node: String,
    source_pin: String,
    target_node: String,
    target_pin: String,
    connection_type: Option<String>,
    graph: Option<String>,
) -> Result<Value> {
    with_session_mut(graph.as_deref(), |session| {
        let source_type = session
            .graph
            .nodes
            .get(&source_node)
            .ok_or_else(|| anyhow!("Source node not found: {}", source_node))
            .and_then(|node| {
                node.outputs
                    .iter()
                    .find(|pin| pin.id == source_pin)
                    .map(|pin| pin.data_type().clone())
                    .ok_or_else(|| {
                        anyhow!(
                            "Source pin '{}' not found on node '{}'",
                            source_pin,
                            source_node
                        )
                    })
            })?;
        let target_type = session
            .graph
            .nodes
            .get(&target_node)
            .ok_or_else(|| anyhow!("Target node not found: {}", target_node))
            .and_then(|node| {
                node.inputs
                    .iter()
                    .find(|pin| pin.id == target_pin)
                    .map(|pin| pin.data_type().clone())
                    .ok_or_else(|| {
                        anyhow!(
                            "Target pin '{}' not found on node '{}'",
                            target_pin,
                            target_node
                        )
                    })
            })?;

        let kind = parse_connection_type(connection_type, &source_type, &target_type)?;
        blueprint_profile()
            .can_connect(
                &session.graph,
                &graphy::PinRef {
                    node: source_node.clone(),
                    pin: source_pin.clone(),
                },
                &graphy::PinRef {
                    node: target_node.clone(),
                    pin: target_pin.clone(),
                },
            )
            .map_err(|error| anyhow!("Invalid connection: {error}"))?;

        if session.graph.connections.iter().any(|existing| {
            existing.source_node == source_node
                && existing.source_pin == source_pin
                && existing.target_node == target_node
                && existing.target_pin == target_pin
        }) {
            return Err(anyhow!("This connection already exists"));
        }

        let mut conn = Connection::new(&source_node, &source_pin, &target_node, &target_pin, kind);
        conn.id = Some(loop {
            let candidate = uuid::Uuid::new_v4().to_string();
            if !session
                .graph
                .connections
                .iter()
                .any(|existing| edge_id(existing) == candidate)
            {
                break candidate;
            }
        });

        // Match interactive pin cardinality: execution and reroute outputs
        // have one outgoing edge; data/execution inputs and reroute inputs
        // have one incoming edge.
        let source_is_reroute = is_reroute(&session.graph, &source_node);
        let target_is_reroute = is_reroute(&session.graph, &target_node);
        if source_type.is_execution() || source_is_reroute {
            session.graph.connections.retain(|existing| {
                !(existing.source_node == source_node && existing.source_pin == source_pin)
            });
        }
        if source_type.is_execution() || target_is_reroute || !target_type.is_execution() {
            session.graph.connections.retain(|existing| {
                !(existing.target_node == target_node && existing.target_pin == target_pin)
            });
        }

        session.graph.connections.push(conn.clone());
        if target_is_reroute {
            propagate_reroute_types(&mut session.graph, &target_node, source_type);
        } else if source_is_reroute {
            propagate_reroute_types(&mut session.graph, &source_node, target_type);
        }
        session.dirty = true;

        Ok(
            json!({ "ok": true, "connection_id": edge_id(&conn), "connection": connection_to_json(&conn) }),
        )
    })
}

/// Remove a connection by id.
///
/// # Arguments
/// * `connection_id` - Id of the connection.
/// * `graph` - A macro or collapsed node of the Blueprint to work in: a `graph` value that blueprint_query_graph lists or that a call node carries. Omit for the main graph.
#[tool(category = "blueprint", effect = "destructive")]
pub fn blueprint_remove_connection(connection_id: String, graph: Option<String>) -> Result<Value> {
    with_session_mut(graph.as_deref(), |session| {
        let before = session.graph.connections.len();
        session
            .graph
            .connections
            .retain(|c| edge_id(c) != connection_id);
        let removed = before != session.graph.connections.len();
        if removed {
            session.dirty = true;
        }

        Ok(json!({
            "ok": true,
            "removed": removed,
            "connections": session.graph.connections.len(),
        }))
    })
}

/// Extract a partial subgraph view by node ids.
///
/// # Arguments
/// * `node_ids` - Ids of the nodes to include.
/// * `include_comments` - Whether to include comment boxes that hold any of the nodes (default true).
/// * `graph` - A macro or collapsed node of the Blueprint to work in: a `graph` value that blueprint_query_graph lists or that a call node carries. Omit for the main graph.
#[tool(category = "blueprint", effect = "read_only")]
pub fn blueprint_get_subgraph(
    node_ids: Vec<String>,
    include_comments: Option<bool>,
    graph: Option<String>,
) -> Result<Value> {
    with_session(graph.as_deref(), |session| {
        let node_set = node_ids.into_iter().collect::<HashSet<_>>();
        let scene = laid_out(&session.graph);

        let nodes = sorted_nodes(&session.graph)
            .into_iter()
            .filter(|n| node_set.contains(&n.id))
            .map(|n| node_to_json(n, &scene))
            .collect::<Vec<_>>();

        let connections = session
            .graph
            .connections
            .iter()
            .filter(|c| node_set.contains(&c.source_node) && node_set.contains(&c.target_node))
            .map(connection_to_json)
            .collect::<Vec<_>>();

        let comments = if include_comments.unwrap_or(true) {
            session
                .graph
                .comments
                .iter()
                .filter(|comment| {
                    comment
                        .contained_node_ids
                        .iter()
                        .any(|id| node_set.contains(id))
                })
                .map(comment_to_json)
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };

        Ok(json!({
            "ok": true,
            "nodes": nodes,
            "connections": connections,
            "comments": comments,
        }))
    })
}

pub fn ai_tools() -> Vec<AiToolDefinition> {
    tool_registry()
        .definitions()
        .into_iter()
        .map(|definition| {
            let mut out = AiToolDefinition::new(
                definition.name,
                definition.description,
                definition.parameters_schema,
            );
            if let Some(category) = definition.category {
                out = out.with_category(category);
            }
            if let Some(effect) = definition.effect {
                out = out.with_effect(effect);
            }
            out
        })
        .collect()
}

pub fn capabilities_for_file(file_path: &Path) -> Vec<String> {
    if !is_blueprint_file(file_path) {
        return Vec::new();
    }

    tool_registry()
        .names()
        .into_iter()
        .map(|name| name.to_string())
        .collect()
}

pub fn execute_compiled_tool(
    file_path: &Path,
    tool_name: &str,
    tool_args: Value,
) -> Result<Value, PluginError> {
    let started_at = Instant::now();
    debug!(tool = tool_name, file = %file_path.display(), "blueprint execute_compiled_tool start");
    set_active_file(file_path);
    let _requested_file_scope = RequestedFileScope::enter(file_path);
    let ctx = ToolContext::new()
        .with_current_file(file_path)
        .with_workspace(file_path.parent().unwrap_or(file_path).to_path_buf());

    tool_registry()
        .execute(tool_name, tool_args, &ctx)
        .map_err(|error| PluginError::Other {
            message: format!("{}", error),
        })
        .inspect(|_value| {
            debug!(tool = tool_name, file = %file_path.display(), elapsed_ms = started_at.elapsed().as_millis() as u64, "blueprint execute_compiled_tool end");
        })
}

pub fn execute_ai_tool(
    file_path: &Path,
    tool_name: &str,
    tool_args: Value,
) -> Result<Value, PluginError> {
    execute_compiled_tool(file_path, tool_name, tool_args)
}

/// An editor for tests, which run the tools' requests against it.
#[cfg(test)]
pub(crate) mod fake {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    pub(crate) struct FakeCanvas {
        /// How often it was asked anything.
        pub asked: Arc<AtomicUsize>,
        /// What the next save reports to.
        pub saving: Option<SaveWait>,
        /// What the next compile request answers.
        pub compiling: Option<crate::features::compilation::compiler::CompileAsk>,
    }

    impl FakeCanvas {
        pub(crate) fn boxed(saving: Option<SaveWait>) -> Box<dyn LiveCanvas> {
            Box::new(Self {
                asked: Default::default(),
                saving,
                compiling: None,
            })
        }
    }

    impl LiveCanvas for FakeCanvas {
        fn read(&mut self, _graph: Option<&str>, _edit: bool) -> Result<CanvasRead, String> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            Ok(CanvasRead {
                graph: GraphDescription::new("EventGraph"),
                graphs: Vec::new(),
            })
        }

        fn apply(
            &mut self,
            _graph: Option<&str>,
            _before: &GraphDescription,
            after: &GraphDescription,
        ) -> Result<AiGraphUpdateAck, String> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            Ok(AiGraphUpdateAck {
                graph: after.clone(),
                applied: true,
            })
        }

        fn save(&mut self) -> Result<SaveWait, String> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            self.saving
                .take()
                .ok_or_else(|| "no save was expected".to_owned())
        }

        fn compile(
            &mut self,
            _start: bool,
        ) -> Result<crate::features::compilation::compiler::CompileAsk, String> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            self.compiling
                .take()
                .ok_or_else(|| "no compile was expected".to_owned())
        }

        fn with_panel(&mut self, _work: PanelWork) -> Result<(), String> {
            Err("this editor has no panel".to_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeCanvas;
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    const SHORT: Duration = Duration::from_millis(100);
    const LONG: Duration = Duration::from_secs(60);

    fn editor(name: &str) -> (PathBuf, smol::channel::Receiver<LiveJob>) {
        let class = std::env::temp_dir().join(format!("{name}_{}.class", std::process::id()));
        let receiver = register_live_editor(
            class.clone(),
            GraphDescription::new("EventGraph"),
            Default::default(),
        );
        (class, receiver)
    }

    fn call(class: &Path, tool: &str, args: Value) -> Result<Value, String> {
        execute_compiled_tool(class, tool, args).map_err(|error| error.to_string())
    }

    #[test]
    fn a_busy_editor_ends_the_call_and_nothing_happens_later() {
        let (class, requests) = editor("bp_busy");
        set_limits(Limits {
            editor: SHORT,
            save: SHORT,
        });
        for tool in ["blueprint_list_nodes", "blueprint_save"] {
            let error = call(&class, tool, json!({})).expect_err("nobody answered");
            assert!(error.contains("will not run"), "{error}");
        }
        let asked = Arc::new(AtomicUsize::new(0));
        let mut canvas: Box<dyn LiveCanvas> = Box::new(FakeCanvas {
            asked: asked.clone(),
            saving: None,
            compiling: None,
        });
        while let Ok(job) = requests.try_recv() {
            job(&mut canvas);
        }
        assert_eq!(asked.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn an_edit_does_not_wait_for_ever_behind_another() {
        let (class, requests) = editor("bp_behind");
        set_limits(Limits {
            editor: SHORT,
            save: SHORT,
        });
        let _other = EDITS.lock();
        let error = call(
            &class,
            "blueprint_add_comment",
            json!({ "text": "late", "x": 0.0, "y": 0.0 }),
        )
        .expect_err("edited beside another edit");
        assert!(error.contains("Nothing was changed"), "{error}");
        assert!(requests.try_recv().is_err());
    }

    /// `blueprint_save` against an editor whose save ends as `outcome` says,
    /// or does not end.
    fn save_ending(name: &str, outcome: Option<SaveOutcome>) -> Result<Value, String> {
        let (class, requests) = editor(name);
        let (report, saving) = mpsc::channel();
        let ui = std::thread::spawn(move || {
            let job = requests.recv_blocking().expect("a save request");
            job(&mut FakeCanvas::boxed(Some(saving)));
        });
        let ends = outcome.is_some();
        if let Some(outcome) = outcome {
            report.send(outcome).expect("the waiter is there");
        }
        set_limits(Limits {
            editor: LONG,
            save: if ends { LONG } else { SHORT },
        });
        let answer = call(&class, "blueprint_save", json!({}));
        ui.join().expect("the editor thread");
        answer
    }

    #[test]
    fn a_save_says_whether_it_saved() {
        let saved = |unsaved_changes| Some(Ok(Saved { unsaved_changes }));
        let answer = save_ending("bp_saved", saved(false)).unwrap();
        assert_eq!(answer["saved"], true);

        let answer = save_ending("bp_edited", saved(true)).unwrap();
        assert_eq!(answer["saved"], false);
        assert_eq!(answer["unsaved_changes"], true);

        let error = save_ending("bp_failed", Some(Err("disk full".into()))).unwrap_err();
        assert!(error.contains("disk full"), "{error}");

        let answer = save_ending("bp_slow", None).unwrap();
        assert_eq!(answer["saved"], false);
        assert_eq!(answer["still_saving"], true);
    }
}
