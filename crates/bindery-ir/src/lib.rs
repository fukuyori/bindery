//! Intermediate representation types for the Bindery PDF→EPUB pipeline.
//!
//! Each pipeline stage reads and writes JSON-serializable IR documents
//! defined here. See `docs/design.md` §5 for the full conceptual schema.

pub mod error;
pub mod extracted;
pub mod layout;
pub mod metadata;

pub use error::{BinderyError, Result};
