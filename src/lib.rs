//! Python-free foreground browser and async client for its private JSON-lines pipe.
#[cfg(not(all(
    target_arch = "x86_64",
    any(all(target_os = "linux", target_env = "gnu"), target_os = "windows")
)))]
compile_error!("Stealthish supports GNU/Linux x86-64 and Windows 11 x64.");
mod acquire;
mod blocker;
mod browser;
mod client;
mod command;
mod config;
mod data;
mod downloads;
mod framing;
mod identity;
mod install;
mod localcheck;
mod observe;
mod ownership;
pub mod release;
mod session;
mod transport;
mod verification;
pub use client::{BrowserMode, BrowserSession};
pub use command::cli;
#[cfg(windows)]
const BUILD_ID: &str = concat!(
    "stealthish/",
    env!("CARGO_PKG_VERSION"),
    "/win32-x64/protocol-1"
);
#[cfg(target_os = "linux")]
const BUILD_ID: &str = concat!(
    "stealthish/",
    env!("CARGO_PKG_VERSION"),
    "/linux-x64/protocol-1"
);
pub use data::{Fault, Result};
