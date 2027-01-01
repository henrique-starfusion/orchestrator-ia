//! Runtime do Orquestrador em Rust.
//!
//! Convive com `runtime/` (Python) sobre o mesmo `.orchestrator/data/orchestrator.db`
//! até a paridade. O que já foi portado, e o que falta, está em `README.md`.

pub mod agent;
pub mod ai_host;
pub mod analysis;
pub mod background;
mod chain;
pub mod checkpoint;
mod conversation;
pub mod documentation;
pub mod error;
mod failures;
pub mod flow;
pub mod git_workspace;
pub mod guidance;
mod handshake;
pub mod integrity;
pub mod json;
pub mod learnings;
pub mod loops;
pub mod mcp;
pub mod models;
pub mod policies;
pub mod process;
pub mod progress;
mod prompts;
pub mod redact;
pub mod repository;
pub mod request;
pub mod scope;
pub mod server;
pub mod state;
mod suite_lock;
pub mod testing;
pub mod text;
pub mod tools;
pub mod validation;
pub mod view;
pub mod watch;
pub mod workspace;

pub use error::{Error, Result};
pub use handshake::runtime_identity;
