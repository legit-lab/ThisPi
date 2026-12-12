//! Extension components for the TUI: factories registered through `ctx.ui` (custom dialogs,
//! widgets, header, footer, editor, autocomplete) and renderers, and the components they build.
//! Components render in JavaScript; [`JsComponent`] makes one a `pi_tui::Component`.

use std::sync::{Arc, Weak};

#[cfg(feature = "compatibility")]
use pi_js::{HostValue, JsError, JsRef};
use pi_tui::{Component, ComponentRef};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::runner::ExtensionRunner;

/// What a factory builds; the factory's arguments follow upstream for each kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComponentKind {
    /// `(tui, theme, keybindings, done)`.
    Custom,
    /// `(tui, theme)`.
    Widget,
    /// `(tui, theme, footerData)`.
    Footer,
    /// `(tui, theme)`.
    Header,
    /// `(tui, editorTheme, keybindings)`; the result is an editor component.
    Editor,
}

/// A component factory an extension handed to the UI. Building runs JavaScript.
#[derive(Clone)]
pub struct ComponentFactory {
    runner: Weak<ExtensionRunner>,
    id: u64,
    target: u64,
    kind: ComponentKind,
    native: Option<Arc<dyn Fn() -> JsComponent + Send + Sync>>,
}

impl std::fmt::Debug for ComponentFactory {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("ComponentFactory").field("id", &self.id).field("kind", &self.kind).finish()
    }
}

impl ComponentFactory {
    pub(crate) fn new(runner: &Arc<ExtensionRunner>, id: u64, target: u64, kind: ComponentKind) -> Self {
        Self { runner: Arc::downgrade(runner), id, target, kind, native: None }
    }

    pub(super) fn native(
        runner: &ExtensionRunner,
        kind: ComponentKind,
        build: impl Fn() -> JsComponent + Send + Sync + 'static,
    ) -> Self {
        Self { runner: runner.weak(), id: runner.next_id(), target: 0, kind, native: Some(Arc::new(build)) }
    }

    pub fn kind(&self) -> ComponentKind {
        self.kind
    }

    /// The factory id; a `custom()` overlay is addressed by it.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Call the JavaScript callback `key` with `arg`, such as the `onHandle` of `custom()`.
    pub async fn invoke_callback(&self, key: u64, arg: Value) -> Result<Value, String> {
        let runner = self.runner.upgrade().ok_or("The extension host has shut down")?;
        runner.call_json("invokeCallback", vec![json!(key), arg]).await.map_err(|error| error.message)
    }

    #[cfg(feature = "compatibility")]
    fn args(&self) -> Vec<HostValue> {
        vec![json!(self.id).into(), json!(self.target).into(), Value::Null.into()]
    }

    /// The session target the factory's components belong to.
    pub fn target(&self) -> u64 {
        self.target
    }

    #[cfg(feature = "compatibility")]
    pub(crate) fn host(&self) -> Result<JsRef, String> {
        let runner = self.runner.upgrade().ok_or("The extension host has shut down")?;
        if runner.is_native() {
            return Err("The factory requires a Compatibility host".into());
        }
        runner.host().cloned().map_err(|error| error.message)
    }

    /// Build the component, waiting for the JavaScript thread. Call it off that thread, such as
    /// from the TUI; async factories are awaited.
    pub fn create(&self) -> Result<JsComponent, String> {
        if let Some(build) = &self.native {
            return Ok(build());
        }
        #[cfg(feature = "compatibility")]
        {
            let component = self.host()?.blocking_call_method_opt_ref("createComponent", self.args());
            wrap(component, self.kind)
        }
        #[cfg(not(feature = "compatibility"))]
        Err("The factory requires a Compatibility host".into())
    }

    pub async fn create_async(&self) -> Result<JsComponent, String> {
        if let Some(build) = &self.native {
            return Ok(build());
        }
        #[cfg(feature = "compatibility")]
        {
            let component = self.host()?.call_method_opt_ref("createComponent", self.args()).await;
            wrap(component, self.kind)
        }
        #[cfg(not(feature = "compatibility"))]
        self.create()
    }
}

#[cfg(feature = "compatibility")]
fn wrap(component: Result<Option<JsRef>, JsError>, kind: ComponentKind) -> Result<JsComponent, String> {
    match component {
        Ok(Some(component)) => Ok(JsComponent::new(component)),
        Ok(None) => Err(format!("The {kind:?} factory returned no component")),
        Err(error) => Err(error.message),
    }
}

/// A `ctx.ui.custom()` call: show the component until its `done` callback delivers a result.
pub struct CustomRequest {
    pub factory: ComponentFactory,
    /// Show it as an overlay above the editor instead of replacing the editor.
    pub overlay: bool,
    /// Upstream `OverlayOptions`, as given.
    pub overlay_options: Option<Value>,
    /// Resolves with the value passed to `done`.
    pub done: oneshot::Receiver<Value>,
    /// The `onHandle` callback, called with the overlay id once the overlay is shown.
    pub handle_key: Option<u64>,
    /// Report pi as blocked on user input: an inline component while it is visible, an overlay
    /// until `done`.
    pub blocked: Option<(pi_tui::program_status::BlockedKind, String)>,
}

