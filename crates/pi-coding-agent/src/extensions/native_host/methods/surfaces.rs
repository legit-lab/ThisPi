use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::{ExtensionRunner, Plugin, RpcError, invalid, lock, required};
use crate::extension_ui::{ExtensionMode, WidgetPlacement};
use crate::extensions::component::{ComponentFactory, ComponentKind, CustomRequest, JsComponent};
use crate::extensions::native_transport::Peer;

pub(in crate::extensions::native_host) type Surfaces = Mutex<HashMap<String, Arc<Surface>>>;

pub(in crate::extensions::native_host) struct Surface {
    kind: Kind,
    lines: Mutex<Vec<String>>,
    size: Mutex<Option<(usize, u16)>>,
    done: Mutex<Option<oneshot::Sender<Value>>>,
}

enum Kind {
    Widget { key: String, placement: WidgetPlacement },
    Footer,
    Panel,
}

fn lines(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|line| {
            line.as_str().map_or_else(
                || {
                    if line.is_null() { String::new() } else { line.to_string() }
                },
                str::to_string,
            )
        })
        .collect()
}

impl Surface {
    fn new(kind: Kind, value: &Value, done: Option<oneshot::Sender<Value>>) -> Arc<Self> {
        Arc::new(Self { kind, lines: Mutex::new(lines(value)), size: Mutex::default(), done: Mutex::new(done) })
    }

    fn finish(&self, result: Value) {
        if let Some(sender) = lock(&self.done).take()
            && sender.send(result).is_err()
        {
            // The UI already closed its receiver.
        }
    }
}

fn send(peer: &Peer, method: &str, params: Value) {
    if let Err(error) = peer.notify(method, params) {
        eprintln!("Native extension {method}: {error}");
    }
}

fn component(runner: Weak<ExtensionRunner>, peer: Peer, id: Arc<str>, surface: Arc<Surface>) -> JsComponent {
    let input_peer = peer.clone();
    let input_id = Arc::clone(&id);
    let is_panel = matches!(surface.kind, Kind::Panel);
    let component = JsComponent::native(move |width| {
        let height = runner.upgrade().map_or(0, |runner| runner.bindings().ui.terminal_size().1);
        let changed = lock(&surface.size).replace((width, height)) != Some((width, height));
        if changed {
            let mut params = json!({"surface":&*id,"width":width});
            if height > 0 {
                params["height"] = json!(height);
            }
            send(&peer, "ui.resize", params);
        }
        lock(&surface.lines).iter().map(|line| pi_tui::utils::truncate_to_width(line, width)).collect()
    });
    if is_panel {
        component.with_native_input(move |data| {
            send(&input_peer, "ui.key", json!({"surface":&*input_id,"data":data,"key":pi_tui::parse_key(data)}))
        })
    } else {
        component
    }
}

fn factory(
    runner: &ExtensionRunner,
    plugin: &Plugin,
    id: &str,
    surface: Arc<Surface>,
) -> Result<ComponentFactory, RpcError> {
    let weak = runner.weak();
    let id: Arc<str> = Arc::from(id);
    let peer = plugin.peer()?.clone();
    let kind = match surface.kind {
        Kind::Widget { .. } => ComponentKind::Widget,
        Kind::Footer => ComponentKind::Footer,
        Kind::Panel => ComponentKind::Custom,
    };
    Ok(ComponentFactory::native(runner, kind, move || {
        component(weak.clone(), peer.clone(), Arc::clone(&id), Arc::clone(&surface))
    }))
}

