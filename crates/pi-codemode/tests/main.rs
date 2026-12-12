//! The integration tests, built as one test binary; worker_admission.rs has its own (see Cargo.toml).

#[cfg(feature = "compatibility")]
mod common;
mod support;

#[cfg(feature = "compatibility")]
mod codemode_models;
#[cfg(feature = "compatibility")]
mod codemode_tool;
mod declarations;
#[cfg(feature = "compatibility")]
mod deterministic;
#[cfg(feature = "compatibility")]
mod loadout;
#[cfg(not(feature = "compatibility"))]
mod native_plan;
#[cfg(feature = "compatibility")]
mod sandbox;
#[cfg(feature = "compatibility")]
mod sandbox_limits;
#[cfg(feature = "compatibility")]
mod source;
mod tool_search;
