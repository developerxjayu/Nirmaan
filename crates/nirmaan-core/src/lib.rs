//! Shared types. Nothing here knows about a UI or a particular model provider.

pub mod config;
mod event;
mod message;

pub use event::*;
pub use message::*;
