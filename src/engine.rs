//! Shared routing engine used by the CLI and the MCP server.

use std::fs;
use std::path::Path;

use crate::drc::{DrcReport, check_board};
use crate::dsn::parse_dsn;
use crate::grid::MapOptions;
use crate::model::Board;
use crate::router::{RouterOptions, RoutingResult, route_board};

/// Default copper-to-board-edge clearance in micrometres.
pub const DEFAULT_COPPER_TO_EDGE_UM: f64 = 250.0;

/// User-facing routing configuration before conversion to board units.
#[derive(Debug, Clone)]
pub struct RouteConfig {
    /// Maximum routing passes.
    pub max_passes: u32,
    /// Optional explicit grid pitch in micrometres.
    pub grid_pitch_um: Option<f64>,
    /// Copper-to-edge clearance in micrometres.
    pub copper_to_edge_um: f64,
    /// Treat planes as obstacles for foreign nets.
    pub plane_as_obstacle: bool,
    /// Enable the post-route optimizer.
    pub optimizer: bool,
    /// Optimizer passes.
    pub optimizer_passes: u32,
    /// Optimizer improvement threshold in percent.
    pub optimizer_improvement_threshold: f64,
    /// Worker threads for speculative routing (0 = all available).
    pub max_threads: usize,
    /// Net class names that should not be routed.
    pub ignore_net_classes: Vec<String>,
}

impl Default for RouteConfig {
    fn default() -> Self {
        Self {
            max_passes: 10,
            grid_pitch_um: None,
            copper_to_edge_um: DEFAULT_COPPER_TO_EDGE_UM,
            plane_as_obstacle: false,
            optimizer: true,
            optimizer_passes: 2,
            optimizer_improvement_threshold: 2.5,
            max_threads: 0,
            ignore_net_classes: Vec::new(),
        }
    }
}

impl RouteConfig {
    /// Converts the configuration to board-unit router options.
    #[must_use]
    pub fn to_router_options(&self, board: &Board) -> RouterOptions {
        let units_per_micrometer = board.resolution.units_per_micrometer();
        let pitch = self
            .grid_pitch_um
            .map(|value| round_to_i64(value * units_per_micrometer).max(1));
        let copper_to_edge = round_to_i64(self.copper_to_edge_um * units_per_micrometer).max(0);
        RouterOptions {
            max_passes: self.max_passes,
            map: MapOptions {
                pitch,
                copper_to_edge,
                plane_as_obstacle: self.plane_as_obstacle,
            },
            optimizer: self.optimizer,
            optimizer_passes: self.optimizer_passes,
            optimizer_improvement_threshold_pct: self.optimizer_improvement_threshold,
            ignore_net_classes: self.ignore_net_classes.clone(),
            max_threads: self.max_threads,
        }
    }
}

/// Parses a DSN document into a board.
///
/// # Errors
///
/// Returns a human-readable error when the design cannot be parsed.
pub fn parse_board_text(text: &str, name: &str) -> Result<Board, String> {
    parse_dsn(text, name)
}

/// Loads a design file from disk.
///
/// # Errors
///
/// Returns a human-readable error when the file cannot be read or parsed.
pub fn load_board(path: &Path) -> Result<Board, String> {
    let text = fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let name = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("design");
    parse_board_text(&text, name)
        .map_err(|error| format!("cannot parse {}: {error}", path.display()))
}

/// Routes a board and checks the resulting copper.
#[must_use]
pub fn route_and_check(board: &Board, options: &RouterOptions) -> (RoutingResult, DrcReport) {
    let routing = route_board(board, options);
    let report = check_board(
        board,
        &routing.traces,
        &routing.vias,
        options.map.copper_to_edge,
    );
    (routing, report)
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "micrometre values are small positive lengths rounded to board units"
)]
fn round_to_i64(value: f64) -> i64 {
    value.round() as i64
}
