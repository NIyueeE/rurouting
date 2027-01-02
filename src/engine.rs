//! Shared routing engine used by the CLI and the MCP server.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::dfm::{DfmOptions, FixedInputDfmPolicy};
use crate::drc::DrcReport;
use crate::dsn::parse_dsn_with_fixed_copper_map;
use crate::grid::{DEFAULT_MAX_CELLS_PER_LAYER, MapOptions, build_grid};
use crate::intent::{ROUTING_INTENT_FILE_NAME, RoutingIntent, is_routing_intent_path};
use crate::kicad;
use crate::model::{Board, Diagnostic, FixedCopperSummary};
use crate::placement::PlacementConfig;
use crate::router::RouterOptions;
use crate::specctra_rules;
use crate::verify::VerifySesMode;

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
    /// Stop negotiation early when non-improving rounds repeat or alternate
    /// their failed-connection set.
    pub oscillation_detection: bool,
    /// Consecutive repeated or alternating failed sets without improvement
    /// that stop negotiation; 0 disables the early stop.
    pub oscillation_round_limit: u32,
    /// Try alternate window configurations after the baseline window repair
    /// leaves connections unrouted (opt-in; off by default).
    pub window_repair_alternates: bool,
    /// Keep and return the best pass of a round instead of its final pass.
    pub keep_best_pass: bool,
    /// SES verification policy: `auto` (default), `always` or `never`.
    pub verify_ses: VerifySesMode,
    /// Optional explicit grid pitch in micrometres.
    pub grid_pitch_um: Option<f64>,
    /// Maximum grid cells on one layer before automatic coarsening.
    pub max_grid_cells_per_layer: usize,
    /// Maximum automatic finer-grid refinement levels.
    pub max_grid_refinements: u32,
    /// Optional pad-escape neckdown width in micrometres. `None` keeps the
    /// automatic 90% class-width neckdown; a set value is an absolute target
    /// that may go below the narrowest class width.
    pub pad_escape_width_um: Option<f64>,
    /// Step cost added for a via.
    pub via_cost: u32,
    /// Extra step cost for crossing a foreign net in a soft search.
    pub foreign_net_penalty: u32,
    /// History cost added per failed connection.
    pub history_step: u32,
    /// History corridor width in grid pitches on each side.
    pub history_band_pitches: u32,
    /// Opt-in PathFinder-style present-congestion cost for soft/rip-up
    /// searches, plus overuse history feedback in negotiation rounds.
    pub present_congestion: bool,
    /// Step cost per unit of present-congestion load in a soft search.
    pub present_congestion_weight: u32,
    /// Extra history deposited on present-congested corridor cells of failed
    /// connections; 0 disables the feedback.
    pub present_congestion_history_step: u32,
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
    /// GPU map rasterization policy: `auto`, `always` or `off`.
    pub gpu_policy: String,
    /// Map builds kept on the CPU before the auto policy may use the GPU.
    pub gpu_min_builds: u32,
    /// Lower bound of the auto-policy element window in layer-cells.
    pub gpu_auto_min_elements: u32,
    /// Upper bound of the auto-policy element window in layer-cells.
    pub gpu_auto_max_elements: u32,
    /// Master switch for the GPU hybrid search when built with the gpu
    /// feature. An explicit `true` without a policy keeps the legacy meaning
    /// `always`; the option boundary resolves the pair before routing.
    pub gpu_search_enabled: bool,
    /// GPU search scheduling policy: `auto` (default board gate), `always`
    /// or `off`.
    pub gpu_search_policy: String,
    /// CPU A* node threshold before a search may switch to the GPU field.
    pub gpu_search_min_nodes: u64,
    /// GPU hybrid search mode: `prune` (default) or `path`.
    pub gpu_search_mode: String,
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
    /// Nets declared pour-deferred or fixed physical obstacles by routing
    /// intent; they are not routing targets but stay in the obstacle map and
    /// real DRC.
    pub routing_intent: crate::intent::RoutingIntent,
    /// Pre-place fanout vias for pads of high-pin-count components.
    pub fanout: bool,
    /// Minimum unique pins for a component to receive fanout vias.
    pub fanout_min_pins: usize,
    /// Geometry-based BGA escape/fanout policy: `auto`, `on` or `off`.
    pub bga_escape: String,
    /// Minimum single-layer SMD pads for a BGA-like pad array.
    pub bga_escape_min_pads: usize,
    /// Explicit differential-pair metadata document.
    pub diff_pairs: crate::diff_pair::DiffPairs,
    /// Pair-aware routing policy: `auto`, `on` or `off`.
    pub diff_pair_routing: String,
    /// Shorter-net length equalization policy: `auto`, `on` or `off`.
    pub diff_pair_meander: String,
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
    /// Opt-in copper-cell mid-trace attach for multi-pin nets.
    pub copper_attach: bool,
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
    /// Policy for fixed-input via DFM findings: `error`, `warn` or `ignore`.
    pub via_dfm_fixed_copper: String,
    /// Mapping from DSN keepout/wire/via names to net names for fixed copper.
    pub fixed_copper_nets: BTreeMap<String, String>,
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
    /// Router-guided placement micro-adjustment search.
    pub placement: PlacementConfig,
    /// Enable opt-in coarse G-Cell corridor guidance.
    pub gcell_enabled: bool,
    /// Explicit coarse G-Cell pitch in micrometres; `None` selects adaptive.
    pub gcell_pitch_um: Option<f64>,
    /// Maximum coarse negotiation iterations.
    pub gcell_max_iterations: u32,
    /// Present-congestion weight per overflowing coarse unit.
    pub gcell_present_weight: u32,
    /// History weight per overflowing coarse unit.
    pub gcell_history_weight: u32,
    /// Coarse via transition cost.
    pub gcell_via_cost: u32,
    /// Coarse bend cost per direction change.
    pub gcell_bend_cost: u32,
    /// Corridor dilation radius in coarse cells.
    pub gcell_corridor_dilation: u32,
    /// Multiplier applied to the off-corridor entry penalty.
    pub gcell_off_penalty_factor: f64,
    /// Capacity scale in permille.
    pub gcell_capacity_scale_permille: u32,
    /// Enable opt-in deterministic portfolio racing across router variants.
    pub portfolio_enabled: bool,
    /// Auto-gate the G-Cell portfolio variant: run it only when deterministic
    /// baseline evidence marks the board hard and structurally safe.
    pub portfolio_auto: bool,
    /// Ordered variant names considered by portfolio racing.
    pub portfolio_variants: Vec<String>,
    /// Maximum number of variants run by one route.
    pub portfolio_max_variants: usize,
    /// Adaptive coarse-cell budget that keeps the 0.5 mm pitch.
    pub gcell_target_cells: usize,
    /// Hard per-layer coarse-cell cap.
    pub gcell_max_cells: usize,
    /// Maximum deterministic coarse A* expansions per plan.
    pub gcell_max_expansions: u64,
    /// Maximum coarse A* expansions per connection (0 = unlimited).
    pub gcell_max_expansions_per_connection: u64,
    /// Allow coarse guidance in last-mile repairs.
    pub gcell_repair_guidance: bool,
    /// Minimum coarse path length in cells that still receives a guide.
    pub gcell_min_corridor_cells: u32,
    /// Ignore the coarse layer mask when matching corridors.
    pub gcell_layer_agnostic: bool,
    /// Guide dense-bus and layer-biased links.
    pub gcell_guide_bus_links: bool,
    /// Negotiation rounds that apply coarse corridors; 0 = all rounds.
    pub gcell_max_guided_rounds: u32,
    /// Skip G-Cell on boards with a wide crossing dense bus.
    pub gcell_gate_wide_bus: bool,
    /// Connection count below which the small-board gate may skip planning.
    pub gcell_min_connections: u64,
    /// Fine-grid cell count below which the small-board gate may skip planning.
    pub gcell_min_grid_cells: u64,
    /// Maximum coarse negotiation iterations that still emit guides; 0 disables.
    pub gcell_max_plan_iterations: u32,
}

