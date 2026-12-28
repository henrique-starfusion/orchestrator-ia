//! Runtime do Orquestrador em Rust.
//!
//! Convive com `runtime/` (Python) sobre o mesmo `.orchestrator/data/orchestrator.db`
//! até a paridade. O que já foi portado, e o que falta, está em `README.md`.

pub mod agent;
pub mod ai_host;
pub mod error;
pub mod git_workspace;
pub mod json;
pub mod models;
pub mod process;
pub mod repository;
pub mod state;
pub mod text;
pub mod tools;
pub mod workspace;

pub use error::{Error, Result};
