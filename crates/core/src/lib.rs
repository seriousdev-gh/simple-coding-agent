//! A warning is a defect the next reader inherits: dead code is a lie about what
//! runs, an unused import about what is used. `cargo check` therefore fails this
//! crate on warnings — and with it `cargo test`, whose profile otherwise lets a
//! warning that only exists in `#[cfg(test)]` code slip past a plain check.
#![deny(warnings)]

pub mod agent;
pub mod agents_md;
pub mod compact;
pub mod daemon;
pub mod diff;
pub mod git;
pub mod image_fit;
pub mod jobs;
pub mod json_repair;
pub mod memory;
pub mod paths;
pub mod proc;
pub mod prompt;
pub mod provider;
pub mod recall;
pub mod repetition;
pub mod shellenv;
pub mod skills;
pub mod store;
pub mod subagent;
pub mod text;
pub mod tools;
pub mod types;

pub use types::*;

#[cfg(test)]
pub(crate) mod testing;
