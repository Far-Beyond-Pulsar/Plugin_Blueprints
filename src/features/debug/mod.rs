//! Blueprint debugger: breakpoints on graph nodes, stopping and stepping in a
//! running game, and the values where it stopped.
//!
//! Each canvas holds its breakpoints. The panel tells them to the editor's
//! debugger registry (`engine_backend::services::script_debug`), which a
//! starting game is given before its first frame, and asks every running
//! game, in the editor or in a process of its own, where it is. While a game
//! is stopped in this class, every canvas of the class shows the stop
//! ([`CanvasDebug`]) and takes the next step.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use engine_backend::services::game_line;
use engine_backend::services::script_debug::{
    self, ClassNodes, Command, Reply, Request, Step, Stop, QUESTION,
};
use gpui::Context;

use crate::editor::graph_canvas_panel::GraphCanvasPanel;
use crate::editor::panel::BlueprintEditorPanel;

/// How often the running games are asked.
const POLL: Duration = Duration::from_millis(100);

type Inbox = Arc<Mutex<Vec<(u64, Result<Reply, String>)>>>;

/// What a canvas shows while a game is stopped in its class.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanvasDebug {
    /// The object whose script is stopped.
    pub object: String,
    /// The node about to run, when the game knows it.
    pub node: Option<String>,
    pub node_title: String,
    /// The values wired into that node, by pin.
    pub inputs: Vec<(String, String)>,
    pub variables: Vec<(String, String)>,
}

/// The panel's side of the debugger.
#[derive(Default)]
pub struct Debugging {
    /// The class told to the registry.
    class: Option<String>,
    /// The object being debugged; `None` for every object of the class.
    pub object: Option<String>,
    /// The class's objects in the running games.
    pub objects: Vec<String>,
    /// The game stopped in this class, and where.
    pub stop: Option<(u64, Stop)>,
    replies: BTreeMap<u64, Reply>,
    /// Games asked and not yet heard from.
    asked: HashSet<u64>,
    inbox: Inbox,
    /// The step chosen on the toolbar.
    step: Option<Step>,
    /// A step on its way to its game.
    command: Option<(u64, Command)>,
}

impl Debugging {
    pub fn breakpoint_count(&self) -> usize {
        self.class
            .as_deref()
            .and_then(|class| {
                script_debug::classes()
                    .into_iter()
                    .find(|wanted| wanted.class == class)
            })
            .map_or(0, |wanted| wanted.nodes.len())
    }

    /// Go on from the stop.
    pub fn step(&mut self, step: Step) {
        self.step = Some(step);
    }
}

impl Drop for Debugging {
    fn drop(&mut self) {
        let Some(class) = &self.class else {
            return;
        };
        script_debug::forget_class(class);
        // Nothing asks the games for this class from here on: tell them now,
        // or they would keep stopping at its breakpoints.
        let request = Request {
            classes: script_debug::classes(),
            command: None,
        };
        let Ok(request) = serde_json::to_value(request) else {
            return;
        };
        for game in game_line::all_games() {
            game_line::ask(game.id, QUESTION, request.clone(), |_| {});
        }
    }
}

impl GraphCanvasPanel {
    pub fn toggle_breakpoint(&mut self, node_id: String, cx: &mut Context<Self>) {
        if !self.breakpoints.remove(&node_id) {
            self.breakpoints.insert(node_id);
        }
        cx.notify();
    }

    /// Go on from the stop; the panel takes it at its next look.
    pub fn debug_step(&mut self, step: Step, cx: &mut Context<Self>) {
        self.debug_step = Some(step);
        cx.notify();
    }
}

