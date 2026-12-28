//! Shared routing engine used by the CLI and the MCP server.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::dfm::DfmOptions;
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
    /// Step cost added for a via.
    pub via_cost: u32,
    /// Extra step cost for crossing a foreign net in a soft search.
    pub foreign_net_penalty: u32,
    /// History cost added per failed connection.
    pub history_step: u32,
    /// History corridor width in grid pitches on each side.
    pub history_band_pitches: u32,
    /// Reverse-reachability pruning budget in cells; 0 disables pruning.
    pub reachability_budget_cells: usize,
    /// Optimizer weighted via penalty in grid pitches.
    pub optimizer_via_penalty_pitches: u32,
    /// Optimizer reroute threshold as a percent above direct length.
    pub optimizer_detour_threshold_percent: f64,
    /// Try a no-via optimizer reroute when the route has vias.
    pub optimizer_no_via_retry: bool,
    /// Multiplicative pitch factor between refinement levels.
    pub grid_refinement_factor: u32,
    /// Retry the same grid sequentially after a multithreaded attempt.
    pub sequential_retry_enabled: bool,
    /// Worker threads used by refinement attempts; 0 uses all available.
    pub refinement_threads: usize,
    /// Minimize fanout ring distance in grid cells.
    pub fanout_min_distance_cells: u32,
    /// Maximize fanout ring distance in grid cells.
    pub fanout_max_distance_cells: u32,
    /// Teardrop width ratio to trace width.
    pub teardrop_width_ratio: f64,
    /// Teardrop length ratio to trace width.
    pub teardrop_length_ratio: f64,
    /// Minimum teardrop length in micrometres; 0 removes the lower bound.
    pub teardrop_min_length_um: f64,
    /// Maximum teardrop length in micrometres; 0 removes the upper bound.
    pub teardrop_max_length_um: f64,
    /// Minimum teardrop width in micrometres; 0 removes the lower bound.
    pub teardrop_min_width_um: f64,
    /// Maximum teardrop width in micrometres; 0 removes the upper bound.
    pub teardrop_max_width_um: f64,
    /// Maximum octilinear simplification iterations per trace.
    pub octilinear_max_iterations: u32,
    /// Adaptive pitch divisor applied to the minimum clearance.
    pub adaptive_grid_pitch_divisor: f64,
    /// Lower adaptive pitch bound in micrometres.
    pub adaptive_grid_pitch_min_um: f64,
    /// Upper adaptive pitch bound and no-clearance fallback in micrometres.
    pub adaptive_grid_pitch_max_um: f64,
    /// GPU adapter name substring, or `auto`.
    pub gpu_adapter: String,
    /// GPU backend selection: `auto`, `vulkan` or `dx12`.
    pub gpu_backend: String,
    /// Maximum layer-cells allowed on the GPU.
    pub gpu_max_elements: u32,
    /// Maximum GPU work tiles per rasterization.
    pub gpu_max_tiles: usize,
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
    /// Board-level trace angle policy: `45_degree`, `90_degree` or `any_angle`.
    pub angle_restriction: String,
    /// Allow a via center inside a same-net SMD pad.
    pub via_in_pad: bool,
    /// Allow via copper to touch same-net SMD pad copper.
    pub via_touching_pad: bool,
    /// Minimum edge-to-edge drill spacing between every pair of vias.
    pub hole_to_hole_clearance_um: f64,
    /// Minimum edge-to-edge spacing between a via drill and foreign copper.
    pub hole_clearance_um: f64,
    /// Per-via-padstack drill diameters in micrometres.
    pub via_drills_um: BTreeMap<String, f64>,
    /// Fallback via drill diameter in micrometres when no mapping applies.
    pub default_via_drill_um: Option<f64>,
    /// Write a checkpoint on every global-best routed-count gain.
    pub checkpoint_on_best: bool,
    /// Minimum interval between interval-throttled checkpoint writes in
    /// milliseconds; 0 disables the interval trigger.
    pub checkpoint_interval_ms: u64,
    /// Run and write a DRC report with each checkpoint.
    pub checkpoint_drc: bool,
    /// Optional separate live-best SES path; defaults to `output`.
    pub checkpoint_output: Option<String>,
    /// Optional separate live-best DRC path; defaults to `drc_output`.
    pub checkpoint_drc_output: Option<String>,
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
            via_cost: 80,
            foreign_net_penalty: 200,
            history_step: 10,
            history_band_pitches: 8,
            reachability_budget_cells: 2048,
            optimizer_via_penalty_pitches: 10,
            optimizer_detour_threshold_percent: 50.0,
            optimizer_no_via_retry: true,
            grid_refinement_factor: 2,
            sequential_retry_enabled: true,
            refinement_threads: 1,
            fanout_min_distance_cells: 2,
            fanout_max_distance_cells: 16,
            teardrop_width_ratio: 2.0,
            teardrop_length_ratio: 2.0,
            teardrop_min_length_um: 0.0,
            teardrop_max_length_um: 0.0,
            teardrop_min_width_um: 0.0,
            teardrop_max_width_um: 0.0,
            octilinear_max_iterations: 3,
            adaptive_grid_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
            adaptive_grid_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
            adaptive_grid_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
            gpu_adapter: "auto".to_string(),
            gpu_backend: "auto".to_string(),
            gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
            gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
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
            angle_restriction: "45_degree".to_string(),
            via_in_pad: false,
            via_touching_pad: false,
            hole_to_hole_clearance_um: crate::dfm::DEFAULT_HOLE_TO_HOLE_CLEARANCE_UM,
            hole_clearance_um: crate::dfm::DEFAULT_HOLE_CLEARANCE_UM,
            via_drills_um: BTreeMap::new(),
            default_via_drill_um: None,
            checkpoint_on_best: false,
            checkpoint_interval_ms: 0,
            checkpoint_drc: false,
            checkpoint_output: None,
            checkpoint_drc_output: None,
        }
    }
}