/// A JavaScript component (`render`, optional `handleInput`, `invalidate`, `dispose`). Calls
/// block on the JavaScript thread; a failing call renders nothing.
pub struct JsComponent {
    #[cfg(feature = "compatibility")]
    component: Option<JsRef>,
    render: Option<NativeRender>,
    input: Option<NativeInput>,
    handles_input: bool,
    wants_key_release: bool,
    focusable: bool,
}

type NativeRender = Box<dyn Fn(usize) -> Vec<String> + Send + Sync>;
type NativeInput = Box<dyn Fn(&str) + Send + Sync>;

impl JsComponent {
    #[cfg(feature = "compatibility")]
    pub fn new(component: JsRef) -> Self {
        let has = |name: &str| component.blocking_get(name).is_ok_and(|value| !value.is_undefined());
        let flags = (has("handleInput"), has("wantsKeyRelease"), has("focused"));
        Self {
            component: Some(component),
            render: None,
            input: None,
            handles_input: flags.0,
            wants_key_release: flags.1,
            focusable: flags.2,
        }
    }

    pub(super) fn native(render: impl Fn(usize) -> Vec<String> + Send + Sync + 'static) -> Self {
        Self {
            #[cfg(feature = "compatibility")]
            component: None,
            render: Some(Box::new(render)),
            input: None,
            handles_input: false,
            wants_key_release: false,
            focusable: false,
        }
    }

    pub(super) fn with_native_input(mut self, input: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.input = Some(Box::new(input));
        self.handles_input = true;
        self
    }

    pub(crate) fn property(&self, name: &str) -> Option<Value> {
        #[cfg(feature = "compatibility")]
        return self.component.as_ref()?.blocking_get(name).ok()?.as_json().cloned();
        #[cfg(not(feature = "compatibility"))]
        {
            let _name = name;
            None
        }
    }

    pub(crate) fn call_json(&self, method: &str, args: Vec<Value>) -> Option<Value> {
        #[cfg(feature = "compatibility")]
        return self
            .component
            .as_ref()?
            .blocking_call_method(method, args.into_iter().map(HostValue::Json).collect())
            .ok()
            .map(HostValue::into_json);
        #[cfg(not(feature = "compatibility"))]
        {
            let _call = (method, args);
            None
        }
    }

    /// Call `dispose()` when the component has one.
    pub fn dispose(&self) {
        #[cfg(feature = "compatibility")]
        if let Some(component) = &self.component {
            let _ = component.blocking_call_optional_method("dispose");
        }
    }
}

/// Calling a method only when the object has it.
#[cfg(feature = "compatibility")]
trait OptionalMethod {
    fn blocking_call_optional_method(&self, method: &str) -> Result<(), JsError>;
}

#[cfg(feature = "compatibility")]
impl OptionalMethod for JsRef {
    fn blocking_call_optional_method(&self, method: &str) -> Result<(), JsError> {
        if let HostValue::Ref(_) = self.blocking_get(method)? {
            self.blocking_call_method(method, Vec::new())?;
        }
        Ok(())
    }
}

impl Component for JsComponent {
    fn render(&mut self, width: usize) -> Vec<String> {
        if let Some(render) = &self.render {
            return render(width);
        }
        match self.call_json("render", vec![json!(width)]) {
            Some(Value::Array(lines)) => {
                lines.iter().map(|line| line.as_str().unwrap_or_default().to_string()).collect()
            }
            _ => Vec::new(),
        }
    }

    fn handle_input(&mut self, data: &str) {
        if let Some(input) = &self.input {
            input(data);
            return;
        }
        if self.handles_input {
            self.call_json("handleInput", vec![json!(data)]);
        }
    }

    fn handles_input(&self) -> bool {
        self.handles_input
    }

    fn wants_key_release(&self) -> bool {
        self.wants_key_release
    }

    fn captures_viewport_input(&self) -> bool {
        self.property("capturesViewportInput") == Some(Value::Bool(true))
    }

    fn invalidate(&mut self) {
        #[cfg(feature = "compatibility")]
        if let Some(component) = &self.component {
            let _ = component.blocking_call_optional_method("invalidate");
        }
    }

    fn is_focusable(&self) -> bool {
        self.focusable
    }

    fn set_focused(&mut self, focused: bool) {
        #[cfg(feature = "compatibility")]
        if let Some(component) = &self.component {
            let _ = component.blocking_set("focused", json!(focused).into());
        }
        #[cfg(not(feature = "compatibility"))]
        let _focused = focused;
    }

    fn container_children(&self) -> Option<Vec<ComponentRef>> {
        None
    }
}
