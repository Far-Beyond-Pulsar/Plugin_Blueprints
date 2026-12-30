//! The editor's own keys. They are listed and can be changed in the project's
//! Keyboard Shortcuts, like every binding.

use gpui::{actions, App, Global, KeyBinding};
use ui_keybindings::utils::{registry, store::KeybindingStore};

/// The key context of the whole editor.
pub(super) const CONTEXT: &str = "BlueprintEditor";

actions!(
    blueprint_editor,
    [
        /// Search the nodes, variables and events of the Blueprint.
        FindInBlueprint
    ]
);

struct Bound;

impl Global for Bound {}

/// Bind the default keys, once, when the first editor opens. The project's
/// overrides are applied over them again, so that they still win.
pub(super) fn bind_default_keys(cx: &mut App) {
    if cx.has_global::<Bound>() {
        return;
    }
    cx.set_global(Bound);
    cx.bind_keys([KeyBinding::new(
        "secondary-f",
        FindInBlueprint,
        Some(CONTEXT),
    )]);
    let store = cx.try_global::<KeybindingStore>();
    if let Some(overrides) = store.map(|store| store.overrides.clone()) {
        for warning in registry::apply(&overrides, cx) {
            tracing::warn!("keybindings: {warning}");
        }
    }
}
