//! What a multiplayer game does with a variable: which players are told its
//! value, and the custom event that runs when it changed.

use super::PropertiesRenderer;
use crate::editor::panel::BlueprintEditorPanel;
use crate::features::variables::ClassVariable;
use gpui::*;
use graphy_blueprint::VariableReplication;
use pulsar_reflection::prims::style;
use ui::button::Button;
use ui::menu::popup_menu::{PopupMenuExt as _, PopupMenuItem};
use ui::Sizable as _;

impl PropertiesRenderer {
    pub(super) fn render_variable_replication(
        var: &ClassVariable,
        cx: &mut Context<BlueprintEditorPanel>,
    ) -> AnyElement {
        let text = |key: &str| rust_i18n::t!(key).to_string();
        let options = vec![
            (
                VariableReplication::Off,
                text("Blueprint.Properties.ReplicatedOff"),
            ),
            (
                VariableReplication::Everyone,
                text("Blueprint.Properties.ReplicatedEveryone"),
            ),
            (
                VariableReplication::Owner,
                text("Blueprint.Properties.ReplicatedOwner"),
            ),
        ];
        Self::variable_choice(
            "variable-replicated",
            &text("Blueprint.Properties.Replicated"),
            (options, var.replicated),
            &var.id,
            |var, choice| var.replicated = choice,
            cx,
        )
    }

    pub(super) fn render_variable_saved(
        var: &ClassVariable,
        cx: &mut Context<BlueprintEditorPanel>,
    ) -> AnyElement {
        let text = |key: &str| rust_i18n::t!(key).to_string();
        let options = vec![
            (false, text("Blueprint.Properties.SavedYes")),
            (true, text("Blueprint.Properties.SavedNo")),
        ];
        Self::variable_choice(
            "variable-saved",
            &text("Blueprint.Properties.Saved"),
            (options, var.dont_save),
            &var.id,
            |var, choice| var.dont_save = choice,
            cx,
        )
    }

    /// A field for the value a new object's variable starts with. Types with
    /// no written form show what they have.
    pub(super) fn render_variable_default(
        panel: &BlueprintEditorPanel,
        var: &ClassVariable,
        cx: &mut Context<BlueprintEditorPanel>,
    ) -> AnyElement {
        let label = rust_i18n::t!("Blueprint.Properties.DefaultValue").to_string();
        let written = crate::core::types::is_text(&var.var_type)
            || matches!(
                var.var_type.as_str(),
                "bool"
                    | "i8"
                    | "i16"
                    | "i32"
                    | "i64"
                    | "isize"
                    | "u8"
                    | "u16"
                    | "u32"
                    | "u64"
                    | "usize"
                    | "f32"
                    | "f64"
            );
        if !written {
            let value = var.default_value.clone().unwrap_or_else(|| "—".to_string());
            return Self::render_info_row(&label, &value, cx).into_any_element();
        }
        pulsar_reflection::prims::style::property_row(
            &label,
            div()
                .flex_1()
                .min_w_0()
                .child(ui::input::TextInput::new(&panel.variable_default_input).text_xs()),
            cx,
        )
        .into_any_element()
    }

    pub(super) fn render_variable_on_change(
        panel: &BlueprintEditorPanel,
        var: &ClassVariable,
        cx: &mut Context<BlueprintEditorPanel>,
    ) -> AnyElement {
        let nothing = rust_i18n::t!("Blueprint.Properties.OnChangeNothing").to_string();
        let events = panel.local_event_defs.iter();
        let events = events
            .filter(|event| event.fields.is_empty())
            .map(|event| (Some(event.uid.clone()), event.name.clone()));
        let options = std::iter::once((None, nothing)).chain(events).collect();
        Self::variable_choice(
            "variable-on-change",
            &rust_i18n::t!("Blueprint.Properties.OnChange").to_string(),
            (options, var.on_change.clone()),
            &var.id,
            |var, choice| var.on_change = choice,
            cx,
        )
    }

    /// [`Self::choice_row`] whose choice is written into the variable with
    /// this id, wherever it is in the list by then.
    fn variable_choice<T: Clone + PartialEq + 'static>(
        element: &'static str,
        label: &str,
        choices: (Vec<(T, String)>, T),
        variable: &str,
        choose: fn(&mut ClassVariable, T),
        cx: &mut Context<BlueprintEditorPanel>,
    ) -> AnyElement {
        let variable = variable.to_owned();
        let write = move |panel: &mut BlueprintEditorPanel, new, cx: &mut Context<_>| {
            panel.edit_variable(&variable, |var| choose(var, new), cx);
        };
        Self::choice_row(element, label, choices, write, cx)
    }

    /// A row with a menu of `options`, that hands the chosen one to `write`.
    pub(super) fn choice_row<T: Clone + PartialEq + 'static>(
        element: &'static str,
        label: &str,
        (options, chosen): (Vec<(T, String)>, T),
        write: impl Fn(&mut BlueprintEditorPanel, T, &mut Context<BlueprintEditorPanel>) + 'static,
        cx: &mut Context<BlueprintEditorPanel>,
    ) -> AnyElement {
        let shown = options.iter().find(|(value, _)| *value == chosen);
        // What it names is gone: the compiler says so too.
        let shown = shown.map_or_else(|| "?".to_owned(), |(_, label)| label.clone());
        let (panel, write) = (cx.entity().downgrade(), std::rc::Rc::new(write));
        let menu = Button::new(element)
            .label(shown)
            .dropdown_caret(true)
            .outline()
            .small()
            .popup_menu(move |menu, _, _| {
                options.iter().fold(menu, |menu, (value, label)| {
                    let (panel, write, new) = (panel.clone(), write.clone(), value.clone());
                    let item = PopupMenuItem::new(label.clone())
                        .checked(*value == chosen)
                        .on_click(move |_, _, cx| {
                            // The panel may be closed by now.
                            let _ = panel.update(cx, |panel, cx| write(panel, new.clone(), cx));
                        });
                    menu.item(item)
                })
            });
        style::property_row(label, menu, cx).into_any_element()
    }
}