impl RouteConfig {
    /// Validates route option ranges before they reach the router.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error for a non-finite, negative or
    /// contradictory value.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(pitch) = self.grid_pitch_um
            && (!pitch.is_finite() || pitch <= 0.0)
        {
            return Err("grid_pitch_um must be a finite positive number".to_string());
        }
        if self.max_grid_cells_per_layer == 0 {
            return Err("max_grid_cells_per_layer must be at least 1".to_string());
        }
        for (name, value) in [
            (
                "adaptive_grid_pitch_divisor",
                self.adaptive_grid_pitch_divisor,
            ),
            (
                "adaptive_grid_pitch_min_um",
                self.adaptive_grid_pitch_min_um,
            ),
            (
                "adaptive_grid_pitch_max_um",
                self.adaptive_grid_pitch_max_um,
            ),
        ] {
            if !value.is_finite() || value <= 0.0 {
                return Err(format!("{name} must be a finite positive number"));
            }
        }
        if self.adaptive_grid_pitch_max_um < self.adaptive_grid_pitch_min_um {
            return Err(
                "adaptive_grid_pitch_max_um must not be below adaptive_grid_pitch_min_um"
                    .to_string(),
            );
        }
        if self.grid_refinement_factor < 2 {
            return Err("grid_refinement_factor must be at least 2".to_string());
        }
        if !self.optimizer_improvement_threshold.is_finite()
            || self.optimizer_improvement_threshold < 0.0
        {
            return Err(
                "optimizer_improvement_threshold must be a finite non-negative number".to_string(),
            );
        }
        if !self.optimizer_detour_threshold_percent.is_finite()
            || self.optimizer_detour_threshold_percent < 0.0
        {
            return Err(
                "optimizer_detour_threshold_percent must be a finite non-negative number"
                    .to_string(),
            );
        }
        if self.fanout_max_distance_cells < self.fanout_min_distance_cells {
            return Err(
                "fanout_max_distance_cells must not be below fanout_min_distance_cells".to_string(),
            );
        }
        for (name, value) in [
            ("teardrop_width_ratio", self.teardrop_width_ratio),
            ("teardrop_length_ratio", self.teardrop_length_ratio),
        ] {
            if !value.is_finite() || value <= 0.0 {
                return Err(format!("{name} must be a finite positive number"));
            }
        }
        for (name, value) in [
            ("teardrop_min_length_um", self.teardrop_min_length_um),
            ("teardrop_max_length_um", self.teardrop_max_length_um),
            ("teardrop_min_width_um", self.teardrop_min_width_um),
            ("teardrop_max_width_um", self.teardrop_max_width_um),
        ] {
            if !value.is_finite() || value < 0.0 {
                return Err(format!("{name} must be a finite non-negative number"));
            }
        }
        if self.teardrop_max_length_um > 0.0
            && self.teardrop_max_length_um < self.teardrop_min_length_um
        {
            return Err(
                "teardrop_max_length_um must not be below teardrop_min_length_um".to_string(),
            );
        }
        if self.teardrop_max_width_um > 0.0
            && self.teardrop_max_width_um < self.teardrop_min_width_um
        {
            return Err(
                "teardrop_max_width_um must not be below teardrop_min_width_um".to_string(),
            );
        }
        if self.gpu_adapter.trim().is_empty() {
            return Err("gpu_adapter must be 'auto' or a non-empty adapter name".to_string());
        }
        crate::grid::GpuBackend::parse(&self.gpu_backend)?;
        if self.gpu_max_elements == 0 {
            return Err("gpu_max_elements must be at least 1".to_string());
        }
        if self.gpu_max_tiles == 0 {
            return Err("gpu_max_tiles must be at least 1".to_string());
        }
        self.validate_dfm()?;
        self.validate_checkpoint_paths()?;
        Ok(())
    }

    fn validate_dfm(&self) -> Result<(), String> {
        crate::router::AngleRestriction::parse(&self.angle_restriction)?;
        if !self.hole_to_hole_clearance_um.is_finite() || self.hole_to_hole_clearance_um < 0.0 {
            return Err(
                "hole_to_hole_clearance_um must be a non-negative finite number".to_string(),
            );
        }
        if !self.hole_clearance_um.is_finite() || self.hole_clearance_um < 0.0 {
            return Err("hole_clearance_um must be a non-negative finite number".to_string());
        }
        for (name, value) in &self.via_drills_um {
            if name.trim().is_empty() {
                return Err("via_drills_um keys must be non-empty padstack names".to_string());
            }
            if !value.is_finite() || *value <= 0.0 {
                return Err(format!(
                    "via_drills_um['{name}'] must be a positive finite number"
                ));
            }
        }
        if let Some(value) = self.default_via_drill_um
            && (!value.is_finite() || value <= 0.0)
        {
            return Err("default_via_drill_um must be a positive finite number".to_string());
        }
        Ok(())
    }

    fn validate_checkpoint_paths(&self) -> Result<(), String> {
        validate_checkpoint_path("checkpoint_output", self.checkpoint_output.as_deref())?;
        validate_checkpoint_path(
            "checkpoint_drc_output",
            self.checkpoint_drc_output.as_deref(),
        )
    }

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
                adaptive_pitch_divisor: self.adaptive_grid_pitch_divisor,
                adaptive_pitch_min_um: self.adaptive_grid_pitch_min_um,
                adaptive_pitch_max_um: self.adaptive_grid_pitch_max_um,
                gpu_adapter: if self.gpu_adapter.eq_ignore_ascii_case("auto")
                    || self.gpu_adapter.trim().is_empty()
                {
                    None
                } else {
                    Some(self.gpu_adapter.clone())
                },
                gpu_backend: crate::grid::GpuBackend::parse(&self.gpu_backend)
                    .unwrap_or(crate::grid::GpuBackend::Auto),
                gpu_max_elements: self.gpu_max_elements,
                gpu_max_tiles: self.gpu_max_tiles,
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
            via_cost: self.via_cost,
            foreign_net_penalty: self.foreign_net_penalty,
            history_step: self.history_step,
            history_band_pitches: self.history_band_pitches,
            reachability_budget_cells: self.reachability_budget_cells,
            optimizer_via_penalty_pitches: self.optimizer_via_penalty_pitches,
            optimizer_detour_threshold_percent: self.optimizer_detour_threshold_percent,
            optimizer_no_via_retry: self.optimizer_no_via_retry,
            grid_refinement_factor: self.grid_refinement_factor,
            sequential_retry_enabled: self.sequential_retry_enabled,
            refinement_threads: self.refinement_threads,
            fanout_min_distance_cells: self.fanout_min_distance_cells,
            fanout_max_distance_cells: self.fanout_max_distance_cells,
            teardrop_width_ratio: self.teardrop_width_ratio,
            teardrop_length_ratio: self.teardrop_length_ratio,
            teardrop_min_length_um: self.teardrop_min_length_um,
            teardrop_max_length_um: self.teardrop_max_length_um,
            teardrop_min_width_um: self.teardrop_min_width_um,
            teardrop_max_width_um: self.teardrop_max_width_um,
            octilinear_max_iterations: self.octilinear_max_iterations,
            max_steps: self.max_steps,
            priority_net_classes: self.priority_net_classes.clone(),
            octilinear_style: self.octilinear_style,
            angle_restriction: crate::router::AngleRestriction::parse(&self.angle_restriction)
                .unwrap_or_default(),
            dfm: resolve_dfm_options(board, self),
        }
    }
}

