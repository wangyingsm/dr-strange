//! Agent runs as a content-addressed conversation tree (ROADMAP §19).
//!
//! A node's key is a hash of its parent's key and its message in canonical
//! form, so identical prefixes of different runs are one node and the tree's
//! branching is the model's jitter. This crate reads recorded runs, folds them
//! into a `<name>_runs` plane, and answers what the tree says.

pub mod ai_sdk;
pub mod anthropic;
pub mod canon;
pub mod checks;
pub mod claude_code;
pub mod codebuddy;
pub mod codex;
pub mod compare;
pub mod config;
pub mod diff;
pub mod diverge;
pub mod error;
pub mod fold;
pub mod forget;
pub mod gemini;
pub mod judge;
pub mod live;
pub mod lookup;
pub mod media;
pub mod mirror;
pub mod noise;
pub mod openai;
pub mod otlp;
pub mod outcome;
mod path;
pub mod pi;
pub mod responses;
pub mod rev;
pub mod runs;
pub mod shim;
pub mod show;
pub mod sig;
pub mod sse;
pub mod stamp;
pub mod stats;
pub mod thread;
pub mod tools;
pub mod wire;

pub use error::{Error, Result};
