//! Blueprint editor toolbar.
//!
//! Keep the primary row focused on actions used while editing. Less frequent
//! graph and compile settings live in the same overflow menu at every width.

use gpui::prelude::FluentBuilder as _;
use gpui::*;
use ui::{
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::DropdownMenu as _,
    ActiveTheme, Disableable, Icon, IconName, Sizable as _,
};

use crate::core::types::CompilationState;
use crate::editor::panel::BlueprintEditorPanel;

pub struct ToolbarRenderer;

impl ToolbarRenderer {
    pub fn render(
        panel: &BlueprintEditorPanel,
        window: &mut Window,
        cx: &mut Context<BlueprintEditorPanel>,
    ) -> impl IntoElement {
        let compile_state = panel.compilation_status.state.clone();
        let is_compiling = panel.compilation_status.is_compiling;
        let is_dirty = panel.is_dirty;
        let is_saving = panel.is_saving;
        let show_minimap = panel.show_minimap;
        let show_debug = panel.show_debug_overlay;
        let show_controls = panel.show_graph_controls;
        let electronic_connections = panel
            .active_canvas()
            .map(|canvas| canvas.read(cx).angular_wires())
            .unwrap_or(false);
        let blueprint_name = panel
            .tab_title
            .clone()
            .unwrap_or_else(|| rust_i18n::t!("Blueprint.Editor.Title").to_string());
        let compile_mode = panel.compile_mode.clone();
        let compact = window.bounds().size.width < px(900.0);

        let debug_is_paused = panel
            .debug_session
            .as_ref()
            .map(|session| session.is_paused)
            .unwrap_or(false);
        let debug_session_active = panel.debug_session.is_some();
        let debug_can_back = panel
            .debug_session
            .as_ref()
            .map(|session| session.can_step_backward())
            .unwrap_or(false);
        let debug_can_fwd = panel
            .debug_session
            .as_ref()
            .map(|session| session.can_step_forward())
            .unwrap_or(false);
        let bp_count = panel.breakpoints.len();

        let compile_icon = match compile_state {
            CompilationState::Success => IconName::BadgeCheck,
            CompilationState::Error => IconName::X,
            _ => IconName::Flash,
        };
        let status_color = match compile_state {
            CompilationState::Compiling => cx.theme().warning,
            CompilationState::Success => cx.theme().success,
            CompilationState::Error => cx.theme().danger,
            CompilationState::Idle => cx.theme().muted_foreground,
        };
        let status_text = panel.compilation_status.message.clone();
        let show_status = compile_state != CompilationState::Idle;

        let active = panel.active_canvas().map(|canvas| canvas.read(cx));
        let history = active.map(|canvas| canvas.history.clone());
        let mut menus = plugin_editor_api::EditorMenuStrip::new("blueprint-editor-menus").menu(
            plugin_editor_api::EditorMenu::new(rust_i18n::t!("Blueprint.Common.Edit").to_string())
                .undo_redo(
                    rust_i18n::t!("Blueprint.Common.Undo").to_string(),
                    rust_i18n::t!("Blueprint.Common.Redo").to_string(),
                    history.map(|history| history as _),
                ),
        );
        if let Some(canvas) = active {
            menus = menus.action_context(canvas.focus_handle.clone());
        }

        let panel_entity = cx.entity().clone();
        let mode_label = compile_mode.label();
        let show_minimap_label = if show_minimap {
            rust_i18n::t!("Blueprint.Toolbar.HideMinimap").to_string()
        } else {
            rust_i18n::t!("Blueprint.Toolbar.ShowMinimap").to_string()
        };
        let show_debug_label = if show_debug {
            rust_i18n::t!("Blueprint.Toolbar.HideDebug").to_string()
        } else {
            rust_i18n::t!("Blueprint.Toolbar.ShowDebug").to_string()
        };
        let show_controls_label = if show_controls {
            rust_i18n::t!("Blueprint.Toolbar.HideControls").to_string()
        } else {
            rust_i18n::t!("Blueprint.Toolbar.ShowControls").to_string()
        };
        let connection_label = if electronic_connections {
            rust_i18n::t!("Blueprint.Toolbar.CurvedConnections").to_string()
        } else {
            rust_i18n::t!("Blueprint.Toolbar.ElectronicConnections").to_string()
        };

        h_flex()
            .w_full()
            .h(px(44.0))
            .px_2()
            .gap_1()
            .items_center()
            .bg(cx.theme().sidebar.opacity(0.98))
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.8))
            .child(menus)
            .child(toolbar_separator(cx))
            .child(
                Button::new("toolbar-save")
                    .ghost()
                    .small()
                    .icon(IconName::FloppyDisk)
                    .disabled(is_saving)
                    .tooltip(if is_saving {
                        rust_i18n::t!("Blueprint.Toolbar.Saving").to_string()
                    } else if is_dirty {
                        rust_i18n::t!("Blueprint.Toolbar.SaveUnsaved").to_string()
                    } else {
                        rust_i18n::t!("Blueprint.Toolbar.Save").to_string()
                    })
                    .on_click(cx.listener(|panel, _, window, cx| {
                        panel.plugin_save(window, cx);
                    })),
            )
            .child({
                let button = Button::new("toolbar-compile")
                    .small()
                    .icon(compile_icon)
                    .when(!compact, |button| {
                        button.label(if is_compiling {
                            rust_i18n::t!("Blueprint.Toolbar.Compiling").to_string()
                        } else {
                            rust_i18n::t!("Blueprint.Toolbar.Compile").to_string()
                        })
                    })
                    .loading(is_compiling)
                    .disabled(is_compiling)
                    .tooltip(rust_i18n::t!("Blueprint.Toolbar.CompileTooltip").to_string())
                    .on_click(cx.listener(|panel, _, _window, cx| {
                        panel.start_compilation(cx);
                    }));
                match compile_state {
                    CompilationState::Success => button.success(),
                    CompilationState::Error => button.danger(),
                    CompilationState::Compiling => button.warning(),
                    CompilationState::Idle => button,
                }
            })
            .child(toolbar_separator(cx))
            .child(
                Button::new("toolbar-add-comment")
                    .ghost()
                    .small()
                    .icon(IconName::Message)
                    .tooltip(rust_i18n::t!("Blueprint.Toolbar.AddComment").to_string())
                    .on_click(cx.listener(|panel, _, _window, cx| {
                        if let Some(canvas) = panel.active_canvas().cloned() {
                            canvas.update(cx, |canvas, cx| canvas.create_comment_at_center(cx));
                        }
                    })),
            )
            .child(
                Button::new("toolbar-find")
                    .ghost()
                    .small()
                    .icon(IconName::Search)
                    .tooltip(rust_i18n::t!("Blueprint.Toolbar.Find").to_string())
                    .on_click(cx.listener(|panel, _, window, cx| {
                        panel.focus_find_panel(window, cx);
                    })),
            )
            .when(debug_session_active && !compact, |toolbar| {
                toolbar
                    .child(toolbar_separator(cx))
                    .when(bp_count > 0, |toolbar| {
                        toolbar.child(
                            div()
                                .px_2()
                                .h_7()
                                .flex()
                                .items_center()
                                .rounded(cx.theme().radius)
                                .bg(cx.theme().danger.opacity(0.12))
                                .text_xs()
                                .text_color(cx.theme().danger)
                                .child(
                                    rust_i18n::t!(
                                        "Blueprint.Toolbar.Breakpoints",
                                        count = bp_count
                                    )
                                    .to_string(),
                                ),
                        )
                    })
                    .when(debug_is_paused, |toolbar| {
                        toolbar.child(
                            Button::new("toolbar-debug-continue")
                                .ghost()
                                .small()
                                .icon(IconName::Play)
                                .tooltip(
                                    rust_i18n::t!("Blueprint.Toolbar.ContinueTooltip").to_string(),
                                )
                                .on_click(cx.listener(|panel, _, _, cx| {
                                    if let Some(canvas) = panel.active_canvas().cloned() {
                                        canvas.update(cx, |canvas, cx| canvas.debug_continue(cx));
                                    }
                                })),
                        )
                    })
                    .child(
                        Button::new("toolbar-debug-back")
                            .ghost()
                            .small()
                            .icon(IconName::ArrowLeft)
                            .tooltip(rust_i18n::t!("Blueprint.Toolbar.StepBackTooltip").to_string())
                            .disabled(!debug_can_back)
                            .on_click(cx.listener(|panel, _, _, cx| {
                                if let Some(canvas) = panel.active_canvas().cloned() {
                                    canvas.update(cx, |canvas, cx| canvas.debug_step_backward(cx));
                                }
                            })),
                    )
                    .child(
                        Button::new("toolbar-debug-forward")
                            .ghost()
                            .small()
                            .icon(IconName::ArrowRight)
                            .tooltip(
                                rust_i18n::t!("Blueprint.Toolbar.StepForwardTooltip").to_string(),
                            )
                            .disabled(!debug_can_fwd)
                            .on_click(cx.listener(|panel, _, _, cx| {
                                if let Some(canvas) = panel.active_canvas().cloned() {
                                    canvas.update(cx, |canvas, cx| canvas.debug_step_forward(cx));
                                }
                            })),
                    )
                    .child(
                        Button::new("toolbar-debug-stop")
                            .danger()
                            .small()
                            .icon(IconName::X)
                            .label(rust_i18n::t!("Blueprint.Toolbar.Stop").to_string())
                            .tooltip(rust_i18n::t!("Blueprint.Toolbar.StopTooltip").to_string())
                            .on_click(cx.listener(|panel, _, _, cx| {
                                if let Some(canvas) = panel.active_canvas().cloned() {
                                    canvas.update(cx, |canvas, cx| canvas.debug_stop(cx));
                                }
                            })),
                    )
            })
            .child(
                Button::new("toolbar-more-actions")
                    .ghost()
                    .small()
                    .icon(IconName::Settings)
                    .tooltip(rust_i18n::t!("Blueprint.Toolbar.MoreTooltip").to_string())
                    .popup_menu_with_anchor(Corner::BottomRight, move |menu, _, _| {
                        let mut menu = menu
                            .menu_handler_with_icon(
                                rust_i18n::t!("Blueprint.Toolbar.Reload").to_string(),
                                IconName::Refresh,
                                {
                                    let panel = panel_entity.clone();
                                    move |window, cx| {
                                        let _ = panel.update(cx, |panel, cx| {
                                            panel.request_reload(window, cx)
                                        });
                                    }
                                },
                            )
                            .menu_handler_with_icon(
                                rust_i18n::t!("Blueprint.Toolbar.CompileMode", mode = mode_label)
                                    .to_string(),
                                IconName::Flash,
                                {
                                    let panel = panel_entity.clone();
                                    move |_, cx| {
                                        let _ = panel.update(cx, |panel, cx| {
                                            panel.compile_mode = panel.compile_mode.toggle();
                                            cx.notify();
                                        });
                                    }
                                },
                            )
                            .separator()
                            .menu_handler_with_icon(show_minimap_label.clone(), IconName::Map, {
                                let panel = panel_entity.clone();
                                move |_, cx| {
                                    let _ = panel.update(cx, |panel, cx| {
                                        panel.show_minimap = !panel.show_minimap;
                                        cx.notify();
                                    });
                                }
                            })
                            .menu_handler_with_icon(show_debug_label.clone(), IconName::Bug, {
                                let panel = panel_entity.clone();
                                move |_, cx| {
                                    let _ = panel.update(cx, |panel, cx| {
                                        panel.show_debug_overlay = !panel.show_debug_overlay;
                                        cx.notify();
                                    });
                                }
                            })
                            .menu_handler_with_icon(
                                show_controls_label.clone(),
                                IconName::Settings,
                                {
                                    let panel = panel_entity.clone();
                                    move |_, cx| {
                                        let _ = panel.update(cx, |panel, cx| {
                                            panel.show_graph_controls = !panel.show_graph_controls;
                                            cx.notify();
                                        });
                                    }
                                },
                            )
                            .menu_handler_with_icon(
                                connection_label.clone(),
                                IconName::GitBranch,
                                {
                                    let panel = panel_entity.clone();
                                    move |_, cx| {
                                        let _ = panel.update(cx, |panel, cx| {
                                            if let Some(canvas) = panel.active_canvas().cloned() {
                                                canvas.update(cx, |canvas, cx| {
                                                    canvas.toggle_angular_wires(cx);
                                                });
                                            }
                                            cx.notify();
                                        });
                                    }
                                },
                            );

                        if debug_session_active && compact {
                            menu = menu.separator();
                            if debug_is_paused {
                                menu = menu.menu_handler_with_icon(
                                    rust_i18n::t!("Blueprint.Toolbar.Continue").to_string(),
                                    IconName::Play,
                                    {
                                        let panel = panel_entity.clone();
                                        move |_, cx| {
                                            let _ = panel.update(cx, |panel, cx| {
                                                if let Some(canvas) = panel.active_canvas().cloned()
                                                {
                                                    canvas.update(cx, |canvas, cx| {
                                                        canvas.debug_continue(cx)
                                                    });
                                                }
                                            });
                                        }
                                    },
                                );
                            }
                            menu = menu
                                .menu_handler_with_icon(
                                    rust_i18n::t!("Blueprint.Toolbar.StepBack").to_string(),
                                    IconName::ArrowLeft,
                                    {
                                        let panel = panel_entity.clone();
                                        move |_, cx| {
                                            let _ = panel.update(cx, |panel, cx| {
                                                if let Some(canvas) = panel.active_canvas().cloned()
                                                {
                                                    canvas.update(cx, |canvas, cx| {
                                                        canvas.debug_step_backward(cx)
                                                    });
                                                }
                                            });
                                        }
                                    },
                                )
                                .menu_handler_with_icon(
                                    rust_i18n::t!("Blueprint.Toolbar.StepForward").to_string(),
                                    IconName::ArrowRight,
                                    {
                                        let panel = panel_entity.clone();
                                        move |_, cx| {
                                            let _ = panel.update(cx, |panel, cx| {
                                                if let Some(canvas) = panel.active_canvas().cloned()
                                                {
                                                    canvas.update(cx, |canvas, cx| {
                                                        canvas.debug_step_forward(cx)
                                                    });
                                                }
                                            });
                                        }
                                    },
                                )
                                .menu_handler_with_icon(
                                    rust_i18n::t!("Blueprint.Toolbar.StopSession").to_string(),
                                    IconName::X,
                                    {
                                        let panel = panel_entity.clone();
                                        move |_, cx| {
                                            let _ = panel.update(cx, |panel, cx| {
                                                if let Some(canvas) = panel.active_canvas().cloned()
                                                {
                                                    canvas.update(cx, |canvas, cx| {
                                                        canvas.debug_stop(cx)
                                                    });
                                                }
                                            });
                                        }
                                    },
                                );
                        }
                        menu
                    }),
            )
            .child(div().flex_1())
            .when(show_status, |toolbar| {
                toolbar.child(
                    div()
                        .max_w(px(280.0))
                        .overflow_hidden()
                        .text_xs()
                        .text_color(status_color)
                        .child(status_text),
                )
            })
            .child(toolbar_separator(cx))
            .child(
                h_flex()
                    .max_w(px(220.0))
                    .gap_2()
                    .items_center()
                    .overflow_hidden()
                    .child(Icon::new(IconName::Component).size(px(14.0)))
                    .child(
                        div()
                            .overflow_hidden()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().foreground)
                            .child(blueprint_name),
                    )
                    .when(is_dirty, |identity| {
                        identity.child(
                            div()
                                .w(px(7.0))
                                .h(px(7.0))
                                .rounded_full()
                                .bg(cx.theme().warning)
                                .flex_shrink_0(),
                        )
                    }),
            )
    }
}

fn toolbar_separator(cx: &mut Context<BlueprintEditorPanel>) -> impl IntoElement {
    div()
        .h_6()
        .w_px()
        .mx_1()
        .bg(cx.theme().border.opacity(0.5))
        .flex_shrink_0()
}