/// Resolves per-via-padstack drill diameters from explicit mappings, `KiCad`
/// project data, board definitions and the configured fallback.
#[must_use]
pub fn resolve_dfm_options(board: &Board, config: &RouteConfig) -> DfmOptions {
    let units_per_micrometer = board.resolution.units_per_micrometer();
    let convert = |micrometres: f64| {
        if units_per_micrometer > 0.0 {
            round_to_i64(micrometres * units_per_micrometer).max(1)
        } else {
            0
        }
    };
    let via_drills = board
        .vias
        .iter()
        .enumerate()
        .map(|(index, definition)| {
            if let Some(value) = config.via_drills_um.get(&definition.name) {
                return Some(convert(*value));
            }
            if let Some(drill) = definition.drill {
                return Some(drill);
            }
            let class_drill = board
                .classes
                .iter()
                .filter(|class| {
                    class.via_drill.is_some()
                        && (class.use_via == Some(index) || class.use_via.is_none())
                })
                .filter_map(|class| class.via_drill)
                .max();
            if class_drill.is_some() {
                return class_drill;
            }
            config.default_via_drill_um.map(convert)
        })
        .collect();
    DfmOptions {
        via_in_pad: config.via_in_pad,
        via_touching_pad: config.via_touching_pad,
        hole_to_hole_clearance: convert(config.hole_to_hole_clearance_um),
        hole_clearance: convert(config.hole_clearance_um),
        via_drills,
    }
}

