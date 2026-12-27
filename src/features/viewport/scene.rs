//! The class as it stands when placed in a level: one instance at the origin
//! lit by a sun with no editor icon and no sky, built by `pulsar_class` from the editor's components
//! (saved or not), so the view shows what a level would.

use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::Arc;

use engine_backend::scene::components::Transform;
use engine_backend::scene::{new_scene, SharedScene};
use pulsar_class::prefab::PrefabAsset;
use pulsar_class::registry::ClassDefinition;
use pulsar_class::world::{attach_components, expand_class_instance, instantiate_class};
use pulsar_class::plan::LocalTransform;
use pulsar_class::{ClassId, ClassInstance, TRANSFORM_KEY};
use pulsar_scene_model::{
    attachments, ComponentInstance, ObjectType, SceneWorldExt as _, SpawnObject, TransformValue, Visibility,
};
use pulsar_scenedb::{Entity, World};
use pulsar_script_vm::Module;
use serde_json::json;
use ui_helio_viewport::preview::PreviewScene;

/// The id of the previewed instance's root object.
const ROOT: &str = "class";

/// What the view is built from.
pub fn definition(dir: &Path, mut prefab: PrefabAsset) -> ClassDefinition {
    // In the view every component stands on its own object, so each can be
    // picked and moved; at no offset that looks the same as on the root.
    for component in &mut prefab.components {
        if let Some(data) = component.data.as_object_mut() {
            data.entry(TRANSFORM_KEY)
                .or_insert_with(|| LocalTransform::default().to_value());
        }
    }
    ClassDefinition {
        // Its own id, so the class templates a level holds are left alone.
        id: ClassId(format!("preview:{}", dir.display())),
        name: dir
            .file_stem()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        dir: dir.to_path_buf(),
        prefab,
        slot_aliases: Default::default(),
    }
}

/// Changes when the components do.
pub fn fingerprint(prefab: &PrefabAsset) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for component in &prefab.components {
        component.slot_id.hash(&mut hasher);
        component.class_name.hash(&mut hasher);
        component.enabled.hash(&mut hasher);
        component.data.to_string().hash(&mut hasher);
    }
    hasher.finish()
}

fn spawn(
    world: &mut World,
    id: &str,
    rotation: [f32; 3],
    components: Vec<ComponentInstance>,
) -> Result<(), String> {
    let spec = SpawnObject {
        stable_id: Some(id.to_string()),
        name: id.to_string(),
        parent: None,
        transform: TransformValue {
            position: [0.0; 3],
            rotation,
            scale: [1.0; 3],
        },
        // Not part of the class: not to be picked or moved.
        visibility: Visibility {
            visible: true,
            locked: true,
        },
        object_type: ObjectType::Empty,
    };
    let entity = world.spawn_object(spec).map_err(|e| e.to_string())?;
    attach_components(world, entity, components);
    Ok(())
}

fn component(class_name: &str, data: serde_json::Value) -> Vec<ComponentInstance> {
    vec![ComponentInstance {
        class_name: class_name.to_string(),
        enabled: true,
        data,
    }]
}

/// Makes the scene, its renderer and the class in it. Call from a task.
pub fn build(
    def: &ClassDefinition,
    module: Option<Module>,
) -> Result<(PreviewScene, Entity), String> {
    let scene: SharedScene = Arc::new(parking_lot::RwLock::new(new_scene()));
    let root = {
        let world = &mut scene.write().world;
        spawn(
            world,
            "preview.sun",
            [-48.0, -35.0, 0.0],
            component(
                "LightComponent",
                json!({
                    "general": { "light_type": "Directional", "editor_icon": false },
                    "intensity": { "intensity": 3 },
                }),
            ),
        )?;
        let spec = SpawnObject {
            stable_id: Some(ROOT.to_string()),
            name: def.name.clone(),
            parent: None,
            transform: TransformValue {
                position: [0.0; 3],
                rotation: [0.0; 3],
                scale: [1.0; 3],
            },
            visibility: Visibility {
                visible: true,
                locked: false,
            },
            object_type: ObjectType::Empty,
        };
        instantiate_class(world, def, ClassInstance::default(), spec)
            .map_err(|e| e.to_string())?;
        let root = world
            .entity_for(ROOT)
            .ok_or_else(|| "the class was not placed".to_string())?;
        construct(world, root, module);
        root
    };
    Ok((PreviewScene::new(scene), root))
}

/// Rebuilds the instance at `root` from the components as they are now.
pub fn rebuild(
    scene: &SharedScene,
    root: Entity,
    def: &ClassDefinition,
    module: Option<Module>,
) -> bool {
    // The renderer may be reading it: the caller tries again.
    let Some(mut scene) = scene.try_write() else {
        return false;
    };
    expand_class_instance(&mut scene.world, root, def);
    construct(&mut scene.world, root, module);
    true
}

/// Runs the class's construction hook on the instance, as the game does before
/// it begins play. A class that does not compile is shown as its components say.
fn construct(world: &mut World, root: Entity, module: Option<Module>) {
    let Some(module) = module else {
        return;
    };
    if let Err(why) = pulsar_game::scripting::run_construction_hook(world, root, module) {
        tracing::warn!("blueprint viewport: construction hook: {why}");
    }
}

/// The component slot the object `entity` was built for.
pub fn slot_of(world: &World, entity: Entity) -> Option<String> {
    attachments::instances(world, entity)
        .into_iter()
        .find_map(|instance| {
            let slot = attachments::meta(world, instance)?.class_slot.as_ref()?;
            Some(slot.slot_id.clone())
        })
}

/// The object built for the component slot `slot_id` of the instance at `root`.
pub fn object_of(world: &World, root: Entity, slot_id: &str) -> Option<Entity> {
    world
        .descendants_of(Some(root))
        .into_iter()
        .find(|entity| slot_of(world, *entity).as_deref() == Some(slot_id))
}

/// Where `entity` stands relative to its parent, as a component records it.
pub fn local_transform(world: &World, entity: Entity) -> Option<LocalTransform> {
    let value = world.get::<Transform>(entity)?.load();
    Some(LocalTransform {
        position: value.position,
        rotation: value.rotation,
        scale: value.scale,
    })
}
