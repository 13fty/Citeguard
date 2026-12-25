//! Pure read-only sandboxed corpus inspection & PDF virtual-line tools.
//!
//! Compile-time layering invariant: depends ONLY on `ratm-domain`.

pub mod base;
pub mod corpus_tools;
pub mod pdf;
pub mod plan_tool;
pub mod registry;
pub mod sandbox;
pub mod submit_tool;
