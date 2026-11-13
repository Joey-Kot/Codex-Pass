//! Wire-level adaptations shared by the HTTP handlers. The native Codex route
//! inspects a decoded copy, while the compatible routes may rewrite the body.
mod chat;
mod input;
mod sse;

pub use chat::{ChatStream, to_chat};
pub use input::{Prepared, inspect_responses, prepare_chat, prepare_responses};
pub use sse::{Collector, Event, SseError, SseParser};

#[cfg(test)]
mod tests;
