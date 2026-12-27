//! Shared routing engine used by the CLI and the MCP server.

use std::fs;
use std::path::{Path, PathBuf};

use crate::drc::{DrcReport, check_board};
use crate::dsn::parse_dsn;
use crate::grid::MapOptions;
use crate::kicad;
use crate::model::Board;
use crate::router::{RouterOptions, RoutingResult, route_board};
use crate::specctra_rules;

/// Default copper-to-board-edge clearance in micrometres.
pub const DEFAULT_COPPER_TO_EDGE_UM: f64 = 250.0;

/// User-facing routing configuration before conversion to board units.
#[derive(Debug, Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "CLI feature switches map directly to independent routing stages"
)]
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
    /// Pre-place fanout vias for pads of high-pin-count components.
    pub fanout: bool,
    /// Minimum unique pins for a component to receive fanout vias.
    pub fanout_min_pins: usize,
    /// Add widened teardrop trace segments at pad-to-trace junctions.
    pub teardrops: bool,
    /// Negotiated-congestion rounds after the first pass (1 = off).
    pub negotiation_rounds: u32,
    /// Deterministic per-search step limit (0 = unlimited).
    pub max_steps: u64,
    /// Net class names routed before other connections.
    pub priority_net_classes: Vec<String>,
    /// Try GPU obstacle-map rasterization when built with the `gpu` feature.
    pub gpu: bool,
    /// Rewrite final traces into clearance-checked octilinear segments.
    pub octilinear_style: bool,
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
            fanout: false,
            fanout_min_pins: 12,
            teardrops: false,
            negotiation_rounds: 4,
            max_steps: 10_000_000,
            priority_net_classes: Vec::new(),
            gpu: cfg!(feature = "gpu"),
            octilinear_style: false,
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
                gpu: self.gpu,
            },
            optimizer: self.optimizer,
            optimizer_passes: self.optimizer_passes,
            optimizer_improvement_threshold_pct: self.optimizer_improvement_threshold,
            ignore_net_classes: self.ignore_net_classes.clone(),
            max_threads: self.max_threads,
            fanout: self.fanout,
            fanout_min_pins: self.fanout_min_pins,
            teardrops: self.teardrops,
            negotiation_rounds: self.negotiation_rounds,
            max_steps: self.max_steps,
            priority_net_classes: self.priority_net_classes.clone(),
            octilinear_style: self.octilinear_style,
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

/// A loaded design plus supplemental settings.
#[derive(Debug, Clone)]
pub struct LoadedDesign {
    /// Parsed board with supplemental rules applied.
    pub board: Board,
    /// Session name derived from the primary design filename.
    pub session_name: String,
    /// Copper-to-edge clearance from a `.kicad_pro`, if present.
    pub copper_to_edge_um: Option<f64>,
}

/// Loads a primary design (`.dsn` or `KiCad` `.json`) and optional supplemental
/// `.rules`, `.kicad_dru`, `.kicad_pro` and `.kicad_pcb` files.
///
/// # Errors
///
/// Returns a human-readable error when a file cannot be read, parsed or
/// applied.
pub fn load_design(paths: &[PathBuf]) -> Result<LoadedDesign, String> {
    if paths.is_empty() {
        return Err("no design input file specified".to_string());
    }
    let primary_index = paths
        .iter()
        .position(|path| extension(path) == "dsn")
        .or_else(|| paths.iter().position(|path| extension(path) == "json"))
        .ok_or_else(|| "no .dsn or KiCad .json design input specified".to_string())?;
    let primary = &paths[primary_index];
    let text = fs::read_to_string(primary)
        .map_err(|error| format!("cannot read {}: {error}", primary.display()))?;
    let session_name = primary
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("design")
        .to_string();
    let mut board = if extension(primary) == "json" {
        kicad::parse_kicad_json(&text, &session_name)
            .map_err(|error| format!("cannot parse {}: {error}", primary.display()))?
    } else {
        parse_board_text(&text, &session_name)
            .map_err(|error| format!("cannot parse {}: {error}", primary.display()))?
    };
    let mut copper_to_edge_um = None;
    for (index, path) in paths.iter().enumerate() {
        if index == primary_index {
            continue;
        }
        let supplemental = fs::read_to_string(path)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        match extension(path).as_str() {
            "rules" => specctra_rules::apply_rules(&mut board, &supplemental)
                .map_err(|error| format!("cannot apply {}: {error}", path.display()))?,
            "kicad_dru" => kicad::apply_kicad_dru(&mut board, &supplemental)
                .map_err(|error| format!("cannot apply {}: {error}", path.display()))?,
            "kicad_pro" => {
                let overrides = kicad::apply_kicad_pro(&mut board, &supplemental)
                    .map_err(|error| format!("cannot apply {}: {error}", path.display()))?;
                if let Some(value) = overrides.copper_to_edge_um {
                    copper_to_edge_um = Some(value);
                }
            }
            "kicad_pcb" => kicad::apply_kicad_pcb(&mut board, &supplemental)
                .map_err(|error| format!("cannot apply {}: {error}", path.display()))?,
            other => {
                return Err(format!(
                    "unsupported supplemental input {} ({other})",
                    path.display()
                ));
            }
        }
    }
    Ok(LoadedDesign {
        board,
        session_name,
        copper_to_edge_um,
    })
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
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
