//! Shared routing engine used by the CLI and the MCP server.

use std::fs;
use std::path::{Path, PathBuf};

use crate::dsn::parse_dsn_with_diagnostics;
use crate::grid::{DEFAULT_MAX_CELLS_PER_LAYER, MapOptions, build_grid};
use crate::kicad;
use crate::model::{Board, Diagnostic};
use crate::router::RouterOptions;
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
    /// Maximum rip-up events per round; 0 removes the cap.
    pub max_ripups: u32,
    /// Consecutive passes without a new route before ending a round; 0 disables.
    pub pass_no_progress_limit: u32,
    /// Consecutive passes without a rip-up before ending a round; 0 disables.
    pub pass_no_ripup_limit: u32,
    /// Consecutive passes without beating the round best before ending it; 0 disables.
    pub pass_no_improvement_limit: u32,
    /// Stop a round when the full route, pending and rip-up-budget state repeats.
    pub cycle_detection: bool,
    /// Keep and return the best pass of a round instead of its final pass.
    pub keep_best_pass: bool,
    /// Optional explicit grid pitch in micrometres.
    pub grid_pitch_um: Option<f64>,
    /// Maximum grid cells on one layer before automatic coarsening.
    pub max_grid_cells_per_layer: usize,
    /// Maximum automatic finer-grid refinement levels.
    pub max_grid_refinements: u32,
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
    /// Consecutive rounds without improvement that stop negotiation (0 = off).
    pub stagnation_round_limit: u32,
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
            max_ripups: 200,
            pass_no_progress_limit: 1,
            pass_no_ripup_limit: 1,
            pass_no_improvement_limit: 0,
            cycle_detection: true,
            keep_best_pass: false,
            grid_pitch_um: None,
            max_grid_cells_per_layer: DEFAULT_MAX_CELLS_PER_LAYER,
            max_grid_refinements: 2,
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
            stagnation_round_limit: 2,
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
            max_ripups: self.max_ripups,
            pass_no_progress_limit: self.pass_no_progress_limit,
            pass_no_ripup_limit: self.pass_no_ripup_limit,
            pass_no_improvement_limit: self.pass_no_improvement_limit,
            cycle_detection: self.cycle_detection,
            keep_best_pass: self.keep_best_pass,
            map: MapOptions {
                pitch,
                copper_to_edge,
                plane_as_obstacle: self.plane_as_obstacle,
                gpu: self.gpu,
                max_cells_per_layer: self.max_grid_cells_per_layer,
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
            stagnation_round_limit: self.stagnation_round_limit,
            max_grid_refinements: self.max_grid_refinements,
            max_steps: self.max_steps,
            priority_net_classes: self.priority_net_classes.clone(),
            octilinear_style: self.octilinear_style,
        }
    }
}

/// Parses a DSN document and returns non-fatal input diagnostics.
///
/// # Errors
///
/// Returns a human-readable error when the design cannot be parsed.
pub fn parse_board_text_with_diagnostics(
    text: &str,
    name: &str,
) -> Result<(Board, Vec<Diagnostic>), String> {
    parse_dsn_with_diagnostics(text, name)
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
    /// Non-fatal input diagnostics from the primary design.
    pub diagnostics: Vec<Diagnostic>,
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
    let (mut board, diagnostics) = if extension(primary) == "json" {
        (
            kicad::parse_kicad_json(&text, &session_name)
                .map_err(|error| format!("cannot parse {}: {error}", primary.display()))?,
            Vec::new(),
        )
    } else {
        parse_dsn_with_diagnostics(&text, &session_name)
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
        diagnostics,
    })
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// Deterministic soft memory estimate for one routing job.
///
/// The estimate covers obstacle maps, history and per-worker search buffers.
/// It is used as a preflight admission check, not as an OS-enforced limit.
#[must_use]
pub fn estimate_routing_memory_mb(
    board: &Board,
    options: &RouterOptions,
    worker_threads: usize,
) -> u64 {
    let grid = build_grid(board, &options.map);
    let cells = u64::try_from(grid.cells()).unwrap_or(u64::MAX);
    let layers = u64::try_from(board.layers.len().max(1)).unwrap_or(u64::MAX);
    let classes = u64::try_from(board.classes.len().max(1)).unwrap_or(u64::MAX);
    let workers = u64::try_from(worker_threads.max(1)).unwrap_or(u64::MAX);
    let map_bytes = classes
        .saturating_mul(layers)
        .saturating_mul(cells)
        .saturating_mul(8);
    let history_bytes = cells.saturating_mul(4);
    let searcher_bytes = workers
        .saturating_mul(layers)
        .saturating_mul(cells)
        .saturating_mul(16);
    let fixed_bytes = 16 * 1024 * 1024_u64;
    map_bytes
        .saturating_add(history_bytes)
        .saturating_add(searcher_bytes)
        .saturating_add(fixed_bytes)
        .saturating_add((1024 * 1024) - 1)
        .div_euclid(1024 * 1024)
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "micrometre values are small positive lengths rounded to board units"
)]
fn round_to_i64(value: f64) -> i64 {
    value.round() as i64
}
