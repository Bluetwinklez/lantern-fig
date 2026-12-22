mod plugin_commands;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod plugin_worker;
pub mod plugin_directory;
pub mod plugins;
pub mod widgets;
