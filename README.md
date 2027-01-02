# Blueprints

Script your game by connecting boxes in a diagram, without writing text code. A Blueprint class has components, variables and graphs that say what it does.

## Get started

1. In Files, right-click and choose **New > Blueprints > Blueprint Class**, then open the file.
2. Right-click the graph, add **On BeginPlay** and **print_string**, and connect them.
3. Click the gear next to **Compile**, set **Compile Mode: VM**, then click **Compile** and save.
4. Place the class in a level and click **Play in Editor**.

The guide [Blueprint basics](https://github.com/Far-Beyond-Pulsar/docs/blob/main/public/docs/guides/game-dev/blueprint-basics.md) walks through these steps.

The plugin comes with Pulsar and is on by default, so there is nothing to add to your project. To turn it off for a project, add this to the project's `Pulsar.toml`:

```toml
[plugins]
"pulsar.blueprints" = false
```

## What you need

- The Pulsar editor.
- The Lights plugin, which is on by default. The Viewport of a class uses it.

## Limits

- The compile mode is **Rust** again after the editor restarts. In that mode, a class with an event such as **On BeginPlay** does not compile.

<img width="2248" height="1331" alt="Screenshot 2026-06-01 at 1 12 32 PM" src="https://github.com/user-attachments/assets/77b06eb9-5251-4a64-9b87-c0aea0b44645" />
<img width="2204" height="1287" alt="Screenshot 2026-06-01 at 1 14 18 PM" src="https://github.com/user-attachments/assets/3def3a57-70c0-4d93-a149-7af8b0421719" />
<img width="2248" height="1331" alt="Screenshot 2026-06-01 at 1 14 30 PM" src="https://github.com/user-attachments/assets/5e348e05-d382-461b-85de-e0cd7e567ab3" />
<img width="3034" height="1483" alt="Screenshot 2026-06-01 at 1 15 20 PM" src="https://github.com/user-attachments/assets/e5c8b251-ee78-4861-8899-676401be9f06" />
<img width="3034" height="1483" alt="Screenshot 2026-06-01 at 1 15 43 PM" src="https://github.com/user-attachments/assets/94a39b15-3c2f-493a-967a-b31602c686c0" />
<img width="3034" height="1483" alt="Screenshot 2026-06-01 at 1 15 58 PM" src="https://github.com/user-attachments/assets/2850860d-5b7a-4f6d-93cc-6c0e3e447b54" />

## For developers

The crate is `blueprint_editor_plugin`. It is an editor tool (`editor_only = true`), so a game never links it.

| Path | What it holds |
|---|---|
| `src/` | The Blueprint editor |
| `compiler/` | The graph compiler |
| `api/` | `blueprint_api`, the contract other plugins read |
| `examples/`, `examples_assets/` | Examples |
| `pulsar-plugin.toml` | The plugin's id (`pulsar.blueprints`), its contracts and what it requires |

The crates are members of the [Pulsar-Native](https://github.com/Far-Beyond-Pulsar/Pulsar-Native) workspace, so build them inside a Pulsar-Native checkout, where this repository is the submodule `plugins/vendor/blueprint_editor`.

The plugin is licensed under the [Mozilla Public License 2.0](LICENSE).
