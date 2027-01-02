//! rurouting — a headless Specctra DSN autorouter.
//!
//! The crate is organised as a small pipeline:
//! `dsn` parses a design into `model`, `geom` provides exact integer
//! geometry, `router` turns the model into routed copper and `ses` writes the
//! result. The command-line entry point is [`run`].

#![recursion_limit = "512"]

mod agent;
mod bga;
mod checkpoint;
mod cli;
mod connectivity;
mod dfm;
mod diff_pair;
mod drc;
mod dsn;
mod engine;
mod gcell;
mod geom;
#[cfg(feature = "gpu")]
mod gpu;
mod gpu_search;
mod grid;
mod intent;
mod kicad;
mod mcp;
mod mcp_config;
mod model;
mod placement;
mod portfolio;
mod profile;
mod router;
mod ses;
mod sexpr;
mod specctra_rules;
mod verify;

use std::process::ExitCode;

/// Runs the command-line program with the arguments after the binary name.
pub fn run(args: &[String]) -> ExitCode {
    cli::run(args)
}
