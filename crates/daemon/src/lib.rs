//! Headless daemon: PTY host, IPC server, push events.

pub mod agy;
mod chat;
pub mod claude;
pub mod codex;
pub mod config;
pub mod generic;
pub mod kinds;
pub mod path_env;
pub mod paths;
mod ports;
pub mod pty;
pub mod server;
