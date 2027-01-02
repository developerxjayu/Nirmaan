//! Shared types. Nothing here knows about a UI or a particular model provider.

mod approval;
pub mod config;
mod event;
mod message;
pub mod net;
pub mod secrets;

pub use approval::for_approval;
pub use event::*;
pub use message::*;
