#![forbid(unsafe_code)]

// rust-embed is only referenced when the SPA is embedded; keep cargo's unused_dependencies
// lint quiet for backend-only `dev-no-web` builds.
#[cfg(feature = "dev-no-web")]
use rust_embed as _;

pub mod auth;
pub mod cli;
pub mod error;
pub mod lifecycle;
pub mod net;
pub mod pipe;
pub mod proxy;
pub mod scratchpad;
pub mod server;
pub mod state;
pub mod transfer;
pub mod tui;