impl Default for RouteConfig {
    #[expect(
        clippy::too_many_lines,
        reason = "the flat default mirrors the public route option surface"
    )]
    fn default() -> Self {
        Self {
            max_passes: 10,
            max_ripups: 200,
            pass_no_progress_limit: 1,
            pass_no_ripup_limit: 1,
            pass_no_improvement_limit: 0,
            cycle_detection: true,
            oscillation_detection: true,
            oscillation_round_limit: 2,
            window_repair_alternates: false,
            keep_best_pass: false,
            verify_ses: VerifySesMode::Auto,
            grid_pitch_um: None,
            max_grid_cells_per_layer: DEFAULT_MAX_CELLS_PER_LAYER,
            max_grid_refinements: 2,
            pad_escape_width_um: None,
            via_cost: 80,
            foreign_net_penalty: 200,
            history_step: 10,
            history_band_pitches: 8,
            present_congestion: false,
            present_congestion_weight: 8,
            present_congestion_history_step: 0,
            reachability_budget_cells: 100_000,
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
            gpu_policy: "auto".to_string(),
            gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
            gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
            gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
            gpu_search_enabled: true,
            gpu_search_policy: crate::gpu_search::DEFAULT_GPU_SEARCH_POLICY.to_string(),
            gpu_search_min_nodes: crate::gpu_search::DEFAULT_GPU_SEARCH_MIN_NODES,
            gpu_search_mode: "prune".to_string(),
            copper_to_edge_um: DEFAULT_COPPER_TO_EDGE_UM,
            plane_as_obstacle: false,
            optimizer: true,
            optimizer_passes: 2,
            optimizer_improvement_threshold: 2.5,
            max_threads: 0,
            ignore_net_classes: Vec::new(),
            routing_intent: crate::intent::RoutingIntent::default(),
            fanout: false,
            fanout_min_pins: 12,
            bga_escape: "off".to_string(),
            bga_escape_min_pads: crate::bga::DEFAULT_BGA_MIN_PADS,
            diff_pairs: crate::diff_pair::DiffPairs::default(),
            diff_pair_routing: "auto".to_string(),
            diff_pair_meander: "auto".to_string(),
            teardrops: false,
            negotiation_rounds: 4,
            stagnation_round_limit: 2,
            max_steps: 10_000_000,
            priority_net_classes: Vec::new(),
            gpu: cfg!(feature = "gpu"),
            octilinear_style: false,
            copper_attach: false,
            angle_restriction: "45_degree".to_string(),
            via_in_pad: false,
            via_touching_pad: false,
            hole_to_hole_clearance_um: crate::dfm::DEFAULT_HOLE_TO_HOLE_CLEARANCE_UM,
            hole_clearance_um: crate::dfm::DEFAULT_HOLE_CLEARANCE_UM,
            via_drills_um: BTreeMap::new(),
            default_via_drill_um: None,
            via_dfm_fixed_copper: "warn".to_string(),
            fixed_copper_nets: BTreeMap::new(),
            checkpoint_on_best: false,
            checkpoint_interval_ms: 0,
            checkpoint_drc: false,
            checkpoint_output: None,
            checkpoint_drc_output: None,
            placement: PlacementConfig::default(),
            gcell_enabled: false,
            gcell_pitch_um: None,
            gcell_max_iterations: 4,
            gcell_present_weight: 60,
            gcell_history_weight: 40,
            gcell_via_cost: 20,
            gcell_bend_cost: 2,
            gcell_corridor_dilation: 1,
            gcell_off_penalty_factor: 0.5,
            gcell_capacity_scale_permille: 1000,
            portfolio_enabled: crate::portfolio::DEFAULT_PORTFOLIO_ENABLED,
            portfolio_auto: crate::portfolio::DEFAULT_PORTFOLIO_AUTO,
            portfolio_variants: crate::portfolio::DEFAULT_PORTFOLIO_VARIANTS
                .iter()
                .map(|name| (*name).to_string())
                .collect(),
            portfolio_max_variants: crate::portfolio::DEFAULT_PORTFOLIO_MAX_VARIANTS,
            gcell_target_cells: 20_000,
            gcell_max_cells: 65_536,
            gcell_max_expansions: 20_000_000,
            gcell_max_expansions_per_connection: 200_000,
            gcell_repair_guidance: false,
            gcell_min_corridor_cells: 0,
            gcell_layer_agnostic: false,
            gcell_guide_bus_links: true,
            gcell_max_guided_rounds: 0,
            gcell_gate_wide_bus: true,
            gcell_min_connections: crate::gcell::DEFAULT_GCELL_MIN_CONNECTIONS,
            gcell_min_grid_cells: crate::gcell::DEFAULT_GCELL_MIN_GRID_CELLS,
            gcell_max_plan_iterations: crate::gcell::DEFAULT_GCELL_MAX_PLAN_ITERATIONS,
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
    #[expect(
        clippy::too_many_lines,
        reason = "route config validation mirrors the flat option table"
    )]
    pub fn validate(&self) -> Result<(), String> {
        if let Some(pitch) = self.grid_pitch_um
            && (!pitch.is_finite() || pitch <= 0.0)
        {
            return Err("grid_pitch_um must be a finite positive number".to_string());
        }
        if self.max_grid_cells_per_layer == 0 {
            return Err("max_grid_cells_per_layer must be at least 1".to_string());
        }
        if let Some(width) = self.pad_escape_width_um
            && (!width.is_finite() || width <= 0.0)
        {
            return Err("pad_escape_width_um must be a finite positive number".to_string());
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
        if crate::bga::BgaEscapeMode::parse(&self.bga_escape).is_none() {
            return Err("bga_escape must be auto, on or off".to_string());
        }
        if self.bga_escape_min_pads < 2 {
            return Err("bga_escape_min_pads must be at least 2".to_string());
        }
        if crate::diff_pair::DiffPairMode::parse(&self.diff_pair_routing).is_none() {
            return Err("diff_pair_routing must be auto, on or off".to_string());
        }
        if crate::diff_pair::DiffPairMode::parse(&self.diff_pair_meander).is_none() {
            return Err("diff_pair_meander must be auto, on or off".to_string());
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
        crate::grid::GpuPolicy::parse(&self.gpu_policy)?;
        crate::gpu_search::GpuSearchPolicy::parse(&self.gpu_search_policy)?;
        crate::gpu_search::GpuSearchMode::parse(&self.gpu_search_mode)?;
        if self.gpu_auto_max_elements == 0 {
            return Err("gpu_auto_max_elements must be at least 1".to_string());
        }
        if self.gpu_auto_min_elements > self.gpu_auto_max_elements {
            return Err("gpu_auto_min_elements must not exceed gpu_auto_max_elements".to_string());
        }
        self.validate_dfm()?;
        self.validate_checkpoint_paths()?;
        self.validate_gcell()?;
        self.validate_portfolio()?;
        self.placement.validate()?;
        if self.placement.enabled && (self.checkpoint_on_best || self.checkpoint_interval_ms > 0) {
            return Err(
                "placement search cannot be combined with checkpointing; disable checkpoint_on_best and checkpoint_interval_ms"
                    .to_string(),
            );
        }
        Ok(())
    }

    fn validate_gcell(&self) -> Result<(), String> {
        if let Some(pitch) = self.gcell_pitch_um
            && (!pitch.is_finite() || pitch <= 0.0)
        {
            return Err("gcell_pitch_um must be a finite positive number".to_string());
        }
        if self.gcell_max_iterations == 0 {
            return Err("gcell_max_iterations must be at least 1".to_string());
        }
        if !self.gcell_off_penalty_factor.is_finite() || self.gcell_off_penalty_factor < 0.0 {
            return Err(
                "gcell_off_penalty_factor must be a finite non-negative number".to_string(),
            );
        }
        if self.gcell_capacity_scale_permille == 0 {
            return Err("gcell_capacity_scale_permille must be at least 1".to_string());
        }
        if self.gcell_corridor_dilation > 8 {
            return Err("gcell_corridor_dilation must be at most 8".to_string());
        }
        if self.gcell_target_cells == 0 {
            return Err("gcell_target_cells must be at least 1".to_string());
        }
        if self.gcell_max_cells == 0 {
            return Err("gcell_max_cells must be at least 1".to_string());
        }
        if self.gcell_max_expansions == 0 {
            return Err("gcell_max_expansions must be at least 1".to_string());
        }
        Ok(())
    }

    fn validate_portfolio(&self) -> Result<(), String> {
        if self.portfolio_auto && !self.portfolio_enabled {
            return Err(
                "portfolio_auto requires portfolio_enabled=true or portfolio_enabled=auto"
                    .to_string(),
            );
        }
        if self.portfolio_variants.is_empty() {
            return Err("portfolio_variants must include at least one variant".to_string());
        }
        if self.portfolio_variants.len() > crate::portfolio::MAX_PORTFOLIO_VARIANTS {
            return Err(format!(
                "portfolio_variants supports at most {} variants",
                crate::portfolio::MAX_PORTFOLIO_VARIANTS
            ));
        }
        if self.portfolio_max_variants == 0
            || self.portfolio_max_variants > crate::portfolio::MAX_PORTFOLIO_VARIANTS
        {
            return Err(format!(
                "portfolio_max_variants must be between 1 and {}",
                crate::portfolio::MAX_PORTFOLIO_VARIANTS
            ));
        }
        let parsed = crate::portfolio::parse_variant_names(&self.portfolio_variants)?;
        if parsed.first() != Some(&crate::portfolio::PortfolioVariant::Baseline) {
            return Err(
                "portfolio_variants must start with 'baseline' so the race always includes the baseline fallback"
                    .to_string(),
            );
        }
        for (index, variant) in parsed.iter().enumerate() {
            if parsed[..index].contains(variant) {
                return Err(format!(
                    "portfolio_variants lists '{}' more than once",
                    variant.name()
                ));
            }
        }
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
        if FixedInputDfmPolicy::parse(&self.via_dfm_fixed_copper).is_none() {
            return Err("via_dfm_fixed_copper must be error, warn or ignore".to_string());
        }
        for (key, net) in &self.fixed_copper_nets {
            if key.trim().is_empty() {
                return Err("fixed_copper_nets keys must be non-empty names".to_string());
            }
            if net.trim().is_empty() {
                return Err(format!(
                    "fixed_copper_nets['{key}'] must be a non-empty net name"
                ));
            }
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

    /// Validates differential-pair metadata against a loaded board.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error for an `on` mode without metadata, an
    /// unknown net, a duplicated net, an unsupported pair width or a gap above
    /// the pairwise class clearance.
    pub fn validate_diff_pairs_for_board(&self, board: &Board) -> Result<(), String> {
        let routing = crate::diff_pair::DiffPairMode::parse(&self.diff_pair_routing)
            .ok_or_else(|| "diff_pair_routing must be auto, on or off".to_string())?;
        let meander = crate::diff_pair::DiffPairMode::parse(&self.diff_pair_meander)
            .ok_or_else(|| "diff_pair_meander must be auto, on or off".to_string())?;
        crate::diff_pair::resolve(board, &self.diff_pairs, routing, meander).map(|_| ())
    }

    /// Converts the configuration to board-unit router options.
    #[expect(
        clippy::too_many_lines,
        reason = "configuration conversion maps the flat CLI/MCP surface into router options"
    )]
    #[must_use]
    pub fn to_router_options(&self, board: &Board) -> RouterOptions {
        let parsed_policy = crate::gpu_search::GpuSearchPolicy::parse(&self.gpu_search_policy)
            .unwrap_or(crate::gpu_search::GpuSearchPolicy::Auto);
        // The engine boundary also honors a bare master switch: `false`
        // forces off and `policy=off` implies `enabled=false`.
        let (gpu_search_enabled, gpu_search_policy) = if self.gpu_search_enabled {
            (parsed_policy.is_enabled(), parsed_policy)
        } else {
            (false, crate::gpu_search::GpuSearchPolicy::Off)
        };
        let units_per_micrometer = board.resolution.units_per_micrometer();
        let pitch = self
            .grid_pitch_um
            .map(|value| round_to_i64(value * units_per_micrometer).max(1));
        let pad_escape_width = self
            .pad_escape_width_um
            .map(|value| round_to_i64(value * units_per_micrometer).max(1));
        let copper_to_edge = round_to_i64(self.copper_to_edge_um * units_per_micrometer).max(0);
        RouterOptions {
            max_passes: self.max_passes,
            max_ripups: self.max_ripups,
            pass_no_progress_limit: self.pass_no_progress_limit,
            pass_no_ripup_limit: self.pass_no_ripup_limit,
            pass_no_improvement_limit: self.pass_no_improvement_limit,
            cycle_detection: self.cycle_detection,
            oscillation_detection: self.oscillation_detection,
            oscillation_round_limit: self.oscillation_round_limit,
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
                gpu_policy: crate::grid::GpuPolicy::parse(&self.gpu_policy)
                    .unwrap_or(crate::grid::GpuPolicy::Auto),
                gpu_min_builds: self.gpu_min_builds,
                gpu_auto_min_elements: self.gpu_auto_min_elements,
                gpu_auto_max_elements: self.gpu_auto_max_elements,
                present_congestion: self.present_congestion,
            },
            optimizer: self.optimizer,
            optimizer_passes: self.optimizer_passes,
            optimizer_improvement_threshold_pct: self.optimizer_improvement_threshold,
            ignore_net_classes: self.ignore_net_classes.clone(),
            routing_intent: self.routing_intent.clone(),
            max_threads: self.max_threads,
            fanout: self.fanout,
            fanout_min_pins: self.fanout_min_pins,
            bga_escape: crate::bga::BgaEscapeMode::parse(&self.bga_escape).unwrap_or_default(),
            bga_escape_min_pads: self.bga_escape_min_pads,
            diff_pairs: self.diff_pairs.clone(),
            diff_pair_routing: crate::diff_pair::DiffPairMode::parse(&self.diff_pair_routing)
                .unwrap_or_default(),
            diff_pair_meander: crate::diff_pair::DiffPairMode::parse(&self.diff_pair_meander)
                .unwrap_or_default(),
            teardrops: self.teardrops,
            negotiation_rounds: self.negotiation_rounds,
            stagnation_round_limit: self.stagnation_round_limit,
            window_repair_alternates: self.window_repair_alternates,
            max_grid_refinements: self.max_grid_refinements,
            pad_escape_width,
            via_cost: self.via_cost,
            foreign_net_penalty: self.foreign_net_penalty,
            history_step: self.history_step,
            history_band_pitches: self.history_band_pitches,
            present_congestion_weight: self.present_congestion_weight,
            present_congestion_history_step: self.present_congestion_history_step,
            reachability_budget_cells: self.reachability_budget_cells,
            gpu_search_enabled,
            gpu_search_policy,
            gpu_search_min_nodes: self.gpu_search_min_nodes,
            gpu_search_mode: crate::gpu_search::GpuSearchMode::parse(&self.gpu_search_mode)
                .unwrap_or_default(),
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
            copper_attach: self.copper_attach,
            angle_restriction: crate::router::AngleRestriction::parse(&self.angle_restriction)
                .unwrap_or_default(),
            dfm: resolve_dfm_options(board, self),
            gcell: crate::gcell::GcellOptions {
                enabled: self.gcell_enabled,
                pitch_um: self.gcell_pitch_um,
                max_iterations: self.gcell_max_iterations,
                present_weight: self.gcell_present_weight,
                history_weight: self.gcell_history_weight,
                via_cost: self.gcell_via_cost,
                bend_cost: self.gcell_bend_cost,
                corridor_dilation: self.gcell_corridor_dilation,
                off_penalty_factor: self.gcell_off_penalty_factor,
                capacity_scale_permille: self.gcell_capacity_scale_permille,
                target_cells: self.gcell_target_cells,
                max_cells: self.gcell_max_cells,
                max_expansions: self.gcell_max_expansions,
                max_expansions_per_connection: self.gcell_max_expansions_per_connection,
                repair_guidance: self.gcell_repair_guidance,
                min_corridor_cells: self.gcell_min_corridor_cells,
                layer_agnostic: self.gcell_layer_agnostic,
                guide_bus_links: self.gcell_guide_bus_links,
                max_guided_rounds: self.gcell_max_guided_rounds,
                gate_wide_bus: self.gcell_gate_wide_bus,
                min_connections: self.gcell_min_connections,
                min_grid_cells: self.gcell_min_grid_cells,
                max_plan_iterations: self.gcell_max_plan_iterations,
            },
            portfolio: self.portfolio_options(),
        }
    }

    fn portfolio_options(&self) -> crate::portfolio::PortfolioOptions {
        crate::portfolio::PortfolioOptions {
            enabled: self.portfolio_enabled,
            auto: self.portfolio_auto,
            variants: crate::portfolio::parse_variant_names(&self.portfolio_variants)
                .unwrap_or_else(|_| vec![crate::portfolio::PortfolioVariant::Baseline]),
            max_variants: self.portfolio_max_variants,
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
        fixed_copper_policy: FixedInputDfmPolicy::parse(&config.via_dfm_fixed_copper)
            .unwrap_or_default(),
    }
}

fn validate_checkpoint_path(name: &str, value: Option<&str>) -> Result<(), String> {
    if value.is_some_and(|path| path.trim().is_empty()) {
        return Err(format!("{name} must be a non-empty path"));
    }
    Ok(())
}

/// Parses inline DSN text with an optional fixed-copper net map.
///
/// # Errors
///
/// Returns a human-readable error when the design cannot be parsed.
pub fn parse_board_text_with_fixed_copper(
    text: &str,
    name: &str,
    fixed_copper_nets: &BTreeMap<String, String>,
) -> Result<(Board, Vec<Diagnostic>, FixedCopperSummary), String> {
    parse_dsn_with_fixed_copper_map(text, name, fixed_copper_nets)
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
    /// Fixed-copper net map conversion counts and issues.
    pub fixed_copper: FixedCopperSummary,
    /// Parsed `routing-intent.json` sidecar, when supplied or discovered.
    pub routing_intent: RoutingIntent,
}

/// Loads a primary design and applies an optional fixed-copper net map.
///
/// # Errors
///
/// Returns a human-readable error when a file cannot be read, parsed or
/// applied.
#[expect(
    clippy::too_many_lines,
    reason = "loading keeps the primary design, supplemental files, sibling intent discovery and diagnostics in one ordered flow"
)]
pub fn load_design_with_fixed_copper(
    paths: &[PathBuf],
    fixed_copper_nets: &BTreeMap<String, String>,
) -> Result<LoadedDesign, String> {
    if paths.is_empty() {
        return Err("no design input file specified".to_string());
    }
    let primary_index = paths
        .iter()
        .position(|path| !is_routing_intent_path(path) && extension(path) == "dsn")
        .or_else(|| {
            paths
                .iter()
                .position(|path| !is_routing_intent_path(path) && extension(path) == "json")
        })
        .ok_or_else(|| "no .dsn or KiCad .json design input specified".to_string())?;
    let primary = &paths[primary_index];
    let text = fs::read_to_string(primary)
        .map_err(|error| format!("cannot read {}: {error}", primary.display()))?;
    let session_name = primary
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("design")
        .to_string();
    let mut diagnostics = Vec::new();
    let mut fixed_copper = FixedCopperSummary {
        mapping_entries: fixed_copper_nets.len(),
        ..FixedCopperSummary::default()
    };
    let mut board = if extension(primary) == "json" {
        if !fixed_copper_nets.is_empty() {
            fixed_copper.unknown_keys = fixed_copper_nets.keys().cloned().collect();
            diagnostics.push(Diagnostic::warning(
                "fixed_copper_map_unsupported_input",
                "fixed_copper_nets applies to named DSN structure items; the KiCad JSON input has no named keepouts, wires or vias, so no mapping was applied",
            ));
        }
        kicad::parse_kicad_json(&text, &session_name)
            .map_err(|error| format!("cannot parse {}: {error}", primary.display()))?
    } else {
        let (board, dsn_diagnostics, summary) =
            parse_dsn_with_fixed_copper_map(&text, &session_name, fixed_copper_nets)
                .map_err(|error| format!("cannot parse {}: {error}", primary.display()))?;
        diagnostics = dsn_diagnostics;
        fixed_copper = summary;
        board
    };
    let mut copper_to_edge_um = None;
    let mut routing_intent: Option<RoutingIntent> = None;
    for (index, path) in paths.iter().enumerate() {
        if index == primary_index {
            continue;
        }
        if is_routing_intent_path(path) {
            if routing_intent.is_some() {
                return Err(format!(
                    "multiple routing-intent inputs supplied; provide one ({})",
                    path.display()
                ));
            }
            let text = fs::read_to_string(path)
                .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
            let intent = RoutingIntent::parse_str(&text, &path.display().to_string())?;
            diagnostics.push(intent.loaded_diagnostic(&path.display().to_string()));
            routing_intent = Some(intent);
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
    if routing_intent.is_none() {
        let sibling = primary
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(ROUTING_INTENT_FILE_NAME);
        if sibling.is_file() {
            let text = fs::read_to_string(&sibling)
                .map_err(|error| format!("cannot read {}: {error}", sibling.display()))?;
            let intent = RoutingIntent::parse_str(&text, &sibling.display().to_string())?;
            diagnostics.push(intent.loaded_diagnostic(&sibling.display().to_string()));
            routing_intent = Some(intent);
        }
    }
    let routing_intent = routing_intent.unwrap_or_default();
    diagnostics.extend(routing_intent.diagnostics_for_board(&board));
    Ok(LoadedDesign {
        board,
        session_name,
        copper_to_edge_um,
        diagnostics,
        fixed_copper,
        routing_intent,
    })
}

/// Parses a fixed-copper net map from JSON.
///
/// Accepts either a bare `{"name": "net"}` object or a wrapper object with a
/// single `fixed_copper_nets` member.
///
/// # Errors
///
/// Returns a human-readable error for invalid JSON, non-string entries or empty
/// keys and values.
pub fn parse_fixed_copper_map_text(
    text: &str,
    context: &str,
) -> Result<BTreeMap<String, String>, String> {
    let value: Value = serde_json::from_str(text)
        .map_err(|error| format!("{context} is not valid JSON: {error}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| format!("{context} must be a JSON object mapping names to nets"))?;
    let entries = if object.len() == 1
        && object
            .get("fixed_copper_nets")
            .is_some_and(Value::is_object)
    {
        object
            .get("fixed_copper_nets")
            .and_then(Value::as_object)
            .ok_or_else(|| format!("{context} fixed_copper_nets must be an object"))?
    } else {
        object
    };
    let mut map = BTreeMap::new();
    for (key, value) in entries {
        let net = value
            .as_str()
            .ok_or_else(|| format!("{context} value for '{key}' must be a net name string"))?;
        if key.trim().is_empty() {
            return Err(format!("{context} keys must be non-empty names"));
        }
        if net.trim().is_empty() {
            return Err(format!(
                "{context} value for '{key}' must be a non-empty net name"
            ));
        }
        map.insert(key.clone(), net.to_string());
    }
    Ok(map)
}

/// Loads a fixed-copper net map from a JSON file.
///
/// # Errors
///
/// Returns a human-readable error when the file cannot be read or parsed.
pub fn load_fixed_copper_map_file(path: &Path) -> Result<BTreeMap<String, String>, String> {
    let text = fs::read_to_string(path)
        .map_err(|error| format!("cannot read fixed copper map {}: {error}", path.display()))?;
    parse_fixed_copper_map_text(&text, &format!("fixed copper map {}", path.display()))
}

/// Merges inline and file-provided fixed-copper maps, rejecting conflicting
/// duplicate keys.
///
/// # Errors
///
/// Returns a human-readable error when a key maps to two different net names.
pub fn merge_fixed_copper_maps(
    inline: BTreeMap<String, String>,
    from_file: Option<BTreeMap<String, String>>,
) -> Result<BTreeMap<String, String>, String> {
    let mut merged = inline;
    if let Some(file_map) = from_file {
        for (key, net) in file_map {
            if let Some(existing) = merged.get(&key) {
                if existing != &net {
                    return Err(format!(
                        "fixed copper mapping key '{key}' is mapped to both '{existing}' and '{net}'"
                    ));
                }
            } else {
                merged.insert(key, net);
            }
        }
    }
    Ok(merged)
}

/// Serialises diagnostics in the shape shared by inspect, route and drc.
#[must_use]
pub fn diagnostics_json(diagnostics: &[Diagnostic]) -> Vec<Value> {
    diagnostics
        .iter()
        .map(|diagnostic| {
            json!({
                "code": diagnostic.code,
                "severity": diagnostic.severity,
                "message": diagnostic.message,
            })
        })
        .collect()
}

/// Serialises fixed-copper map conversion counts and issues.
#[must_use]
pub fn fixed_copper_json(summary: &FixedCopperSummary) -> Value {
    json!({
        "mapping_entries": summary.mapping_entries,
        "converted_keepout_paths": summary.converted_keepout_paths,
        "converted_wires": summary.converted_wires,
        "converted_vias": summary.converted_vias,
        "converted_by_net": summary.converted_by_net,
        "unknown_keys": summary.unknown_keys,
        "unconverted_keys": summary.unconverted_keys,
        "multiple_matches": summary.multiple_matches,
        "remaining_width_keepout_paths": summary.remaining_width_keepout_paths,
    })
}

/// Returns the effective DRC-relevant options echoed by the MCP `drc` tool and
/// CLI DRC reports.
#[must_use]
pub fn drc_effective_options_json(board: &Board, config: &RouteConfig) -> Value {
    let dfm = resolve_dfm_options(board, config);
    let (resolved, total) = dfm.drill_coverage(board);
    let policy = FixedInputDfmPolicy::parse(&config.via_dfm_fixed_copper).unwrap_or_default();
    json!({
        "copper_to_edge_um": config.copper_to_edge_um,
        "verify_ses": config.verify_ses.as_str(),
        "verify_ses_ran": false,
        "via_in_pad": config.via_in_pad,
        "via_touching_pad": config.via_touching_pad,
        "hole_to_hole_clearance_um": config.hole_to_hole_clearance_um,
        "hole_clearance_um": config.hole_clearance_um,
        "via_dfm_fixed_copper": policy.as_str(),
        "fixed_copper_nets": config.fixed_copper_nets,
        "ignore_net_classes": config.ignore_net_classes,
        "routing_intent": config.routing_intent.to_json(),
        "via_drills_um": config.via_drills_um,
        "default_via_drill_um": config.default_via_drill_um,
        "via_drills_resolved": resolved,
        "via_drills_total": total,
        "via_dfm_checked": resolved == total,
    })
}

/// Builds the route/DRC diagnostic describing fixed-input via DFM findings
/// under the active `via_dfm_fixed_copper` policy.
#[must_use]
pub fn fixed_input_dfm_diagnostic(report: &DrcReport, config: &RouteConfig) -> Option<Diagnostic> {
    if report.fixed_input_dfm_findings == 0 {
        return None;
    }
    let policy = FixedInputDfmPolicy::parse(&config.via_dfm_fixed_copper).unwrap_or_default();
    let message = match policy {
        FixedInputDfmPolicy::Error => format!(
            "{} fixed-input via DFM finding(s) count as blocking violations under via_dfm_fixed_copper=error; new-copper via DFM constraints remain enforced",
            report.fixed_input_dfm_findings
        ),
        FixedInputDfmPolicy::Warn => format!(
            "{} fixed-input via DFM finding(s) were reported separately in fixed_input_violations under via_dfm_fixed_copper=warn and do not block route success; new-copper via DFM constraints remain enforced",
            report.fixed_input_dfm_findings
        ),
        FixedInputDfmPolicy::Ignore => format!(
            "{} fixed-input via DFM finding(s) were omitted under via_dfm_fixed_copper=ignore; new-copper via DFM constraints remain enforced",
            report.fixed_input_dfm_findings
        ),
    };
    Some(Diagnostic {
        code: "fixed_input_via_dfm".to_string(),
        severity: match policy {
            FixedInputDfmPolicy::Ignore => "info".to_string(),
            FixedInputDfmPolicy::Error | FixedInputDfmPolicy::Warn => "warning".to_string(),
        },
        message,
    })
}

/// Appends DRC-specific diagnostics for missing drills, unused drill mappings
/// and fixed-input via DFM findings. Existing input diagnostics are preserved.
pub fn append_drc_diagnostics(
    board: &Board,
    config: &RouteConfig,
    report: &DrcReport,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let options = config.to_router_options(board);
    let (resolved, total) = options.dfm.drill_coverage(board);
    if resolved < total {
        let missing = options.dfm.missing_drills(board);
        diagnostics.push(Diagnostic::warning(
            "via_drill_unknown",
            format!(
                "via drill data is missing for {}/{} via padstack(s) ({}); hole_to_hole_clearance_um and hole_clearance_um are not checked for routes using them",
                missing.len(),
                total,
                missing.join(", ")
            ),
        ));
    }
    let unused_mappings: Vec<&str> = config
        .via_drills_um
        .keys()
        .filter(|name| {
            !board
                .vias
                .iter()
                .any(|definition| definition.name == **name)
        })
        .map(String::as_str)
        .collect();
    if !unused_mappings.is_empty() {
        diagnostics.push(Diagnostic::warning(
            "via_drill_mapping_unused",
            format!(
                "via_drills_um contains padstack name(s) not present in the design: {}",
                unused_mappings.join(", ")
            ),
        ));
    }
    if let Some(diagnostic) = fixed_input_dfm_diagnostic(report, config) {
        diagnostics.push(diagnostic);
    }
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
/// A sequential portfolio does not multiply maps or search buffers: only one
/// candidate is active at a time. It reserves one retained result per extra
/// selected variant because the champion's traces and vias stay alive while
/// the next candidate runs.
/// It is used as a preflight admission check, not as an OS-enforced limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoutingMemoryEstimate {
    /// Per-class obstacle maps.
    pub map_bytes: u64,
    /// Congestion history cells.
    pub history_bytes: u64,
    /// Per-worker search buffers.
    pub searcher_bytes: u64,
    /// Device buffers held by the opt-in GPU hybrid search (0 when disabled).
    pub gpu_search_bytes: u64,
    /// Fixed overhead.
    pub fixed_bytes: u64,
    /// Retained champion result reserve for portfolio racing.
    pub portfolio_bytes: u64,
    /// Selected portfolio variants accounted for by the reserve.
    pub portfolio_variants: usize,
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
    let present_bytes = if options.map.present_congestion { 2 } else { 0 };
    let map_bytes = classes
        .saturating_mul(layers)
        .saturating_mul(cells)
        .saturating_mul(8_u64.saturating_add(present_bytes));
    let history_bytes = cells.saturating_mul(4);
    let searcher_bytes = workers
        .saturating_mul(layers)
        .saturating_mul(cells)
        .saturating_mul(16);
    let gpu_search_bytes = if options.gpu_search_enabled
        && options.gpu_search_policy.is_enabled()
        && options.map.gpu
        && options.map.effective_gpu_policy() != crate::grid::GpuPolicy::Off
        && (options.gpu_search_policy != crate::gpu_search::GpuSearchPolicy::Auto
            || crate::router::gpu_search_auto_eligible(board, options, grid.cells()))
    {
        // Work buffers (dist: 4 bytes/state, two frontiers: 2 * 2 words each)
        // plus up to three class map snapshots, the history buffer and a small
        // auxiliary/metadata margin (aux, counters and round counters).
        let work = layers.saturating_mul(cells).saturating_mul(20);
        let class_maps = classes
            .min(3)
            .saturating_mul(layers)
            .saturating_mul(cells)
            .saturating_mul(8);
        // In prune mode each active worker's Searcher retains the prune field
        // (4 bytes per state) until its search finishes; path mode does not.
        let prune_field = if options.gpu_search_mode == crate::gpu_search::GpuSearchMode::Prune {
            workers
                .saturating_mul(layers)
                .saturating_mul(cells)
                .saturating_mul(4)
        } else {
            0
        };
        work.saturating_add(class_maps)
            .saturating_add(prune_field)
            .saturating_add(history_bytes)
            .saturating_add(4 * 1024 * 1024)
    } else {
        0
    };
    let fixed_bytes = 16 * 1024 * 1024_u64;
    let portfolio_variants = if options.portfolio.enabled {
        options.portfolio.selected_variants().len().max(1)
    } else {
        1
    };
    let retained_results = u64::try_from(portfolio_variants.saturating_sub(1)).unwrap_or(u64::MAX);
    let portfolio_bytes = retained_results.saturating_mul(crate::portfolio::RETAINED_RESULT_BYTES);
    let total_bytes = map_bytes
        .saturating_add(history_bytes)
        .saturating_add(searcher_bytes)
        .saturating_add(gpu_search_bytes)
        .saturating_add(fixed_bytes)
        .saturating_add(portfolio_bytes);
    let total_mb = total_bytes
        .saturating_add((1024 * 1024) - 1)
        .div_euclid(1024 * 1024);
    RoutingMemoryEstimate {
        map_bytes,
        history_bytes,
        searcher_bytes,
        gpu_search_bytes,
        fixed_bytes,
        portfolio_bytes,
        portfolio_variants,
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
