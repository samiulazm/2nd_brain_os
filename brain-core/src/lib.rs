//! Prodigy Brain core.
//!
//! The vault is plain Markdown. This crate reads it as a memory: typed
//! notes (commitment, opportunity, goal, person), what is still open, what
//! is worth surfacing, and compact source-cited packs for a model.
//!
//! Callers: `mcp-server` (tools for outside AI clients) and the desktop app
//! (`app/src-tauri/src/brain_tools.rs`). Add memory logic here, not in
//! either caller.

/// Markdown and front-matter parsing.
///
/// This is the MCP server's own `workspace.rs`, compiled into this crate by
/// path rather than copied, so there is one parser and fixes from the
/// original project arrive with a normal merge.
#[allow(dead_code)]
#[path = "../../mcp-server/src/workspace.rs"]
pub mod vault;

pub mod brief;
pub mod calendar;
pub mod drafts;
pub mod mail;
pub mod numbers;
pub mod people;
pub mod privacy;
pub mod redact;
pub mod recent;
pub mod review;
pub mod memory;
