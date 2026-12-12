//! Extensions (upstream `core/extensions/*`): TypeScript and JavaScript extensions run unchanged
//! on the embedded pi-js runtime, one runtime per session. JavaScript host modules port the
//! upstream API and event runner; host operations in Rust reach the session, models, and UI.

pub mod autocomplete;
pub mod backend;
pub mod component;
pub(crate) mod convert;
pub mod inline;
pub mod loader;
mod login_bridge;
#[cfg(feature = "compatibility")]
mod modules;
mod native_host;
#[cfg(feature = "compatibility")]
mod native_provider;
mod native_transport;
mod ops;
#[cfg(feature = "compatibility")]
mod ops_ai;
mod ops_async;
#[cfg(feature = "compatibility")]
mod ops_builtins;
mod ops_host;
#[cfg(feature = "compatibility")]
mod ops_sdk;
#[cfg(feature = "compatibility")]
mod ops_sdk_create;
#[cfg(feature = "compatibility")]
mod ops_sdk_model_runtime;
#[cfg(feature = "compatibility")]
mod ops_sdk_packages;
#[cfg(feature = "compatibility")]
mod ops_sdk_resources;
#[cfg(feature = "compatibility")]
mod ops_sdk_settings;
#[cfg(feature = "compatibility")]
mod ops_sdk_storage;
mod ops_session;
mod ops_ui;
mod provider;
mod provider_hooks;
pub mod registry;
mod replace;
pub mod rpc;
pub mod runner;
#[cfg(all(test, feature = "compatibility"))]
mod sdk_settings_tests;
mod session;
#[cfg(all(test, feature = "compatibility"))]
mod session_entries_tests;
#[cfg(feature = "compatibility")]
pub(crate) mod shell;
pub mod tool;
mod tui_hooks;
pub(crate) mod values;
pub mod vendor;

pub use component::{ComponentFactory, ComponentKind, CustomRequest, JsComponent};
pub use inline::{InlineExtension, inline_path};
pub use loader::{LoadEntry, discover_extensions_in_dir, load_entries, resolve_extension_entries};
pub use registry::{
    BuiltinReplacement, CommandInfo, FlagInfo, LoadedExtension, Registry, ShortcutInfo, ToolDescriptor,
};
pub use runner::{
    ExtensionBindings, ExtensionError, ExtensionErrorFn, ExtensionLoadError, ExtensionRunner, ShutdownFn,
};
pub use session::{LoadOptions, LoadedExtensions, load_extensions};
pub use tool::ExtensionTool;
pub use tui_hooks::{MESSAGE_DISPLAY_LIMIT, TerminalInputVerdict, ToolRenderRequest, ToolRendererInfo};
