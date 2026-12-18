//! pulse-ai — inference-layer polling and model inventory for Pulse AI
//! (Phase 2). A Rust port of the Swift build's AIEngines.swift +
//! ModelLibrary.swift, with host-parameterized probes for multi-Mac
//! awareness. Zero external crates.

pub mod engines;
pub mod http;
pub mod inventory;
pub mod json;
