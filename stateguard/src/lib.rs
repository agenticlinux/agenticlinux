//! stateguard: a numbered, append-only history of the files under protected
//! directory trees, and undo. See README.md.

// The casts of stat fields are no-ops on x86_64 and needed on 32-bit targets.
#![allow(clippy::unnecessary_cast)]

pub mod apply;
pub mod cli;
pub mod codec;
pub mod config;
pub mod deploy;
pub mod engine;
pub mod error;
pub mod failpoint;
pub mod glob;
pub mod model;
pub mod scan;
pub mod service;
pub mod store;
pub mod sys;