impl BlueprintEditorPanel {
    /// Keep the running games and the graph in step for as long as the panel
    /// lives.
    pub(crate) fn watch_debugger(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(POLL).await;
            if this
                .update(cx, |panel, cx| panel.poll_debugger(cx))
                .is_err()
            {
                break;
            }
        })
        .detach();
    }

    fn poll_debugger(&mut self, cx: &mut Context<Self>) {
        let class = self
            .current_class_path
            .as_deref()
            .and_then(crate::features::class_dirs::class_name_of);
        if self.debugger.class != class {
            if let Some(old) = self.debugger.class.take() {
                script_debug::forget_class(&old);
            }
            self.debugger.class = class.clone();
            self.debugger.object = None;
        }
        let Some(class) = class else {
            return;
        };

        let mut nodes = BTreeSet::new();
        let mut step = self.debugger.step.take();
        for (_, canvas) in self.graph_panels.clone() {
            canvas.update(cx, |canvas, _| {
                nodes.extend(canvas.breakpoints.iter().cloned());
                step = canvas.debug_step.take().or(step);
            });
        }
        script_debug::set_class(ClassNodes {
            class: class.clone(),
            nodes: nodes.into_iter().collect(),
            object: self.debugger.object.clone(),
        });
        if let (Some(step), Some((game, stop))) = (step, &self.debugger.stop) {
            let command = Command {
                serial: stop.serial,
                step,
            };
            self.debugger.command = Some((*game, command));
        }

        let games: Vec<u64> = game_line::all_games().iter().map(|game| game.id).collect();
        let heard = std::mem::take(
            &mut *self
                .debugger
                .inbox
                .lock()
                .unwrap_or_else(|p| p.into_inner()),
        );
        for (game, answer) in heard {
            self.debugger.asked.remove(&game);
            match answer {
                Ok(reply) => {
                    self.debugger.replies.insert(game, reply);
                }
                // A game built without the debugger, or one that ended.
                Err(error) => tracing::debug!("Debugger: {error}"),
            }
        }
        self.debugger.replies.retain(|game, _| games.contains(game));
        self.debugger.asked.retain(|game| games.contains(game));

        for game in games {
            if !self.debugger.asked.insert(game) {
                continue;
            }
            let command = self
                .debugger
                .command
                .filter(|(to, _)| *to == game)
                .map(|(_, command)| command);
            if command.is_some() {
                self.debugger.command = None;
            }
            let request = Request {
                classes: script_debug::classes(),
                command,
            };
            let Ok(request) = serde_json::to_value(request) else {
                continue;
            };
            let inbox = Arc::clone(&self.debugger.inbox);
            game_line::ask(game, QUESTION, request, move |answer| {
                let reply = answer.and_then(|value| {
                    serde_json::from_value::<Reply>(value).map_err(|error| error.to_string())
                });
                inbox
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push((game, reply));
            });
        }
        self.show_debugger(&class, cx);
    }

    /// Bring the panel and its canvases up to what the games last said.
    fn show_debugger(&mut self, class: &str, cx: &mut Context<Self>) {
        let objects: BTreeSet<String> = self
            .debugger
            .replies
            .values()
            .flat_map(|reply| &reply.objects)
            .filter(|object| object.class == class)
            .map(|object| object.id.clone())
            .collect();
        let objects: Vec<String> = objects.into_iter().collect();
        let stop = self.debugger.replies.iter().find_map(|(game, reply)| {
            let stop = reply.stop.as_ref()?;
            (stop.object.class == class).then(|| (*game, stop.clone()))
        });
        let objects_changed = objects != self.debugger.objects;
        let stop_changed = stop != self.debugger.stop;
        self.debugger.objects = objects;
        if !stop_changed {
            // A tab opened while the game is stopped shows the stop too.
            if let Some((_, stop)) = &self.debugger.stop {
                for (_, canvas) in self.graph_panels.clone() {
                    canvas.update(cx, |canvas, cx| {
                        if canvas.debug.is_none() {
                            canvas.debug = Some(canvas_debug(canvas, stop, cx));
                            cx.notify();
                        }
                    });
                }
            }
            if objects_changed {
                cx.notify();
            }
            return;
        }
        self.debugger.stop = stop.clone();
        let node = stop
            .as_ref()
            .and_then(|(_, stop)| stop.frames.last()?.node.clone());
        for (_, canvas) in self.graph_panels.clone() {
            canvas.update(cx, |canvas, cx| {
                canvas.debug = stop
                    .as_ref()
                    .map(|(_, stop)| canvas_debug(canvas, stop, cx));
                if let Some(node) = &node {
                    if canvas.graph(cx).nodes.contains_key(node) {
                        canvas.animate_pan_to_node(node, cx);
                    }
                }
                cx.notify();
            });
        }
        self.set_running_nodes(node, cx);
        cx.notify();
    }
}

fn canvas_debug(canvas: &GraphCanvasPanel, stop: &Stop, cx: &gpui::App) -> CanvasDebug {
    let node = stop.frames.last().and_then(|frame| frame.node.clone());
    let graph = canvas.graph(cx);
    let value = |source: &str, pin: &str| {
        stop.pins
            .iter()
            .find(|it| it.node == source && it.pin == pin)
            .map(|it| it.value.clone())
    };
    let inputs = node
        .as_deref()
        .map(|node| {
            graph
                .connections
                .iter()
                .filter(|wire| wire.target_node == node)
                .filter_map(|wire| {
                    let value = value(&wire.source_node, &wire.source_pin)?;
                    Some((wire.target_pin.clone(), value))
                })
                .collect()
        })
        .unwrap_or_default();
    let node_title = node
        .as_deref()
        .and_then(|node| {
            let scene = canvas.canvas.read(cx).scene();
            scene.node(node).map(|it| it.presentation.title.clone())
        })
        .or_else(|| stop.frames.last().map(|frame| frame.function.clone()))
        .unwrap_or_default();
    CanvasDebug {
        object: stop.object.id.clone(),
        node,
        node_title,
        inputs,
        variables: stop.variables.clone(),
    }
}
