//! Read-only store view. All interpretation and ranking belong to the shared library.
pub mod filters;
pub mod reader;
pub mod view;
pub use view::{draw, View};
pub mod answers;
pub mod candidates;
pub mod health;
pub mod help;
pub mod notice;
pub mod session;
pub mod source;