fn validate_checkpoint_path(name: &str, value: Option<&str>) -> Result<(), String> {
    if value.is_some_and(|path| path.trim().is_empty()) {
        return Err(format!("{name} must be a non-empty path"));
    }
    Ok(())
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoutingMemoryEstimate {
    /// Per-class obstacle maps.
    pub map_bytes: u64,
    /// Congestion history cells.
    pub history_bytes: u64,
    /// Per-worker search buffers.
    pub searcher_bytes: u64,
    /// Fixed overhead.
    pub fixed_bytes: u64,
    /// Rounded-up total in MiB.
    pub total_mb: u64,
}

/// Returns the full preflight memory estimate breakdown.
#[must_use]
pub fn estimate_routing_memory_breakdown(
    board: &Board,
    options: &RouterOptions,
    worker_threads: usize,
) -> RoutingMemoryEstimate {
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
    let total_bytes = map_bytes
        .saturating_add(history_bytes)
        .saturating_add(searcher_bytes)
        .saturating_add(fixed_bytes);
    let total_mb = total_bytes
        .saturating_add((1024 * 1024) - 1)
        .div_euclid(1024 * 1024);
    RoutingMemoryEstimate {
        map_bytes,
        history_bytes,
        searcher_bytes,
        fixed_bytes,
        total_mb,
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "micrometre values are small positive lengths rounded to board units"
)]
fn round_to_i64(value: f64) -> i64 {
    value.round() as i64
}
