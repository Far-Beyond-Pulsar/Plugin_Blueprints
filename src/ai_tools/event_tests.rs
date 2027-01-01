//! The custom event steps of `blueprint_edit`, on an editor with a class of its
//! own.

use gpui::TestAppContext;
use serde_json::{json, Value};

use super::class_tests::Open;

fn events(open: &Open, cx: &mut TestAppContext) -> Value {
    open.inspect(cx)["events"]["items"].clone()
}

#[gpui::test]
fn an_event_and_its_fields_are_made_changed_and_taken_back(cx: &mut TestAppContext) {
    let open = Open::new(cx, "events");

    let made = open
        .edit(
            cx,
            json!([
                { "create_event": { "name": "Hit", "fields": [{ "name": "damage", "type": "f32" }] } },
                { "add_field": { "event": "Hit", "name": "from", "type": "Entity", "at": 0 } },
                { "set_event": { "event": "Hit", "runs_on": "server", "unreliable": true } },
            ]),
        )
        .unwrap();
    assert_eq!(made["undo_steps"], 1, "{made}");
    let listed = events(&open, cx);
    assert_eq!(listed[0]["name"], "Hit");
    assert_eq!(listed[0]["fields"][0]["name"], "from");
    assert_eq!(listed[0]["fields"][1]["type"], "f32");
    assert_eq!(listed[0]["runs_on"], "server");
    assert_eq!(listed[0]["unreliable"], true);

    let changed = open
        .edit(
            cx,
            json!([
                { "rename_event": { "event": "Hit", "name": "Damaged" } },
                { "move_field": { "event": "Damaged", "field": "damage", "to": 0 } },
                { "rename_field": { "event": "Damaged", "field": "from", "name": "source" } },
                { "set_field": { "event": "Damaged", "field": "damage", "type": "i32" } },
            ]),
        )
        .unwrap();
    assert_eq!(changed["undo_steps"], 1, "{changed}");
    let listed = events(&open, cx);
    assert_eq!(listed[0]["name"], "Damaged");
    assert_eq!(listed[0]["fields"][0], json!({ "name": "damage", "type": "i32" }));
    assert_eq!(listed[0]["fields"][1]["name"], "source");

    open.edit(
        cx,
        json!([{ "remove_field": { "event": "Damaged", "field": "source" } }]),
    )
    .unwrap();
    open.edit(cx, json!([{ "remove_event": { "event": "Damaged" } }]))
        .unwrap();
    assert_eq!(events(&open, cx), json!([]));

    for _ in 0..4 {
        open.step(cx, false);
    }
    assert_eq!(events(&open, cx), json!([]));
    for _ in 0..2 {
        open.step(cx, true);
    }
    assert_eq!(events(&open, cx)[0]["name"], "Damaged");
}

#[gpui::test]
fn an_event_step_that_cannot_be_done_changes_nothing(cx: &mut TestAppContext) {
    let open = Open::new(cx, "events_refused");
    open.edit(
        cx,
        json!([{ "create_event": { "name": "Hit", "fields": [{ "name": "damage", "type": "f32" }] } }]),
    )
    .unwrap();
    let before = events(&open, cx);

    for (step, why) in [
        (json!({ "create_event": { "name": "HIT" } }), "is taken"),
        (json!({ "create_event": { "name": "a b" } }), "not a valid"),
        (json!({ "create_event": { "name": "x", "unreliable": true } }), "lost on the way"),
        (json!({ "rename_event": { "event": "Gone", "name": "x" } }), "no custom event"),
        (json!({ "add_field": { "event": "Hit", "name": "Damage", "type": "f32" } }), "already"),
        (json!({ "add_field": { "event": "Hit", "name": "target", "type": "f32" } }), "is taken"),
        (json!({ "add_field": { "event": "Hit", "name": "x", "type": "Vec3" } }), "cannot be sent"),
        (json!({ "set_field": { "event": "Hit", "field": "gone", "type": "f32" } }), "no field"),
        (json!({ "move_field": { "event": "Hit", "field": "damage", "to": 1 } }), "no position"),
        (json!({ "set_event": { "event": "Hit" } }), "nothing to set"),
    ] {
        let error = open
            .edit(cx, json!([{ "create_event": { "name": "Kept" } }, step]))
            .expect_err(why);
        assert!(error.contains("Step 2") && error.contains(why), "{why}: {error}");
        assert_eq!(events(&open, cx), before, "{why}");
    }
}
