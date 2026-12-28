//! Runtime do Orquestrador em Rust.
//!
//! Convive com `runtime/` (Python) sobre o mesmo `.orchestrator/data/orchestrator.db`
//! até a paridade. O que já foi portado, e o que falta, está em `README.md`.

pub mod agent;
pub mod ai_host;
pub mod analysis;
pub mod documentation;
pub mod error;
pub mod flow;
pub mod git_workspace;
pub mod integrity;
pub mod json;
pub mod loops;
pub mod models;
pub mod policies;
pub mod process;
mod prompts;
pub mod repository;
pub mod state;
pub mod testing;
pub mod text;
pub mod tools;
pub mod validation;
pub mod workspace;

pub use error::{Error, Result};
