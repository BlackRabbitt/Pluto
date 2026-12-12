pub mod agent;
pub mod api;
pub mod diagnostics;
pub mod history;
pub mod model_fallback;
pub mod packages;
pub mod providers;
pub mod tools;
pub mod vm_inference;
#[cfg(unix)]
pub mod vm_ltm;

pub const ASSISTANT_NAME: &str = "Pluto";
