//! Headless daemon: PTY host, IPC server, push events.

pub mod agy;
mod chat;
mod chat_formats;
mod chat_source;
#[cfg(target_os = "macos")]
mod chat_wal;
pub mod claude;
pub mod codex;
pub mod config;
pub mod generic;
mod helpers;
pub mod kinds;
pub mod path_env;
pub mod paths;
mod ports;
pub mod pty;
pub mod server;
mod resume;
mod secrets;
mod automations;
mod issues;
mod slack;
mod trust;
