//! Blueprint debugger: breakpoints on graph nodes, stopping and stepping in a
//! running game, the values where it stopped, and highlighting the nodes that
//! run while the game plays.
//!
//! Each canvas holds its breakpoints. The panel tells them to the editor's
//! debugger registry (`engine_backend::services::script_debug`), which a
//! starting game is given before its first frame, and asks every running
//! game, in the editor or in a process of its own, where it is. While a game
//! is stopped in this class, every canvas of the class shows the stop
//! ([`CanvasDebug`]) and takes the next step.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use engine_backend::services::game_line;
use engine_backend::services::script_debug::{
    self, ClassNodes, Command, Reply, Request, Step, Stop, QUESTION,
};
use gpui::Context;

use crate::editor::graph_canvas_panel::GraphCanvasPanel;
use crate::editor::panel::BlueprintEditorPanel;

mod tool;

pub(crate) use tool::{is_call, Breakpoint, Breakpoints, DebugView, StopDetail, WiredInput};

/// How often the running games are asked.
const POLL: Duration = Duration::from_millis(100);

/// How long a node stays highlighted after a game last said it ran, so that one
/// that runs once can be seen and one that runs every frame does not flicker.
const LIT: Duration = Duration::from_millis(500);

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
    /// The serial of the last stop each game was told to leave, so that one
    /// stop is left once: a second step would be lost, or replace the first.
    sent: BTreeMap<u64, u64>,
    /// When each highlighted node was last said to have run.
    lit: BTreeMap<String, Instant>,
    /// The nodes the canvases were last told to highlight.
    shown: BTreeSet<String>,
    /// How many breakpoints the canvases hold.
    marked: usize,
    /// Those inside macros, as compiled.
    inlined: tool::Inlined,
    /// Where the stop is, as the graphs name it.
    place: Option<tool::Place>,
}

