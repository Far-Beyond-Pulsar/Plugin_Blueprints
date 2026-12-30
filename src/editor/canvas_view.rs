//! The per-tab canvas view: mounts the shared Graphy canvas and layers the
//! Blueprint-only chrome over it (menus, quick palette, comment title editor,
//! macro pin editor, breakpoint badges, debug HUD).

use gpui::prelude::*;
use gpui::*;

use crate::editor::graph_canvas_panel::GraphCanvasPanel;

impl GraphCanvasPanel {
    // Shown as a top-right overlay when the active tab is a local macro.
    // Lets the user add and remove interface pins (inputs / outputs) and reflects
    // changes immediately in the Macro Entry / Exit nodes and all instances.

    pub(crate) fn render_macro_pin_editor(
        canvas: &GraphCanvasPanel,
        cx: &mut Context<GraphCanvasPanel>,
    ) -> AnyElement {
        use ui::{h_flex, v_flex, ActiveTheme};

        // Only show when we're inside a macro graph tab.
        if canvas.is_main {
            return div().into_any_element();
        }
        let macro_id = canvas.id.clone();

        // subgraphs live on the shared panel
        let subgraphs = canvas
            .panel
            .upgrade()
            .map(|p| p.read(cx).subgraphs.clone())
            .unwrap_or_default();
        let macro_def = match subgraphs.iter().find(|m| m.id == macro_id) {
            Some(m) => m.clone(),
            None => return div().into_any_element(),
        };

        // UI inputs for pin name / type also live on the shared panel
        let (name_input_opt, type_dd_opt) = canvas
            .panel
            .upgrade()
            .map(|p| {
                let r = p.read(cx);
                (
                    r.variable_name_input.clone(),
                    r.variable_type_dropdown.clone(),
                )
            })
            .unzip();
        let (Some(name_input_shared), Some(type_dd_shared)) = (name_input_opt, type_dd_opt) else {
            return div().into_any_element();
        };

        let pe = cx.entity().clone();
        let mid = macro_id.clone();

        // ── Add-pin form (shown when macro_pin_add_mode is Some) ──────────────
        let add_form = if let Some(is_input) = canvas.macro_pin_add_mode {
            let pe_submit = pe.clone();
            let pe_cancel = pe.clone();
            let mid2 = mid.clone();
            let name_input = name_input_shared.clone();
            let type_dd = type_dd_shared.clone();
            let pin_heading = if is_input {
                rust_i18n::t!("Blueprint.Canvas.AddInputPin").to_string()
            } else {
                rust_i18n::t!("Blueprint.Canvas.AddOutputPin").to_string()
            };

            h_flex()
                .gap(px(6.0))
                .items_center()
                .px(px(8.0))
                .py(px(4.0))
                .bg(cx.theme().muted.opacity(0.4))
                .rounded(px(4.0))
                .child(
                    div()
                        .text_size(px(10.0))
                        .text_color(cx.theme().muted_foreground)
                        .child(pin_heading),
                )
                .child(
                    div()
                        .w(px(110.0))
                        .h(px(24.0))
                        .child(ui::input::TextInput::new(&name_input)),
                )
                .child(
                    div()
                        .w(px(90.0))
                        .h(px(24.0))
                        .child(ui::dropdown::Dropdown::new(&type_dd)),
                )
                // Confirm
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(3.0))
                        .text_size(px(10.0))
                        .rounded(px(3.0))
                        .bg(gpui::rgba(0x1A4A1AFF))
                        .text_color(gpui::rgba(0x88FF88FF))
                        .cursor_pointer()
                        .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                            pe_submit.update(cx, |canvas, cx| {
                                let name = canvas
                                    .panel
                                    .upgrade()
                                    .map(|p| {
                                        p.read(cx).variable_name_input.read(cx).text().to_string()
                                    })
                                    .unwrap_or_default()
                                    .trim()
                                    .to_string();
                                let type_str = canvas
                                    .panel
                                    .upgrade()
                                    .and_then(|p| {
                                        p.read(cx)
                                            .variable_type_dropdown
                                            .read(cx)
                                            .selected_value()
                                            .map(|v| v.to_string())
                                    })
                                    .unwrap_or_else(|| "f32".to_string());
                                if !name.is_empty() {
                                    if let Some(p) = canvas.panel.upgrade() {
                                        p.update(cx, |panel, cx| {
                                            panel.add_macro_pin(&mid2, name, type_str, is_input, cx)
                                        });
                                    }
                                }
                                canvas.macro_pin_add_mode = None;
                                cx.notify();
                            });
                        })
                        .child(rust_i18n::t!("Blueprint.Canvas.ConfirmAdd").to_string()),
                )
                // Cancel
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(3.0))
                        .text_size(px(10.0))
                        .rounded(px(3.0))
                        .bg(cx.theme().muted.opacity(0.3))
                        .text_color(cx.theme().muted_foreground)
                        .cursor_pointer()
                        .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                            pe_cancel.update(cx, |canvas, cx| {
                                canvas.macro_pin_add_mode = None;
                                cx.notify();
                            });
                        })
                        .child("✕"),
                )
                .into_any_element()
        } else {
            div().into_any_element()
        };

        // ── Pin list ──────────────────────────────────────────────────────────
        let inputs_col = {
            let pe_add = pe.clone();
            let mut col = v_flex().gap(px(3.0)).min_w(px(140.0)).child(
                h_flex()
                    .gap(px(4.0))
                    .items_center()
                    .child(
                        div()
                            .text_size(px(10.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(cx.theme().success)
                            .child(rust_i18n::t!("Blueprint.Canvas.InputsHeading").to_string()),
                    )
                    .child(
                        div()
                            .px(px(6.0))
                            .py(px(2.0))
                            .text_size(px(9.0))
                            .rounded(px(3.0))
                            .bg(cx.theme().success.opacity(0.15))
                            .text_color(cx.theme().success)
                            .cursor_pointer()
                            .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                                pe_add.update(cx, |canvas, cx| {
                                    canvas.macro_pin_add_mode = Some(true);
                                    if let Some(p) = canvas.panel.upgrade() {
                                        p.update(cx, |panel, cx| {
                                            panel.start_creating_variable(window, cx)
                                        });
                                    };
                                    cx.notify();
                                });
                            })
                            .child(rust_i18n::t!("Blueprint.Canvas.Add").to_string()),
                    ),
            );
            for pin in &macro_def.interface.inputs {
                let pe2 = pe.clone();
                let mid2 = mid.clone();
                let pin_id = pin.id.clone();
                let pin_name = pin.name.clone();
                let type_label = format!("{:?}", pin.data_type)
                    .split('(')
                    .next()
                    .unwrap_or("?")
                    .to_string();
                col = col.child(
                    h_flex()
                        .gap(px(4.0))
                        .items_center()
                        .px(px(4.0))
                        .py(px(2.0))
                        .rounded(px(3.0))
                        .bg(cx.theme().muted.opacity(0.2))
                        .child(
                            div()
                                .text_size(px(10.0))
                                .text_color(cx.theme().foreground)
                                .child(pin_name),
                        )
                        .child(
                            div()
                                .text_size(px(9.0))
                                .text_color(cx.theme().muted_foreground)
                                .child(format!(":{}", type_label)),
                        )
                        .child(div().flex_1())
                        .child(
                            div()
                                .w(px(14.0))
                                .h(px(14.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(9.0))
                                .text_color(cx.theme().muted_foreground)
                                .cursor_pointer()
                                .hover(|s| s.text_color(gpui::rgba(0xFF6666FF)))
                                .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                                    pe2.update(cx, |canvas, cx| {
                                        if let Some(p) = canvas.panel.upgrade() {
                                            p.update(cx, |panel, cx| {
                                                panel.remove_macro_pin(&mid2, &pin_id, true, cx)
                                            });
                                        }
                                    });
                                })
                                .child("✕"),
                        ),
                );
            }
            col
        };

        let outputs_col = {
            let pe_add = pe.clone();
            let mut col = v_flex().gap(px(3.0)).min_w(px(140.0)).child(
                h_flex()
                    .gap(px(4.0))
                    .items_center()
                    .child(
                        div()
                            .text_size(px(10.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(cx.theme().warning)
                            .child(rust_i18n::t!("Blueprint.Canvas.OutputsHeading").to_string()),
                    )
                    .child(
                        div()
                            .px(px(6.0))
                            .py(px(2.0))
                            .text_size(px(9.0))
                            .rounded(px(3.0))
                            .bg(cx.theme().warning.opacity(0.15))
                            .text_color(cx.theme().warning)
                            .cursor_pointer()
                            .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                                pe_add.update(cx, |canvas, cx| {
                                    canvas.macro_pin_add_mode = Some(false);
                                    if let Some(p) = canvas.panel.upgrade() {
                                        p.update(cx, |panel, cx| {
                                            panel.start_creating_variable(window, cx)
                                        });
                                    };
                                    cx.notify();
                                });
                            })
                            .child(rust_i18n::t!("Blueprint.Canvas.Add").to_string()),
                    ),
            );
            for pin in &macro_def.interface.outputs {
                let pe2 = pe.clone();
                let mid2 = mid.clone();
                let pin_id = pin.id.clone();
                let pin_name = pin.name.clone();
                let type_label = format!("{:?}", pin.data_type)
                    .split('(')
                    .next()
                    .unwrap_or("?")
                    .to_string();
                col = col.child(
                    h_flex()
                        .gap(px(4.0))
                        .items_center()
                        .px(px(4.0))
                        .py(px(2.0))
                        .rounded(px(3.0))
                        .bg(cx.theme().muted.opacity(0.2))
                        .child(
                            div()
                                .text_size(px(10.0))
                                .text_color(cx.theme().foreground)
                                .child(pin_name),
                        )
                        .child(
                            div()
                                .text_size(px(9.0))
                                .text_color(cx.theme().muted_foreground)
                                .child(format!(":{}", type_label)),
                        )
                        .child(div().flex_1())
                        .child(
                            div()
                                .w(px(14.0))
                                .h(px(14.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(9.0))
                                .text_color(cx.theme().muted_foreground)
                                .cursor_pointer()
                                .hover(|s| s.text_color(gpui::rgba(0xFF6666FF)))
                                .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                                    pe2.update(cx, |canvas, cx| {
                                        if let Some(p) = canvas.panel.upgrade() {
                                            p.update(cx, |panel, cx| {
                                                panel.remove_macro_pin(&mid2, &pin_id, false, cx)
                                            });
                                        }
                                    });
                                })
                                .child("✕"),
                        ),
                );
            }
            col
        };

        // ── Outer panel (top-right of canvas) ─────────────────────────────────
        div()
            .absolute()
            .top(px(8.0))
            .right(px(8.0))
            .child(
                v_flex()
                    .occlude()
                    .gap(px(6.0))
                    .p(px(10.0))
                    .bg(cx.theme().popover.opacity(0.95))
                    .border_1()
                    .border_color(gpui::rgba(0x9B59B644))
                    .shadow_lg()
                    .rounded(px(8.0))
                    .child(
                        h_flex()
                            .gap(px(6.0))
                            .items_center()
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(gpui::rgba(0xC084FCFF))
                                    .child(
                                        rust_i18n::t!("Blueprint.Canvas.MacroInterface")
                                            .to_string(),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!("— {}", macro_def.name)),
                            ),
                    )
                    .child(add_form)
                    .child(
                        h_flex()
                            .gap(px(16.0))
                            .items_start()
                            .child(inputs_col)
                            .child(
                                div()
                                    .w(px(1.0))
                                    .self_stretch()
                                    .bg(cx.theme().border.opacity(0.4)),
                            )
                            .child(outputs_col),
                    ),
            )
            .into_any_element()
    }

    // Shown at the bottom-centre of the graph canvas while a game is stopped in
    // this class: where, the values there, and the ways to go on.

    pub(crate) fn render_debug_hud(
        canvas: &GraphCanvasPanel,
        cx: &mut Context<GraphCanvasPanel>,
    ) -> AnyElement {
        use engine_backend::services::script_debug::Step;
        use ui::button::{Button, ButtonVariants as _};
        use ui::{h_flex, v_flex, ActiveTheme, Sizable as _};

        let Some(debug) = canvas.debug.clone() else {
            return div().into_any_element();
        };
        let muted = cx.theme().muted_foreground;
        let foreground = cx.theme().popover_foreground;
        let values = |title: String, values: &[(String, String)]| {
            v_flex()
                .gap(px(3.0))
                .child(div().text_size(px(10.0)).text_color(muted).child(title))
                .children(values.iter().take(8).map(|(name, value)| {
                    h_flex()
                        .gap(px(8.0))
                        .text_size(px(11.0))
                        .child(div().w(px(120.0)).text_color(muted).child(name.clone()))
                        .child(div().text_color(foreground).child(value.clone()))
                }))
        };
        let steps = [
            (
                "debug-continue",
                Step::Continue,
                rust_i18n::t!("Blueprint.Debug.Continue"),
            ),
            (
                "debug-over",
                Step::Over,
                rust_i18n::t!("Blueprint.Debug.StepOver"),
            ),
            (
                "debug-into",
                Step::Into,
                rust_i18n::t!("Blueprint.Debug.StepInto"),
            ),
            (
                "debug-out",
                Step::Out,
                rust_i18n::t!("Blueprint.Debug.StepOut"),
            ),
        ];
        let buttons = steps.map(|(id, step, label)| {
            Button::new(id)
                .ghost()
                .small()
                .label(label.to_string())
                .on_click(cx.listener(move |canvas, _, _, cx| canvas.debug_step(step, cx)))
        });

        div()
            .absolute()
            .bottom(px(16.0))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                v_flex()
                    .occlude()
                    .w(px(520.0))
                    .px(px(12.0))
                    .py(px(8.0))
                    .gap(px(8.0))
                    .bg(cx.theme().popover.opacity(0.96))
                    .border_1()
                    .border_color(cx.theme().danger)
                    .shadow_xl()
                    .rounded(px(8.0))
                    .child(
                        h_flex()
                            .justify_between()
                            .text_size(px(12.0))
                            .child(div().text_color(foreground).child(debug.node_title.clone()))
                            .child(
                                div().text_color(muted).child(
                                    rust_i18n::t!("Blueprint.Debug.Paused", object = debug.object)
                                        .to_string(),
                                ),
                            ),
                    )
                    .when(!debug.inputs.is_empty(), |el| {
                        el.child(values(
                            rust_i18n::t!("Blueprint.Debug.Inputs").to_string(),
                            &debug.inputs,
                        ))
                    })
                    .when(!debug.variables.is_empty(), |el| {
                        el.child(values(
                            rust_i18n::t!("Blueprint.Debug.Variables").to_string(),
                            &debug.variables,
                        ))
                    })
                    .child(h_flex().gap(px(4.0)).children(buttons)),
            )
            .into_any_element()
    }
}
