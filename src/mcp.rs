//! Reserved MCP entry point.
//!
//! The command is deliberately present but not implemented yet. It gives the
//! future MCP server a stable process entry point without pulling protocol
//! code into the router.

use std::process::ExitCode;

/// Runs the reserved MCP command.
pub fn run(_args: &[String]) -> ExitCode {
    eprintln!("rurouting: the MCP server entry point is reserved but not implemented yet.");
    ExitCode::from(3)
}