pub(super) async fn handle(
    runner: &ExtensionRunner,
    plugin: &Plugin,
    method: &str,
    p: &Value,
    cancel: CancellationToken,
) -> Result<Value, RpcError> {
    let ui = runner.bindings().ui;
    match method {
        "setWidget" => {
            let key = required(p, "key")?;
            let id = format!("widget:{key}");
            let placement = match p["placement"].as_str() {
                Some("belowEditor") => WidgetPlacement::BelowEditor,
                _ => WidgetPlacement::AboveEditor,
            };
            if p["lines"].is_null() {
                close(runner, plugin, &id, Value::Null);
            } else if runner.mode() != ExtensionMode::Tui {
                ui.set_widget(key, Some(&lines(&p["lines"])), Some(placement));
            } else {
                let previous = lock(&plugin.surfaces).get(&id).cloned();
                if let Some(previous) = previous
                    .filter(|surface| matches!(surface.kind,Kind::Widget{placement: old,..} if old == placement))
                {
                    *lock(&previous.lines) = lines(&p["lines"]);
                    ui.request_render(false);
                } else {
                    let surface = Surface::new(
                        Kind::Widget { key: format!("{}:{key}", plugin.path), placement },
                        &p["lines"],
                        None,
                    );
                    let component = factory(runner, plugin, &id, Arc::clone(&surface))?;
                    if let Kind::Widget { key, .. } = &surface.kind {
                        ui.set_widget_component(key, Some(component), Some(placement));
                    }
                    lock(&plugin.surfaces).insert(id, surface);
                }
            }
        }
        "setFooter" => {
            if p["lines"].is_null() {
                close(runner, plugin, "footer", Value::Null);
            } else {
                let old = lock(&plugin.surfaces).get("footer").cloned();
                if let Some(old) = old {
                    *lock(&old.lines) = lines(&p["lines"]);
                    ui.request_render(false);
                } else {
                    let surface = Surface::new(Kind::Footer, &p["lines"], None);
                    let component = factory(runner, plugin, "footer", Arc::clone(&surface))?;
                    lock(&plugin.surfaces).insert("footer".into(), surface);
                    ui.set_footer(Some(component));
                }
            }
        }
        "update" => {
            let id = required(p, "surface")?;
            let surface = lock(&plugin.surfaces).get(id).cloned().ok_or_else(|| invalid(format!("No surface {id}")))?;
            *lock(&surface.lines) = lines(&p["lines"]);
            ui.request_render(false);
        }
        "close" => close(runner, plugin, required(p, "surface")?, p["result"].clone()),
        "custom" => return custom(runner, plugin, p, cancel).await,
        _ => return Err(RpcError::new(-32601, "Unknown surface method")),
    }
    Ok(Value::Null)
}

async fn custom(
    runner: &ExtensionRunner,
    plugin: &Plugin,
    p: &Value,
    cancel: CancellationToken,
) -> Result<Value, RpcError> {
    let id = required(p, "surface")?;
    let (sender, done) = oneshot::channel();
    let surface = Surface::new(Kind::Panel, &p["lines"], Some(sender));
    let factory = factory(runner, plugin, id, Arc::clone(&surface))?;
    {
        let mut surfaces = lock(&plugin.surfaces);
        if surfaces.contains_key(id) || surfaces.len() >= 128 {
            return Err(invalid("Surface is already open or the surface limit was reached"));
        }
        surfaces.insert(id.into(), Arc::clone(&surface));
    }
    let _cleanup = PanelGuard { runner, plugin, id };
    let request = CustomRequest {
        factory,
        overlay: p["overlay"] == true,
        overlay_options: p.get("overlayOptions").cloned(),
        done,
        handle_key: None,
        blocked: None,
    };
    let ui = runner.bindings().ui;
    let panel = ui.custom(request);
    tokio::pin!(panel);
    let result = tokio::select! {
        () = cancel.cancelled() => {
            surface.finish(Value::Null);
            plugin.notify("ui.closed",json!({"surface":id}));
            return Err(RpcError::new(-32800,"Panel cancelled"));
        }
        result = &mut panel => result,
    }
    .map_err(super::internal)?;
    Ok(json!({"result":result}))
}

struct PanelGuard<'a> {
    runner: &'a ExtensionRunner,
    plugin: &'a Plugin,
    id: &'a str,
}

impl Drop for PanelGuard<'_> {
    fn drop(&mut self) {
        close(self.runner, self.plugin, self.id, Value::Null);
    }
}

fn close(runner: &ExtensionRunner, plugin: &Plugin, id: &str, result: Value) {
    let surface = lock(&plugin.surfaces).remove(id);
    let Some(surface) = surface else { return };
    let ui = runner.bindings().ui;
    match &surface.kind {
        Kind::Panel => surface.finish(result),
        Kind::Footer => ui.set_footer(None),
        Kind::Widget { key, placement } => ui.set_widget_component(key, None, Some(*placement)),
    }
}

pub(super) fn close_all(runner: &ExtensionRunner, plugin: &Plugin) {
    let ids: Vec<_> = lock(&plugin.surfaces).keys().cloned().collect();
    for id in ids {
        close(runner, plugin, &id, Value::Null);
    }
}