impl Debugging {
    pub fn breakpoint_count(&self) -> usize {
        self.marked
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

    pub(crate) fn poll_debugger(&mut self, cx: &mut Context<Self>) {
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
            self.debugger.lit.clear();
        }
        let Some(class) = class else {
            self.debugger.marked = 0;
            return;
        };

        let mut step = self.debugger.step.take();
        // Watching runs every object of the class interpreted, so only for a graph on screen.
        let mut watch = false;
        for (_, canvas) in self.graph_panels.clone() {
            canvas.update(cx, |canvas, _| {
                watch |= self.editor_shown && canvas.tab_shown;
                step = canvas.debug_step.take().or(step);
            });
        }
        let nodes = self.compiled_breakpoints(cx);
        script_debug::set_class(ClassNodes {
            class: class.clone(),
            nodes: nodes.into_iter().collect(),
            object: self.debugger.object.clone(),
            watch,
        });
        if let (Some(step), Some((game, stop))) = (step, &self.debugger.stop) {
            let (game, serial) = (*game, stop.serial);
            if self.debugger.sent.get(&game) != Some(&serial) {
                self.debugger.sent.insert(game, serial);
                self.debugger.command = Some((game, Command { serial, step }));
            }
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
                Ok(mut reply) => {
                    script_debug::record_ran(std::mem::take(&mut reply.ran));
                    self.debugger.replies.insert(game, reply);
                }
                // A game built without the debugger, or one that ended.
                Err(error) => tracing::debug!("Debugger: {error}"),
            }
        }
        // A step for a game that ended has nowhere to go.
        let replies = &self.debugger.replies;
        self.debugger.command = self
            .debugger
            .command
            .filter(|(game, _)| games.contains(game) || !replies.contains_key(game));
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
        self.show_running(&class, cx);
    }

    /// Highlight the node a game is stopped at, or else those that just ran.
    fn show_running(&mut self, class: &str, cx: &mut Context<Self>) {
        let now = Instant::now();
        let ran = script_debug::take_ran(class);
        let lit = &mut self.debugger.lit;
        lit.extend(ran.into_iter().map(|node| (node, now)));
        lit.retain(|_, at| now.duration_since(*at) < LIT);
        let shown: BTreeSet<String> = match &self.debugger.stop {
            Some(_) => self
                .debugger
                .place
                .iter()
                .map(|place| place.node().to_owned())
                .collect(),
            None => lit.keys().cloned().collect(),
        };
        if shown != self.debugger.shown {
            self.set_running_nodes(&shown, cx);
            self.debugger.shown = shown;
        }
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
                let place = self.debugger.place.clone();
                for (_, canvas) in self.graph_panels.clone() {
                    canvas.update(cx, |canvas, cx| {
                        if canvas.debug.is_none() {
                            canvas.debug = Some(canvas_debug(canvas, stop, place.as_ref(), cx));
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
        let place = stop
            .as_ref()
            .and_then(|(_, stop)| self.stop_place(stop, cx));
        self.debugger.place = place.clone();
        for (_, canvas) in self.graph_panels.clone() {
            canvas.update(cx, |canvas, cx| {
                canvas.debug = stop
                    .as_ref()
                    .map(|(_, stop)| canvas_debug(canvas, stop, place.as_ref(), cx));
                if let Some(node) = place.as_ref().and_then(|place| place.node_on(&canvas.id)) {
                    if canvas.graph(cx).nodes.contains_key(node) {
                        canvas.animate_pan_to_node(node, cx);
                    }
                }
                cx.notify();
            });
        }
        cx.notify();
    }
}

fn canvas_debug(
    canvas: &GraphCanvasPanel,
    stop: &Stop,
    place: Option<&tool::Place>,
    cx: &gpui::App,
) -> CanvasDebug {
    let node = place
        .and_then(|place| place.node_on(&canvas.id))
        .map(str::to_owned);
    // The values of a macro's nodes are under the ids of its call.
    let prefix = place
        .filter(|place| node.as_deref() == Some(place.node()))
        .map_or("", tool::Place::prefix);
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
                    let source = format!("{prefix}{}", wire.source_node);
                    let value = value(&source, &wire.source_pin)?;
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

#[cfg(test)]
mod tests {
    // Named one by one: a glob would bring in gpui's own `test` attribute.
    use super::CanvasDebug;
    use crate::editor::panel::BlueprintEditorPanel;
    use crate::features::macros::operations::pin_instance;
    use engine_backend::services::script_debug::{
        self, Command, Frame, Object, Pin, Reply, Step, Stop,
    };
    use gpui::AppContext as _;

    /// An editor in a window, with `source.value` wired into the node `p`.
    fn open(
        cx: &mut gpui::TestAppContext,
    ) -> (
        gpui::Entity<BlueprintEditorPanel>,
        &mut gpui::VisualTestContext,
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
        panel.update(cx, |panel, cx| {
            let canvas = panel.active_canvas().expect("a graph").clone();
            canvas.update(cx, |canvas, cx| {
                let at = graphy::Position::new(0.0, 0.0);
                let number = || graphy::DataType::typed("i64");
                let mut source = graphy::NodeInstance::new("source", "get_count", at);
                source
                    .outputs
                    .push(pin_instance("value", "", number(), graphy::PinType::Output));
                let mut target = graphy::NodeInstance::new("p", "print", at);
                target
                    .inputs
                    .push(pin_instance("value", "", number(), graphy::PinType::Input));
                let wire = graphy::Connection::data("source", "value", "p", "value");
                let commands = vec![
                    graphy::GraphCommand::AddNode(source),
                    graphy::GraphCommand::AddNode(target),
                    graphy::GraphCommand::Connect(wire),
                ];
                canvas.apply("Paste", commands, cx).unwrap();
            });
        });
        cx.run_until_parked();
        (panel, cx)
    }

    fn stopped_at_p() -> Reply {
        let object = Object {
            id: "door-1".into(),
            class: "DebugDoor".into(),
        };
        Reply {
            objects: vec![object.clone()],
            stop: Some(Stop {
                serial: 4,
                object,
                frames: vec![Frame {
                    function: "begin_play".into(),
                    node: Some("p".into()),
                }],
                pins: vec![Pin {
                    node: "source".into(),
                    pin: "value".into(),
                    value: "7".into(),
                }],
                variables: vec![("count".into(), "3".into())],
            }),
            ran: Vec::new(),
        }
    }

    #[gpui::test]
    fn a_stop_shows_the_nodes_inputs_and_the_variables_until_the_game_goes_on(
        cx: &mut gpui::TestAppContext,
    ) {
        let (panel, cx) = open(cx);
        let shown = |cx: &gpui::VisualTestContext| -> Option<CanvasDebug> {
            panel.read_with(cx, |panel, cx| {
                panel
                    .active_canvas()
                    .expect("a graph")
                    .read(cx)
                    .debug
                    .clone()
            })
        };
        panel.update(cx, |panel, cx| {
            panel.debugger.replies.insert(1, stopped_at_p());
            panel.show_debugger("DebugDoor", cx);
            assert_eq!(panel.debugger.objects, ["door-1"]);
        });
        let debug = shown(cx).expect("the stop");
        assert_eq!(debug.object, "door-1");
        assert_eq!(debug.node.as_deref(), Some("p"));
        assert_eq!(debug.inputs, [("value".to_owned(), "7".to_owned())]);
        assert_eq!(debug.variables, [("count".to_owned(), "3".to_owned())]);

        panel.update(cx, |panel, cx| {
            panel.debugger.replies.clear();
            panel.show_debugger("DebugDoor", cx);
        });
        assert_eq!(shown(cx), None);
    }

    #[gpui::test]
    fn the_nodes_that_ran_are_highlighted(cx: &mut gpui::TestAppContext) {
        let (panel, cx) = open(cx);
        let running = |cx: &gpui::VisualTestContext| {
            panel.read_with(cx, |panel, cx| {
                let canvas = panel.active_canvas().expect("a graph").read(cx);
                let data = canvas.profile_data.read().expect("not poisoned");
                data.running.clone()
            })
        };
        panel.update(cx, |panel, cx| {
            script_debug::set_class(script_debug::ClassNodes {
                class: "RunningDoor".into(),
                watch: true,
                ..Default::default()
            });
            script_debug::record_ran(vec![script_debug::Ran {
                class: "RunningDoor".into(),
                nodes: vec!["p".into()],
            }]);
            panel.show_running("RunningDoor", cx);
        });
        assert!(running(cx).contains("p"));
        script_debug::forget_class("RunningDoor");
    }

    #[gpui::test]
    fn the_class_is_watched_only_while_its_graph_is_on_screen(cx: &mut gpui::TestAppContext) {
        use ui::dock::Panel as _;
        let (panel, cx) = open(cx);
        let watched = |cx: &mut gpui::VisualTestContext| {
            panel.update(cx, |panel, cx| panel.poll_debugger(cx));
            script_debug::classes()
                .into_iter()
                .find(|class| class.class == "WatchedDoor")
                .expect("the open class")
                .watch
        };
        panel.update(cx, |panel, _| {
            panel.current_class_path = Some("WatchedDoor.class".into());
        });
        assert!(watched(cx));

        // Play opens the Game tab over the editor's.
        panel.update_in(cx, |panel, window, cx| panel.set_active(false, window, cx));
        assert!(!watched(cx));
        panel.update_in(cx, |panel, window, cx| panel.set_active(true, window, cx));
        assert!(watched(cx));

        // The viewport tab in front of the graph.
        panel.update_in(cx, |panel, window, cx| {
            let viewport = panel
                .viewport_panel
                .as_ref()
                .expect("a viewport")
                .entity_id();
            let dock = panel.workspace.as_ref().expect("a workspace").read(cx);
            for (_, tabs) in dock.dock_area().clone().read(cx).tab_panels(cx) {
                tabs.update(cx, |tabs, cx| {
                    if let Some(index) = tabs.index_of_panel_by_entity_id(viewport) {
                        tabs.set_active_tab(index, window, cx);
                    }
                });
            }
        });
        cx.run_until_parked();
        assert!(!watched(cx));
    }

    #[gpui::test]
    fn breakpoints_and_steps_from_the_canvas_reach_the_debugger(cx: &mut gpui::TestAppContext) {
        let (panel, cx) = open(cx);
        let wanted = || {
            script_debug::classes()
                .into_iter()
                .find(|class| class.class == "DebugDoor")
                .map(|class| class.nodes)
        };
        panel.update(cx, |panel, cx| {
            panel.current_class_path = Some("DebugDoor.class".into());
            let canvas = panel.active_canvas().expect("a graph").clone();
            canvas.update(cx, |canvas, cx| canvas.toggle_breakpoint("p".into(), cx));
            panel.poll_debugger(cx);
            assert_eq!(wanted(), Some(vec!["p".to_owned()]));
            assert_eq!(panel.debugger.breakpoint_count(), 1);

            // Step over, from the canvas, while a game is stopped here.
            panel.debugger.stop = stopped_at_p().stop.map(|stop| (1, stop));
            canvas.update(cx, |canvas, cx| canvas.debug_step(Step::Over, cx));
            panel.poll_debugger(cx);
            let step = Command {
                serial: 4,
                step: Step::Over,
            };
            assert_eq!(panel.debugger.command, Some((1, step)));

            canvas.update(cx, |canvas, cx| canvas.toggle_breakpoint("p".into(), cx));
            panel.poll_debugger(cx);
            assert_eq!(panel.debugger.breakpoint_count(), 0);
        });
    }
}
