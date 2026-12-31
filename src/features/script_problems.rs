//! Script problems from Play-in-Editor on the graph (Pulsar-Native#854,
//! #868).
//!
//! The editor publishes the running game's script problems on the host bus
//! (`pulsar_events::publish_script_problem`), each naming the class,
//! function and, from the module's debug info, the graph node. A problem
//! for the class open in this editor selects that node and is listed with
//! the validation problems.

use gpui::Context;
use plugin_editor_api::pulsar_events::{self, ScriptProblem, ScriptProblemsEvent};

use crate::editor::panel::BlueprintEditorPanel;

/// How long a burst of problems is collected before the panel takes it.
const BURST: std::time::Duration = std::time::Duration::from_millis(250);

/// Prefix of the entries this adds to `validation_problems`.
const PREFIX: &str = "Play: ";

impl BlueprintEditorPanel {
    /// Follow script problems for as long as the panel lives.
    pub(crate) fn watch_script_problems(cx: &mut Context<Self>) {
        let (inbox, events) = smol::channel::unbounded::<ScriptProblemsEvent>();
        let subscription = pulsar_events::subscribe_script_problems(move |event| {
            let _ = inbox.try_send(event.clone());
        });
        cx.spawn(async move |this, cx| {
            let _subscription = subscription;
            while let Ok(first) = events.recv().await {
                cx.background_executor().timer(BURST).await;
                let mut burst = vec![first];
                while let Ok(event) = events.try_recv() {
                    burst.push(event);
                }
                if this
                    .update(cx, |panel, cx| panel.apply_script_problems(burst, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn is_open_class(&self, problem: &ScriptProblem) -> bool {
        let Some(class_path) = &self.current_class_path else {
            return false;
        };
        if let Some(path) = &problem.path {
            return path.starts_with(class_path);
        }
        let name = crate::features::class_dirs::class_name_of(class_path);
        name.is_some()
            && problem
                .class
                .as_deref()
                .map(crate::features::class_dirs::strip_class_ext)
                == name.as_deref()
    }

    fn apply_script_problems(&mut self, events: Vec<ScriptProblemsEvent>, cx: &mut Context<Self>) {
        let mut changed = false;
        for event in events {
            match event {
                ScriptProblemsEvent::Cleared => {
                    self.validation_problems.retain(|p| !p.starts_with(PREFIX));
                    changed = true;
                }
                ScriptProblemsEvent::Reported(problem) if self.is_open_class(&problem) => {
                    let line = format!("{PREFIX}{}", problem.summary());
                    if !self.validation_problems.contains(&line) {
                        self.validation_problems.push(line);
                    }
                    if let (Some(node), Some(canvas)) =
                        (problem.node.clone(), self.active_canvas().cloned())
                    {
                        canvas.update(cx, |canvas, cx| {
                            if canvas.graph(cx).nodes.contains_key(&node) {
                                canvas.canvas.update(cx, |c, cx| c.select_nodes([node], cx));
                            }
                            cx.notify();
                        });
                    }
                    changed = true;
                }
                ScriptProblemsEvent::Reported(_) => {}
            }
        }
        if changed {
            cx.notify();
        }
    }
}
