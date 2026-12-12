//! The Changes panel: the comparison a view belongs to, the two viewers of one
//! diff, the ceilings that decide what gets painted, and the commit chooser.
//!
//! One file per question the panel answers. Each is a child of this module, so
//! `use super::*` still reaches the app's internals and the shared GUI harness —
//! a test that lost its view of the private state would stop being one.
mod commits;
mod paint;
mod panel;
mod review;
mod views;

use super::*;
