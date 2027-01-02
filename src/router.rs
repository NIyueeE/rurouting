//! Deterministic grid maze router.
//!
//! Nets are decomposed into two-pin connections (explicit `fromto` pairs or a
//! minimum spanning tree). Each connection is routed with an A* search on the
//! clearance-aware grid. A failed search may fall back to a soft search that
//! crosses foreign nets at a high cost; the crossed nets are then ripped up
//! and rerouted in later passes.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::bga::{BgaArray, BgaEscapeMode, BgaEscapeStats, detect_bga_arrays};
use crate::connectivity::analyze_net;
use crate::dfm::DfmOptions;
use crate::diff_pair::{
    DIFF_PAIR_GUIDE_WEIGHT, DiffPairMode, DiffPairReport, DiffPairs, PairRole, ResolvedDiffPairs,
};
use crate::drc;
use crate::geom::{BBox, Point, Shape, point_segment_within, segments_within};
use crate::gpu_search::{
    AttemptOutcome, AttemptRequest, GpuMapRef, GpuSearchMode, GpuSearchPolicy, GpuSearchRuntime,
    GpuSearchStats,
};
use crate::grid::{
    EDGE_BLOCK, GpuStatus, GridPitchReason, HARD_BLOCK, MapOptions, MapSet, ObstacleMap,
    build_grid, build_grid_with_reason, build_mapset, build_mapset_parallel, net_value,
    pitch_fits_cell_limit, value_net,
};
use crate::intent::RoutingIntent;
use crate::model::{Board, ClearanceItem, PinKey, Trace, Via};
use radix_heap::RadixHeapMap;
use rayon::ThreadPool;
use rayon::prelude::*;

const DEFAULT_GRID_REFINEMENTS: u32 = 2;

/// Maximum present-congestion load charged per cell, keeping the cost bounded
/// so a very dense cluster cannot dominate ordering through saturation.
const PRESENT_LOAD_CAP: u32 = 16;

type SearchKey = Reverse<u64>;
type SearchHeap = RadixHeapMap<SearchKey, usize>;

/// Terminal or in-progress state of one routing run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteStatus {
    /// The normal routing, refinement and optimizer stages finished.
    Completed,
    /// The wall-clock budget expired before the normal stages finished.
    TimeBudgetExceeded,
    /// A cooperative graceful-stop request ended the run before completion.
    Stopped,
    /// A cooperative cancellation request stopped the run.
    Cancelled,
}

impl RouteStatus {
    /// Stable lower-case label used in diagnostics.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::TimeBudgetExceeded => "time_budget",
            Self::Stopped => "stopped",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Board-level trace angle policy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AngleRestriction {
    /// Allow arbitrary trace angles.
    AnyAngle,
    /// Allow horizontal, vertical and 45-degree segments.
    #[default]
    FortyFiveDegree,
    /// Allow only horizontal and vertical segments.
    NinetyDegree,
}

impl AngleRestriction {
    /// Parses an angle restriction name.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error for an unsupported value.
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.to_ascii_lowercase().as_str() {
            "45_degree" | "45" | "octilinear" => Ok(Self::FortyFiveDegree),
            "90_degree" | "90" | "orthogonal" => Ok(Self::NinetyDegree),
            "any_angle" | "any" | "none" => Ok(Self::AnyAngle),
            other => Err(format!(
                "angle_restriction must be 45_degree, 90_degree or any_angle (got '{other}')"
            )),
        }
    }

    /// Stable lower-case name used in options and diagnostics.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AnyAngle => "any_angle",
            Self::FortyFiveDegree => "45_degree",
            Self::NinetyDegree => "90_degree",
        }
    }

    /// Returns true when the segment direction satisfies this policy.
    #[must_use]
    pub fn allows(self, start: Point, end: Point) -> bool {
        let dx = (end.x - start.x).abs();
        let dy = (end.y - start.y).abs();
        match self {
            Self::AnyAngle => true,
            Self::FortyFiveDegree => dx == 0 || dy == 0 || dx == dy,
            Self::NinetyDegree => dx == 0 || dy == 0,
        }
    }

    /// Returns true when diagonal grid steps are allowed.
    #[must_use]
    pub const fn allows_diagonal(self) -> bool {
        !matches!(self, Self::NinetyDegree)
    }
}

/// Major routing phase reported through [`RouteControl`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutePhase {
    /// Grid or obstacle-map construction.
    Grid,
    /// Negotiated routing batches and passes.
    Routing,
    /// Adaptive finer-grid refinement attempts.
    Refinement,
    /// Post-route optimizer passes.
    Optimizer,
    /// Design-rule checking of the routed snapshot.
    Drc,
    /// Writing SES/DRC output files.
    Output,
}

impl RoutePhase {
    /// Stable lower-case name used by progress notifications.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Grid => "grid",
            Self::Routing => "routing",
            Self::Refinement => "refinement",
            Self::Optimizer => "optimizer",
            Self::Drc => "drc",
            Self::Output => "output",
        }
    }
}

/// One bounded progress event from the routing engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteProgress {
    /// Current phase.
    pub phase: RoutePhase,
    /// Negotiation round, 1-based, when applicable.
    pub round: Option<u32>,
    /// Routing pass, 1-based, when applicable.
    pub pass: Option<u32>,
    /// Refinement level, 0-based, when applicable.
    pub refinement_level: Option<u32>,
    /// Connections with an accepted route when known.
    pub routed: Option<usize>,
    /// Global-best accepted routes retained so far when known.
    pub best_routed: Option<usize>,
    /// Total two-pin connections.
    pub connections: Option<usize>,
    /// Elapsed execution time in milliseconds.
    pub elapsed_ms: u64,
}

/// One global-best routing snapshot offered to a checkpoint sink.
#[derive(Debug, Clone)]
pub struct RouteSnapshot {
    /// Newly routed traces in the snapshot.
    pub traces: Vec<Trace>,
    /// Newly routed vias in the snapshot.
    pub vias: Vec<Via>,
    /// Total two-pin connections.
    pub connections: usize,
    /// Connections with an accepted route in the snapshot.
    pub routed: usize,
    /// One-based negotiation round that produced the snapshot when known.
    pub round: Option<u32>,
    /// Passes performed by that round when known.
    pub pass: Option<u32>,
    /// Elapsed wall-clock time in milliseconds.
    pub elapsed_ms: u64,
}

/// Callback invoked only when the run's global-best routed count improves.
pub type RouteSnapshotSink = Arc<dyn Fn(&RouteSnapshot) + Send + Sync>;

struct SnapshotState {
    sink: RouteSnapshotSink,
    best_routed: Mutex<usize>,
}

/// Cooperative execution control for one routing run.
///
/// The deadline is checked at safe boundaries between batches, passes,
/// rounds, optimizer passes and refinement attempts. The cancellation flag
/// is shared with MCP clients and stops work at the next such boundary. A
/// graceful stop uses a separate flag and keeps the best snapshot for final
/// output; hard cancellation takes priority over stop and deadline, and stop
/// takes priority over the deadline.
#[derive(Clone)]
pub struct RouteControl {
    start: Instant,
    deadline: Option<Instant>,
    cancel: Option<Arc<AtomicBool>>,
    stop: Option<Arc<AtomicBool>>,
    progress: Option<Arc<dyn Fn(RouteProgress) + Send + Sync>>,
    round_progress: Option<Arc<dyn Fn(RoundStats) + Send + Sync>>,
    snapshots: Option<Arc<SnapshotState>>,
}

impl RouteControl {
    /// Control that never stops and reports no progress.
    #[must_use]
    pub fn unlimited() -> Self {
        Self {
            start: Instant::now(),
            deadline: None,
            cancel: None,
            stop: None,
            progress: None,
            round_progress: None,
            snapshots: None,
        }
    }

    /// Creates control with an optional wall-clock budget, cancellation flag
    /// and progress callback.
    #[must_use]
    pub fn new(
        time_budget: Option<Duration>,
        cancel: Option<Arc<AtomicBool>>,
        progress: Option<Arc<dyn Fn(RouteProgress) + Send + Sync>>,
    ) -> Self {
        let start = Instant::now();
        Self {
            start,
            deadline: time_budget.and_then(|budget| start.checked_add(budget)),
            cancel,
            stop: None,
            progress,
            round_progress: None,
            snapshots: None,
        }
    }

    /// Installs the cooperative graceful-stop flag.
    #[must_use]
    pub fn with_stop(mut self, stop: Option<Arc<AtomicBool>>) -> Self {
        self.stop = stop;
        self
    }

    /// Installs a callback notified on every global-best routed-count gain.
    #[must_use]
    pub fn with_snapshot_sink(mut self, sink: Option<RouteSnapshotSink>) -> Self {
        self.snapshots = sink.map(|sink| {
            Arc::new(SnapshotState {
                sink,
                best_routed: Mutex::new(0),
            })
        });
        self
    }

    /// Returns a control that shares this control's deadline, cancellation
    /// and stop flags but emits no progress, round or snapshot callbacks.
    ///
    /// Placement search uses this for candidate probe routes so trying a
    /// candidate neither disturbs job progress nor replaces checkpoint state.
    #[must_use]
    pub fn for_probe(&self) -> Self {
        Self {
            start: self.start,
            deadline: self.deadline,
            cancel: self.cancel.clone(),
            stop: self.stop.clone(),
            progress: None,
            round_progress: None,
            snapshots: None,
        }
    }

    /// Offers one candidate snapshot; only a strict global-best routed-count
    /// gain invokes the sink.
    pub fn report_snapshot(&self, snapshot: &RouteSnapshot) {
        let Some(state) = &self.snapshots else {
            return;
        };
        let improved = {
            let mut best = match state.best_routed.lock() {
                Ok(best) => best,
                Err(poisoned) => poisoned.into_inner(),
            };
            if snapshot.routed > *best {
                *best = snapshot.routed;
                true
            } else {
                false
            }
        };
        if improved {
            (state.sink)(snapshot);
        }
    }

    /// True when a snapshot sink is installed.
    #[must_use]
    pub fn has_snapshot_sink(&self) -> bool {
        self.snapshots.is_some()
    }

    /// True when hard cancellation was requested.
    #[must_use]
    pub fn hard_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
    }

    /// Installs a callback for completed negotiation rounds.
    #[must_use]
    pub fn with_round_progress(mut self, progress: Arc<dyn Fn(RoundStats) + Send + Sync>) -> Self {
        self.round_progress = Some(progress);
        self
    }

    /// Returns the stop reason when execution should stop at the next safe
    /// boundary.
    #[must_use]
    pub fn check_stop(&self) -> Option<RouteStatus> {
        if self.hard_cancelled() {
            return Some(RouteStatus::Cancelled);
        }
        if self
            .stop
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
        {
            return Some(RouteStatus::Stopped);
        }
        if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Some(RouteStatus::TimeBudgetExceeded);
        }
        None
    }

    /// Elapsed wall-clock time since this control was created.
    #[must_use]
    pub fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Emits one bounded progress event when a callback is installed.
    #[expect(
        clippy::too_many_arguments,
        reason = "progress events mirror the public progress fields in one call"
    )]
    pub fn report(
        &self,
        phase: RoutePhase,
        round: Option<u32>,
        pass: Option<u32>,
        refinement_level: Option<u32>,
        routed: Option<usize>,
        best_routed: Option<usize>,
        connections: Option<usize>,
    ) {
        let Some(progress) = &self.progress else {
            return;
        };
        progress(RouteProgress {
            phase,
            round,
            pass,
            refinement_level,
            routed,
            best_routed,
            connections,
            elapsed_ms: self.elapsed_ms(),
        });
    }

    /// Emits one round summary when a callback is installed.
    pub fn report_round(&self, stats: RoundStats) {
        if let Some(progress) = &self.round_progress {
            progress(stats);
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ViaLink {
    pub(crate) definition: usize,
    pub(crate) other_layers: Vec<usize>,
}

type ViaLinks = Vec<Vec<ViaLink>>;
pub(crate) const DIRECTIONS: [(i8, i8, u32); 8] = [
    (1, 0, 10),
    (-1, 0, 10),
    (0, 1, 10),
    (0, -1, 10),
    (1, 1, 14),
    (1, -1, 14),
    (-1, 1, 14),
    (-1, -1, 14),
];

/// Options for the autorouter.
#[derive(Debug, Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent opt-in routing stages map directly to boolean options"
)]
pub struct RouterOptions {
    /// Maximum number of routing passes.
    pub max_passes: u32,
    /// Maximum rip-up events per round; 0 removes the cap.
    pub max_ripups: u32,
    /// Consecutive passes without a newly routed connection before ending a
    /// round; 0 disables the heuristic.
    pub pass_no_progress_limit: u32,
    /// Consecutive passes without a rip-up or deferred parallel conflict
    /// before ending a round; 0 disables the heuristic.
    pub pass_no_ripup_limit: u32,
    /// Consecutive passes whose routed count does not beat the round's best
    /// before ending a round; 0 disables the heuristic.
    pub pass_no_improvement_limit: u32,
    /// Stop a round when the full route, pending set and rip-up budget state
    /// repeats.
    pub cycle_detection: bool,
    /// Stop negotiation early when non-improving rounds repeat or alternate
    /// their failed-connection set.
    pub oscillation_detection: bool,
    /// Consecutive repeated or alternating failed sets without improvement
    /// that stop negotiation; 0 disables the early stop.
    pub oscillation_round_limit: u32,
    /// Return the best pass state from a round instead of its final pass.
    pub keep_best_pass: bool,
    /// Grid construction options.
    pub map: MapOptions,
    /// Whether to straighten routed paths.
    pub optimizer: bool,
    /// Maximum optimizer passes after autorouting.
    pub optimizer_passes: u32,
    /// Stop optimizing when a pass improves the weighted cost by less than this percent.
    pub optimizer_improvement_threshold_pct: f64,
    /// Net class names that should not be routed.
    pub ignore_net_classes: Vec<String>,
    /// Nets declared pour-deferred or fixed physical obstacles by routing
    /// intent; they are not routing targets but stay in the obstacle map and
    /// real DRC.
    pub routing_intent: RoutingIntent,
    /// Worker threads for speculative route searches; 0 uses all available.
    pub max_threads: usize,
    /// Pre-place fanout vias for pads of high-pin-count components.
    pub fanout: bool,
    /// Minimum unique pins for a component to receive fanout vias.
    pub fanout_min_pins: usize,
    /// Geometry-based BGA escape/fanout policy.
    pub bga_escape: BgaEscapeMode,
    /// Minimum single-layer SMD pads for a BGA-like pad array.
    pub bga_escape_min_pads: usize,
    /// Explicit differential-pair metadata (no net-name inference).
    pub diff_pairs: DiffPairs,
    /// Pair-aware routing and partner coupling guide policy.
    pub diff_pair_routing: DiffPairMode,
    /// Shorter-net length equalization/meander post-pass policy.
    pub diff_pair_meander: DiffPairMode,
    /// Add widened teardrop trace segments at pad-to-trace junctions.
    pub teardrops: bool,
    /// Negotiated-congestion rounds after the first routing pass (1 = off).
    pub negotiation_rounds: u32,
    /// Consecutive rounds without improvement that stop negotiation (0 = off).
    pub stagnation_round_limit: u32,
    /// Try alternate window configurations after the baseline window repair
    /// leaves connections unrouted (opt-in; off by default).
    pub window_repair_alternates: bool,
    /// Deterministic per-search step limit (0 = unlimited).
    pub max_steps: u64,
    /// Net class names routed before other connections.
    pub priority_net_classes: Vec<String>,
    /// Maximum automatic finer-grid refinement levels.
    pub max_grid_refinements: u32,
    /// Optional target width for the pad-escape neckdown retry, in board
    /// units. `None` keeps the automatic 90% class-width neckdown.
    pub pad_escape_width: Option<i64>,
    /// Step cost added for a via, in the same unit as orthogonal steps.
    pub via_cost: u32,
    /// Extra step cost for crossing a foreign net in a soft search.
    pub foreign_net_penalty: u32,
    /// History cost added per failed connection along its corridor.
    pub history_step: u32,
    /// History corridor width in grid pitches on each side.
    pub history_band_pitches: u32,
    /// Step cost per unit of present-congestion load in a soft search; active
    /// only when `map.present_congestion` is enabled.
    pub present_congestion_weight: u32,
    /// Extra history deposited on present-congested cells of a failed
    /// connection's corridor; 0 disables the feedback.
    pub present_congestion_history_step: u32,
    /// Reverse-reachability pruning budget in cells; 0 disables pruning.
    pub reachability_budget_cells: usize,
    /// Master switch for the GPU hybrid search.
    pub gpu_search_enabled: bool,
    /// GPU search scheduling policy: `auto` (default board gate), `always`
    /// or `off`.
    pub gpu_search_policy: GpuSearchPolicy,
    /// CPU A* node threshold before a search may switch to the GPU field.
    pub gpu_search_min_nodes: u64,
    /// GPU search hand-off strategy: `prune` (default, exact CPU path) or
    /// `path` extraction (experimental, tie order can differ from CPU).
    pub gpu_search_mode: GpuSearchMode,
    /// Weighted via penalty used by the optimizer, in grid pitches.
    pub optimizer_via_penalty_pitches: u32,
    /// Optimizer reroutes routes longer than this percent over direct length.
    pub optimizer_detour_threshold_percent: f64,
    /// Try a no-via reroute in the optimizer when the current route has vias.
    pub optimizer_no_via_retry: bool,
    /// Multiplicative pitch factor between adaptive refinement levels.
    pub grid_refinement_factor: u32,
    /// Retry the same grid sequentially after a multithreaded attempt leaves
    /// connections unrouted.
    pub sequential_retry_enabled: bool,
    /// Worker threads used for refinement attempts; 0 uses all available.
    pub refinement_threads: usize,
    /// Minimum fanout ring distance in grid cells.
    pub fanout_min_distance_cells: u32,
    /// Maximum fanout ring distance in grid cells.
    pub fanout_max_distance_cells: u32,
    /// Teardrop width as a multiple of the trace width.
    pub teardrop_width_ratio: f64,
    /// Teardrop length as a multiple of the trace width.
    pub teardrop_length_ratio: f64,
    /// Minimum teardrop length in micrometres; 0 removes the lower bound.
    pub teardrop_min_length_um: f64,
    /// Maximum teardrop length in micrometres; 0 removes the upper bound.
    pub teardrop_max_length_um: f64,
    /// Minimum teardrop width in micrometres; 0 removes the lower bound.
    pub teardrop_min_width_um: f64,
    /// Maximum teardrop width in micrometres; 0 removes the upper bound.
    pub teardrop_max_width_um: f64,
    /// Maximum simplification iterations per trace during octilinear cleanup.
    pub octilinear_max_iterations: u32,
    /// Rewrite final traces into clearance-checked octilinear segments.
    pub octilinear_style: bool,
    /// Opt-in copper-cell mid-trace attach: multi-pin connections may start on
    /// routed same-net trace/via copper of their connected component, not just
    /// on component pin pads. Dependency tracking keeps attached branches from
    /// being stranded by rip-up, repair or the optimizer.
    pub copper_attach: bool,
    /// Board-level trace angle policy.
    pub angle_restriction: AngleRestriction,
    /// Via manufacturing and drill constraints.
    pub dfm: DfmOptions,
    /// Coarse G-Cell corridor guidance options.
    pub gcell: crate::gcell::GcellOptions,
    /// Deterministic opt-in portfolio racing options.
    pub portfolio: crate::portfolio::PortfolioOptions,
}

impl Default for RouterOptions {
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
            keep_best_pass: false,
            map: MapOptions {
                pitch: None,
                copper_to_edge: 0,
                plane_as_obstacle: false,
                max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                gpu_adapter: None,
                gpu_backend: crate::grid::GpuBackend::Auto,
                gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                gpu: cfg!(feature = "gpu"),
                gpu_policy: crate::grid::GpuPolicy::Auto,
                gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                present_congestion: false,
            },
            optimizer: true,
            optimizer_passes: 2,
            optimizer_improvement_threshold_pct: 2.5,
            ignore_net_classes: Vec::new(),
            routing_intent: RoutingIntent::default(),
            max_threads: 0,
            fanout: false,
            fanout_min_pins: 12,
            bga_escape: BgaEscapeMode::Off,
            bga_escape_min_pads: crate::bga::DEFAULT_BGA_MIN_PADS,
            diff_pairs: DiffPairs::default(),
            diff_pair_routing: DiffPairMode::Auto,
            diff_pair_meander: DiffPairMode::Auto,
            teardrops: false,
            negotiation_rounds: 4,
            stagnation_round_limit: 2,
            window_repair_alternates: false,
            max_grid_refinements: DEFAULT_GRID_REFINEMENTS,
            pad_escape_width: None,
            via_cost: 80,
            foreign_net_penalty: 200,
            history_step: 10,
            history_band_pitches: 8,
            present_congestion_weight: 8,
            present_congestion_history_step: 0,
            reachability_budget_cells: 100_000,
            gpu_search_enabled: true,
            gpu_search_policy: GpuSearchPolicy::Auto,
            gpu_search_min_nodes: crate::gpu_search::DEFAULT_GPU_SEARCH_MIN_NODES,
            gpu_search_mode: GpuSearchMode::Prune,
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
            max_steps: 10_000_000,
            priority_net_classes: Vec::new(),
            octilinear_style: false,
            copper_attach: false,
            angle_restriction: AngleRestriction::FortyFiveDegree,
            dfm: DfmOptions::default(),
            gcell: crate::gcell::GcellOptions::default(),
            portfolio: crate::portfolio::PortfolioOptions::default(),
        }
    }
}

impl RouterOptions {
    /// True when copper-cell mid-trace attach is active: requested and not
    /// combined with the octilinear style pass, which rewrites parent traces.
    fn copper_attach_active(&self) -> bool {
        self.copper_attach && !self.octilinear_style
    }

    /// Present-congestion cost weight active for soft searches. Zero when the
    /// feature is disabled or the map has no occupancy surface.
    fn soft_present_weight(&self) -> u32 {
        if self.map.present_congestion {
            self.present_congestion_weight
        } else {
            0
        }
    }
}

/// Counters and grid information from one routing run.
#[derive(Debug, Clone)]
pub struct RouteStats {
    /// Number of two-pin connections.
    pub connections: usize,
    /// Number of connections with a route.
    pub routed: usize,
    /// Number of connections without a route.
    pub unrouted: usize,
    /// A* node expansions.
    pub nodes: u64,
    /// Routing passes performed.
    pub passes: u32,
    /// Connections improved by the optimizer.
    pub optimizer_improved: usize,
    /// Vias removed by the optimizer.
    pub optimizer_vias_saved: usize,
    /// Connections considered by the optimizer.
    pub optimizer_candidates: usize,
    /// Weighted route cost before optimizer passes.
    pub optimizer_cost_before: i64,
    /// Weighted route cost after optimizer passes.
    pub optimizer_cost_after: i64,
    /// Vias inserted by the fanout stage.
    pub fanout_vias: usize,
    /// Connections recovered by the last-mile window repair.
    pub window_repair_recovered: usize,
    /// Connections recovered by alternate window repair configurations.
    pub window_repair_alternate_recovered: usize,
    /// Per-configuration window repair trials and recoveries.
    pub window_repair_variants: Vec<WindowRepairVariantStats>,
    /// Connections recovered by the structured dense-bus last-mile repair.
    pub dense_bus_recovered: usize,
    /// Connections assigned to a crossing dense-bus group (`bus_crossing`).
    /// Portfolio auto-gating uses the same `WIDE_CROSSING_BUS_LINKS` threshold
    /// as multi-pin attach to skip boards that depend on lane planning.
    pub dense_bus_crossing_links: usize,
    /// Fanout candidate pads considered.
    pub fanout_candidates: usize,
    /// Fanout candidates that produced no via.
    pub fanout_skipped: usize,
    /// Teardrop segments added at pad junctions.
    pub teardrops: usize,
    /// Teardrop candidates rejected by geometry or clearance checks.
    pub teardrops_skipped: usize,
    /// Negotiation rounds performed.
    pub negotiation_rounds: u32,
    /// Structured reason negotiation stopped early, when one was recorded.
    pub negotiation_stopped: Option<String>,
    /// Whether present-congestion cost and overuse feedback were enabled.
    pub present_congestion: bool,
    /// Whether the dense-bus gate suppressed a requested present-congestion
    /// feature for this run.
    pub present_congestion_gated: bool,
    /// Overuse history cell deposits made by present-congestion feedback.
    pub present_congestion_history_cells: u64,
    /// Grid pitch in board units.
    pub grid_pitch: i64,
    /// Grid width in cells.
    pub grid_width: usize,
    /// Grid height in cells.
    pub grid_height: usize,
    /// Why the reported grid pitch was chosen.
    pub grid_pitch_reason: GridPitchReason,
    /// Structured evidence when oscillation detection ended negotiation early.
    pub oscillation: Option<OscillationStats>,
    /// Net-class obstacle maps rasterized on the GPU.
    pub gpu_maps: usize,
    /// GPU adapter details and fallback reason.
    pub gpu_status: GpuStatus,
    /// Structured opt-in GPU hybrid search counters.
    pub gpu_search: GpuSearchStats,
    /// Finer-grid refinement levels that improved the routing result.
    pub grid_refinements: u32,
    /// Finer-grid refinement levels actually attempted.
    pub grid_refinement_attempts: u32,
    /// Refinement levels skipped because no finer feasible pitch existed.
    pub grid_refinement_skipped: u32,
    /// Same-grid sequential retries performed after speculative conflicts.
    pub sequential_retry_attempts: u32,
    /// Traces rewritten into octilinear style segments.
    pub style_traces: usize,
    /// Per-round outcome summaries in execution order.
    pub rounds: Vec<RoundStats>,
    /// Coarse G-Cell planning diagnostics when the planner ran.
    pub gcell: Option<crate::gcell::GcellStats>,
    /// Portfolio race statistics when the opt-in portfolio driver ran.
    pub portfolio: Option<crate::portfolio::PortfolioStats>,
    /// BGA escape stage statistics when detection or forcing was active.
    pub bga_escape: Option<BgaEscapeStats>,
    /// Differential-pair coupling and equalization report when metadata was present.
    pub diff_pairs: Option<DiffPairReport>,
}

impl RouteStats {
    /// Connections recovered only by a last-mile repair stage. A board that
    /// needed such a repair still gets finer-grid refinement even when the
    /// repaired attempt finishes every connection.
    pub(crate) fn repair_recovered(&self) -> usize {
        self.window_repair_recovered
            .saturating_add(self.dense_bus_recovered)
    }
}

/// Why one negotiation round ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoundStopReason {
    /// No pending connections remained.
    Completed,
    /// The configured pass ceiling ended the round.
    MaxPasses,
    /// The per-round rip-up ceiling blocked further rip-ups.
    MaxRipups,
    /// Consecutive passes routed no new connection.
    NoProgress,
    /// Consecutive passes neither ripped up nor deferred a conflict.
    NoRipup,
    /// Consecutive passes failed to beat the round's best routed count.
    NoImprovement,
    /// The route, pending set and rip-up budget state repeated.
    Cycle,
    /// The wall-clock budget expired during the round.
    TimeBudget,
    /// A cooperative cancellation stopped the round.
    Cancelled,
    /// A cooperative graceful-stop request ended the round.
    Stopped,
}

impl RoundStopReason {
    /// Stable lower-case name used in structured results and logs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::MaxPasses => "max_passes",
            Self::MaxRipups => "max_ripups",
            Self::NoProgress => "no_progress",
            Self::NoRipup => "no_ripup",
            Self::NoImprovement => "no_improvement",
            Self::Cycle => "cycle",
            Self::TimeBudget => "time_budget",
            Self::Cancelled => "cancelled",
            Self::Stopped => "stopped",
        }
    }
}

/// Structured outcome of one negotiation round.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoundStats {
    /// One-based round number.
    pub round: u32,
    /// Passes performed in the round.
    pub passes: u32,
    /// Connections routed at the end of the round.
    pub end_routed: usize,
    /// Best routed count observed at any pass in the round.
    pub best_routed: usize,
    /// Reason the round ended.
    pub stopped_by: RoundStopReason,
    /// Round wall-clock duration in milliseconds.
    pub elapsed_ms: u64,
}

/// How non-improving negotiation rounds repeated their failed-connection set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OscillationPattern {
    /// Consecutive rounds failed the same set of connections.
    Repeated,
    /// Rounds alternated between two failed-connection sets.
    Alternating,
}

impl OscillationPattern {
    /// Stable lower-case name used in structured results.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Repeated => "repeated",
            Self::Alternating => "alternating",
        }
    }
}

/// Structured evidence for an oscillation-detected negotiation stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OscillationStats {
    /// Repeated or alternating failed-set pattern.
    pub pattern: OscillationPattern,
    /// One-based round in which the pattern reached the stop threshold.
    pub round: u32,
    /// Consecutive pattern matches observed since the last improvement.
    pub matches: u32,
    /// Failed connections in the repeated set.
    pub failed_connections: usize,
    /// Consecutive non-improving rounds including the detected round.
    pub rounds_without_improvement: u32,
}

/// Tracks per-round failed sets and progress for oscillation detection.
#[derive(Debug, Default)]
struct OscillationTracker {
    previous: Option<Vec<usize>>,
    previous_previous: Option<Vec<usize>>,
    matches: u32,
    pattern: Option<OscillationPattern>,
    rounds_without_improvement: u32,
}

impl OscillationTracker {
    /// Records one completed round and reports the oscillation evidence when
    /// the configured match threshold is reached.
    fn observe(
        &mut self,
        failed: &[usize],
        improved: bool,
        round: u32,
        limit: u32,
    ) -> Option<OscillationStats> {
        if improved {
            self.previous = Some(failed.to_vec());
            self.previous_previous = None;
            self.matches = 0;
            self.pattern = None;
            self.rounds_without_improvement = 0;
            return None;
        }
        self.rounds_without_improvement = self.rounds_without_improvement.saturating_add(1);
        let repeated = self.previous.as_deref() == Some(failed);
        let alternating = !repeated
            && self.previous_previous.as_deref() == Some(failed)
            && self.previous.as_deref() != Some(failed);
        if repeated {
            self.matches = self.matches.saturating_add(1);
            self.pattern = Some(OscillationPattern::Repeated);
        } else if alternating {
            self.matches = self.matches.saturating_add(1);
            self.pattern = Some(OscillationPattern::Alternating);
        } else {
            self.matches = 0;
            self.pattern = None;
        }
        self.previous_previous = self.previous.take();
        self.previous = Some(failed.to_vec());
        if limit > 0
            && self.matches >= limit
            && let Some(pattern) = self.pattern
        {
            return Some(OscillationStats {
                pattern,
                round,
                matches: self.matches,
                failed_connections: failed.len(),
                rounds_without_improvement: self.rounds_without_improvement,
            });
        }
        None
    }
}

/// Trials and recoveries for one window repair configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowRepairVariantStats {
    /// Stable configuration name.
    pub variant: &'static str,
    /// Window trials attempted with this configuration.
    pub attempts: usize,
    /// Connections recovered by this configuration.
    pub recovered: usize,
}

/// A connection that could not be routed.
#[derive(Debug, Clone)]
pub struct Unrouted {
    /// Net name.
    pub net: String,
    /// Source pin.
    pub from: PinKey,
    /// Target pin reference or `plane`.
    pub to: String,
}

/// Per-class counts in the pin-escape preflight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinEscapeClass {
    /// Net class name.
    pub class: String,
    /// Connections in this class.
    pub connections: usize,
    /// Connections with passable source and target cells.
    pub reachable: usize,
    /// Connections with at least one endpoint without a passable pin cell.
    pub unreachable: usize,
}

/// Component with at least one unreachable connection endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinEscapeComponent {
    /// Component reference.
    pub component: String,
    /// Number of connection endpoints on this component that have no
    /// passable pin cell.
    pub unreachable_endpoints: usize,
}

/// One example connection that cannot start or end at the current grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinEscapeExample {
    /// Net name.
    pub net: String,
    /// Net class name.
    pub class: String,
    /// Source pin rendered as `component-pin`.
    pub from: String,
    /// Target pin rendered as `component-pin`, or `plane`.
    pub to: String,
    /// Stable reason code.
    pub reason: &'static str,
}

/// Pin-escape preflight at a configured pad-escape width.
///
/// The preflight reruns the passable-pin filter after reducing every net
/// class wider than the escape width to that width. It shows how many
/// connections a local pad-escape rule could start without changing the
/// nominal class widths.
#[derive(Debug, Clone, PartialEq)]
pub struct PinEscapePadEscape {
    /// Pad-escape width in micrometres.
    pub width_um: f64,
    /// Connections considered.
    pub connections: usize,
    /// Connections startable at the escape width.
    pub reachable_connections: usize,
    /// Connections with at least one endpoint still without a passable cell.
    pub unreachable_connections: usize,
    /// Distinct pins still without a passable cell at the escape width.
    pub unreachable_pins: usize,
    /// Nominal unreachable connections that become startable at the escape
    /// width.
    pub recoverable_connections: usize,
    /// Per-class counts at the escape width.
    pub by_class: Vec<PinEscapeClass>,
}

/// Result of the pin-escape preflight that uses the same obstacle maps and
/// passable-pin filter as routing.
///
/// A connection whose source or target has no passable pin cell cannot be
/// started at the current class width/clearance and grid. Finer-grid
/// refinement and the pad-escape neckdown may still make some pin cells
/// passable, so a profile summary is advisory before routing; the route
/// result's summary is computed on the grid that produced the returned route.
#[derive(Debug, Clone, Default)]
pub struct PinEscapeSummary {
    /// Selected grid pitch in micrometres.
    pub grid_pitch_um: f64,
    /// Grid width in cells.
    pub grid_width: usize,
    /// Grid height in cells.
    pub grid_height: usize,
    /// Number of residual connections considered.
    pub connections: usize,
    /// Connections with passable source and target cells (or a plane target).
    pub reachable_connections: usize,
    /// Connections with at least one unreachable endpoint.
    pub unreachable_connections: usize,
    /// Connections whose source pin has no passable cell.
    pub unreachable_sources: usize,
    /// Connections whose pin target has no passable cell.
    pub unreachable_targets: usize,
    /// Connections whose source and pin target are both unreachable.
    pub unreachable_both: usize,
    /// Distinct pins with no passable cell.
    pub unreachable_pins: usize,
    /// Counts per net class.
    pub by_class: Vec<PinEscapeClass>,
    /// Components with the most unreachable endpoints.
    pub top_components: Vec<PinEscapeComponent>,
    /// First few unreachable connections, for quick inspection.
    pub examples: Vec<PinEscapeExample>,
    /// Sorted `component-pin` references of distinct unreachable pins.
    pub unreachable_pin_refs: Vec<String>,
    /// Optional preflight at a configured pad-escape width.
    pub pad_escape: Option<PinEscapePadEscape>,
}

impl PinEscapeSummary {
    /// Returns the stable JSON document used by profile and route results.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "grid_pitch_um": self.grid_pitch_um,
            "grid_width": self.grid_width,
            "grid_height": self.grid_height,
            "connections": self.connections,
            "reachable_connections": self.reachable_connections,
            "unreachable_connections": self.unreachable_connections,
            "unreachable_sources": self.unreachable_sources,
            "unreachable_targets": self.unreachable_targets,
            "unreachable_both": self.unreachable_both,
            "unreachable_pins": self.unreachable_pins,
            "by_class": self.by_class.iter().map(|entry| json!({
                "class": entry.class,
                "connections": entry.connections,
                "reachable": entry.reachable,
                "unreachable": entry.unreachable,
            })).collect::<Vec<_>>(),
            "top_components": self.top_components.iter().map(|entry| json!({
                "component": entry.component,
                "unreachable_endpoints": entry.unreachable_endpoints,
            })).collect::<Vec<_>>(),
            "examples": self.examples.iter().map(|entry| json!({
                "net": entry.net,
                "class": entry.class,
                "from": entry.from,
                "to": entry.to,
                "reason": entry.reason,
            })).collect::<Vec<_>>(),
            "unreachable_pin_refs": self.unreachable_pin_refs,
            "pad_escape": self.pad_escape.as_ref().map(|preview| json!({
                "width_um": preview.width_um,
                "connections": preview.connections,
                "reachable_connections": preview.reachable_connections,
                "unreachable_connections": preview.unreachable_connections,
                "unreachable_pins": preview.unreachable_pins,
                "recoverable_connections": preview.recoverable_connections,
                "by_class": preview.by_class.iter().map(|entry| json!({
                    "class": entry.class,
                    "connections": entry.connections,
                    "reachable": entry.reachable,
                    "unreachable": entry.unreachable,
                })).collect::<Vec<_>>(),
            })),
            "note": "Passable pin cells use the same obstacle maps and passable_pin_states filter as routing. A connection with no passable source or target cell cannot be started at the current class width/clearance and grid; finer-grid refinement and pad-escape neckdown may still recover some of them, so use a route result's summary to see what remains unreachable under the configured fallback stages. A configured pad_escape preview reruns the filter at that reduced class width.",
        })
    }
}

struct ParallelWorkers {
    pool: ThreadPool,
    buffers: Mutex<Vec<Searcher>>,
    threads: usize,
    control: Option<RouteControl>,
    angle_restriction: AngleRestriction,
    gpu: Option<Arc<GpuSearchRuntime>>,
    gpu_mode: GpuSearchMode,
}

impl ParallelWorkers {
    fn new(
        threads: usize,
        control: Option<RouteControl>,
        angle_restriction: AngleRestriction,
        gpu: Option<Arc<GpuSearchRuntime>>,
        gpu_mode: GpuSearchMode,
    ) -> Option<Self> {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .ok()?;
        let threads = pool.current_num_threads();
        Some(Self {
            pool,
            buffers: Mutex::new(Vec::new()),
            threads,
            control,
            angle_restriction,
            gpu,
            gpu_mode,
        })
    }

    fn take_searcher(&self, grid: crate::grid::Grid, layers: usize, max_steps: u64) -> Searcher {
        let mut buffers = match self.buffers.lock() {
            Ok(buffers) => buffers,
            Err(poisoned) => poisoned.into_inner(),
        };
        let mut searcher = buffers
            .pop()
            .unwrap_or_else(|| Searcher::new(grid, layers.max(1)));
        searcher.max_steps = max_steps;
        searcher.nodes = 0;
        searcher.control.clone_from(&self.control);
        searcher.angle_restriction = self.angle_restriction;
        searcher.gpu.clone_from(&self.gpu);
        searcher.gpu_map = None;
        searcher.gpu_mode = self.gpu_mode;
        searcher
    }

    fn return_searcher(&self, searcher: Searcher) {
        let mut buffers = match self.buffers.lock() {
            Ok(buffers) => buffers,
            Err(poisoned) => poisoned.into_inner(),
        };
        buffers.push(searcher);
    }
}

fn build_maps(
    board: &Board,
    options: &MapOptions,
    workers: Option<&ParallelWorkers>,
    dfm: &DfmOptions,
) -> MapSet {
    let mut maps = if let Some(workers) = workers {
        build_mapset_parallel(board, options, &workers.pool)
    } else {
        build_mapset(board, options)
    };
    maps.apply_dfm(board, dfm);
    maps
}

/// Result of one autorouter run.
#[derive(Debug, Clone)]
pub struct RoutingResult {
    /// Newly routed traces.
    pub traces: Vec<Trace>,
    /// Newly routed vias.
    pub vias: Vec<Via>,
    /// Routing statistics.
    pub stats: RouteStats,
    /// Connections left unrouted.
    pub unrouted: Vec<Unrouted>,
    /// Whether the run completed or stopped early.
    pub status: RouteStatus,
    /// Pin-escape preflight for the reported run. `None` when routing stopped
    /// before obstacle maps were built.
    pub pin_escape: Option<PinEscapeSummary>,
}

/// Routes a board with the grid maze router, retrying on a finer grid once when
/// the adaptive default grid leaves connections unrouted and the coarse search
/// was cheap enough that the finer attempt is expected to be affordable.
#[cfg(test)]
#[must_use]
pub fn route_board(board: &Board, options: &RouterOptions) -> RoutingResult {
    route_board_with_control(board, options, &RouteControl::unlimited())
}

#[derive(Default)]
struct RetryTotals {
    nodes: u64,
    passes: u32,
    gpu_maps: usize,
    style_traces: usize,
    rounds: u32,
    present_history_cells: u64,
    accepted: u32,
    attempts: u32,
    skipped: u32,
    sequential_retries: u32,
    gpu_search: GpuSearchStats,
}

impl RetryTotals {
    fn from_result(result: &RoutingResult) -> Self {
        Self {
            nodes: result.stats.nodes,
            passes: result.stats.passes,
            gpu_maps: result.stats.gpu_maps,
            style_traces: result.stats.style_traces,
            rounds: result.stats.negotiation_rounds,
            gpu_search: result.stats.gpu_search.clone(),
            present_history_cells: result.stats.present_congestion_history_cells,
            ..Self::default()
        }
    }

    fn add(&mut self, result: &RoutingResult) {
        self.nodes = self.nodes.saturating_add(result.stats.nodes);
        self.passes = self.passes.saturating_add(result.stats.passes);
        self.gpu_maps = self.gpu_maps.saturating_add(result.stats.gpu_maps);
        self.style_traces = self.style_traces.saturating_add(result.stats.style_traces);
        self.rounds = self.rounds.max(result.stats.negotiation_rounds);
        self.gpu_search.merge(&result.stats.gpu_search);
        self.present_history_cells = self
            .present_history_cells
            .saturating_add(result.stats.present_congestion_history_cells);
    }

    fn finish(&self, best: &mut RoutingResult, status: RouteStatus) {
        best.stats.nodes = self.nodes;
        best.stats.passes = self.passes;
        best.stats.gpu_maps = self.gpu_maps;
        best.stats.style_traces = self.style_traces;
        best.stats.negotiation_rounds = self.rounds;
        best.stats.gpu_search = self.gpu_search.clone();
        best.stats.present_congestion_history_cells = self.present_history_cells;
        best.stats.grid_refinements = self.accepted;
        best.stats.grid_refinement_attempts = self.attempts;
        best.stats.grid_refinement_skipped = self.skipped;
        best.stats.sequential_retry_attempts = self.sequential_retries;
        best.status = status;
    }
}

/// Routes a board with cooperative time-budget, cancellation and progress
/// control.
#[must_use]
pub fn route_board_with_control(
    board: &Board,
    options: &RouterOptions,
    control: &RouteControl,
) -> RoutingResult {
    crate::grid::reset_gpu_route_state(options.map.effective_gpu_policy());
    let mut result = route_board_with_control_impl(board, options, control, true);
    // The portfolio driver resets and aggregates the thread-local GPU policy
    // state for each variant, so the champion already carries its own status.
    if !options.portfolio.enabled {
        result.stats.gpu_status = crate::grid::route_gpu_status(&result.stats.gpu_status);
    }
    result
}

fn route_board_with_control_impl(
    board: &Board,
    options: &RouterOptions,
    control: &RouteControl,
    allow_neckdown: bool,
) -> RoutingResult {
    if options.portfolio.enabled {
        return crate::portfolio::route_board_portfolio(board, options, control, allow_neckdown);
    }
    route_board_with_control_single(board, options, control, allow_neckdown)
}

/// Runs one non-portfolio route, including sequential retry, refinement and
/// pad-escape neckdown fallbacks.
pub(crate) fn route_board_with_control_single(
    board: &Board,
    options: &RouterOptions,
    control: &RouteControl,
    allow_neckdown: bool,
) -> RoutingResult {
    let mut best = route_board_once(board, options, control);
    if best.status != RouteStatus::Completed {
        return best;
    }
    if best.stats.unrouted == 0 && best.stats.repair_recovered() == 0 {
        return best;
    }
    let base_pitch = build_grid(board, &options.map).pitch;
    let mut totals = RetryTotals::from_result(&best);
    let mut last_pitch = base_pitch;
    let mut refinement_options = options.clone();
    let mut status = RouteStatus::Completed;
    if options.sequential_retry_enabled && best.stats.unrouted > 0 && effective_threads(options) > 1
    {
        if let Some(stop) = control.check_stop() {
            best.status = stop;
            return best;
        }
        // A multithreaded first pass can lose a connection to a speculative
        // batch conflict that a single worker would not have created. Retry
        // the same grid sequentially and keep it when it routes more; all
        // subsequent refinement levels also run sequentially so the deep
        // search is not exposed to another batch race.
        refinement_options.max_threads = 1;
        let sequential = route_board_once(board, &refinement_options, control);
        totals.sequential_retries = totals.sequential_retries.saturating_add(1);
        let sequential_status = sequential.status;
        totals.add(&sequential);
        if sequential.stats.routed > best.stats.routed {
            best = sequential;
        }
        if sequential_status != RouteStatus::Completed {
            status = sequential_status;
        }
        if status != RouteStatus::Completed {
            totals.finish(&mut best, status);
            return best;
        }
    }
    refinement_options.max_threads = options.refinement_threads;
    for level in 0..refinement_level_count(options) {
        if let Some(stop) = control.check_stop() {
            status = stop;
            break;
        }
        let Some(refined) =
            refined_options(board, &refinement_options, base_pitch, level, last_pitch)
        else {
            totals.skipped = totals.skipped.saturating_add(1);
            continue;
        };
        let refined_pitch = build_grid(board, &refined.map).pitch;
        if refined_pitch == last_pitch {
            totals.skipped = totals.skipped.saturating_add(1);
            continue;
        }
        last_pitch = refined_pitch;
        totals.attempts = totals.attempts.saturating_add(1);
        control.report(
            RoutePhase::Refinement,
            None,
            None,
            Some(level),
            Some(best.stats.routed),
            Some(best.stats.routed),
            Some(best.stats.connections),
        );
        let mut candidate = route_board_once(board, &refined, control);
        candidate.stats.grid_pitch_reason = GridPitchReason::Refinement;
        let candidate_status = candidate.status;
        totals.add(&candidate);
        let better = candidate.stats.routed > best.stats.routed
            || (candidate.stats.routed == best.stats.routed
                && best.stats.repair_recovered() > 0
                && candidate.stats.repair_recovered() == 0);
        if better {
            best = candidate;
            totals.accepted = totals.accepted.saturating_add(1);
            if best.stats.unrouted == 0 && best.stats.repair_recovered() == 0 {
                break;
            }
        }
        if best.status != RouteStatus::Completed && status == RouteStatus::Completed {
            status = best.status;
        }
        if candidate_status != RouteStatus::Completed {
            status = candidate_status;
            break;
        }
    }
    totals.finish(&mut best, status);
    if allow_neckdown && best.status == RouteStatus::Completed && best.stats.unrouted > 0 {
        apply_neckdown_fallback(board, options, control, &mut best);
    }
    best
}

/// Retries a board with reduced widths only when normal routing leaves
/// connections open. Traces are widened back wherever the normal class width
/// remains legal, so only pad escapes that genuinely need a narrower neckdown
/// keep the reduced width.
fn apply_neckdown_fallback(
    board: &Board,
    options: &RouterOptions,
    control: &RouteControl,
    best: &mut RoutingResult,
) {
    if let Some(status) = control.check_stop() {
        best.status = status;
        return;
    }
    let open_nets: HashSet<&str> = best
        .unrouted
        .iter()
        .map(|entry| entry.net.as_str())
        .collect();
    let classes: HashSet<usize> = board
        .nets
        .iter()
        .filter(|net| open_nets.contains(net.name.as_str()))
        .map(|net| net.class)
        .collect();
    if classes.is_empty() {
        return;
    }
    let mut recovery_board = board.clone();
    let floor = recovery_board
        .classes
        .iter()
        .map(|class| class.width)
        .min()
        .unwrap_or(recovery_board.default_width)
        .max(1);
    let configured_width = options.pad_escape_width.filter(|width| *width > 0);
    if let Some(width) = configured_width {
        // Trace creation floors widths at `default_width`. Lower that floor
        // for the recovery attempt so an explicit escape width below the
        // board default can actually be routed.
        recovery_board.default_width = recovery_board.default_width.min(width).max(1);
    }
    let mut reduced = false;
    for (index, class) in recovery_board.classes.iter_mut().enumerate() {
        if !classes.contains(&index) {
            continue;
        }
        // Without an explicit escape width, keep the historical 90% reduction
        // floored by the narrowest class. A configured width is an absolute
        // pad-escape target and may go below that floor.
        let target = configured_width.map_or_else(
            || {
                class
                    .width
                    .saturating_mul(9)
                    .saturating_div(10)
                    .max(floor)
                    .max(1)
            },
            |width| class.width.min(width).max(1),
        );
        if target < class.width {
            class.width = target;
            reduced = true;
        }
    }
    if !reduced {
        return;
    }
    let mut recovery_options = options.clone();
    // Keep raw grid paths during pad-escape recovery: the widening pass checks
    // each grid segment individually, and arbitrary-angle or octilinear
    // shortcuts taken while routing can consume cells that a later escape
    // needs. The optimizer is skipped for this recovery pass.
    recovery_options.optimizer = false;
    recovery_options.fanout = false;
    recovery_options.teardrops = false;
    recovery_options.octilinear_style = false;
    // The neckdown pass widens and may re-simplify every trace afterwards, so
    // copper-cell attach is turned off for this recovery attempt.
    recovery_options.copper_attach = false;
    recovery_options.gcell.enabled = false;
    recovery_options.portfolio.enabled = false;
    let mut recovery =
        route_board_with_control_impl(&recovery_board, &recovery_options, control, false);
    if recovery.status != RouteStatus::Completed {
        best.status = recovery.status;
        return;
    }
    if recovery.stats.routed <= best.stats.routed {
        return;
    }

    let mut nominal_board = board.clone();
    for class in &mut nominal_board.classes {
        class.width = class.width.max(nominal_board.default_width).max(1);
    }
    let mut map_options = options.map.clone();
    map_options.pitch = Some(recovery.stats.grid_pitch);
    let mut maps = build_maps(&nominal_board, &map_options, None, &options.dfm);
    // Seed every escape-width trace before widening any of them so a trace
    // cannot widen into the clearance shadow of a neighbour that has not been
    // visited yet.
    maps.add_copper(&nominal_board, &recovery.traces, &recovery.vias);
    let widened = widen_neckdown_traces(
        &nominal_board,
        &recovery,
        &mut maps,
        options.angle_restriction,
    );
    recovery.traces = widened;
    *best = recovery;
}

fn widen_neckdown_traces(
    board: &Board,
    recovery: &RoutingResult,
    maps: &mut MapSet,
    angle_restriction: AngleRestriction,
) -> Vec<Trace> {
    let mut result = Vec::new();
    for trace in &recovery.traces {
        let Some(net) = board.nets.get(trace.net) else {
            continue;
        };
        let wide_width = board.class_width(net.class).max(board.default_width).max(1);
        let pieces = if trace.width >= wide_width {
            vec![trace.clone()]
        } else if let Some(points) = expand_grid_trace_points(&maps.grid, &trace.points) {
            let map = maps.for_class(net.class);
            let mut groups: Vec<(i64, Vec<Point>)> = Vec::new();
            for pair in points.windows(2) {
                let Some((first, second)) = grid_cells(maps, pair) else {
                    push_width_run(&mut groups, trace.width, pair[0], pair[1]);
                    continue;
                };
                let wide = map.trace_passable(trace.layer, first, trace.net)
                    && map.trace_passable(trace.layer, second, trace.net);
                let width = if wide { wide_width } else { trace.width };
                push_width_run(&mut groups, width, pair[0], pair[1]);
            }
            groups
                .into_iter()
                .filter(|(_, points)| points.len() >= 2)
                .map(|(width, points)| {
                    let points = remove_collinear(points);
                    let points = if width == wide_width && points.len() > 2 {
                        match angle_restriction {
                            AngleRestriction::AnyAngle => {
                                simplify_path(points, &maps.grid, map, trace.layer, trace.net)
                            }
                            AngleRestriction::FortyFiveDegree => simplify_path_octilinear(
                                points,
                                &maps.grid,
                                map,
                                trace.layer,
                                trace.net,
                            ),
                            AngleRestriction::NinetyDegree => simplify_path_axis_aligned(
                                points,
                                &maps.grid,
                                map,
                                trace.layer,
                                trace.net,
                            ),
                        }
                    } else {
                        points
                    };
                    Trace {
                        net: trace.net,
                        layer: trace.layer,
                        width,
                        points,
                        protected: false,
                    }
                })
                .collect()
        } else {
            // Non-grid-aligned shortcuts cannot be checked cell by cell; keep
            // them narrow rather than risk a clearance regression.
            vec![trace.clone()]
        };
        if !pieces.is_empty() {
            maps.add_copper(board, &pieces, &[]);
            result.extend(pieces);
        }
    }
    result
}

fn expand_grid_trace_points(grid: &crate::grid::Grid, points: &[Point]) -> Option<Vec<Point>> {
    let mut result = Vec::with_capacity(points.len());
    result.push(*points.first()?);
    for pair in points.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        if start == end {
            continue;
        }
        let start_cell = grid.cell_of(start)?;
        let end_cell = grid.cell_of(end)?;
        let (start_x, start_y) = grid.cell_xy(start_cell);
        let (end_x, end_y) = grid.cell_xy(end_cell);
        let dx = isize::try_from(end_x).ok()? - isize::try_from(start_x).ok()?;
        let dy = isize::try_from(end_y).ok()? - isize::try_from(start_y).ok()?;
        if !(dx == 0 || dy == 0 || dx.abs() == dy.abs()) {
            return None;
        }
        let steps = dx.abs().max(dy.abs());
        let step_x = dx.signum();
        let step_y = dy.signum();
        for step in 1..=steps {
            let next_x = isize::try_from(start_x).ok()?.checked_add(step_x * step)?;
            let next_y = isize::try_from(start_y).ok()?.checked_add(step_y * step)?;
            let next_x = usize::try_from(next_x).ok()?;
            let next_y = usize::try_from(next_y).ok()?;
            let point = grid.center(next_y.checked_mul(grid.width)?.checked_add(next_x)?);
            if result.last() != Some(&point) {
                result.push(point);
            }
        }
    }
    Some(result)
}

fn grid_cells(maps: &MapSet, pair: &[Point]) -> Option<(usize, usize)> {
    let first = *pair.first()?;
    let second = *pair.get(1)?;
    Some((maps.grid.cell_of(first)?, maps.grid.cell_of(second)?))
}

fn push_width_run(groups: &mut Vec<(i64, Vec<Point>)>, width: i64, start: Point, end: Point) {
    if let Some((last_width, points)) = groups.last_mut()
        && *last_width == width
    {
        points.push(end);
        return;
    }
    groups.push((width, vec![start, end]));
}

fn refinement_level_count(options: &RouterOptions) -> u32 {
    if options.map.pitch.is_some() {
        0
    } else {
        options.max_grid_refinements
    }
}

/// Returns the finest grid the router could plan to use with automatic
/// refinement, plus the number of refinement levels that fit the cell cap.
///
/// This mirrors the refinement pitch selection used during routing without
/// running any search; read-only layout scoring uses it for its work estimate.
#[must_use]
pub(crate) fn planning_grid(board: &Board, options: &RouterOptions) -> (crate::grid::Grid, u32) {
    let base = build_grid(board, &options.map);
    let base_pitch = base.pitch;
    let mut grid = base;
    let mut current_pitch = base_pitch;
    let mut levels = 0_u32;
    for level in 0..refinement_level_count(options) {
        let Some(refined) = refined_options(board, options, base_pitch, level, current_pitch)
        else {
            break;
        };
        let candidate = build_grid(board, &refined.map);
        if candidate.pitch == current_pitch {
            break;
        }
        current_pitch = candidate.pitch;
        grid = candidate;
        levels = level.saturating_add(1);
    }
    (grid, levels)
}

fn refined_options(
    board: &Board,
    options: &RouterOptions,
    base_pitch: i64,
    level: u32,
    current_pitch: i64,
) -> Option<RouterOptions> {
    if options.map.pitch.is_some() || level >= options.max_grid_refinements {
        return None;
    }
    let factor = i64::from(options.grid_refinement_factor.max(2));
    let divisor = factor
        .checked_pow(level.saturating_add(1))
        .unwrap_or(i64::MAX);
    let nominal_pitch = base_pitch / divisor;
    let per_micrometre = board.resolution.units_per_micrometer();
    if !per_micrometre.is_finite() || per_micrometre <= 0.0 {
        return None;
    }
    // Refinement grids are conventionally requested in whole micrometres.
    // Search upward from the nominal target for the finest whole-micrometre
    // pitch that still fits the per-layer cell limit, so a capped grid is not
    // silently skipped when an intermediate pitch is feasible.
    let nominal_micrometres = (f64_from_i64(nominal_pitch) / per_micrometre).floor();
    if nominal_micrometres < 1.0 {
        return None;
    }
    let upper_micrometres =
        (f64_from_i64(current_pitch.saturating_sub(1)) / per_micrometre).floor();
    let mut low = i64_from_f64(nominal_micrometres).max(1);
    let mut high = i64_from_f64(upper_micrometres);
    if low > high {
        return None;
    }
    let max_cells = options.map.max_cells_per_layer.max(1);
    let mut best: Option<i64> = None;
    while low <= high {
        let middle = low + (high - low) / 2;
        let candidate = i64_from_f64(f64_from_i64(middle) * per_micrometre).max(1);
        if pitch_fits_cell_limit(board, candidate, max_cells) {
            best = Some(middle);
            high = middle - 1;
        } else {
            low = middle + 1;
        }
    }
    let micrometres = best?;
    let fine_pitch = i64_from_f64(f64_from_i64(micrometres) * per_micrometre).max(1);
    if fine_pitch >= base_pitch || fine_pitch >= current_pitch {
        return None;
    }
    let mut fine_options = options.clone();
    fine_options.map.pitch = Some(fine_pitch);
    let fine_grid = build_grid(board, &fine_options.map);
    if fine_grid.pitch >= base_pitch || fine_grid.pitch >= current_pitch {
        return None;
    }
    Some(fine_options)
}

/// Routes a board with the grid maze router.
#[must_use]
fn unrouted_entry(board: &Board, connection: &Connection) -> Unrouted {
    Unrouted {
        net: board
            .nets
            .get(connection.net)
            .map_or_else(String::new, |net| net.name.clone()),
        from: connection.from.clone(),
        to: match &connection.to {
            ConnectionTarget::Pin(pin) => format!("{}-{}", pin.component, pin.pin),
            ConnectionTarget::Plane => "plane".to_string(),
        },
    }
}

/// Layer-cell state count used by the `auto` GPU search gate.
fn gpu_search_states(grid: &crate::grid::Grid, board: &Board) -> u64 {
    u64::try_from(grid.cells())
        .unwrap_or(u64::MAX)
        .saturating_mul(u64::try_from(board.layers.len().max(1)).unwrap_or(u64::MAX))
}

/// Returns whether the `auto` GPU search policy enables the GPU field for this
/// board, used by the engine's preflight memory estimate. `cells` is the grid
/// cell count of one layer (`grid.cells()`).
#[must_use]
pub(crate) fn gpu_search_auto_eligible(
    board: &Board,
    options: &RouterOptions,
    cells: usize,
) -> bool {
    let states = u64::try_from(cells)
        .unwrap_or(u64::MAX)
        .saturating_mul(u64::try_from(board.layers.len().max(1)).unwrap_or(u64::MAX));
    if crate::gpu_search::auto_eligible(states, 0) {
        return true;
    }
    let pin_pads = board.pin_pads();
    let connections = build_connections(board, &pin_pads, options);
    crate::gpu_search::auto_eligible(states, connections.len())
}

fn stopped_before_maps(
    board: &Board,
    options: &RouterOptions,
    connections: &[Connection],
    status: RouteStatus,
    present_gated: bool,
) -> RoutingResult {
    let unrouted: Vec<Unrouted> = connections
        .iter()
        .map(|connection| unrouted_entry(board, connection))
        .collect();
    let (grid, grid_pitch_reason) = build_grid_with_reason(board, &options.map);
    let gpu_search = crate::gpu_search::disabled_stats(
        &options.map,
        options.gpu_search_enabled,
        options.gpu_search_policy,
        crate::gpu_search::auto_eligible(gpu_search_states(&grid, board), connections.len()),
    );
    RoutingResult {
        traces: Vec::new(),
        vias: Vec::new(),
        stats: RouteStats {
            connections: connections.len(),
            routed: 0,
            unrouted: unrouted.len(),
            nodes: 0,
            passes: 0,
            optimizer_improved: 0,
            optimizer_vias_saved: 0,
            optimizer_candidates: 0,
            optimizer_cost_before: 0,
            optimizer_cost_after: 0,
            fanout_vias: 0,
            window_repair_recovered: 0,
            window_repair_alternate_recovered: 0,
            window_repair_variants: Vec::new(),
            dense_bus_recovered: 0,
            dense_bus_crossing_links: connections
                .iter()
                .filter(|connection| connection.bus_crossing)
                .count(),
            fanout_candidates: 0,
            fanout_skipped: 0,
            teardrops: 0,
            teardrops_skipped: 0,
            negotiation_rounds: 0,
            negotiation_stopped: None,
            oscillation: None,
            present_congestion: options.map.present_congestion && !present_gated,
            present_congestion_gated: present_gated,
            present_congestion_history_cells: 0,
            grid_pitch: options.map.pitch.unwrap_or(0),
            grid_width: 0,
            grid_height: 0,
            grid_pitch_reason,
            gpu_maps: 0,
            gpu_status: GpuStatus {
                attempted: options.map.gpu,
                failure: options
                    .map
                    .gpu
                    .then(|| "routing stopped before GPU obstacle-map construction".to_string()),
                ..GpuStatus::default()
            },
            gpu_search,
            grid_refinements: 0,
            grid_refinement_attempts: 0,
            grid_refinement_skipped: 0,
            sequential_retry_attempts: 0,
            style_traces: 0,
            rounds: Vec::new(),
            gcell: None,
            portfolio: None,
            bga_escape: None,
            diff_pairs: None,
        },
        unrouted,
        status,
        pin_escape: None,
    }
}

fn collect_route_copper(
    connections: &[Connection],
    routes: &[Option<RouteCopper>],
    fanout_traces: &[Trace],
    fanout_vias: &[Via],
) -> (Vec<Trace>, Vec<Via>, usize) {
    let mut traces = fanout_traces.to_vec();
    let mut vias = fanout_vias.to_vec();
    let mut routed_count = 0_usize;
    for (index, route) in routes.iter().enumerate() {
        if index >= connections.len() {
            break;
        }
        if let Some(route) = route {
            routed_count += 1;
            traces.extend(route.traces.iter().cloned());
            vias.extend(route.vias.iter().cloned());
        }
    }
    (traces, vias, routed_count)
}

/// Applies resolved pair metadata to the routing connections: pair trace widths
/// for every member, and coupling links for both members when pair-aware
/// routing is active.
fn assign_diff_pair_links(plan: &ResolvedDiffPairs, connections: &mut [Connection]) {
    for connection in connections {
        connection.trace_width = plan.width_for_net(connection.net);
        let Some((pair_index, role)) = plan.membership(connection.net) else {
            connection.pair_link = None;
            continue;
        };
        if !plan.routing_enabled {
            connection.pair_link = None;
            continue;
        }
        let Some(pair) = plan.pairs.get(pair_index) else {
            connection.pair_link = None;
            continue;
        };
        connection.pair_link = Some(PairLink {
            partner_net: if role == PairRole::Leader {
                pair.b
            } else {
                pair.a
            },
            pitch: pair.pitch,
            role,
        });
    }
}

/// Builds the differential-pair report and runs the length-equalization
/// post-pass when pair metadata or an explicit mode requires it. Returns
/// `None` for a route with no pair metadata and no error, so ordinary boards
/// keep an unchanged result shape.
#[expect(
    clippy::too_many_arguments,
    reason = "the equalization report needs the board, options, plan, routes and grid pitch"
)]
fn diff_pair_report(
    board: &Board,
    options: &RouterOptions,
    plan: &ResolvedDiffPairs,
    error: Option<String>,
    traces: &mut [Trace],
    vias: &[Via],
    grid_pitch: i64,
    allow_meander: bool,
) -> Option<DiffPairReport> {
    let declared = options.diff_pairs.is_declared();
    if !declared && error.is_none() && !plan.is_active() {
        return None;
    }
    let mut report = DiffPairReport {
        routing_mode: options.diff_pair_routing.as_str().to_string(),
        meander_mode: options.diff_pair_meander.as_str().to_string(),
        declared,
        error,
        pairs: Vec::new(),
    };
    let context = crate::diff_pair::MeanderContext {
        copper_to_edge: options.map.copper_to_edge,
        angle_restriction: options.angle_restriction,
        grid_pitch,
    };
    for pair in &plan.pairs {
        let pair_report = crate::diff_pair::equalize_pair(
            board,
            traces,
            vias,
            pair,
            &context,
            allow_meander && plan.meander_enabled,
        );
        report.pairs.push(pair_report);
    }
    Some(report)
}

#[expect(
    clippy::too_many_lines,
    reason = "the negotiation loop keeps the state machine in one place"
)]
fn route_board_once(
    board: &Board,
    options: &RouterOptions,
    control: &RouteControl,
) -> RoutingResult {
    let pin_pads = board.pin_pads();
    let mut connections = build_connections(board, &pin_pads, options);
    let (diff_plan, diff_error) = match crate::diff_pair::resolve(
        board,
        &options.diff_pairs,
        options.diff_pair_routing,
        options.diff_pair_meander,
    ) {
        Ok(plan) => (plan, None),
        Err(error) => (ResolvedDiffPairs::default(), Some(error)),
    };
    assign_diff_pair_links(&diff_plan, &mut connections);
    let net_connections = connection_indices_by_net(&connections, board.nets.len());
    let present_gated =
        options.map.present_congestion && present_congestion_dense_bus_gate(&connections);
    if let Some(stop) = control.check_stop() {
        return stopped_before_maps(board, options, &connections, stop, present_gated);
    }
    // A gated attempt runs as if present congestion were never requested, so
    // maps, soft-search costs, overuse feedback and GPU fallbacks all match the
    // flag-off baseline. The stats record the requested-then-gated state.
    let gated_options = present_gated.then(|| RouterOptions {
        map: MapOptions {
            present_congestion: false,
            ..options.map.clone()
        },
        ..options.clone()
    });
    let options = gated_options.as_ref().unwrap_or(options);
    let direct_lengths = direct_lengths(board, &pin_pads, &connections);
    let via_links = build_via_links(board);
    let planes_by_net = plane_indices_by_net(board);
    let threads = effective_threads(options).min(connections.len().max(1));
    control.report(
        RoutePhase::Grid,
        None,
        None,
        None,
        None,
        None,
        Some(connections.len()),
    );
    let (grid, grid_pitch_reason) = build_grid_with_reason(board, &options.map);
    let search_state_count = gpu_search_states(&grid, board);
    let gpu_search = crate::gpu_search::runtime_for(
        &options.map,
        options.gpu_search_enabled,
        options.gpu_search_policy,
        options.gpu_search_min_nodes,
        search_state_count,
        connections.len(),
    );
    let workers = (threads > 1)
        .then(|| {
            ParallelWorkers::new(
                threads,
                Some(control.clone()),
                options.angle_restriction,
                gpu_search.clone(),
                options.gpu_search_mode,
            )
        })
        .flatten();
    // Geometry-based BGA escape: only arrays detected from pad geometry (or
    // every dense single-layer pad group under the forced `on` policy).
    let bga_mode = options.bga_escape;
    let bga_arrays = if bga_mode == BgaEscapeMode::Off {
        Vec::new()
    } else {
        detect_bga_arrays(board, bga_mode, options.bga_escape_min_pads)
    };
    let bga_run = bga_mode != BgaEscapeMode::Off && !bga_arrays.is_empty();
    let bga_stats_enabled = bga_run || bga_mode == BgaEscapeMode::On;
    let (initial_maps, fanout_traces, fanout_vias, fanout_candidates, fanout_skipped, bga_escape) =
        if options.fanout || bga_run {
            let mut maps = build_maps(board, &options.map, workers.as_ref(), &options.dfm);
            let mut traces = Vec::new();
            let mut vias = Vec::new();
            let mut candidates = 0_usize;
            let mut skipped = 0_usize;
            let mut escaped_pads: HashSet<usize> = HashSet::new();
            let mut bga_stats = bga_stats_enabled.then(|| BgaEscapeStats {
                mode: bga_mode.as_str().to_string(),
                arrays: bga_arrays.len(),
                components: bga_arrays
                    .iter()
                    .map(|array| array.component.clone())
                    .collect(),
                candidates: 0,
                vias: 0,
                skipped: 0,
            });
            if bga_run {
                let (bga_traces, bga_vias, bga_candidates, bga_skipped, pads) =
                    create_bga_escape(board, &mut maps, options, control, &bga_arrays, &diff_plan);
                let bga_via_count = bga_vias.len();
                traces.extend(bga_traces);
                vias.extend(bga_vias);
                candidates += bga_candidates;
                skipped += bga_skipped;
                escaped_pads = pads;
                if let Some(stats) = bga_stats.as_mut() {
                    stats.candidates = bga_candidates;
                    stats.vias = bga_via_count;
                    stats.skipped = bga_skipped;
                }
            }
            if options.fanout {
                let (fanout_traces, fanout_vias, fanout_candidates, fanout_skipped) = create_fanout(
                    board,
                    &mut maps,
                    options,
                    control,
                    &escaped_pads,
                    &diff_plan,
                );
                traces.extend(fanout_traces);
                vias.extend(fanout_vias);
                candidates += fanout_candidates;
                skipped += fanout_skipped;
            }
            (Some(maps), traces, vias, candidates, skipped, bga_stats)
        } else {
            (None, Vec::new(), Vec::new(), 0, 0, None)
        };
    let mut pending_maps = initial_maps;
    let mut searcher = Searcher::new(grid, board.layers.len().max(1));
    searcher.gpu.clone_from(&gpu_search);
    searcher.gpu_mode = options.gpu_search_mode;
    searcher.max_steps = options.max_steps;
    searcher.via_cost = options.via_cost;
    searcher.foreign_penalty = options.foreign_net_penalty;
    searcher.reachability_budget = options.reachability_budget_cells;
    searcher.angle_restriction = options.angle_restriction;
    searcher.control = Some(control.clone());
    let pin_states = build_pin_states(board, &pin_pads, grid, &connections);
    if pending_maps.is_none() {
        pending_maps = Some(build_maps(
            board,
            &options.map,
            workers.as_ref(),
            &options.dfm,
        ));
    }
    let mut gpu_status = pending_maps.as_ref().map_or_else(
        || GpuStatus {
            attempted: options.map.gpu,
            ..GpuStatus::default()
        },
        |maps| maps.gpu_status.clone(),
    );
    let pin_escape = pending_maps
        .as_ref()
        .map(|maps| pin_escape_summary_from_maps(board, &connections, &pin_states, maps, grid));
    let priority_flags: Vec<bool> = connections
        .iter()
        .map(|connection| connection_priority(board, options, connection))
        .collect();
    let mut component_pins: HashMap<&str, HashSet<&str>> = HashMap::new();
    for pad in &board.pads {
        component_pins
            .entry(pad.pin.component.as_str())
            .or_default()
            .insert(pad.pin.pin.as_str());
    }
    let is_dense = |pin: &PinKey| {
        component_pins
            .get(pin.component.as_str())
            .map_or(0, HashSet::len)
            >= 8
    };
    // Route connections touching dense components (at least eight unique
    // pins) first, shortest direct pin distance first. Those links share the
    // component's escape and bus lanes; routing them before unrelated
    // point-to-point nets keeps long detours from consuming those lanes.
    // Connections with a planned layer preference (the dense-bus links) come
    // before the remaining dense-component links, so the bus claims its
    // lanes before local power and signal stubs fill them.
    let mut order: Vec<usize> = (0..connections.len()).collect();
    order.sort_by_key(|&index| {
        let connection = &connections[index];
        let to_dense = match &connection.to {
            ConnectionTarget::Pin(pin) => is_dense(pin),
            ConnectionTarget::Plane => false,
        };
        let dense = is_dense(&connection.from) || to_dense;
        let bus = connection.layer_bias != LayerBias::None;
        let pair_rank = connection
            .pair_link
            .as_ref()
            .map_or(0, |link| u8::from(link.role == PairRole::Follower));
        (
            u8::from(!priority_flags[index]),
            pair_rank,
            u8::from(!bus),
            u8::from(!dense),
            direct_lengths
                .get(index)
                .copied()
                .flatten()
                .unwrap_or(i64::MAX),
            index,
        )
    });
    let mut gcell_stats: Option<crate::gcell::GcellStats> = None;
    if options.gcell.enabled
        && let Some(maps) = pending_maps.as_ref()
    {
        let views = coarse_connection_views(&connections);
        let plan = crate::gcell::plan_gcell(
            board,
            maps,
            &views,
            &pin_states,
            &planes_by_net,
            &order,
            &options.gcell,
            control,
        );
        for (connection, guide) in connections.iter_mut().zip(plan.guides) {
            connection.coarse_guide = guide;
        }
        gcell_stats = Some(plan.stats);
    }
    let mut round_order = order.clone();
    let mut history = vec![0_u32; grid.cells()];
    let mut fail_counts = vec![0_u32; connections.len()];
    let rounds = options.negotiation_rounds.max(1);
    let context = RoundContext {
        board,
        options,
        connections: &connections,
        net_connections: &net_connections,
        via_links: &via_links,
        pin_states: &pin_states,
        planes_by_net: &planes_by_net,
        fanout_traces: &fanout_traces,
        fanout_vias: &fanout_vias,
        workers: workers.as_ref(),
        control,
    };
    let mut best_routes: Option<Vec<Option<RouteCopper>>> = None;
    let mut best_maps: Option<MapSet> = None;
    let mut best_routed_count = 0_usize;
    let mut total_passes = 0_u32;
    let mut rounds_used = 0_u32;
    let mut negotiation_stopped: Option<String> = None;
    let mut stagnant_rounds = 0_u32;
    let mut oscillation_tracker = OscillationTracker::default();
    let mut oscillation: Option<OscillationStats> = None;
    let mut gpu_maps = 0_usize;
    let mut present_congestion_history_cells = 0_u64;
    let mut round_stats: Vec<RoundStats> = Vec::new();
    let mut status = control.check_stop().unwrap_or(RouteStatus::Completed);
    if status == RouteStatus::Completed {
        for round in 0..rounds {
            if let Some(stop) = control.check_stop() {
                status = stop;
                break;
            }
            round_order.clone_from(&order);
            rounds_used = round.saturating_add(1);
            let history_slice: &[u32] = if round == 0 { &[] } else { &history };
            let outcome = context.route_round(
                round,
                &round_order,
                history_slice,
                &mut searcher,
                pending_maps.take(),
            );
            gpu_status = outcome.maps.gpu_status.clone();
            let round_summary = RoundStats {
                round: round.saturating_add(1),
                passes: outcome.passes,
                end_routed: outcome.end_routed,
                best_routed: outcome.best_routed,
                stopped_by: outcome.stopped_by,
                elapsed_ms: outcome.elapsed_ms,
            };
            round_stats.push(round_summary.clone());
            control.report_round(round_summary);
            total_passes = total_passes.saturating_add(outcome.passes);
            gpu_maps = gpu_maps.saturating_add(outcome.maps.gpu_maps);
            if outcome.stop.is_some() {
                status = outcome.stop.unwrap_or(RouteStatus::Completed);
            }
            let routed = outcome
                .routes
                .iter()
                .filter(|route| route.is_some())
                .count();
            let failed: Vec<usize> = outcome
                .routes
                .iter()
                .enumerate()
                .filter_map(|(index, route)| route.is_none().then_some(index))
                .collect();
            // Present-congestion overuse feedback: cells on a failed
            // connection's corridor that still carry routed-copper load on its
            // class map. Deduplicated so each cell is deposited at most once
            // per round, deterministically ordered.
            let present_overuse: Vec<usize> = if options.map.present_congestion
                && options.present_congestion_history_step > 0
                && !failed.is_empty()
            {
                let mut cells = Vec::new();
                for &index in &failed {
                    if let Some(connection) = connections.get(index) {
                        present_overuse_cells(
                            &outcome.maps,
                            grid,
                            board,
                            &pin_pads,
                            connection,
                            options.history_band_pitches,
                            &mut cells,
                        );
                    }
                }
                cells.sort_unstable();
                cells.dedup();
                cells
            } else {
                Vec::new()
            };
            let improved = best_routes.is_none() || routed > best_routed_count;
            if improved {
                best_routed_count = routed;
                best_routes = Some(outcome.routes);
                best_maps = Some(outcome.maps);
                stagnant_rounds = 0;
                if control.has_snapshot_sink()
                    && let Some(best) = best_routes.as_deref()
                {
                    let (traces, vias, snapshot_routed) =
                        collect_route_copper(&connections, best, &fanout_traces, &fanout_vias);
                    control.report_snapshot(&RouteSnapshot {
                        traces,
                        vias,
                        connections: connections.len(),
                        routed: snapshot_routed,
                        round: Some(round.saturating_add(1)),
                        pass: Some(outcome.passes),
                        elapsed_ms: control.elapsed_ms(),
                    });
                }
            } else {
                stagnant_rounds = stagnant_rounds.saturating_add(1);
            }
            if status != RouteStatus::Completed {
                break;
            }
            if routed == connections.len() || round + 1 >= rounds {
                break;
            }
            if options.stagnation_round_limit > 0
                && stagnant_rounds >= options.stagnation_round_limit
            {
                negotiation_stopped = Some("stagnation".to_string());
                break;
            }
            if options.oscillation_detection
                && options.oscillation_round_limit > 0
                && let Some(stats) = oscillation_tracker.observe(
                    &failed,
                    improved,
                    round.saturating_add(1),
                    options.oscillation_round_limit,
                )
            {
                oscillation = Some(stats);
                negotiation_stopped = Some("oscillation".to_string());
                break;
            }
            for &index in &failed {
                fail_counts[index] = fail_counts[index].saturating_add(1);
                if let Some(connection) = connections.get(index) {
                    deposit_history(
                        &mut history,
                        grid,
                        board,
                        &pin_pads,
                        connection,
                        options.history_step,
                        options.history_band_pitches,
                    );
                }
            }
            for &cell in &present_overuse {
                if let Some(entry) = history.get_mut(cell) {
                    let before = *entry;
                    *entry = entry.saturating_add(options.present_congestion_history_step);
                    if *entry > before {
                        present_congestion_history_cells =
                            present_congestion_history_cells.saturating_add(1);
                    }
                }
            }
            if !failed.is_empty() {
                let mut next_order: Vec<usize> = (0..connections.len()).collect();
                next_order.sort_by_key(|&index| {
                    let pair_rank = connections[index]
                        .pair_link
                        .as_ref()
                        .map_or(0, |link| u8::from(link.role == PairRole::Follower));
                    (
                        u8::from(!priority_flags[index]),
                        pair_rank,
                        std::cmp::Reverse(fail_counts[index]),
                        std::cmp::Reverse(
                            direct_lengths.get(index).copied().flatten().unwrap_or(0),
                        ),
                        index,
                    )
                });
                order = next_order;
            }
        }
    }
    let mut routes = best_routes.unwrap_or_else(|| vec![None; connections.len()]);
    let mut style_maps = best_maps;
    let mut window_repair_recovered = 0_usize;
    let mut window_repair_alternate_recovered = 0_usize;
    let mut window_repair_variants: Vec<WindowRepairVariantStats> = Vec::new();
    let mut dense_bus_recovered = 0_usize;
    if status == RouteStatus::Completed
        && routes.iter().any(Option::is_none)
        && let Some(maps) = style_maps.as_mut()
    {
        let args = RipupArgs {
            board,
            options,
            connections: &connections,
            net_connections: &net_connections,
            via_links: &via_links,
            pin_states: &pin_states,
            planes_by_net: &planes_by_net,
            extra_traces: &fanout_traces,
            extra_vias: &fanout_vias,
            history: &history,
            workers: workers.as_ref(),
        };
        let failed_before_window = window_repair_failed(&routes, &[]);
        let (baseline_attempts, baseline_recovered) = repair_window_connections(
            &args,
            maps,
            &mut routes,
            &mut searcher,
            control,
            &[],
            BASELINE_WINDOW_REPAIR,
            None,
            &failed_before_window,
        );
        if baseline_attempts > 0 {
            window_repair_variants.push(WindowRepairVariantStats {
                variant: "baseline",
                attempts: baseline_attempts,
                recovered: baseline_recovered,
            });
        }
        window_repair_recovered = baseline_recovered;
        let open_after_window = routes.iter().filter(|route| route.is_none()).count();
        if open_after_window > 0
            && open_after_window <= DENSE_BUS_REPAIR_MAX_OPEN
            && repair_unrouted_dense_bus(&args, maps, &mut routes, &mut searcher, control)
        {
            dense_bus_recovered = open_after_window
                .saturating_sub(routes.iter().filter(|route| route.is_none()).count());
        }
        if options.window_repair_alternates && routes.iter().any(Option::is_none) {
            window_repair_alternate_recovered = repair_unrouted_window_alternates(
                &args,
                maps,
                &mut routes,
                &mut searcher,
                control,
                &[],
                &mut window_repair_variants,
            );
            window_repair_recovered =
                window_repair_recovered.saturating_add(window_repair_alternate_recovered);
        }
    }
    let optimizer_summary =
        if status == RouteStatus::Completed && options.optimizer && options.optimizer_passes > 0 {
            let context = OptimizerContext {
                board,
                options,
                connections: &connections,
                net_connections: &net_connections,
                direct_lengths: &direct_lengths,
                pin_states: &pin_states,
                planes_by_net: &planes_by_net,
                via_links: &via_links,
                pitch: grid.pitch,
                extra_traces: &fanout_traces,
                extra_vias: &fanout_vias,
                workers: workers.as_ref(),
                control,
            };
            let (summary, maps, stop) =
                context.optimize(&mut routes, &mut searcher, style_maps.take());
            gpu_maps = gpu_maps.saturating_add(summary.gpu_maps);
            style_maps = maps;
            if let Some(stop) = stop {
                status = stop;
            }
            summary
        } else {
            OptimizerSummary::default()
        };
    let style_traces = if status != RouteStatus::Cancelled && options.octilinear_style {
        let (count, stop) = octilinear_style_cleanup(
            board,
            &mut routes,
            style_maps.as_mut(),
            control,
            options.octilinear_max_iterations,
            options.angle_restriction,
        );
        if let Some(stop) = stop {
            status = stop;
        }
        count
    } else {
        0
    };
    if options.copper_attach {
        // Final safety gate: never emit a route that starts on copper its owner
        // no longer has. A violation is a construction bug; debug runs assert,
        // release runs drop the affected branch (and its dependents) instead of
        // emitting stranded copper.
        let dropped = drop_invalid_copper_attachments(board, &grid, &mut routes);
        debug_assert_eq!(dropped, 0, "copper attach invariant violated at output");
        debug_assert_copper_dependencies(board, &grid, &routes);
    }
    let mut traces = fanout_traces.clone();
    let mut vias = fanout_vias.clone();
    let mut unrouted = Vec::new();
    let mut routed_count = 0_usize;
    for (index, connection) in connections.iter().enumerate() {
        if let Some(route) = &routes[index] {
            routed_count += 1;
            traces.extend(route.traces.clone());
            vias.extend(route.vias.clone());
        } else {
            unrouted.push(unrouted_entry(board, connection));
        }
    }
    // Differential-pair length equalization runs after the optimizer and
    // octilinear cleanup, so it equalizes the final copper; every meander
    // candidate is validated by the exact clearance and board-edge rules.
    let diff_pairs = diff_pair_report(
        board,
        options,
        &diff_plan,
        diff_error,
        &mut traces,
        &vias,
        grid.pitch,
        status != RouteStatus::Cancelled,
    );
    let (teardrop_traces, teardrops_skipped) = if options.teardrops {
        create_teardrops(board, &traces, &vias, grid.pitch, options)
    } else {
        (Vec::new(), 0)
    };
    traces.extend(teardrop_traces.iter().cloned());
    if let Some(maps) = &style_maps {
        gpu_status = maps.gpu_status.clone();
    }
    let routing_stats = RouteStats {
        connections: connections.len(),
        routed: routed_count,
        unrouted: unrouted.len(),
        nodes: searcher.nodes,
        passes: total_passes,
        optimizer_improved: optimizer_summary.improved,
        optimizer_vias_saved: optimizer_summary.vias_saved,
        optimizer_candidates: optimizer_summary.candidates,
        optimizer_cost_before: optimizer_summary.cost_before,
        optimizer_cost_after: optimizer_summary.cost_after,
        fanout_vias: fanout_vias.len(),
        window_repair_recovered,
        window_repair_alternate_recovered,
        window_repair_variants,
        dense_bus_recovered,
        dense_bus_crossing_links: connections
            .iter()
            .filter(|connection| connection.bus_crossing)
            .count(),
        fanout_candidates,
        fanout_skipped,
        teardrops: teardrop_traces.len(),
        teardrops_skipped,
        negotiation_rounds: rounds_used,
        negotiation_stopped,
        oscillation,
        present_congestion: options.map.present_congestion,
        present_congestion_gated: present_gated,
        present_congestion_history_cells,
        grid_pitch: grid.pitch,
        grid_width: grid.width,
        grid_height: grid.height,
        grid_pitch_reason,
        gpu_maps,
        gpu_status,
        gpu_search: gpu_search.as_ref().map_or_else(
            || {
                crate::gpu_search::disabled_stats(
                    &options.map,
                    options.gpu_search_enabled,
                    options.gpu_search_policy,
                    crate::gpu_search::auto_eligible(search_state_count, connections.len()),
                )
            },
            |runtime| runtime.snapshot(),
        ),
        grid_refinements: 0,
        grid_refinement_attempts: 0,
        grid_refinement_skipped: 0,
        sequential_retry_attempts: 0,
        style_traces,
        rounds: round_stats,
        gcell: gcell_stats,
        portfolio: None,
        bga_escape,
        diff_pairs,
    };
    RoutingResult {
        traces,
        vias,
        stats: routing_stats,
        unrouted,
        status,
        pin_escape,
    }
}

struct RoundOutcome {
    routes: Vec<Option<RouteCopper>>,
    passes: u32,
    maps: MapSet,
    stop: Option<RouteStatus>,
    best_routed: usize,
    end_routed: usize,
    stopped_by: RoundStopReason,
    elapsed_ms: u64,
}

struct SeenRoundState {
    hash: u64,
    routes: Vec<Option<RouteCopper>>,
    pending: Vec<usize>,
    remaining_ripups: Option<u32>,
}

fn round_state_hash(
    routes: &[Option<RouteCopper>],
    pending: &[usize],
    remaining_ripups: Option<u32>,
) -> u64 {
    let mut hash = route_state_hash(routes, pending);
    let mix = |state: &mut u64, value: u64| {
        *state ^= value;
        *state = state.wrapping_mul(0x0000_0100_0000_01b3);
    };
    match remaining_ripups {
        Some(value) => {
            mix(&mut hash, 1);
            mix(&mut hash, u64::from(value));
        }
        None => mix(&mut hash, 0),
    }
    hash
}

fn round_state_seen(
    seen: &mut Vec<SeenRoundState>,
    routes: &[Option<RouteCopper>],
    pending: &[usize],
    remaining_ripups: Option<u32>,
) -> bool {
    let hash = round_state_hash(routes, pending, remaining_ripups);
    let repeated = seen.iter().any(|state| {
        state.hash == hash
            && state.remaining_ripups == remaining_ripups
            && state.pending.as_slice() == pending
            && state.routes.as_slice() == routes
    });
    if repeated {
        return true;
    }
    seen.push(SeenRoundState {
        hash,
        routes: routes.to_vec(),
        pending: pending.to_vec(),
        remaining_ripups,
    });
    false
}

fn round_stop_reason_for_status(status: RouteStatus) -> RoundStopReason {
    match status {
        RouteStatus::TimeBudgetExceeded => RoundStopReason::TimeBudget,
        RouteStatus::Cancelled => RoundStopReason::Cancelled,
        RouteStatus::Stopped => RoundStopReason::Stopped,
        RouteStatus::Completed => RoundStopReason::Completed,
    }
}

#[derive(Default)]
struct RoundGuardCounters {
    stalled: u32,
    unripped: u32,
    plateau: u32,
}

fn round_guard_reason(
    options: &RouterOptions,
    counters: &RoundGuardCounters,
    ripup_cap_reached: bool,
    pass_progress: bool,
    pass_unripped: bool,
) -> Option<RoundStopReason> {
    if ripup_cap_reached && (!pass_progress || pass_unripped) {
        Some(RoundStopReason::MaxRipups)
    } else if options.pass_no_progress_limit > 0
        && counters.stalled >= options.pass_no_progress_limit
    {
        Some(RoundStopReason::NoProgress)
    } else if options.pass_no_ripup_limit > 0 && counters.unripped >= options.pass_no_ripup_limit {
        Some(RoundStopReason::NoRipup)
    } else if options.pass_no_improvement_limit > 0
        && counters.plateau >= options.pass_no_improvement_limit
    {
        Some(RoundStopReason::NoImprovement)
    } else {
        None
    }
}

fn adopt_best_pass(
    routes: &mut Vec<Option<RouteCopper>>,
    best_pass_routes: Option<Vec<Option<RouteCopper>>>,
    best_routed: usize,
    end_routed: usize,
) -> bool {
    if best_routed > end_routed
        && let Some(best) = best_pass_routes
    {
        *routes = best;
        return true;
    }
    false
}

struct RoundContext<'a> {
    board: &'a Board,
    options: &'a RouterOptions,
    connections: &'a [Connection],
    net_connections: &'a [Vec<usize>],
    via_links: &'a [ViaLinks],
    pin_states: &'a HashMap<PinKey, Vec<usize>>,
    planes_by_net: &'a HashMap<usize, Vec<usize>>,
    fanout_traces: &'a [Trace],
    fanout_vias: &'a [Via],
    workers: Option<&'a ParallelWorkers>,
    control: &'a RouteControl,
}

impl RoundContext<'_> {
    /// Offers the current retained best-pass state to the checkpoint sink.
    fn offer_snapshot(&self, round: u32, pass: u32, routes: &[Option<RouteCopper>]) {
        if !self.control.has_snapshot_sink() {
            return;
        }
        let (traces, vias, snapshot_routed) = collect_route_copper(
            self.connections,
            routes,
            self.fanout_traces,
            self.fanout_vias,
        );
        self.control.report_snapshot(&RouteSnapshot {
            traces,
            vias,
            connections: self.connections.len(),
            routed: snapshot_routed,
            round: Some(round),
            pass: Some(pass),
            elapsed_ms: self.control.elapsed_ms(),
        });
    }

    /// Reports live pass progress so clients do not stay at `phase=grid`
    /// (or at the previous pass's routed count) until a pass finishes.
    fn report_routing_progress(
        &self,
        round: u32,
        pass: u32,
        routes: &[Option<RouteCopper>],
        best_routed: usize,
    ) {
        let pass_routed = routes.iter().filter(|route| route.is_some()).count();
        self.control.report(
            RoutePhase::Routing,
            Some(round.saturating_add(1)),
            Some(pass),
            None,
            Some(pass_routed),
            Some(best_routed.max(pass_routed)),
            Some(self.connections.len()),
        );
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one routing round keeps the rip-up state machine in one place"
    )]
    fn route_round(
        &self,
        round: u32,
        order: &[usize],
        history: &[u32],
        searcher: &mut Searcher,
        initial_maps: Option<MapSet>,
    ) -> RoundOutcome {
        let board = self.board;
        let options = self.options;
        let connections = self.connections;
        let net_connections = self.net_connections;
        let via_links = self.via_links;
        let pin_states = self.pin_states;
        let planes_by_net = self.planes_by_net;
        let guided_round =
            options.gcell.max_guided_rounds == 0 || round < options.gcell.max_guided_rounds;
        let mut maps = if let Some(maps) = initial_maps {
            maps
        } else {
            let mut maps = build_maps(board, &options.map, self.workers, &self.options.dfm);
            maps.add_copper(board, self.fanout_traces, self.fanout_vias);
            maps
        };
        let mut routes: Vec<Option<RouteCopper>> = vec![None; connections.len()];
        let mut pending: Vec<usize> = order.to_vec();
        let mut passes = 0_u32;
        let mut ripups = 0_u32;
        let mut stop: Option<RouteStatus> = None;
        let mut stopped_by: Option<RoundStopReason> = None;
        let mut best_routed = 0_usize;
        let mut best_pass_routes: Option<Vec<Option<RouteCopper>>> = None;
        let mut guard_counters = RoundGuardCounters::default();
        let round_started = Instant::now();
        let threads = self.workers.map_or(1, |workers| workers.threads);
        let ripup_args = RipupArgs {
            board,
            options,
            connections,
            net_connections,
            via_links,
            pin_states,
            planes_by_net,
            extra_traces: self.fanout_traces,
            extra_vias: self.fanout_vias,
            history,
            workers: self.workers,
        };
        let mut seen_states: Vec<SeenRoundState> = Vec::new();
        loop {
            if pending.is_empty() {
                stopped_by = Some(RoundStopReason::Completed);
                break;
            }
            if options.max_passes != 0 && passes >= options.max_passes {
                stopped_by = Some(RoundStopReason::MaxPasses);
                break;
            }
            if let Some(reason) = self.control.check_stop() {
                stop = Some(reason);
                stopped_by = Some(round_stop_reason_for_status(reason));
                break;
            }
            passes += 1;
            self.report_routing_progress(round, passes, &routes, best_routed);
            let ripups_before = ripups;
            let mut next_pending = Vec::new();
            let mut progress = false;
            let mut conflict_deferred = false;
            if let Some(workers) = self.workers
                && threads > 1
                && pending.len() > 1
            {
                let mut retry = Vec::new();
                let mut remaining = pending;
                while !remaining.is_empty() {
                    if let Some(reason) = self.control.check_stop() {
                        stop = Some(reason);
                        break;
                    }
                    let batch = next_distinct_batch(&mut remaining, connections, threads);
                    if batch.len() == 1 {
                        let connection_index = batch[0];
                        let env = RouteEnv {
                            board,
                            maps: &maps,
                            via_links,
                            pin_states,
                            planes_by_net,
                            connections,
                            net_connections,
                            history,
                            max_steps: options.max_steps,
                            via_cost: options.via_cost,
                            foreign_penalty: options.foreign_net_penalty,
                            present_weight: options.soft_present_weight(),
                            reachability_budget: options.reachability_budget_cells,
                            angle_restriction: options.angle_restriction,
                            coarse_guidance: guided_round,
                            copper_attach: options.copper_attach_active(),
                        };
                        let candidate = route_connection_with_attach(
                            &env,
                            searcher,
                            connection_index,
                            &connections[connection_index],
                            options.optimizer,
                            &routes,
                            &[],
                        );
                        if let Some(copper) = candidate {
                            if route_conflicts(
                                board,
                                &maps,
                                connections[connection_index].net,
                                &copper,
                            ) {
                                conflict_deferred = true;
                                retry.push(connection_index);
                            } else {
                                maps.add_copper(board, &copper.traces, &copper.vias);
                                routes[connection_index] = Some(copper);
                                progress = true;
                                self.report_routing_progress(round, passes, &routes, best_routed);
                            }
                        } else {
                            retry.push(connection_index);
                        }
                        continue;
                    }
                    let env = RouteEnv {
                        board,
                        maps: &maps,
                        via_links,
                        pin_states,
                        planes_by_net,
                        connections,
                        net_connections,
                        history,
                        max_steps: options.max_steps,
                        via_cost: options.via_cost,
                        foreign_penalty: options.foreign_net_penalty,
                        present_weight: options.soft_present_weight(),
                        reachability_budget: options.reachability_budget_cells,
                        angle_restriction: options.angle_restriction,
                        coarse_guidance: guided_round,
                        copper_attach: options.copper_attach_active(),
                    };
                    let results = parallel_candidates(
                        &env,
                        connections,
                        &batch,
                        options.optimizer,
                        workers,
                        &routes,
                    );
                    for BatchResult {
                        index: connection_index,
                        copper: candidate,
                        nodes,
                    } in results
                    {
                        searcher.nodes = searcher.nodes.saturating_add(nodes);
                        if let Some(copper) = candidate {
                            if route_conflicts(
                                board,
                                &maps,
                                connections[connection_index].net,
                                &copper,
                            ) {
                                conflict_deferred = true;
                                retry.push(connection_index);
                            } else {
                                maps.add_copper(board, &copper.traces, &copper.vias);
                                routes[connection_index] = Some(copper);
                                progress = true;
                            }
                        } else {
                            retry.push(connection_index);
                        }
                    }
                    self.report_routing_progress(round, passes, &routes, best_routed);
                    if let Some(reason) = self.control.check_stop() {
                        stop = Some(reason);
                        break;
                    }
                }
                if stop.is_some() {
                    break;
                }
                retry.sort_unstable();
                retry.dedup();
                // A connection deferred from a parallel batch may only have
                // conflicted with another candidate accepted earlier in that
                // batch. Retry it once against the settled maps before
                // resorting to a soft (foreign-net crossing) search; treating
                // every batch conflict as a blockage used to rip up unrelated
                // nets and made multithreaded runs route fewer connections
                // than the same board single-threaded.
                let mut blocked = Vec::new();
                for connection_index in retry {
                    if let Some(reason) = self.control.check_stop() {
                        stop = Some(reason);
                        break;
                    }
                    let env = RouteEnv {
                        board,
                        maps: &maps,
                        via_links,
                        pin_states,
                        planes_by_net,
                        connections,
                        net_connections,
                        history,
                        max_steps: options.max_steps,
                        via_cost: options.via_cost,
                        foreign_penalty: options.foreign_net_penalty,
                        present_weight: options.soft_present_weight(),
                        reachability_budget: options.reachability_budget_cells,
                        angle_restriction: options.angle_restriction,
                        coarse_guidance: guided_round,
                        copper_attach: options.copper_attach_active(),
                    };
                    let candidate = route_connection_with_attach(
                        &env,
                        searcher,
                        connection_index,
                        &connections[connection_index],
                        options.optimizer,
                        &routes,
                        &[],
                    );
                    if let Some(copper) = candidate
                        && !route_conflicts(
                            board,
                            &maps,
                            connections[connection_index].net,
                            &copper,
                        )
                    {
                        maps.add_copper(board, &copper.traces, &copper.vias);
                        routes[connection_index] = Some(copper);
                        progress = true;
                        self.report_routing_progress(round, passes, &routes, best_routed);
                    } else {
                        blocked.push(connection_index);
                    }
                }
                if stop.is_some() {
                    break;
                }
                for connection_index in blocked {
                    if let Some(reason) = self.control.check_stop() {
                        stop = Some(reason);
                        break;
                    }
                    if soft_retry(
                        &ripup_args,
                        connection_index,
                        &mut routes,
                        &mut maps,
                        searcher,
                        &mut ripups,
                        true,
                    ) {
                        progress = true;
                        self.report_routing_progress(round, passes, &routes, best_routed);
                    } else {
                        next_pending.push(connection_index);
                    }
                }
            } else {
                for connection_index in pending {
                    if let Some(reason) = self.control.check_stop() {
                        stop = Some(reason);
                        break;
                    }
                    let env = RouteEnv {
                        board,
                        maps: &maps,
                        via_links,
                        pin_states,
                        planes_by_net,
                        connections,
                        net_connections,
                        history,
                        max_steps: options.max_steps,
                        via_cost: options.via_cost,
                        foreign_penalty: options.foreign_net_penalty,
                        present_weight: options.soft_present_weight(),
                        reachability_budget: options.reachability_budget_cells,
                        angle_restriction: options.angle_restriction,
                        coarse_guidance: guided_round,
                        copper_attach: options.copper_attach_active(),
                    };
                    if let Some(copper) = route_connection_with_attach(
                        &env,
                        searcher,
                        connection_index,
                        &connections[connection_index],
                        options.optimizer,
                        &routes,
                        &[],
                    ) {
                        maps.add_copper(board, &copper.traces, &copper.vias);
                        routes[connection_index] = Some(copper);
                        progress = true;
                        self.report_routing_progress(round, passes, &routes, best_routed);
                    } else if soft_retry(
                        &ripup_args,
                        connection_index,
                        &mut routes,
                        &mut maps,
                        searcher,
                        &mut ripups,
                        true,
                    ) {
                        progress = true;
                        self.report_routing_progress(round, passes, &routes, best_routed);
                    } else {
                        next_pending.push(connection_index);
                    }
                }
            }
            if stop.is_none() {
                stop = self.control.check_stop();
            }
            if let Some(reason) = stop {
                stopped_by = Some(round_stop_reason_for_status(reason));
                break;
            }
            let pass_routed = routes.iter().filter(|route| route.is_some()).count();
            let improved_best = pass_routed > best_routed;
            if improved_best {
                best_routed = pass_routed;
                if options.keep_best_pass {
                    best_pass_routes = Some(routes.clone());
                }
                self.offer_snapshot(
                    round.saturating_add(1),
                    passes,
                    best_pass_routes.as_deref().unwrap_or(&routes),
                );
            }
            self.control.report(
                RoutePhase::Routing,
                Some(round.saturating_add(1)),
                Some(passes),
                None,
                Some(pass_routed),
                Some(best_routed),
                Some(connections.len()),
            );
            next_pending.sort_unstable();
            next_pending.dedup();
            if next_pending.is_empty() {
                stopped_by = Some(RoundStopReason::Completed);
                break;
            }
            if progress {
                guard_counters.stalled = 0;
            } else {
                guard_counters.stalled = guard_counters.stalled.saturating_add(1);
            }
            if ripups > ripups_before || conflict_deferred {
                guard_counters.unripped = 0;
            } else {
                guard_counters.unripped = guard_counters.unripped.saturating_add(1);
            }
            if improved_best {
                guard_counters.plateau = 0;
            } else {
                guard_counters.plateau = guard_counters.plateau.saturating_add(1);
            }
            let ripup_cap_reached = options.max_ripups > 0 && ripups >= options.max_ripups;
            let no_ripup_pass = ripups == ripups_before && !conflict_deferred;
            if let Some(reason) = round_guard_reason(
                options,
                &guard_counters,
                ripup_cap_reached,
                progress,
                no_ripup_pass,
            ) {
                stopped_by = Some(reason);
                break;
            }
            if options.cycle_detection {
                let remaining_ripups =
                    (options.max_ripups > 0).then(|| options.max_ripups.saturating_sub(ripups));
                if round_state_seen(&mut seen_states, &routes, &next_pending, remaining_ripups) {
                    stopped_by = Some(RoundStopReason::Cycle);
                    break;
                }
            }
            pending = next_pending;
        }
        let stopped_by = stopped_by.unwrap_or_else(|| {
            stop.map_or(RoundStopReason::Completed, round_stop_reason_for_status)
        });
        let end_routed = routes.iter().filter(|route| route.is_some()).count();
        if end_routed > best_routed {
            best_routed = end_routed;
            if options.keep_best_pass {
                best_pass_routes = Some(routes.clone());
            }
            self.offer_snapshot(
                round.saturating_add(1),
                passes,
                best_pass_routes.as_deref().unwrap_or(&routes),
            );
        }
        if options.keep_best_pass
            && adopt_best_pass(&mut routes, best_pass_routes, best_routed, end_routed)
        {
            let mut rebuilt = build_maps(board, &options.map, self.workers, &options.dfm);
            rebuilt.add_copper(board, self.fanout_traces, self.fanout_vias);
            for route in routes.iter().flatten() {
                rebuilt.add_copper(board, &route.traces, &route.vias);
            }
            maps = rebuilt;
        }
        debug_assert_copper_dependencies(board, &maps.grid, &routes);
        RoundOutcome {
            routes,
            passes,
            maps,
            stop,
            best_routed,
            end_routed,
            stopped_by,
            elapsed_ms: u64::try_from(round_started.elapsed().as_millis()).unwrap_or(u64::MAX),
        }
    }
}

fn connection_priority(board: &Board, options: &RouterOptions, connection: &Connection) -> bool {
    if options.priority_net_classes.is_empty() {
        return false;
    }
    let class_name = board
        .nets
        .get(connection.net)
        .and_then(|net| board.classes.get(net.class))
        .map_or("", |class| class.name.as_str());
    options
        .priority_net_classes
        .iter()
        .any(|name| name.eq_ignore_ascii_case(class_name))
}

fn deposit_history(
    history: &mut [u32],
    grid: crate::grid::Grid,
    board: &Board,
    pin_pads: &HashMap<PinKey, Vec<usize>>,
    connection: &Connection,
    amount: u32,
    band_pitches: u32,
) {
    let ConnectionTarget::Pin(target_pin) = &connection.to else {
        return;
    };
    let Some(from) = pin_center(board, pin_pads, &connection.from) else {
        return;
    };
    let Some(to) = pin_center(board, pin_pads, target_pin) else {
        return;
    };
    let class = board.nets.get(connection.net).map_or(0, |net| net.class);
    let band = board
        .class_width(class)
        .max(1)
        .saturating_div(2)
        .saturating_add(grid.pitch.saturating_mul(i64::from(band_pitches)));
    let Some((x0, x1, y0, y1)) = grid.bbox_cells(BBox::new(from, to).expanded(band)) else {
        return;
    };
    for y in y0..=y1 {
        for x in x0..=x1 {
            let cell = y * grid.width + x;
            if point_segment_within(grid.center(cell), from, to, band)
                && let Some(entry) = history.get_mut(cell)
            {
                *entry = entry.saturating_add(amount);
            }
        }
    }
}

/// Collects corridor cells of a failed connection that are occupied by foreign
/// routed copper on the connection's class map. Own-net copper, hard blocks
/// and board-edge cells are excluded so the opt-in overuse history feedback
/// targets contested foreign resources rather than the connection's own trunk.
fn present_overuse_cells(
    maps: &MapSet,
    grid: crate::grid::Grid,
    board: &Board,
    pin_pads: &HashMap<PinKey, Vec<usize>>,
    connection: &Connection,
    band_pitches: u32,
    out: &mut Vec<usize>,
) {
    let ConnectionTarget::Pin(target_pin) = &connection.to else {
        return;
    };
    let Some(from) = pin_center(board, pin_pads, &connection.from) else {
        return;
    };
    let Some(to) = pin_center(board, pin_pads, target_pin) else {
        return;
    };
    let class = board.nets.get(connection.net).map_or(0, |net| net.class);
    let map = maps.for_class(class);
    if map.present.is_empty() {
        return;
    }
    let own = net_value(connection.net);
    let band = board
        .class_width(class)
        .max(1)
        .saturating_div(2)
        .saturating_add(grid.pitch.saturating_mul(i64::from(band_pitches)));
    let Some((x0, x1, y0, y1)) = grid.bbox_cells(BBox::new(from, to).expanded(band)) else {
        return;
    };
    let layers = board.layers.len().max(1);
    for y in y0..=y1 {
        for x in x0..=x1 {
            let cell = y * grid.width + x;
            if !point_segment_within(grid.center(cell), from, to, band) {
                continue;
            }
            if (0..layers).any(|layer| {
                let value = map.value(layer, cell);
                value != 0
                    && value != own
                    && value != HARD_BLOCK
                    && value != EDGE_BLOCK
                    && map.present_load(layer, cell) > 0
            }) {
                out.push(cell);
            }
        }
    }
}

#[derive(Clone)]
struct Connection {
    net: usize,
    from: PinKey,
    to: ConnectionTarget,
    layer_bias: LayerBias,
    /// Dense-bus group this connection belongs to when the board has a
    /// crossing dense bus.
    bus_group: Option<u16>,
    /// Lane coordinate along the facing row, used to order the group's links.
    bus_lane: i64,
    /// True when the link wraps from a dense component to a pin that is not on
    /// the facing row of the dense pair.
    bus_wrap: bool,
    /// True when the link takes part in a crossing of the facing rows (or is a
    /// far-side wrap that uses the opposite layer); these links are re-planned
    /// by the structured dense-bus last-mile repair.
    bus_crossing: bool,
    /// Soft lane guide used by the structured dense-bus repair.
    lane_guide: Option<LaneGuide>,
    /// Soft via-slot guide used by the structured dense-bus repair.
    via_guide: Option<ViaGuide>,
    /// Soft coarse G-Cell corridor guide from the opt-in global planner.
    coarse_guide: Option<Arc<crate::gcell::GcellGuide>>,
    /// Explicit differential-pair trace width override from pair metadata.
    trace_width: Option<i64>,
    /// Differential-pair coupling link when pair-aware routing is active.
    pair_link: Option<PairLink>,
}

/// Coupling link of one differential-pair connection: the partner net, the
/// target centre-to-centre pitch of the distance-band guide and the net's role.
#[derive(Debug, Clone, Copy)]
struct PairLink {
    partner_net: usize,
    pitch: i64,
    role: PairRole,
}

/// Soft lane guide for one dense-bus link: a polyline from the source-side
/// escape, along the planned lane, to the target via or target pad edge.
#[derive(Debug, Clone)]
struct LaneGuide {
    points: Vec<Point>,
    layer: usize,
    weight: u32,
    /// Target perpendicular distance from the guide in board units; dense-bus
    /// guides use 0 (follow the polyline), differential-pair follower guides use
    /// the pair centre-to-centre pitch so the follower runs alongside the leader.
    offset: i64,
}

/// Soft via-slot guide for one dense-bus link: a via placed far from either
/// planned slot pays a per-cell penalty, so the staggered via rows of a dense
/// bus are filled in the planned order instead of greedily.
#[derive(Debug, Clone, Copy)]
struct ViaGuide {
    slots: [Point; 2],
    weight: u32,
}

/// Preferred layer for a dense-component bus connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum LayerBias {
    /// No preference.
    #[default]
    None,
    /// The connection wraps around the dense component: prefer the opposite
    /// signal layer as a trunk.
    PreferBack,
    /// The connection stays in the local fan-out: keep it on the pad layer.
    PreferFront,
    /// Structured dense-bus lock: leave the pad layer at the nearest legal via
    /// and carry the connection on the opposite signal layer as a trunk.
    StrictBack,
    /// Structured dense-bus lock: stay on the pad layer without layer changes.
    StrictFront,
}

type DenseBusPair = (String, String);
type DenseBusGroup = Vec<(usize, f64, f64)>;

struct BusPairFrame {
    facing_a: HashSet<String>,
    facing_b: HashSet<String>,
    perp_x: f64,
    perp_y: f64,
    origin_x: f64,
    origin_y: f64,
    centroid_a: (f64, f64),
    centroid_b: (f64, f64),
}

#[derive(Debug, Clone)]
enum ConnectionTarget {
    Pin(PinKey),
    Plane,
}

#[derive(Clone, Copy)]
struct RouteEnv<'a> {
    board: &'a Board,
    maps: &'a MapSet,
    via_links: &'a [ViaLinks],
    pin_states: &'a HashMap<PinKey, Vec<usize>>,
    planes_by_net: &'a HashMap<usize, Vec<usize>>,
    connections: &'a [Connection],
    net_connections: &'a [Vec<usize>],
    history: &'a [u32],
    max_steps: u64,
    via_cost: u32,
    foreign_penalty: u32,
    present_weight: u32,
    reachability_budget: usize,
    angle_restriction: AngleRestriction,
    coarse_guidance: bool,
    copper_attach: bool,
}

struct RipupArgs<'a> {
    board: &'a Board,
    options: &'a RouterOptions,
    connections: &'a [Connection],
    net_connections: &'a [Vec<usize>],
    via_links: &'a [ViaLinks],
    pin_states: &'a HashMap<PinKey, Vec<usize>>,
    planes_by_net: &'a HashMap<usize, Vec<usize>>,
    extra_traces: &'a [Trace],
    extra_vias: &'a [Via],
    history: &'a [u32],
    workers: Option<&'a ParallelWorkers>,
}

struct BatchResult {
    index: usize,
    copper: Option<RouteCopper>,
    nodes: u64,
}

fn effective_threads(options: &RouterOptions) -> usize {
    if options.max_threads == 0 {
        std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
    } else {
        options.max_threads
    }
}

fn next_distinct_batch(
    remaining: &mut Vec<usize>,
    connections: &[Connection],
    limit: usize,
) -> Vec<usize> {
    let mut used_nets = HashSet::new();
    // Partner nets reserved by a connection already in this batch; a leader and
    // its follower must never be routed speculatively in parallel, because the
    // follower's guide is derived from the leader's committed copper.
    let mut reserved_partners = HashSet::new();
    let mut batch = Vec::with_capacity(limit.min(remaining.len()));
    let mut deferred = Vec::new();
    for index in remaining.drain(..) {
        let net = connections
            .get(index)
            .map_or(usize::MAX, |connection| connection.net);
        let partner = connections
            .get(index)
            .and_then(|connection| connection.pair_link.as_ref())
            .map(|link| link.partner_net);
        let pair_conflict = partner.is_some_and(|partner| used_nets.contains(&partner))
            || reserved_partners.contains(&net);
        if batch.len() < limit && !pair_conflict && used_nets.insert(net) {
            if let Some(partner) = partner {
                reserved_partners.insert(partner);
            }
            batch.push(index);
        } else {
            deferred.push(index);
        }
    }
    *remaining = deferred;
    batch
}

fn parallel_candidates(
    env: &RouteEnv<'_>,
    connections: &[Connection],
    batch: &[usize],
    optimizer: bool,
    workers: &ParallelWorkers,
    routes: &[Option<RouteCopper>],
) -> Vec<BatchResult> {
    let board = env.board;
    let maps = env.maps;
    let via_links = env.via_links;
    let pin_states = env.pin_states;
    let planes_by_net = env.planes_by_net;
    let net_connections = env.net_connections;
    let history = env.history;
    let max_steps = env.max_steps;
    let via_cost = env.via_cost;
    let foreign_penalty = env.foreign_penalty;
    let present_weight = env.present_weight;
    let reachability_budget = env.reachability_budget;
    let angle_restriction = env.angle_restriction;
    let grid = maps.grid;
    let layers = board.layers.len().max(1);
    workers.pool.install(|| {
        let mut results: Vec<BatchResult> = batch
            .par_iter()
            .copied()
            .map(|index| {
                let mut searcher = workers.take_searcher(grid, layers, max_steps);
                let thread_env = RouteEnv {
                    board,
                    maps,
                    via_links,
                    pin_states,
                    planes_by_net,
                    connections,
                    net_connections,
                    history,
                    max_steps,
                    via_cost,
                    foreign_penalty,
                    present_weight,
                    reachability_budget,
                    angle_restriction,
                    coarse_guidance: env.coarse_guidance,
                    copper_attach: env.copper_attach,
                };
                let copper = route_connection_with_attach(
                    &thread_env,
                    &mut searcher,
                    index,
                    &connections[index],
                    optimizer,
                    routes,
                    &[],
                );
                let nodes = searcher.nodes;
                workers.return_searcher(searcher);
                BatchResult {
                    index,
                    copper,
                    nodes,
                }
            })
            .collect();
        results.sort_by_key(|result| result.index);
        results
    })
}

/// One optimizer candidate evaluated against an immutable snapshot of the
/// pass's obstacle maps and committed routes.
struct OptimizerBatchResult {
    index: usize,
    candidate: Option<RouteCopper>,
    nodes: u64,
}

/// Routes one optimizer candidate (normal search plus the optional no-via
/// retry) against the maps and route view captured in `env`.
#[expect(
    clippy::too_many_arguments,
    reason = "the candidate triple travels with its shared route environment"
)]
fn optimizer_route_candidate(
    env: &RouteEnv<'_>,
    searcher: &mut Searcher,
    connection_index: usize,
    connection: &Connection,
    has_vias: bool,
    routes: &[Option<RouteCopper>],
    via_penalty: i64,
    no_via_retry: bool,
) -> Option<RouteCopper> {
    let mut best = route_connection_with_attach(
        env,
        searcher,
        connection_index,
        connection,
        true,
        routes,
        &[],
    );
    if has_vias && no_via_retry {
        let no_via: [ViaLinks; 0] = [];
        let no_via_env = RouteEnv {
            via_links: &no_via,
            ..*env
        };
        if let Some(candidate) = route_connection_with_attach(
            &no_via_env,
            searcher,
            connection_index,
            connection,
            true,
            routes,
            &[],
        ) && best.as_ref().is_none_or(|current_best| {
            route_cost(&candidate, via_penalty) < route_cost(current_best, via_penalty)
        }) {
            best = Some(candidate);
        }
    }
    best
}

/// Evaluates a batch of optimizer candidates in the shared worker pool. Each
/// candidate is searched against the batch-start maps and routes; normal and
/// no-via variants run as separate tasks so a small candidate list still uses
/// the pool. Results come back in connection-index order with the normal
/// candidate winning equal-cost ties, matching the sequential acceptance rule.
fn optimizer_parallel_batch(
    env: &RouteEnv<'_>,
    connections: &[Connection],
    batch: &[usize],
    routes: &[Option<RouteCopper>],
    no_via_retry: bool,
    via_penalty: i64,
    workers: &ParallelWorkers,
) -> Vec<OptimizerBatchResult> {
    let board = env.board;
    let maps = env.maps;
    let via_links = env.via_links;
    let pin_states = env.pin_states;
    let planes_by_net = env.planes_by_net;
    let net_connections = env.net_connections;
    let history = env.history;
    let max_steps = env.max_steps;
    let via_cost = env.via_cost;
    let foreign_penalty = env.foreign_penalty;
    let present_weight = env.present_weight;
    let reachability_budget = env.reachability_budget;
    let angle_restriction = env.angle_restriction;
    let grid = maps.grid;
    let layers = board.layers.len().max(1);
    let mut tasks: Vec<(usize, bool)> = Vec::new();
    for &index in batch {
        let has_vias = routes
            .get(index)
            .and_then(Option::as_ref)
            .is_some_and(|route| !route.vias.is_empty());
        tasks.push((index, false));
        if has_vias && no_via_retry {
            tasks.push((index, true));
        }
    }
    workers.pool.install(|| {
        let mut raw: Vec<((usize, bool), Option<RouteCopper>, u64)> = tasks
            .par_iter()
            .copied()
            .map(|(index, no_via_variant)| {
                let mut searcher = workers.take_searcher(grid, layers, max_steps);
                let no_via: [ViaLinks; 0] = [];
                let thread_env = RouteEnv {
                    board,
                    maps,
                    via_links: if no_via_variant { &no_via } else { via_links },
                    pin_states,
                    planes_by_net,
                    connections,
                    net_connections,
                    history,
                    max_steps,
                    via_cost,
                    foreign_penalty,
                    present_weight,
                    reachability_budget,
                    angle_restriction,
                    coarse_guidance: env.coarse_guidance,
                    copper_attach: env.copper_attach,
                };
                let copper = route_connection_with_attach(
                    &thread_env,
                    &mut searcher,
                    index,
                    &connections[index],
                    true,
                    routes,
                    &[],
                );
                let nodes = searcher.nodes;
                workers.return_searcher(searcher);
                ((index, no_via_variant), copper, nodes)
            })
            .collect();
        raw.sort_by_key(|(task, _, _)| *task);
        let mut results: Vec<OptimizerBatchResult> = Vec::new();
        for ((index, _), copper, nodes) in raw {
            if let Some(last) = results.last_mut()
                && last.index == index
            {
                last.nodes = last.nodes.saturating_add(nodes);
                if let Some(candidate) = copper
                    && last.candidate.as_ref().is_none_or(|current_best| {
                        route_cost(&candidate, via_penalty) < route_cost(current_best, via_penalty)
                    })
                {
                    last.candidate = Some(candidate);
                }
                continue;
            }
            results.push(OptimizerBatchResult {
                index,
                candidate: copper,
                nodes,
            });
        }
        results
    })
}

fn route_conflicts(board: &Board, maps: &MapSet, net: usize, route: &RouteCopper) -> bool {
    let Some(net_entry) = board.nets.get(net) else {
        return true;
    };
    let map = maps.for_class(net_entry.class);
    for trace in &route.traces {
        for pair in trace.points.windows(2) {
            let [start, end] = pair else {
                continue;
            };
            if !line_clear(&maps.grid, map, trace.layer, net, *start, *end) {
                return true;
            }
        }
    }
    for via in &route.vias {
        let Some(definition) = board.vias.get(via.def) else {
            return true;
        };
        let Some(cell) = maps.grid.cell_of(via.center) else {
            return true;
        };
        for (layer, _) in &definition.shapes {
            if !map.via_passable(*layer, cell, net) {
                return true;
            }
        }
    }
    for (index, first) in route.vias.iter().enumerate() {
        for second in route.vias.iter().skip(index + 1) {
            if maps.dfm().vias_conflict_hole_spacing(board, first, second) {
                return true;
            }
        }
    }
    false
}

fn soft_retry(
    args: &RipupArgs<'_>,
    connection_index: usize,
    routes: &mut [Option<RouteCopper>],
    maps: &mut MapSet,
    searcher: &mut Searcher,
    ripups: &mut u32,
    attach_allowed: bool,
) -> bool {
    soft_retry_protected(
        args,
        connection_index,
        routes,
        maps,
        searcher,
        ripups,
        &[],
        attach_allowed,
    )
}

/// Soft-path retry that never rips the connections in `protect`. The dense-bus
/// recovery uses it to free room for a foreign connection while keeping the
/// guided bus routes fixed.
#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "the rip-up retry threads the routing state, protect list and active route view in one place"
)]
fn soft_retry_protected(
    args: &RipupArgs<'_>,
    connection_index: usize,
    routes: &mut [Option<RouteCopper>],
    maps: &mut MapSet,
    searcher: &mut Searcher,
    ripups: &mut u32,
    protect: &[usize],
    attach_allowed: bool,
) -> bool {
    if args.options.max_passes == 1
        || (args.options.max_ripups > 0 && *ripups >= args.options.max_ripups)
    {
        return false;
    }
    // Protected routes stay fixed for the soft path as well: marking their
    // copper as hard obstacles makes the soft detour search around them
    // instead of cutting straight through them and finding nothing to rip.
    let scratch = if protect.is_empty() {
        None
    } else {
        let mut scratch = maps.clone();
        for &index in protect {
            if let Some(route) = routes.get(index).and_then(Option::as_ref) {
                scratch.add_blocked_copper(args.board, &route.traces, &route.vias);
            }
        }
        Some(scratch)
    };
    let soft_maps = scratch.as_ref().unwrap_or(&*maps);
    let soft_route = {
        let env = RouteEnv {
            board: args.board,
            maps: soft_maps,
            via_links: args.via_links,
            pin_states: args.pin_states,
            planes_by_net: args.planes_by_net,
            connections: args.connections,
            net_connections: args.net_connections,
            history: args.history,
            max_steps: args.options.max_steps,
            via_cost: args.options.via_cost,
            foreign_penalty: args.options.foreign_net_penalty,
            present_weight: args.options.soft_present_weight(),
            reachability_budget: args.options.reachability_budget_cells,
            angle_restriction: args.options.angle_restriction,
            coarse_guidance: false,
            copper_attach: args.options.copper_attach_active(),
        };
        let attach = if attach_allowed {
            attach_source_states(
                &env,
                connection_index,
                &args.connections[connection_index],
                &*routes,
                &[],
            )
        } else {
            AttachSources::default()
        };
        soft_path(
            &env,
            searcher,
            &args.connections[connection_index],
            &attach.states,
        )
    };
    if let Some(path) = soft_route {
        let failed_net = args.connections[connection_index].net;
        let failed_class = args.board.nets.get(failed_net).map_or(0, |net| net.class);
        let map = soft_maps.for_class(failed_class);
        let rip: HashSet<usize> =
            soft_blocking_connections(args, map, &maps.grid, connection_index, &path, routes)
                .into_iter()
                .filter(|index| !protect.contains(index))
                .collect();
        if !rip.is_empty()
            && apply_ripup_and_route(
                args,
                connection_index,
                &rip,
                routes,
                maps,
                searcher,
                ripups,
                attach_allowed,
                protect,
            )
        {
            return true;
        }
    }
    // A soft path can be blocked by routed copper or by a short local wall
    // that does not form a traversable corridor. Try a bounded local rip-up
    // around the connection pins before giving up for this pass.
    let units_per_micrometer = args.board.resolution.units_per_micrometer();
    for radius_um in [500.0_f64, 1_000.0_f64] {
        let radius = i64_from_f64(radius_um * units_per_micrometer);
        let rip: HashSet<usize> =
            local_foreign_connections(args, connection_index, routes, &maps.grid, radius)
                .into_iter()
                .filter(|index| !protect.contains(index))
                .collect();
        if rip.is_empty() {
            continue;
        }
        if apply_ripup_and_route(
            args,
            connection_index,
            &rip,
            routes,
            maps,
            searcher,
            ripups,
            attach_allowed,
            protect,
        ) {
            return true;
        }
    }
    false
}

#[expect(
    clippy::too_many_arguments,
    reason = "the rip-up attempt threads the routing state, rip set and active route view"
)]
fn apply_ripup_and_route(
    args: &RipupArgs<'_>,
    connection_index: usize,
    rip_indices: &HashSet<usize>,
    routes: &mut [Option<RouteCopper>],
    maps: &mut MapSet,
    searcher: &mut Searcher,
    ripups: &mut u32,
    attach_allowed: bool,
    protect: &[usize],
) -> bool {
    // Anything copper-attached to a ripped route, directly or transitively,
    // must be ripped too: its start copper is about to disappear. A protected
    // dependent cannot move, so the whole attempt is refused instead of
    // committing a state that strands it.
    let roots: Vec<usize> = rip_indices.iter().copied().collect();
    let closure = copper_dependent_closure(routes, &roots);
    if closure.iter().any(|index| protect.contains(index)) {
        return false;
    }
    let mut ripped: Vec<usize> = closure
        .into_iter()
        .filter(|&index| routes.get(index).is_some_and(Option::is_some))
        .collect();
    if ripped.is_empty() {
        return false;
    }
    ripped.sort_unstable();
    let mut orders = Vec::with_capacity(3);
    orders.push(ripped.clone());
    let mut by_length = ripped.clone();
    by_length.sort_by_key(|&index| {
        (
            routes
                .get(index)
                .and_then(Option::as_ref)
                .map_or(i64::MAX, route_copper_length),
            index,
        )
    });
    orders.push(by_length);
    orders.dedup();
    for order in orders {
        if attempt_ripup_and_route(
            args,
            connection_index,
            &order,
            routes,
            maps,
            searcher,
            attach_allowed,
        ) {
            *ripups += 1;
            return true;
        }
    }
    false
}

fn attempt_ripup_and_route(
    args: &RipupArgs<'_>,
    connection_index: usize,
    order: &[usize],
    routes: &mut [Option<RouteCopper>],
    maps: &mut MapSet,
    searcher: &mut Searcher,
    attach_allowed: bool,
) -> bool {
    // Build a trial state with the selected routes removed. Nothing is
    // committed unless the failed connection actually routes on it.
    let mut trial_maps = build_maps(
        args.board,
        &args.options.map,
        args.workers,
        &args.options.dfm,
    );
    trial_maps.add_copper(args.board, args.extra_traces, args.extra_vias);
    for (index, route) in routes.iter().enumerate() {
        let Some(route) = route else {
            continue;
        };
        if !order.contains(&index) {
            trial_maps.add_copper(args.board, &route.traces, &route.vias);
        }
    }
    let retry = {
        let env = RouteEnv {
            board: args.board,
            maps: &trial_maps,
            via_links: args.via_links,
            pin_states: args.pin_states,
            planes_by_net: args.planes_by_net,
            connections: args.connections,
            net_connections: args.net_connections,
            history: args.history,
            max_steps: args.options.max_steps,
            via_cost: args.options.via_cost,
            foreign_penalty: args.options.foreign_net_penalty,
            present_weight: args.options.soft_present_weight(),
            reachability_budget: args.options.reachability_budget_cells,
            angle_restriction: args.options.angle_restriction,
            coarse_guidance: false,
            copper_attach: args.options.copper_attach_active(),
        };
        route_connection_for_attempt(
            &env,
            searcher,
            connection_index,
            &args.connections[connection_index],
            args.options.optimizer,
            &*routes,
            order,
            attach_allowed,
        )
    };
    let Some(copper) = retry else {
        return false;
    };
    trial_maps.add_copper(args.board, &copper.traces, &copper.vias);
    let mut restored = Vec::with_capacity(order.len());
    for &index in order {
        let connection = &args.connections[index];
        let env = RouteEnv {
            board: args.board,
            maps: &trial_maps,
            via_links: args.via_links,
            pin_states: args.pin_states,
            planes_by_net: args.planes_by_net,
            connections: args.connections,
            net_connections: args.net_connections,
            history: args.history,
            max_steps: args.options.max_steps,
            via_cost: args.options.via_cost,
            foreign_penalty: args.options.foreign_net_penalty,
            present_weight: args.options.soft_present_weight(),
            reachability_budget: args.options.reachability_budget_cells,
            angle_restriction: args.options.angle_restriction,
            coarse_guidance: false,
            copper_attach: args.options.copper_attach_active(),
        };
        let Some(restored_copper) = route_connection_for_attempt(
            &env,
            searcher,
            index,
            connection,
            args.options.optimizer,
            &*routes,
            order,
            attach_allowed,
        ) else {
            return false;
        };
        trial_maps.add_copper(args.board, &restored_copper.traces, &restored_copper.vias);
        restored.push((index, restored_copper));
    }
    for &index in order {
        routes[index] = None;
    }
    for (index, restored_copper) in restored {
        routes[index] = Some(restored_copper);
    }
    *maps = trial_maps;
    routes[connection_index] = Some(copper);
    debug_assert_copper_dependencies(args.board, &maps.grid, routes);
    true
}
fn route_copper_length(route: &RouteCopper) -> i64 {
    route
        .traces
        .iter()
        .map(|trace| {
            trace
                .points
                .windows(2)
                .map(|pair| {
                    let dx = pair[1].x - pair[0].x;
                    let dy = pair[1].y - pair[0].y;
                    dx.abs().max(dy.abs())
                })
                .sum::<i64>()
        })
        .sum()
}

fn local_foreign_connections(
    args: &RipupArgs<'_>,
    connection_index: usize,
    routes: &[Option<RouteCopper>],
    grid: &crate::grid::Grid,
    radius: i64,
) -> HashSet<usize> {
    let Some(connection) = args.connections.get(connection_index) else {
        return HashSet::new();
    };
    let cells = grid.cells();
    let mut centers = Vec::new();
    if let Some(states) = args.pin_states.get(&connection.from)
        && let Some(center) = pin_center_from_states(grid, states, cells)
    {
        centers.push(center);
    }
    if let ConnectionTarget::Pin(pin) = &connection.to
        && let Some(states) = args.pin_states.get(pin)
        && let Some(center) = pin_center_from_states(grid, states, cells)
    {
        centers.push(center);
    }
    if centers.is_empty() {
        return HashSet::new();
    }
    let mut foreign = HashSet::new();
    for (index, route) in routes.iter().enumerate() {
        let Some(route) = route else {
            continue;
        };
        let Some(entry) = args.connections.get(index) else {
            continue;
        };
        if entry.net == connection.net {
            continue;
        }
        if route_near_points(args.board, route, &centers, radius) {
            foreign.insert(index);
        }
    }
    foreign
}

fn pin_center_from_states(
    grid: &crate::grid::Grid,
    states: &[usize],
    cells: usize,
) -> Option<Point> {
    if states.is_empty() {
        return None;
    }
    let mut x = 0_i128;
    let mut y = 0_i128;
    for &state in states {
        let cell = state % cells;
        let center = grid.center(cell);
        x += i128::from(center.x);
        y += i128::from(center.y);
    }
    let count = i128::try_from(states.len()).ok()?;
    Some(Point::new(
        i64::try_from(x / count).ok()?,
        i64::try_from(y / count).ok()?,
    ))
}

fn route_near_points(board: &Board, route: &RouteCopper, centers: &[Point], radius: i64) -> bool {
    for trace in &route.traces {
        let reach = radius.saturating_add(trace.width / 2);
        for pair in trace.points.windows(2) {
            if let [start, end] = pair
                && centers
                    .iter()
                    .any(|center| point_segment_within(*center, *start, *end, reach))
            {
                return true;
            }
        }
    }
    for via in &route.vias {
        let reach = radius.saturating_add(board.vias.get(via.def).map_or(0, |def| def.radius));
        let reach_sq = i128::from(reach) * i128::from(reach);
        if centers
            .iter()
            .any(|center| center.distance_sq(via.center) <= reach_sq)
        {
            return true;
        }
    }
    false
}

#[derive(Default)]
struct OptimizerSummary {
    improved: usize,
    vias_saved: usize,
    gpu_maps: usize,
    candidates: usize,
    cost_before: i64,
    cost_after: i64,
}

fn direct_lengths(
    board: &Board,
    pin_pads: &HashMap<PinKey, Vec<usize>>,
    connections: &[Connection],
) -> Vec<Option<i64>> {
    connections
        .iter()
        .map(|connection| {
            let ConnectionTarget::Pin(to) = &connection.to else {
                return None;
            };
            let from = pin_center(board, pin_pads, &connection.from)?;
            let to = pin_center(board, pin_pads, to)?;
            Some((from.x - to.x).abs() + (from.y - to.y).abs())
        })
        .collect()
}

/// Returns foreign routes nearest to a connection's pin corridor first.
fn ranked_foreign_connections(
    args: &RipupArgs<'_>,
    connection_index: usize,
    routes: &[Option<RouteCopper>],
    grid: &crate::grid::Grid,
    radius: i64,
) -> Vec<usize> {
    let Some(connection) = args.connections.get(connection_index) else {
        return Vec::new();
    };
    let cells = grid.cells();
    let mut centers = Vec::new();
    if let Some(states) = args.pin_states.get(&connection.from)
        && let Some(center) = pin_center_from_states(grid, states, cells)
    {
        centers.push(center);
    }
    if let ConnectionTarget::Pin(pin) = &connection.to
        && let Some(states) = args.pin_states.get(pin)
        && let Some(center) = pin_center_from_states(grid, states, cells)
    {
        centers.push(center);
    }
    if centers.is_empty() {
        return Vec::new();
    }
    if centers.len() >= 2 {
        let first = centers[0];
        let last = centers[centers.len() - 1];
        for step in 1..8_i64 {
            centers.push(Point::new(
                first.x + (last.x - first.x) * step / 8,
                first.y + (last.y - first.y) * step / 8,
            ));
        }
    }
    let mut ranked: Vec<(i128, usize)> = Vec::new();
    for (index, route) in routes.iter().enumerate() {
        let Some(route) = route else {
            continue;
        };
        let Some(entry) = args.connections.get(index) else {
            continue;
        };
        if entry.net == connection.net {
            continue;
        }
        let mut distance = i128::MAX;
        for trace in &route.traces {
            let reach = i128::from(radius + trace.width / 2);
            for point in &trace.points {
                for center in &centers {
                    let dx = i128::from(point.x - center.x);
                    let dy = i128::from(point.y - center.y);
                    let value = dx * dx + dy * dy;
                    if value < distance && value <= reach * reach {
                        distance = value;
                    }
                }
            }
        }
        for via in &route.vias {
            let reach = i128::from(radius);
            for center in &centers {
                let dx = i128::from(via.center.x - center.x);
                let dy = i128::from(via.center.y - center.y);
                let value = dx * dx + dy * dy;
                if value < distance && value <= reach * reach {
                    distance = value;
                }
            }
        }
        if distance < i128::MAX {
            ranked.push((distance, index));
        }
    }
    ranked.sort_unstable();
    ranked.into_iter().map(|(_, index)| index).collect()
}

/// Tries a local window negotiation for connections still unrouted after the
/// negotiation rounds. The nearest foreign routes around the failed
/// connection's corridor are removed, then the window is re-routed with the
/// failed connection first and any connection that fails again promoted to
/// the front of the next window round. Only a window that routes completely is
/// committed, so the best route state is never regressed.
#[expect(
    clippy::too_many_arguments,
    reason = "a corridor window repair threads the routing state and its search bounds"
)]
fn repair_unrouted_window(
    args: &RipupArgs<'_>,
    maps: &mut MapSet,
    routes: &mut [Option<RouteCopper>],
    searcher: &mut Searcher,
    control: &RouteControl,
    protect: &[usize],
    radius_um: f64,
    max_window: usize,
) -> bool {
    let config = WindowRepairConfig {
        radius_um,
        max_window,
        max_rounds: 3,
        order: WindowOrder::FailedFirst,
    };
    let failed = window_repair_failed(routes, protect);
    let (_, recovered) = repair_window_connections(
        args, maps, routes, searcher, control, protect, config, None, &failed,
    );
    recovered > 0
}

/// Configuration of one local window repair attempt.
#[derive(Debug, Clone, Copy)]
struct WindowRepairConfig {
    radius_um: f64,
    max_window: usize,
    max_rounds: u32,
    order: WindowOrder,
}

/// Ordering strategy for a window repair trial.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowOrder {
    /// Failed connection first, then the rest by direct pin length.
    FailedFirst,
    /// Window routes by direct pin length, failed connection last.
    ForeignFirst,
    /// Failed connection first, then the rest by descending direct pin length.
    ReverseLength,
    /// Failed connection first, then the rest in corridor-rank order.
    RankedFirst,
    /// Bounded deterministic enumeration of window orderings.
    Exact,
}

/// Baseline local window repair configuration.
const BASELINE_WINDOW_REPAIR: WindowRepairConfig = WindowRepairConfig {
    radius_um: 2_000.0,
    max_window: 8,
    max_rounds: 3,
    order: WindowOrder::FailedFirst,
};

/// Alternate configurations tried after the baseline repair leaves connections open.
const ALTERNATE_WINDOW_REPAIRS: [(&str, WindowRepairConfig); 6] = [
    (
        "wide",
        WindowRepairConfig {
            radius_um: 4_000.0,
            max_window: 12,
            max_rounds: 3,
            order: WindowOrder::FailedFirst,
        },
    ),
    (
        "narrow",
        WindowRepairConfig {
            radius_um: 1_000.0,
            max_window: 6,
            max_rounds: 3,
            order: WindowOrder::FailedFirst,
        },
    ),
    (
        "foreign_first",
        WindowRepairConfig {
            radius_um: 2_000.0,
            max_window: 8,
            max_rounds: 3,
            order: WindowOrder::ForeignFirst,
        },
    ),
    (
        "reverse_length",
        WindowRepairConfig {
            radius_um: 2_000.0,
            max_window: 8,
            max_rounds: 3,
            order: WindowOrder::ReverseLength,
        },
    ),
    (
        "ranked_first",
        WindowRepairConfig {
            radius_um: 2_000.0,
            max_window: 8,
            max_rounds: 3,
            order: WindowOrder::RankedFirst,
        },
    ),
    (
        "exact_order",
        WindowRepairConfig {
            radius_um: 2_000.0,
            max_window: 3,
            max_rounds: 1,
            order: WindowOrder::Exact,
        },
    ),
];

/// Window trials allowed across all alternate configurations of one repair pass.
const WINDOW_REPAIR_ALTERNATE_BUDGET: usize = 20;

/// Maximum candidate orderings enumerated by the exact-order variant.
const WINDOW_REPAIR_EXACT_TRIALS: usize = 12;

/// Failed, unprotected connection indices in connection order.
fn window_repair_failed(routes: &[Option<RouteCopper>], protect: &[usize]) -> Vec<usize> {
    routes
        .iter()
        .enumerate()
        .filter_map(|(index, route)| route.is_none().then_some(index))
        .filter(|index| !protect.contains(index))
        .collect()
}

/// Direct pin-to-pin Manhattan length used to order a window trial.
fn window_direct_length(args: &RipupArgs<'_>, grid: &crate::grid::Grid, index: usize) -> i64 {
    let Some(connection) = args.connections.get(index) else {
        return i64::MAX;
    };
    let cells = grid.cells();
    let center = |pin: &PinKey| -> Option<Point> {
        args.pin_states
            .get(pin)
            .and_then(|states| pin_center_from_states(grid, states, cells))
    };
    let Some(from) = center(&connection.from) else {
        return i64::MAX;
    };
    let to = match &connection.to {
        ConnectionTarget::Pin(pin) => center(pin),
        ConnectionTarget::Plane => None,
    };
    to.map_or(i64::MAX, |to| (from.x - to.x).abs() + (from.y - to.y).abs())
}

/// Next lexicographic permutation; returns false after the last one.
fn next_permutation(values: &mut [usize]) -> bool {
    let Some(pivot) = (0..values.len().saturating_sub(1))
        .rev()
        .find(|&i| values[i] < values[i + 1])
    else {
        return false;
    };
    let Some(swap) = (pivot + 1..values.len())
        .rev()
        .find(|&i| values[i] > values[pivot])
    else {
        return false;
    };
    values.swap(pivot, swap);
    values[pivot + 1..].reverse();
    true
}

/// Candidate initial orders for one window trial. Non-exact strategies return
/// exactly one order; the exact strategy enumerates a bounded number of
/// permutations with failed-connection-first orders tried first.
fn window_trial_orders(
    order: WindowOrder,
    window_all: &[usize],
    index: usize,
    direct_length: &dyn Fn(usize) -> i64,
) -> Vec<Vec<usize>> {
    let mut rest: Vec<usize> = window_all.iter().copied().filter(|&i| i != index).collect();
    match order {
        WindowOrder::FailedFirst | WindowOrder::RankedFirst => {
            if order == WindowOrder::FailedFirst {
                rest.sort_by_key(|&i| direct_length(i));
            }
            let mut ordered = Vec::with_capacity(rest.len() + 1);
            ordered.push(index);
            ordered.extend(rest);
            vec![ordered]
        }
        WindowOrder::ForeignFirst => {
            rest.sort_by_key(|&i| direct_length(i));
            rest.push(index);
            vec![rest]
        }
        WindowOrder::ReverseLength => {
            rest.sort_by_key(|&i| Reverse(direct_length(i)));
            let mut ordered = Vec::with_capacity(rest.len() + 1);
            ordered.push(index);
            ordered.extend(rest);
            vec![ordered]
        }
        WindowOrder::Exact => {
            rest.sort_by_key(|&i| direct_length(i));
            let mut orders: Vec<Vec<usize>> = Vec::new();
            loop {
                let mut candidate = Vec::with_capacity(window_all.len());
                candidate.push(index);
                candidate.extend(rest.iter().copied());
                orders.push(candidate);
                if orders.len() >= WINDOW_REPAIR_EXACT_TRIALS || !next_permutation(&mut rest) {
                    break;
                }
            }
            let mut all = window_all.to_vec();
            all.sort_unstable();
            loop {
                if orders.len() >= WINDOW_REPAIR_EXACT_TRIALS {
                    break;
                }
                if all.first() != Some(&index) {
                    orders.push(all.clone());
                }
                if !next_permutation(&mut all) {
                    break;
                }
            }
            orders
        }
    }
}

/// Runs one window trial: rebuilds the fixed map, re-routes the window in the
/// given order, promotes failed connections to the front and repeats until the
/// window routes or no new order is reached. Commits only a fully routed window.
#[expect(
    clippy::too_many_lines,
    reason = "one window trial keeps map setup, re-routing, promotion and commit together"
)]
#[expect(
    clippy::too_many_arguments,
    reason = "a window trial threads the routing state, window members and search bounds"
)]
fn run_window_trial(
    args: &RipupArgs<'_>,
    maps: &mut MapSet,
    routes: &mut [Option<RouteCopper>],
    searcher: &mut Searcher,
    control: &RouteControl,
    index: usize,
    window_all: &[usize],
    initial_order: &[usize],
    max_rounds: u32,
) -> bool {
    let mut fixed_traces = args.extra_traces.to_vec();
    let mut fixed_vias = args.extra_vias.to_vec();
    for (i, route) in routes.iter().enumerate() {
        if window_all.contains(&i) {
            continue;
        }
        if let Some(route) = route {
            fixed_traces.extend(route.traces.iter().cloned());
            fixed_vias.extend(route.vias.iter().cloned());
        }
    }
    let mut base_maps = build_maps(
        args.board,
        &args.options.map,
        args.workers,
        &args.options.dfm,
    );
    base_maps.add_copper(args.board, &fixed_traces, &fixed_vias);
    let trial_connections: Vec<Connection> = args.connections.to_vec();
    let trial_args = RipupArgs {
        board: args.board,
        options: args.options,
        connections: &trial_connections,
        net_connections: args.net_connections,
        via_links: args.via_links,
        pin_states: args.pin_states,
        planes_by_net: args.planes_by_net,
        extra_traces: &fixed_traces,
        extra_vias: &fixed_vias,
        history: args.history,
        workers: args.workers,
    };
    let mut order = initial_order.to_vec();
    let mut round_routes: Vec<Option<RouteCopper>> = vec![None; args.connections.len()];
    let mut round_maps = base_maps.clone();
    let mut succeeded = false;
    let mut seen_orders: Vec<Vec<usize>> = Vec::new();
    for _ in 0..max_rounds.max(1) {
        if control.check_stop().is_some() {
            break;
        }
        // A repeated order starts from the same fixed map with the same
        // deterministic searches, so it can only repeat the previous failure.
        if seen_orders.iter().any(|seen| seen == &order) {
            break;
        }
        seen_orders.push(order.clone());
        round_maps = base_maps.clone();
        round_routes = vec![None; args.connections.len()];
        let mut failed_this: Vec<usize> = Vec::new();
        for &i in &order {
            let env = RouteEnv {
                board: args.board,
                maps: &round_maps,
                via_links: args.via_links,
                pin_states: args.pin_states,
                planes_by_net: args.planes_by_net,
                connections: &trial_connections,
                net_connections: args.net_connections,
                history: args.history,
                max_steps: args.options.max_steps,
                via_cost: args.options.via_cost,
                foreign_penalty: args.options.foreign_net_penalty,
                present_weight: args.options.soft_present_weight(),
                reachability_budget: args.options.reachability_budget_cells,
                angle_restriction: args.options.angle_restriction,
                coarse_guidance: args.options.gcell.repair_guidance,
                copper_attach: args.options.copper_attach_active(),
            };
            // Last-mile window repair stays pin-only so it re-negotiates the
            // same candidate source set as the baseline repair pass.
            if let Some(copper) = route_connection(
                &env,
                searcher,
                &trial_connections[i],
                args.options.optimizer,
                &AttachSources::default(),
                None,
            ) {
                round_maps.add_copper(args.board, &copper.traces, &copper.vias);
                round_routes[i] = Some(copper);
                continue;
            }
            let mut ripups = 0_u32;
            if soft_retry(
                &trial_args,
                i,
                &mut round_routes,
                &mut round_maps,
                searcher,
                &mut ripups,
                false,
            ) {
                continue;
            }
            failed_this.push(i);
        }
        if failed_this.is_empty() {
            succeeded = true;
            break;
        }
        let mut rest: Vec<usize> = order
            .iter()
            .copied()
            .filter(|i| !failed_this.contains(i))
            .collect();
        rest.sort_by_key(|&i| window_direct_length(&trial_args, &base_maps.grid, i));
        failed_this.sort_by_key(|&i| {
            (
                u8::from(i != index),
                window_direct_length(&trial_args, &base_maps.grid, i),
            )
        });
        order = failed_this;
        order.extend(rest);
    }
    if succeeded {
        for &i in window_all {
            routes[i] = round_routes[i].take();
        }
        *maps = round_maps;
        debug_assert_copper_dependencies(args.board, &maps.grid, routes);
    }
    succeeded
}

/// Applies one window repair configuration to the currently failed
/// connections. Returns the number of window trials attempted and connections
/// recovered. A deterministic budget optionally caps the trials.
#[expect(
    clippy::too_many_arguments,
    reason = "a window repair configuration threads the routing state, protect list and budget"
)]
fn repair_window_connections(
    args: &RipupArgs<'_>,
    maps: &mut MapSet,
    routes: &mut [Option<RouteCopper>],
    searcher: &mut Searcher,
    control: &RouteControl,
    protect: &[usize],
    config: WindowRepairConfig,
    mut budget: Option<usize>,
    failed: &[usize],
) -> (usize, usize) {
    let grid = maps.grid;
    let units_per_micrometer = args.board.resolution.units_per_micrometer();
    let radius = i64_from_f64(config.radius_um * units_per_micrometer);
    let mut attempts = 0_usize;
    let mut recovered = 0_usize;
    for &index in failed {
        if budget == Some(0) {
            break;
        }
        if routes.get(index).is_some_and(Option::is_some) {
            continue;
        }
        if control.check_stop().is_some() {
            break;
        }
        let ranked = ranked_foreign_connections(args, index, routes, &grid, radius);
        // Copper-attached dependents must move with their owner, so a window
        // root brings its transitive dependents. Drop a root whose closure
        // reaches a protected route: a protected route cannot be re-routed.
        let mut window_roots: Vec<usize> = Vec::new();
        let mut window_all: Vec<usize> = vec![index];
        for other in ranked {
            if protect.contains(&other) || window_roots.len() >= config.max_window.max(1) {
                continue;
            }
            let closure = copper_dependent_closure(routes, &[other]);
            if closure.iter().any(|&member| protect.contains(&member)) {
                continue;
            }
            window_roots.push(other);
            for member in closure {
                if !window_all.contains(&member) {
                    window_all.push(member);
                }
            }
        }
        // The failed connection has no committed copper, so it cannot own
        // dependents in a valid state; expand its closure defensively and
        // refuse the window if that would move a protected route.
        let failed_closure = copper_dependent_closure(routes, &[index]);
        if failed_closure
            .iter()
            .any(|&member| protect.contains(&member))
        {
            continue;
        }
        for member in failed_closure {
            if !window_all.contains(&member) {
                window_all.push(member);
            }
        }
        if window_roots.is_empty() {
            continue;
        }
        let direct_length = |i: usize| window_direct_length(args, &grid, i);
        let orders = window_trial_orders(config.order, &window_all, index, &direct_length);
        for order in orders {
            if budget == Some(0) || control.check_stop().is_some() {
                break;
            }
            if let Some(remaining) = budget.as_mut() {
                *remaining = remaining.saturating_sub(1);
            }
            attempts = attempts.saturating_add(1);
            if run_window_trial(
                args,
                maps,
                routes,
                searcher,
                control,
                index,
                &window_all,
                &order,
                config.max_rounds,
            ) {
                recovered = recovered.saturating_add(1);
                break;
            }
        }
    }
    (attempts, recovered)
}

/// Runs alternate window repair configurations over connections still open
/// after the baseline window and dense-bus repairs. Trials are deterministic,
/// capped by [`WINDOW_REPAIR_ALTERNATE_BUDGET`] and only commit a fully routed
/// window.
fn repair_unrouted_window_alternates(
    args: &RipupArgs<'_>,
    maps: &mut MapSet,
    routes: &mut [Option<RouteCopper>],
    searcher: &mut Searcher,
    control: &RouteControl,
    protect: &[usize],
    variants: &mut Vec<WindowRepairVariantStats>,
) -> usize {
    let mut remaining_budget = WINDOW_REPAIR_ALTERNATE_BUDGET;
    let mut remaining_variants = ALTERNATE_WINDOW_REPAIRS.len();
    let mut total_recovered = 0_usize;
    for (name, config) in ALTERNATE_WINDOW_REPAIRS {
        if remaining_budget == 0 || remaining_variants == 0 {
            break;
        }
        remaining_variants -= 1;
        let failed = window_repair_failed(routes, protect);
        if failed.is_empty() {
            break;
        }
        // Give every configuration a fair share so a long window list cannot
        // starve later orderings (and the exact enumeration gets the last
        // remaining budget).
        let share = (remaining_budget / (remaining_variants + 1)).max(1);
        let variant_budget = remaining_budget.min(share);
        let (attempts, recovered) = repair_window_connections(
            args,
            maps,
            routes,
            searcher,
            control,
            protect,
            config,
            Some(variant_budget),
            &failed,
        );
        remaining_budget = remaining_budget.saturating_sub(attempts);
        if attempts > 0 {
            variants.push(WindowRepairVariantStats {
                variant: name,
                attempts,
                recovered,
            });
        }
        total_recovered = total_recovered.saturating_add(recovered);
    }
    total_recovered
}

/// How many connections may still be open when the structured dense-bus
/// last-mile repair runs. It re-plans a whole bus group, so it is reserved for
/// the end of a routing attempt rather than spent on every intermediate pass.
const DENSE_BUS_REPAIR_MAX_OPEN: usize = 2;

/// Phase of one link in a structured dense-bus repair order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BusOrderPhase {
    /// Facing-row link kept on the pad layer.
    LocalFront,
    /// Facing-row link carried on the opposite layer as a trunk.
    LocalBack,
    /// Wrap link carried on the opposite layer as a trunk.
    WrapBack,
    /// Wrap link kept on the pad layer around the side of the component.
    WrapFront,
}

/// Orders one dense-bus repair window for a variant: the group's own links come
/// first in lane order grouped by bus phase, and any foreign routes ripped up
/// with the window are re-routed afterwards so the bus claims its lanes first.
fn dense_bus_plan_order(
    connections: &[Connection],
    window: &[usize],
    members: &[usize],
    ascending_x: bool,
    phases: [BusOrderPhase; 4],
    direct_lengths: &[i64],
) -> Vec<usize> {
    let mut ordered: Vec<(usize, i64, usize)> = Vec::new();
    let mut foreign = Vec::new();
    for &index in window {
        let Some(connection) = connections.get(index) else {
            continue;
        };
        // Only this group's own links are lane-ordered; connections of other
        // dense buses (or foreign routes) must follow the bus, never precede
        // it and consume the corridor it needs.
        if !members.contains(&index) || connection.bus_group.is_none() {
            foreign.push(index);
            continue;
        }
        let phase = match (connection.bus_wrap, connection.layer_bias) {
            (true, LayerBias::PreferFront | LayerBias::StrictFront) => BusOrderPhase::WrapFront,
            (true, _) => BusOrderPhase::WrapBack,
            (false, LayerBias::PreferFront | LayerBias::StrictFront) => BusOrderPhase::LocalFront,
            (false, _) => BusOrderPhase::LocalBack,
        };
        let rank = phases
            .iter()
            .position(|entry| *entry == phase)
            .unwrap_or(phases.len());
        // Ascending source/target x order gives the reference nesting: the
        // leftmost source lane is routed first and later lanes pass above it.
        let lane = if ascending_x {
            connection.bus_lane.saturating_neg()
        } else {
            connection.bus_lane
        };
        ordered.push((rank, lane, index));
    }
    ordered.sort_unstable();
    foreign.sort_by_key(|&index| {
        (
            direct_lengths.get(index).copied().unwrap_or(i64::MAX),
            index,
        )
    });
    let mut result: Vec<usize> = ordered.into_iter().map(|(_, _, index)| index).collect();
    result.extend(foreign);
    result
}

/// Layer lock applied to one dense-bus link for a repair variant.
fn bus_repair_bias(connection: &Connection, strict: bool) -> LayerBias {
    if !strict || connection.bus_group.is_none() {
        return connection.layer_bias;
    }
    if matches!(
        connection.layer_bias,
        LayerBias::PreferFront | LayerBias::StrictFront
    ) {
        LayerBias::StrictFront
    } else {
        LayerBias::StrictBack
    }
}

/// Returns foreign routes nearest to the planned dense-bus corridor: a route
/// enters the corridor when one of its trace segments or vias passes near a
/// member pin, a planned lane guide, or a planned via slot. Traces are only
/// compared with features on their own copper layer; vias are compared with
/// every layer. Routes are ordered nearest first and limited to `limit`.
#[expect(
    clippy::too_many_lines,
    reason = "corridor feature collection and segment distance ranking stay in one deterministic pass"
)]
#[expect(
    clippy::too_many_arguments,
    reason = "the ranking threads the group, its planned geometry and the current routes"
)]
fn ranked_foreign_for_bus(
    args: &RipupArgs<'_>,
    members: &[usize],
    routes: &[Option<RouteCopper>],
    grid: &crate::grid::Grid,
    guides: &[Option<LaneGuide>],
    via_guides: &[Option<ViaGuide>],
    radius: i64,
    limit: usize,
) -> Vec<usize> {
    let cells = grid.cells();
    let mut points_any: Vec<Point> = Vec::new();
    let mut points_on_layer: Vec<(usize, Point)> = Vec::new();
    let segments_any: Vec<(Point, Point)> = Vec::new();
    let mut segments_on_layer: Vec<(usize, Point, Point)> = Vec::new();
    for &index in members {
        let Some(connection) = args.connections.get(index) else {
            continue;
        };
        for pin in [
            Some(&connection.from),
            match &connection.to {
                ConnectionTarget::Pin(pin) => Some(pin),
                ConnectionTarget::Plane => None,
            },
        ]
        .into_iter()
        .flatten()
        {
            let Some(states) = args.pin_states.get(pin) else {
                continue;
            };
            let Some(center) = pin_center_from_states(grid, states, cells) else {
                continue;
            };
            let layer = states.first().map_or(0, |state| state / cells);
            points_on_layer.push((layer, center));
        }
        if let Some(guide) = guides.get(index).and_then(Option::as_ref) {
            for pair in guide.points.windows(2) {
                segments_on_layer.push((guide.layer, pair[0], pair[1]));
            }
            for point in &guide.points {
                points_on_layer.push((guide.layer, *point));
            }
        }
        if let Some(guide) = via_guides.get(index).and_then(Option::as_ref) {
            for slot in &guide.slots {
                points_any.push(*slot);
            }
        }
    }
    if points_any.is_empty()
        && points_on_layer.is_empty()
        && segments_any.is_empty()
        && segments_on_layer.is_empty()
    {
        return Vec::new();
    }
    let point_nearest = |point: Point, layer: Option<usize>, reach: i128| -> i128 {
        let limit = reach * reach;
        let mut best = i128::MAX;
        for feature in &points_any {
            let dx = i128::from(point.x - feature.x);
            let dy = i128::from(point.y - feature.y);
            let value = dx * dx + dy * dy;
            if value < best && value <= limit {
                best = value;
            }
        }
        for &(feature_layer, feature) in &points_on_layer {
            if let Some(layer) = layer
                && layer != feature_layer
            {
                continue;
            }
            let dx = i128::from(point.x - feature.x);
            let dy = i128::from(point.y - feature.y);
            let value = dx * dx + dy * dy;
            if value < best && value <= limit {
                best = value;
            }
        }
        for &(start, end) in &segments_any {
            let value = point_segment_distance_sq(point, start, end);
            if value < best && value <= limit {
                best = value;
            }
        }
        for &(feature_layer, start, end) in &segments_on_layer {
            if let Some(layer) = layer
                && layer != feature_layer
            {
                continue;
            }
            let value = point_segment_distance_sq(point, start, end);
            if value < best && value <= limit {
                best = value;
            }
        }
        best
    };
    let segment_nearest = |start: Point, end: Point, layer: Option<usize>, reach: i128| -> i128 {
        let limit = reach * reach;
        let mut best = i128::MAX;
        for feature in &points_any {
            let value = point_segment_distance_sq(*feature, start, end);
            if value < best && value <= limit {
                best = value;
            }
        }
        for &(feature_layer, feature) in &points_on_layer {
            if let Some(layer) = layer
                && layer != feature_layer
            {
                continue;
            }
            let value = point_segment_distance_sq(feature, start, end);
            if value < best && value <= limit {
                best = value;
            }
        }
        for &(first, second) in &segments_any {
            let value = segment_segment_distance_sq(start, end, first, second);
            if value < best && value <= limit {
                best = value;
            }
        }
        for &(feature_layer, first, second) in &segments_on_layer {
            if let Some(layer) = layer
                && layer != feature_layer
            {
                continue;
            }
            let value = segment_segment_distance_sq(start, end, first, second);
            if value < best && value <= limit {
                best = value;
            }
        }
        best
    };
    let base_reach = i128::from(radius.max(0));
    let mut ranked: Vec<(i128, usize)> = Vec::new();
    for (index, route) in routes.iter().enumerate() {
        if members.contains(&index) {
            continue;
        }
        let Some(route) = route else {
            continue;
        };
        let mut nearest = i128::MAX;
        for trace in &route.traces {
            let reach = base_reach + i128::from(trace.width / 2);
            for pair in trace.points.windows(2) {
                nearest = nearest.min(segment_nearest(pair[0], pair[1], Some(trace.layer), reach));
            }
            for point in &trace.points {
                nearest = nearest.min(point_nearest(*point, Some(trace.layer), reach));
            }
        }
        for via in &route.vias {
            nearest = nearest.min(point_nearest(via.center, None, base_reach));
        }
        if nearest < i128::MAX {
            ranked.push((nearest, index));
        }
    }
    ranked.sort_unstable();
    ranked.truncate(limit);
    ranked.into_iter().map(|(_, index)| index).collect()
}

/// Squared distance between the segments `first_start..first_end` and
/// `second_start..second_end`.
fn segment_segment_distance_sq(
    first_start: Point,
    first_end: Point,
    second_start: Point,
    second_end: Point,
) -> i128 {
    if segments_intersect(first_start, first_end, second_start, second_end) {
        return 0;
    }
    let mut best = point_segment_distance_sq(first_start, second_start, second_end);
    best = best.min(point_segment_distance_sq(
        first_end,
        second_start,
        second_end,
    ));
    best = best.min(point_segment_distance_sq(
        second_start,
        first_start,
        first_end,
    ));
    best = best.min(point_segment_distance_sq(
        second_end,
        first_start,
        first_end,
    ));
    best
}

/// Returns whether two closed segments intersect or touch.
fn segments_intersect(
    first_start: Point,
    first_end: Point,
    second_start: Point,
    second_end: Point,
) -> bool {
    let orientation = |a: Point, b: Point, c: Point| -> i128 {
        i128::from(b.x - a.x) * i128::from(c.y - a.y)
            - i128::from(b.y - a.y) * i128::from(c.x - a.x)
    };
    let first_a = orientation(first_start, first_end, second_start);
    let first_b = orientation(first_start, first_end, second_end);
    let second_a = orientation(second_start, second_end, first_start);
    let second_b = orientation(second_start, second_end, first_end);
    let straddles = |first: i128, second: i128| -> bool {
        (first <= 0 && second >= 0) || (first >= 0 && second <= 0)
    };
    let on_segment = |a: Point, b: Point, point: Point| -> bool {
        point.x >= a.x.min(b.x)
            && point.x <= a.x.max(b.x)
            && point.y >= a.y.min(b.y)
            && point.y <= a.y.max(b.y)
    };
    if straddles(first_a, first_b) && straddles(second_a, second_b) {
        return true;
    }
    (first_a == 0 && on_segment(first_start, first_end, second_start))
        || (first_b == 0 && on_segment(first_start, first_end, second_end))
        || (second_a == 0 && on_segment(second_start, second_end, first_start))
        || (second_b == 0 && on_segment(second_start, second_end, first_end))
}

/// Squared distance from `point` to the segment `start..end`.
fn point_segment_distance_sq(point: Point, start: Point, end: Point) -> i128 {
    let dx = i128::from(end.x - start.x);
    let dy = i128::from(end.y - start.y);
    let px = i128::from(point.x - start.x);
    let py = i128::from(point.y - start.y);
    let length_sq = dx * dx + dy * dy;
    if length_sq == 0 {
        return px * px + py * py;
    }
    let dot = px * dx + py * dy;
    if dot <= 0 {
        return px * px + py * py;
    }
    if dot >= length_sq {
        let qx = i128::from(point.x - end.x);
        let qy = i128::from(point.y - end.y);
        return qx * qx + qy * qy;
    }
    let cross = px * dy - py * dx;
    (cross * cross) / length_sq
}

/// One opposite-layer link of a dense-bus group whose trunk lane wraps
/// around the target component.
struct WrapLink {
    index: usize,
    source_point: Option<Point>,
    target_point: Option<Point>,
    source_slot: Point,
    target_slot: Point,
    near_source: bool,
    layer: usize,
    lane_x: i64,
}

/// Plans soft lane guides for the local (facing-row) links and the wraps of
/// one dense-bus group. The facing-row channel is measured along the pair
/// axis, perpendicular to the facing rows; pad-layer lanes are assigned from
/// the target row towards the source row in target-coordinate order, while
/// trunk lanes are assigned from the source row downwards in source-coordinate
/// order. Each link measures the channel against its own pins, so a slightly
/// tilted row does not shift the lanes off the channel. When the crossings
/// include opposite-layer links, the target side of the channel reserves a via
/// row, so the lowest pad-layer lane clears those vias.
#[expect(
    clippy::too_many_lines,
    reason = "lane geometry derives axis, row edges, via rows and lane ranks in one deterministic pass"
)]
fn plan_dense_bus_lane_guides(
    args: &RipupArgs<'_>,
    members: &[usize],
    grid: &crate::grid::Grid,
    via_guides: &[Option<ViaGuide>],
) -> Vec<Option<LaneGuide>> {
    // A guided link follows its planned lane exactly: the corridors leave only
    // one grid row of clearance between neighbouring lanes, so a cheap
    // one-cell detour is enough to collide with the next lane. Each cell pays
    // for every pitch it deviates from the guide, and the weight makes the
    // planned path cheaper than any off-lane shortcut.
    const LANE_GUIDE_WEIGHT: u32 = 30;
    // Every 45 degree diagonal of the pad-layer front links runs along the
    // lattice diagonal `x + y = c`; the diagonals are spread by this step.
    const FRONT_DIAGONAL_STEP: i64 = 5600;
    // Wrap fan steps: the outer wrap fans are nested 45 degree diagonals
    // offset from the near fan, and each outer source via raises the next
    // diagonal by WRAP_VIA_STEP; near wraps leave their source via downward
    // by NEAR_FAN_DROP pitches.
    const WRAP_FAN_STEP: i64 = 5600;
    const WRAP_VIA_STEP: i64 = 7560;
    const NEAR_FAN_DROP: i64 = 14;
    let mut guides: Vec<Option<LaneGuide>> = vec![None; args.connections.len()];
    let cells = grid.cells();
    let pin_pads = args.board.pin_pads();
    let pin_center = |pin: &PinKey| -> Option<Point> {
        let states = args.pin_states.get(pin)?;
        pin_center_from_states(grid, states, cells)
    };
    let pin_layer = |pin: &PinKey| -> Option<usize> {
        let states = args.pin_states.get(pin)?;
        states.first().map(|state| state / cells)
    };
    let mut component_a = String::new();
    let mut component_b = String::new();
    // (connection index, source center, target center, source pin, target pin)
    let mut local: Vec<(usize, Point, Point, PinKey, PinKey)> = Vec::new();
    for &index in members {
        let Some(connection) = args.connections.get(index) else {
            continue;
        };
        if connection.bus_wrap || connection.bus_group.is_none() {
            continue;
        }
        let ConnectionTarget::Pin(to_pin) = &connection.to else {
            continue;
        };
        let from = &connection.from;
        if from.component == to_pin.component {
            continue;
        }
        if component_a.is_empty() {
            let (a, b) = if from.component <= to_pin.component {
                (from.component.clone(), to_pin.component.clone())
            } else {
                (to_pin.component.clone(), from.component.clone())
            };
            component_a = a;
            component_b = b;
        }
        let (Some(from_center), Some(to_center)) = (pin_center(from), pin_center(to_pin)) else {
            continue;
        };
        let (source_pin, source_center, target_pin, target_center) =
            if from.component == component_b {
                (from, from_center, to_pin, to_center)
            } else if to_pin.component == component_b {
                (to_pin, to_center, from, from_center)
            } else {
                continue;
            };
        local.push((
            index,
            source_center,
            target_center,
            source_pin.clone(),
            target_pin.clone(),
        ));
    }
    if local.len() < 2 {
        return guides;
    }
    // Row axis from the centred pin clouds (the two facing rows are parallel);
    // the pair axis is its perpendicular, oriented from the target row towards
    // the source row. The centroid difference alone would tilt the axis
    // whenever the two rows carry different pin distributions.
    let count = f64_from_i64(i64::try_from(local.len()).unwrap_or(1));
    let inv = 1.0 / count;
    let mut sum_source = (0.0_f64, 0.0_f64);
    let mut sum_target = (0.0_f64, 0.0_f64);
    for &(_, source, target, _, _) in &local {
        sum_source.0 += f64_from_i64(source.x);
        sum_source.1 += f64_from_i64(source.y);
        sum_target.0 += f64_from_i64(target.x);
        sum_target.1 += f64_from_i64(target.y);
    }
    let mean_source = (sum_source.0 * inv, sum_source.1 * inv);
    let mean_target = (sum_target.0 * inv, sum_target.1 * inv);
    let (mut cxx, mut cyy, mut cxy) = (0.0_f64, 0.0_f64, 0.0_f64);
    for &(_, source, target, _, _) in &local {
        for (point, mean) in [(source, mean_source), (target, mean_target)] {
            let dx = f64_from_i64(point.x) - mean.0;
            let dy = f64_from_i64(point.y) - mean.1;
            cxx += dx * dx;
            cyy += dy * dy;
            cxy += dx * dy;
        }
    }
    if cxx + cyy <= 0.0 {
        return guides;
    }
    let angle = 0.5 * (2.0 * cxy).atan2(cxx - cyy);
    let (rx, ry) = (angle.cos(), angle.sin());
    let mut ux = -ry;
    let mut uy = rx;
    if (mean_source.0 - mean_target.0) * ux + (mean_source.1 - mean_target.1) * uy < 0.0 {
        ux = -ux;
        uy = -uy;
    }
    let (px, py) = (rx, ry);
    let project_u =
        |point: Point| -> f64 { f64_from_i64(point.x) * ux + f64_from_i64(point.y) * uy };
    let project_p =
        |point: Point| -> f64 { f64_from_i64(point.x) * px + f64_from_i64(point.y) * py };
    let pad_corners = |pad_index: usize| -> Vec<Point> {
        let Some(pad) = args.board.pads.get(pad_index) else {
            return Vec::new();
        };
        let bbox = pad.shape.bbox();
        vec![
            Point::new(bbox.min.x, bbox.min.y),
            Point::new(bbox.max.x, bbox.min.y),
            Point::new(bbox.min.x, bbox.max.y),
            Point::new(bbox.max.x, bbox.max.y),
        ]
    };
    // Projected channel-side pad edge of one pin: the minimum for the source
    // row (edge facing the target) and the maximum for the target row.
    let pin_edge_u = |pin: &PinKey, source_side: bool| -> f64 {
        let mut edge = if source_side {
            f64::INFINITY
        } else {
            f64::NEG_INFINITY
        };
        if let Some(indices) = pin_pads.get(pin) {
            for &pad_index in indices {
                for corner in pad_corners(pad_index) {
                    let value = project_u(corner);
                    if source_side {
                        edge = edge.min(value);
                    } else {
                        edge = edge.max(value);
                    }
                }
            }
        }
        edge
    };
    let Some(first_connection) = local
        .first()
        .and_then(|&(index, _, _, _, _)| args.connections.get(index))
    else {
        return guides;
    };
    let Some(first_net) = args.board.nets.get(first_connection.net) else {
        return guides;
    };
    let class = first_net.class;
    let width = args
        .board
        .class_width(class)
        .max(args.board.default_width)
        .max(1);
    let clearance = args.board.clearance(class, class);
    let pitch = grid.pitch.max(1);
    let halo = width / 2 + clearance + pitch;
    let via_radius = if args.board.layers.len() >= 2 {
        selected_via(args.board, class, 0, 1)
            .and_then(|definition| args.board.vias.get(definition))
            .map_or(0, |via| via.radius)
    } else {
        0
    };
    let via_clear = via_radius + clearance + 3 * pitch;
    let via_trace = via_radius + clearance + width / 2 + pitch;
    let lane_pitch = ((width + clearance + pitch + pitch - 1) / pitch) * pitch;
    let lane_pitch_f = f64_from_i64(lane_pitch);
    let halo_f = f64_from_i64(halo);
    let via_clear_f = f64_from_i64(via_clear);
    let via_trace_f = f64_from_i64(via_trace);
    let trace_margin_f = f64_from_i64(width + clearance + pitch);
    let pad_layer = pin_layer(&local[0].3).unwrap_or(0);
    let trunk_layer = args
        .board
        .layers
        .iter()
        .enumerate()
        .find(|(index, layer)| *index != pad_layer && layer.signal)
        .map_or(pad_layer, |(index, _)| index);
    let frame_point = |u_coord: f64, perp_coord: f64| -> Point {
        Point::new(
            i64_from_f64(ux * u_coord + px * perp_coord),
            i64_from_f64(uy * u_coord + py * perp_coord),
        )
    };
    let mut front: Vec<(usize, f64, f64, f64, f64)> = Vec::new();
    let mut back: Vec<(usize, f64, f64, f64, f64)> = Vec::new();
    for &(index, source, target, ref source_pin, ref target_pin) in &local {
        let Some(connection) = args.connections.get(index) else {
            continue;
        };
        let entry = (
            index,
            project_p(source),
            project_p(target),
            pin_edge_u(source_pin, true),
            pin_edge_u(target_pin, false),
        );
        if matches!(
            connection.layer_bias,
            LayerBias::PreferFront | LayerBias::StrictFront
        ) {
            front.push(entry);
        } else {
            back.push(entry);
        }
    }
    let reserve_via = !back.is_empty();
    // Pad-layer lanes: from the target row towards the source row in target
    // order. Each lane runs from the source pad down to its lane row, turns 45
    // degrees down onto its own drop column (clearing the source-via row and
    // the target-via row), descends and finally steps sideways into the target
    // pad. Lane rows, drop columns and diagonals sit on the grid so the search
    // can follow the guide exactly.
    front.sort_by(|first, second| first.2.total_cmp(&second.2));
    let local_entry = |index: usize| -> Option<&(usize, Point, Point, PinKey, PinKey)> {
        local.iter().find(|entry| entry.0 == index)
    };
    let mut back_target_x = i64::MIN;
    for &(index, _, _, _, _) in &back {
        if let Some(guide) = via_guides.get(index).and_then(Option::as_ref) {
            back_target_x = back_target_x.max(guide.slots[1].x);
        }
    }
    let mut next_drop_x = if back_target_x > i64::MIN {
        back_target_x + via_trace + 2 * pitch
    } else {
        i64::MIN / 2
    };
    let drop_step = i64_from_f64(trace_margin_f) + 2 * pitch;
    let mut front_drops: Vec<i64> = Vec::with_capacity(front.len());
    for &(index, _, _, _, _) in &front {
        let target_x = local_entry(index).map_or(back_target_x, |entry| entry.2.x);
        let drop_x = grid_ceil_x(grid, target_x.max(next_drop_x));
        front_drops.push(drop_x);
        next_drop_x = drop_x + drop_step;
    }
    let lane_source_x = front
        .first()
        .and_then(|entry| local_entry(entry.0))
        .map_or(0, |entry| entry.1.x);
    let mut c_max: Option<i64> = None;
    for source_slot in via_guides.iter().flatten().map(|guide| guide.slots[0]) {
        if source_slot.x <= lane_source_x {
            continue;
        }
        let sum = source_slot.x + source_slot.y;
        let bound = f64_from_i64(sum)
            - (via_trace_f + 2.0 * f64_from_i64(pitch)) * std::f64::consts::SQRT_2;
        let steps = ((bound - f64_from_i64(sum)) / f64_from_i64(pitch)).floor();
        let candidate = sum + i64_from_f64(steps) * pitch;
        c_max = Some(c_max.map_or(candidate, |current: i64| current.min(candidate)));
    }
    let front_last = front.len().saturating_sub(1);
    for (slot, &(index, source_perp, _target_perp, source_edge, target_edge)) in
        front.iter().enumerate()
    {
        let Some(entry) = local_entry(index) else {
            continue;
        };
        let (source_point, target_point, target_pin) = (entry.1, entry.2, &entry.4);
        let rank = i64::try_from(slot).unwrap_or(0);
        let lowest = if reserve_via {
            target_edge + via_clear_f + via_trace_f
        } else {
            target_edge + halo_f
        };
        let mut lane = lowest + f64_from_i64(rank) * lane_pitch_f;
        let limit = source_edge - halo_f;
        if lane > limit {
            lane = limit;
        }
        let lane_y = grid_snap_y(grid, frame_point(lane, source_perp).y);
        let drop_x = front_drops[slot];
        // Target pad geometry: top edge, right edge and the left edge of the
        // next pad in the same row (the halo wall the drop must not enter).
        let mut target_top = i64::MIN;
        let mut target_bottom = i64::MAX;
        let mut target_right = i64::MIN;
        let mut target_layer = pad_layer;
        if let Some(indices) = pin_pads.get(target_pin) {
            for &pad_index in indices {
                if let Some(pad) = args.board.pads.get(pad_index) {
                    let bbox = pad.shape.bbox();
                    target_top = target_top.max(bbox.max.y);
                    target_bottom = target_bottom.min(bbox.min.y);
                    target_right = target_right.max(bbox.max.x);
                    target_layer = pad.layer;
                }
            }
        }
        let mut adjacent_left = i64::MAX;
        for pad in &args.board.pads {
            if pad.layer != target_layer {
                continue;
            }
            let bbox = pad.shape.bbox();
            if bbox.min.y > target_top || bbox.max.y < target_bottom {
                continue;
            }
            if bbox.min.x > target_right && bbox.min.x - target_right <= 3000 {
                adjacent_left = adjacent_left.min(bbox.min.x);
            }
        }
        let delta = drop_x - target_point.x;
        let exclusive = if adjacent_left < i64::MAX {
            adjacent_left - halo - target_point.x
        } else {
            i64::MAX / 4
        };
        let mut points: Vec<Point> = vec![
            Point::new(source_point.x, source_point.y),
            Point::new(source_point.x, lane_y),
        ];
        let mut placed_diagonal = false;
        if let Some(c_max) = c_max {
            let step = i64::try_from(front_last.saturating_sub(slot)).unwrap_or(0);
            let c = c_max - step * FRONT_DIAGONAL_STEP;
            let p_turn = c - lane_y;
            if p_turn > source_point.x {
                points.push(Point::new(p_turn, lane_y));
                points.push(Point::new(drop_x, c - drop_x));
                placed_diagonal = true;
            }
        }
        if !placed_diagonal {
            points.push(Point::new(drop_x, lane_y));
        }
        // Approach the target pad: a straight drop into the pad centre while
        // the column stays outside the neighbouring pad's halo, otherwise a 45
        // degree step to the pad centre above the pad row.
        let jog = adjacent_left < i64::MAX && delta > exclusive - 3 * pitch;
        if jog && target_top > i64::MIN {
            let gap_offset = f64_from_i64(adjacent_left - target_point.x);
            let d = f64_from_i64(delta);
            let mut h = if d <= gap_offset {
                (halo_f * std::f64::consts::SQRT_2 - (gap_offset - d)).max(0.0)
            } else {
                (d - gap_offset + halo_f * std::f64::consts::SQRT_2).max(halo_f)
            };
            h += 3.0 * f64_from_i64(pitch);
            let u_app = i64_from_f64(f64_from_i64(target_top) + h);
            points.push(Point::new(drop_x, u_app));
            points.push(Point::new(target_point.x, u_app - delta));
            points.push(Point::new(target_point.x, target_point.y));
        } else {
            points.push(Point::new(drop_x, target_point.y));
            if drop_x != target_point.x {
                points.push(Point::new(target_point.x, target_point.y));
            }
        }
        guides[index] = Some(LaneGuide {
            points,
            layer: pad_layer,
            weight: LANE_GUIDE_WEIGHT,
            offset: 0,
        });
    }
    // Trunk lanes: from the source row towards the target row in source order.
    // A lane that passes over a foreign source via is jogged down (with a 45
    // degree step) past the via row before continuing on its base lane; the
    // jog positions are staggered so the diagonals keep lane clearance.
    // Four facing-row back links pack as a nested fan: the two outer lanes
    // turn down left of the lanes inside them, and the middle lanes dip under
    // the source-via row and the previous dip before settling on their row.
    // This keeps the corridor beside the component free for the side-pin
    // escapes and the opposite-side routes.
    let mut local_fan_done = false;
    if trunk_layer != pad_layer && back.len() == 4 {
        let mut sorted: Vec<(usize, f64, f64, f64, f64)> = Vec::new();
        for &(index, _, _, _, _) in &back {
            let Some(guide) = via_guides.get(index).and_then(Option::as_ref) else {
                continue;
            };
            let source = guide.slots[0];
            let target = guide.slots[1];
            sorted.push((
                index,
                project_u(source),
                project_p(source),
                project_u(target),
                project_p(target),
            ));
        }
        sorted.sort_by(|first, second| first.2.total_cmp(&second.2));
        let monotone = sorted.len() == 4
            && sorted
                .windows(2)
                .all(|pair| pair[0].2 < pair[1].2 && pair[0].4 < pair[1].4);
        if monotone {
            let (i0, u0, p0, tgt0_u, t0) = sorted[0];
            let (i1, src1_u, p1, tgt1_u, t1) = sorted[1];
            let (i2, src2_u, p2, tgt2_u, t2) = sorted[2];
            let (i3, u3, p3, tgt3_u, t3) = sorted[3];
            let lane1_u = u0 - lane_pitch_f;
            let lane2_u = u0 - 2.0 * lane_pitch_f;
            let dip1 = u0 - via_trace_f - f64_from_i64(pitch);
            let dip2 = dip1 - trace_margin_f - f64_from_i64(pitch);
            let p_end1 = p0 - via_trace_f - f64_from_i64(pitch);
            let p_end2 = p_end1 - trace_margin_f - f64_from_i64(pitch);
            let turn3 = t3;
            let turn2 = (t2 + 2500.0).min(turn3 - trace_margin_f);
            let turn1 = (t1 + 2500.0).min(turn2 - trace_margin_f);
            let turn0 = (t0 + 2500.0).min(turn1 - trace_margin_f);
            let pad = |index: usize| -> Option<(Point, Point)> {
                local
                    .iter()
                    .find(|entry| entry.0 == index)
                    .map(|entry| (entry.1, entry.2))
            };
            let push_descent =
                |points: &mut Vec<Point>, lane_u: f64, turn: f64, target_u: f64, target_p: f64| {
                    let drop = lane_u - target_u;
                    if drop > 0.0 {
                        let reach = turn - target_p;
                        if reach >= drop {
                            points.push(frame_point(target_u, turn - drop));
                            if turn - drop - target_p > 1.0 {
                                points.push(frame_point(target_u, target_p));
                            }
                        } else {
                            points.push(frame_point(lane_u - reach, target_p));
                            if lane_u - reach - target_u > 1.0 {
                                points.push(frame_point(target_u, target_p));
                            }
                        }
                    } else {
                        points.push(frame_point(lane_u, target_p));
                    }
                };
            let place = |index: usize, points: Vec<Point>, guides: &mut Vec<Option<LaneGuide>>| {
                guides[index] = Some(LaneGuide {
                    points,
                    layer: trunk_layer,
                    weight: LANE_GUIDE_WEIGHT,
                    offset: 0,
                });
            };
            if let (Some((s0, tpad0)), Some(guide)) =
                (pad(i0), via_guides.get(i0).and_then(Option::as_ref))
            {
                let mut points = vec![s0, guide.slots[0], frame_point(u0, turn0)];
                push_descent(&mut points, u0, turn0, tgt0_u, t0);
                points.push(guide.slots[1]);
                points.push(tpad0);
                place(i0, points, &mut guides);
            }
            if let (Some((s1, tpad1)), Some(guide)) =
                (pad(i1), via_guides.get(i1).and_then(Option::as_ref))
            {
                let drop = src1_u - dip1;
                let rise = dip1 - lane1_u;
                let mut points = vec![
                    s1,
                    guide.slots[0],
                    frame_point(dip1, p1 - drop),
                    frame_point(dip1, p_end1),
                    frame_point(lane1_u, p_end1 - rise),
                    frame_point(lane1_u, turn1),
                ];
                push_descent(&mut points, lane1_u, turn1, tgt1_u, t1);
                points.push(guide.slots[1]);
                points.push(tpad1);
                place(i1, points, &mut guides);
            }
            if let (Some((s2, tpad2)), Some(guide)) =
                (pad(i2), via_guides.get(i2).and_then(Option::as_ref))
            {
                let drop = src2_u - dip2;
                let rise = dip2 - lane2_u;
                let mut points = vec![
                    s2,
                    guide.slots[0],
                    frame_point(dip2, p2 - drop),
                    frame_point(dip2, p_end2),
                    frame_point(lane2_u, p_end2 - rise),
                    frame_point(lane2_u, turn2),
                ];
                push_descent(&mut points, lane2_u, turn2, tgt2_u, t2);
                points.push(guide.slots[1]);
                points.push(tpad2);
                place(i2, points, &mut guides);
            }
            if let (Some((s3, tpad3)), Some(guide)) =
                (pad(i3), via_guides.get(i3).and_then(Option::as_ref))
            {
                let mut points = vec![
                    s3,
                    frame_point(src1_u, p3),
                    guide.slots[0],
                    frame_point(u3, turn3),
                ];
                if (u3 - tgt3_u).abs() > 1.0 {
                    points.push(frame_point(tgt3_u, turn3));
                }
                points.push(guide.slots[1]);
                points.push(tpad3);
                place(i3, points, &mut guides);
            }
            local_fan_done = true;
        }
    }
    if trunk_layer != pad_layer && !local_fan_done {
        back.sort_by(|first, second| first.1.total_cmp(&second.1));
        let mut lanes: Vec<(usize, f64)> = Vec::new();
        for (rank, &(index, _, _, source_edge, target_edge)) in back.iter().enumerate() {
            let lane = source_edge
                - halo_f
                - f64_from_i64(i64::try_from(rank).unwrap_or(0)) * lane_pitch_f;
            if lane < target_edge + halo_f - 0.001 {
                continue;
            }
            lanes.push((index, lane));
        }
        let mut back_sources: Vec<(usize, f64, f64)> = Vec::new();
        for &(index, _, _, _, _) in &back {
            if let Some(guide) = via_guides.get(index).and_then(Option::as_ref) {
                let slot = guide.slots[0];
                back_sources.push((index, project_p(slot), project_u(slot)));
            }
        }
        let source_clear = via_trace_f + f64_from_i64(pitch);
        let mut first_jog: Option<usize> = None;
        let mut shift = 0.0_f64;
        for (rank, &(index, lane)) in lanes.iter().enumerate() {
            let Some(guide) = via_guides.get(index).and_then(Option::as_ref) else {
                continue;
            };
            let source_perp = project_p(guide.slots[0]);
            let target_perp = project_p(guide.slots[1]);
            let low = source_perp.min(target_perp);
            let high = source_perp.max(target_perp);
            let mut needed = 0.0_f64;
            for &(other, perp, u) in &back_sources {
                if other == index || perp <= low || perp >= high {
                    continue;
                }
                let bound = u - source_clear;
                if lane > bound {
                    needed = needed.max(lane - bound);
                }
            }
            if needed > 0.0 {
                if first_jog.is_none() {
                    first_jog = Some(rank);
                }
                shift = shift.max(needed);
            }
        }
        let mut jog_base = 0.0_f64;
        if let Some(first) = first_jog {
            let index = lanes[first].0;
            if let Some(guide) = via_guides.get(index).and_then(Option::as_ref) {
                let source_perp = project_p(guide.slots[0]);
                let target_perp = project_p(guide.slots[1]);
                let low = source_perp.min(target_perp);
                let high = source_perp.max(target_perp);
                let mut leftmost = f64::INFINITY;
                for &(other, perp, u) in &back_sources {
                    if other == index || perp <= low || perp >= high {
                        continue;
                    }
                    if u - source_clear <= lanes[first].1 + 0.01 {
                        leftmost = leftmost.min(perp);
                    }
                }
                if leftmost.is_finite() {
                    jog_base = leftmost - 5000.0;
                }
            }
        }
        for (rank, &(index, lane)) in lanes.iter().enumerate() {
            let Some(guide) = via_guides.get(index).and_then(Option::as_ref) else {
                continue;
            };
            let source_perp = project_p(guide.slots[0]);
            let target_perp = project_p(guide.slots[1]);
            let target_slot = guide.slots[1];
            // Inset the target end of the trunk: leave the target via
            // vertically and then turn 45 degrees onto the lane. The lane's
            // left end therefore starts to the right of the target via column,
            // leaving room for the outer wrap fans to run parallel to it.
            let lane_y = grid_snap_y(grid, frame_point(lane, target_perp).y);
            let reach = target_slot.y - lane_y;
            let vertical = (14 * pitch).min(reach.max(0));
            let inset_y = target_slot.y - vertical;
            let inset_x = target_slot.x + (inset_y - lane_y);
            let mut points = if let Some(first) = first_jog
                && rank >= first
                && source_perp > target_perp
            {
                let shifted = lane - shift;
                let steps = f64_from_i64(i64::try_from(rank - first).unwrap_or(0));
                let x0 = jog_base - 1600.0 * steps;
                vec![
                    guide.slots[0],
                    frame_point(shifted, source_perp),
                    frame_point(shifted, x0 + shift),
                    frame_point(lane, x0),
                    Point::new(inset_x, lane_y),
                    Point::new(target_slot.x, inset_y),
                    target_slot,
                ]
            } else {
                vec![
                    guide.slots[0],
                    frame_point(lane, source_perp),
                    Point::new(inset_x, lane_y),
                    Point::new(target_slot.x, inset_y),
                    target_slot,
                ]
            };
            // Keep the short pad escapes on the guide too: the source pad
            // centre above the source via and the target pad centre below the
            // target via.
            if let Some(entry) = local.iter().find(|entry| entry.0 == index) {
                points.insert(0, entry.1);
                points.push(entry.2);
            }
            guides[index] = Some(LaneGuide {
                points,
                layer: trunk_layer,
                weight: LANE_GUIDE_WEIGHT,
                offset: 0,
            });
        }
    }
    // Wrap lanes: straight columns beside the target component, ordered from
    // the deepest target outwards and packed into the corridor cells that are
    // free of board cutouts; each lane turns into its target via on the target
    // row. Source via clearance and outer-source fan staggering set the lane
    // start rows.
    let mut a_min_x = i64::MAX;
    let mut a_max_x = i64::MIN;
    for pad in &args.board.pads {
        if pad.pin.component != component_a {
            continue;
        }
        let bbox = pad.shape.bbox();
        a_min_x = a_min_x.min(bbox.min.x);
        a_max_x = a_max_x.max(bbox.max.x);
    }
    let mut wraps: Vec<WrapLink> = Vec::new();
    for &index in members {
        let Some(connection) = args.connections.get(index) else {
            continue;
        };
        if !connection.bus_wrap || connection.bus_group.is_none() {
            continue;
        }
        let ConnectionTarget::Pin(to_pin) = &connection.to else {
            continue;
        };
        let from = &connection.from;
        if from.component == to_pin.component {
            continue;
        }
        let (source_pin, target_pin) = if from.component == component_b {
            (from, to_pin)
        } else if to_pin.component == component_b {
            (to_pin, from)
        } else {
            continue;
        };
        let Some(guide) = via_guides.get(index).and_then(Option::as_ref) else {
            continue;
        };
        let source_slot = guide.slots[0];
        let target_slot = guide.slots[1];
        let source_edge = pin_edge_u(source_pin, true);
        let layer = match connection.layer_bias {
            LayerBias::PreferFront | LayerBias::StrictFront => pad_layer,
            _ => trunk_layer,
        };
        wraps.push(WrapLink {
            index,
            source_point: pin_center(source_pin),
            target_point: pin_center(target_pin),
            source_slot,
            target_slot,
            near_source: project_u(source_slot) <= source_edge,
            layer,
            lane_x: 0,
        });
    }
    if !wraps.is_empty() && a_min_x <= a_max_x {
        let obstacle_maps = build_maps(
            args.board,
            &args.options.map,
            args.workers,
            &args.options.dfm,
        );
        let obstacle_map = obstacle_maps.for_class(class);
        let midpoint_x = a_min_x.saturating_add(a_max_x) / 2;
        let near_row_y = wraps
            .iter()
            .filter(|wrap| wrap.near_source)
            .map(|wrap| wrap.source_slot.y)
            .max();
        let near_row_y = near_row_y.unwrap_or_else(|| {
            wraps
                .iter()
                .map(|wrap| wrap.source_slot.y)
                .max()
                .unwrap_or(0)
        });
        let initial_start = |wrap: &WrapLink| -> i64 {
            if wrap.near_source {
                wrap.source_slot.y
            } else {
                near_row_y - 5000
            }
        };
        let mut left: Vec<WrapLink> = Vec::new();
        let mut right: Vec<WrapLink> = Vec::new();
        for wrap in wraps {
            if wrap.target_slot.x < midpoint_x {
                left.push(wrap);
            } else {
                right.push(wrap);
            }
        }
        left.sort_by_key(|wrap| wrap.target_slot.y);
        right.sort_by_key(|wrap| wrap.target_slot.y);
        let via_trace_clear = via_trace + pitch;
        let trace_clear = width + clearance + pitch + pitch;
        for (side, mut list) in [(-1_i64, left), (1_i64, right)] {
            let count = list.len();
            if count == 0 {
                continue;
            }
            let layer = list[0].layer;
            let scan_top = list.iter().map(initial_start).max().unwrap_or(0);
            let scan_bottom = list
                .iter()
                .map(|wrap| wrap.target_slot.y)
                .min()
                .unwrap_or(0);
            let column_clear = |x: i64| -> bool {
                let Some(x_cell) = grid.cell_of(Point::new(x, scan_bottom)) else {
                    return false;
                };
                let Some(top_cell) = grid.cell_of(Point::new(x, scan_top)) else {
                    return false;
                };
                let column = x_cell % grid.width;
                let row_bottom = x_cell / grid.width;
                let row_top = top_cell / grid.width;
                for row in row_bottom..=row_top {
                    let cell = row * grid.width + column;
                    if obstacle_map.value(layer, cell) != 0 {
                        return false;
                    }
                }
                true
            };
            let source_min = list
                .iter()
                .map(|wrap| wrap.source_slot.x.min(wrap.target_slot.x))
                .min()
                .unwrap_or(0);
            let target_min = list
                .iter()
                .map(|wrap| wrap.target_slot.x)
                .min()
                .unwrap_or(0);
            let target_max = list
                .iter()
                .map(|wrap| wrap.target_slot.x)
                .max()
                .unwrap_or(0);
            let source_max = list
                .iter()
                .map(|wrap| wrap.source_slot.x.max(wrap.target_slot.x))
                .max()
                .unwrap_or(0);
            let (outer_bound, inner_bound) = if side < 0 {
                (source_min - 6000, target_max + 6000)
            } else {
                (target_min - 6000, source_max + 6000)
            };
            let target_xs: Vec<i64> = list.iter().map(|wrap| wrap.target_slot.x).collect();
            let mut previous_x: Option<i64> = None;
            for (k, wrap) in list.iter_mut().enumerate() {
                let min_x = previous_x.map_or(outer_bound, |previous| {
                    if side < 0 {
                        previous + lane_pitch
                    } else {
                        previous - lane_pitch
                    }
                });
                let mut x = if side < 0 {
                    grid_ceil_x(grid, min_x)
                } else {
                    grid_floor_x(grid, min_x)
                };
                let mut chosen: Option<i64> = None;
                loop {
                    if side < 0 && x > inner_bound || side > 0 && x < inner_bound {
                        break;
                    }
                    let mut ok = column_clear(x);
                    if ok {
                        for &target_x in target_xs.iter().skip(k + 1) {
                            if (x - target_x).abs() < via_trace_clear {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if ok
                        && side < 0
                        && x > wrap.target_slot.x
                        && let Some(previous) = previous_x
                        && previous > wrap.target_slot.x - trace_clear
                    {
                        ok = false;
                    }
                    if ok
                        && side > 0
                        && x < wrap.target_slot.x
                        && let Some(previous) = previous_x
                        && previous < wrap.target_slot.x + trace_clear
                    {
                        ok = false;
                    }
                    if ok {
                        chosen = Some(x);
                        break;
                    }
                    x += if side < 0 { pitch } else { -pitch };
                }
                let Some(x) = chosen else {
                    continue;
                };
                wrap.lane_x = x;
                previous_x = Some(x);
            }
            // Near wraps leave their source via downward, turn 45 degrees onto
            // their lane and run down it; the short diagonal keeps the right end
            // of the fan well above the outer fans. Outer wraps source from vias
            // above the source component and come down on the trunk layer under
            // its pads; their fans are nested 45 degree diagonals (x + y = c) on
            // the lattice that clear every near fan and the other outer source
            // vias, and they turn into their lanes in order.
            let near_sum_max = list
                .iter()
                .filter(|wrap| wrap.near_source)
                .map(|wrap| wrap.source_slot.x - wrap.source_slot.y)
                .max()
                .unwrap_or(0);
            let anchor = near_sum_max;
            let near_c = near_sum_max + NEAR_FAN_DROP * pitch + WRAP_FAN_STEP;
            let mut outer_c = near_c - WRAP_FAN_STEP;
            let outer_slots: Vec<(i64, i64)> = list
                .iter()
                .filter(|wrap| !wrap.near_source && wrap.lane_x != 0)
                .map(|wrap| (wrap.source_slot.x, wrap.source_slot.y))
                .collect();
            let mut previous_outer: Option<i64> = None;
            for wrap in &list {
                if wrap.lane_x == 0 {
                    continue;
                }
                let mut y_start = initial_start(wrap);
                if !wrap.near_source
                    && side > 0
                    && let Some(previous) = previous_outer
                {
                    y_start = y_start.min(previous - 1500);
                }
                for other in &list {
                    if other.index == wrap.index {
                        continue;
                    }
                    let dx = (wrap.lane_x - other.source_slot.x).abs();
                    if dx < 5800 {
                        let extent = i64_from_f64(f64_from_i64(5800_i64 * 5800 - dx * dx).sqrt());
                        y_start = y_start.min(other.source_slot.y - extent - 500);
                    }
                }
                let mut fan_y: Option<i64> = None;
                let mut fan_diag: Option<i64> = None;
                if wrap.near_source && side < 0 {
                    let drop = wrap.source_slot.y - NEAR_FAN_DROP * pitch;
                    let reach = (wrap.source_slot.x - wrap.lane_x).abs();
                    let diag_end = drop - reach;
                    fan_y = Some(drop);
                    fan_diag = Some(diag_end);
                    y_start = y_start.min(diag_end);
                } else if !wrap.near_source && side < 0 {
                    let mut k = outer_c + WRAP_FAN_STEP;
                    loop {
                        let steps = (f64_from_i64(k - anchor) / f64_from_i64(pitch)).ceil();
                        k = anchor + i64_from_f64(steps) * pitch;
                        let mut raised = false;
                        for &(vx, vy) in &outer_slots {
                            if vx == wrap.source_slot.x || vx <= wrap.lane_x {
                                continue;
                            }
                            if vx >= wrap.source_slot.x {
                                continue;
                            }
                            let need = vx - vy + WRAP_VIA_STEP;
                            if k < need {
                                k = need;
                                raised = true;
                            }
                        }
                        if !raised {
                            break;
                        }
                    }
                    outer_c = k;
                    y_start = (wrap.lane_x - k).min(y_start);
                } else {
                    y_start = grid_snap_y(grid, y_start);
                }
                if !wrap.near_source {
                    previous_outer = Some(y_start);
                }
                let mut points: Vec<Point> = Vec::new();
                if let Some(point) = wrap.source_point {
                    points.push(point);
                }
                points.push(wrap.source_slot);
                if let (Some(row), Some(diag)) = (fan_y, fan_diag) {
                    points.push(Point::new(wrap.source_slot.x, row));
                    points.push(Point::new(wrap.lane_x, diag));
                    if y_start < diag {
                        points.push(Point::new(wrap.lane_x, y_start));
                    }
                } else if !wrap.near_source && side < 0 {
                    let k = outer_c;
                    points.push(Point::new(wrap.source_slot.x, wrap.source_slot.x - k));
                    points.push(Point::new(wrap.lane_x, wrap.lane_x - k));
                }
                points.push(Point::new(wrap.lane_x, wrap.target_slot.y));
                points.push(wrap.target_slot);
                if let Some(point) = wrap.target_point {
                    points.push(point);
                }
                guides[wrap.index] = Some(LaneGuide {
                    points,
                    layer,
                    weight: LANE_GUIDE_WEIGHT,
                    offset: 0,
                });
            }
        }
    }
    guides
}

/// Returns the largest grid cell centre on the x axis that is <= `x`.
fn grid_floor_x(grid: &crate::grid::Grid, x: i64) -> i64 {
    let pitch = grid.pitch.max(1);
    let center = grid.origin.x + pitch / 2;
    center + (x - center).div_euclid(pitch) * pitch
}

/// Returns the smallest grid cell centre on the x axis that is >= `x`.
fn grid_ceil_x(grid: &crate::grid::Grid, x: i64) -> i64 {
    let pitch = grid.pitch.max(1);
    let center = grid.origin.x + pitch / 2;
    let mut k = (x - center).div_euclid(pitch);
    let mut value = center + k * pitch;
    if value < x {
        k += 1;
        value = center + k * pitch;
    }
    value
}

/// Returns the nearest grid cell centre on the y axis to `y`.
fn grid_snap_y(grid: &crate::grid::Grid, y: i64) -> i64 {
    let pitch = grid.pitch.max(1);
    let center = grid.origin.y + pitch / 2;
    let low = center + (y - center).div_euclid(pitch) * pitch;
    if y - low <= low + pitch - y {
        low
    } else {
        low + pitch
    }
}

/// Snaps a board point to the nearest grid cell center.
fn snap_to_cell(grid: &crate::grid::Grid, point: Point) -> Option<Point> {
    let pitch = grid.pitch.max(1);
    let base_x = (point.x - grid.origin.x - pitch / 2).div_euclid(pitch);
    let base_y = (point.y - grid.origin.y - pitch / 2).div_euclid(pitch);
    let mut best: Option<(i128, Point)> = None;
    for dx in 0..=1_i64 {
        for dy in 0..=1_i64 {
            let Ok(ix) = usize::try_from(base_x + dx) else {
                continue;
            };
            let Ok(iy) = usize::try_from(base_y + dy) else {
                continue;
            };
            if ix >= grid.width || iy >= grid.height {
                continue;
            }
            let center = grid.center(iy * grid.width + ix);
            let ddx = i128::from(center.x - point.x);
            let ddy = i128::from(center.y - point.y);
            let distance = ddx * ddx + ddy * ddy;
            if best.is_none_or(|(current, _)| distance < current) {
                best = Some((distance, center));
            }
        }
    }
    best.map(|(_, center)| center)
}

/// Plans staggered via slots for the opposite-layer links of one dense-bus
/// group. Source-side vias sit just outside their source pad row (wraps whose
/// source lies over the target component leave on the far side of the row);
/// target-side vias of facing-row links form a staggered row just above the
/// target pads; wrap vias alternate two columns along the wrapped side.
#[expect(
    clippy::too_many_lines,
    reason = "source, target and wrap stagger rules stay in one deterministic pass"
)]
fn plan_dense_bus_via_guides(
    args: &RipupArgs<'_>,
    members: &[usize],
    grid: &crate::grid::Grid,
) -> Vec<Option<ViaGuide>> {
    const VIA_GUIDE_WEIGHT: u32 = 40;
    let mut guides: Vec<Option<ViaGuide>> = vec![None; args.connections.len()];
    let cells = grid.cells();
    let pin_pads = args.board.pin_pads();
    let pin_center = |pin: &PinKey| -> Option<Point> {
        let states = args.pin_states.get(pin)?;
        pin_center_from_states(grid, states, cells)
    };
    let mut component_a = String::new();
    let mut component_b = String::new();
    for &index in members {
        let Some(connection) = args.connections.get(index) else {
            continue;
        };
        let ConnectionTarget::Pin(to_pin) = &connection.to else {
            continue;
        };
        if connection.from.component == to_pin.component {
            continue;
        }
        let (a, b) = if connection.from.component <= to_pin.component {
            (connection.from.component.clone(), to_pin.component.clone())
        } else {
            (to_pin.component.clone(), connection.from.component.clone())
        };
        component_a = a;
        component_b = b;
        break;
    }
    if component_a.is_empty() {
        return guides;
    }
    let Some(first_net) = members.iter().find_map(|&index| {
        args.connections
            .get(index)
            .and_then(|connection| args.board.nets.get(connection.net))
    }) else {
        return guides;
    };
    let class = first_net.class;
    let clearance = args.board.clearance(class, class);
    let pitch = grid.pitch.max(1);
    let via_radius = if args.board.layers.len() >= 2 {
        selected_via(args.board, class, 0, 1)
            .and_then(|definition| args.board.vias.get(definition))
            .map_or(0, |via| via.radius)
    } else {
        0
    };
    let via_clear = via_radius + clearance + pitch;
    let width = args
        .board
        .class_width(class)
        .max(args.board.default_width)
        .max(1);
    // One grid step of slack over the exact via-to-via minimum keeps a slot
    // usable when the previous via snapped one cell towards it.
    let min_spacing = ((2 * via_radius + clearance + 2 * pitch - 1) / pitch) * pitch;
    let mut a_min_x = i64::MAX;
    let mut a_max_x = i64::MIN;
    for pad in &args.board.pads {
        if pad.pin.component != component_a {
            continue;
        }
        let bbox = pad.shape.bbox();
        a_min_x = a_min_x.min(bbox.min.x);
        a_max_x = a_max_x.max(bbox.max.x);
    }
    if a_min_x > a_max_x {
        return guides;
    }
    let pad_extents = |pin: &PinKey| -> Option<(i64, i64)> {
        let indices = pin_pads.get(pin)?;
        let mut bottom = i64::MAX;
        let mut top = i64::MIN;
        for &pad_index in indices {
            let pad = args.board.pads.get(pad_index)?;
            let bbox = pad.shape.bbox();
            bottom = bottom.min(bbox.min.y);
            top = top.max(bbox.max.y);
        }
        (bottom <= top).then_some((bottom, top))
    };
    // Collect back links: (index, source pin, target pin, wrap)
    let mut back: Vec<(usize, PinKey, PinKey, bool)> = Vec::new();
    for &index in members {
        let Some(connection) = args.connections.get(index) else {
            continue;
        };
        if !matches!(
            connection.layer_bias,
            LayerBias::PreferBack | LayerBias::StrictBack
        ) {
            continue;
        }
        let ConnectionTarget::Pin(to_pin) = &connection.to else {
            continue;
        };
        let from = &connection.from;
        if from.component == to_pin.component {
            continue;
        }
        let (source_pin, target_pin) = if from.component == component_b {
            (from, to_pin)
        } else if to_pin.component == component_b {
            (to_pin, from)
        } else {
            continue;
        };
        back.push((
            index,
            source_pin.clone(),
            target_pin.clone(),
            connection.bus_wrap,
        ));
    }
    if back.is_empty() {
        return guides;
    }
    // Facing-row target slots, staggered from the first target outwards.
    let mut facing: Vec<(usize, i64, i64)> = Vec::new();
    // Wrap targets grouped by side, ranked by target y for column alternation.
    let mut left: Vec<(usize, i64)> = Vec::new();
    let mut right: Vec<(usize, i64)> = Vec::new();
    let mut source_slots: Vec<Option<Point>> = vec![None; args.connections.len()];
    for &(index, ref source_pin, ref target_pin, wrap) in &back {
        let (Some(source_center), Some(target_center)) =
            (pin_center(source_pin), pin_center(target_pin))
        else {
            continue;
        };
        let (Some((source_bottom, source_top)), Some((_, target_top))) =
            (pad_extents(source_pin), pad_extents(target_pin))
        else {
            continue;
        };
        let over_target = source_center.x >= a_min_x && source_center.x <= a_max_x;
        let source_y = if wrap && over_target {
            source_top + via_clear
        } else {
            source_bottom - via_clear
        };
        let source_point = snap_to_cell(grid, Point::new(source_center.x, source_y));
        source_slots[index] = source_point;
        if wrap {
            let target_x = target_center.x;
            let target_y = target_center.y;
            if target_x < i64::midpoint(a_min_x, a_max_x) {
                left.push((index, target_y));
            } else {
                right.push((index, target_y));
            }
        } else {
            facing.push((index, target_center.x, target_top + via_clear));
        }
    }
    // Four facing-row back links share a narrow channel between the two
    // dense rows. Move the outer source via down onto its lane row and the
    // innermost source via into the target row so the lanes can fan out
    // without a source-via fence sealing the corridor beside the component.
    {
        let mut facing_links: Vec<(i64, i64, i64, usize, i64)> = Vec::new();
        for &(index, ref source_pin, ref target_pin, wrap) in &back {
            if wrap {
                continue;
            }
            let (Some(source_center), Some(target_center)) =
                (pin_center(source_pin), pin_center(target_pin))
            else {
                continue;
            };
            let (Some((source_bottom, _)), Some((_, target_top))) =
                (pad_extents(source_pin), pad_extents(target_pin))
            else {
                continue;
            };
            facing_links.push((
                source_center.x,
                target_center.x,
                target_top + via_clear,
                index,
                source_bottom,
            ));
        }
        facing_links.sort_by_key(|entry| entry.0);
        if facing_links.len() == 4
            && facing_links.windows(2).all(|pair| pair[0].1 < pair[1].1)
            && let Some(first) = facing_links.first()
            && let Some(last) = facing_links.last()
        {
            let halo = width / 2 + clearance + pitch;
            let outer_y = first.4 - halo;
            if let Some(slot) = snap_to_cell(grid, Point::new(first.0, outer_y)) {
                source_slots[first.3] = Some(slot);
            }
            let deep_x = facing_links[2].0;
            let deep_y = last.2;
            if let Some(slot) = snap_to_cell(grid, Point::new(deep_x, deep_y)) {
                source_slots[last.3] = Some(slot);
            }
        }
    }
    // Facing-row target slots: distribute along x with the minimum via spacing.
    facing.sort_by_key(|&(_, target_x, _)| target_x);
    let mut previous_x = i64::MIN;
    for (index, target_x, row_y) in facing {
        let mut slot_x = target_x - 2600;
        if previous_x != i64::MIN {
            slot_x = slot_x.max(previous_x + min_spacing);
        }
        previous_x = slot_x;
        let Some(source_slot) = source_slots[index] else {
            continue;
        };
        let Some(target_slot) = snap_to_cell(grid, Point::new(slot_x, row_y)) else {
            continue;
        };
        guides[index] = Some(ViaGuide {
            slots: [source_slot, target_slot],
            weight: VIA_GUIDE_WEIGHT,
        });
    }
    // Wrap target slots alternate two columns along the wrapped side. The
    // inner column sits just outside the target component's pad edge (leaving
    // room for the own-pad via-touch rule); the outer column is offset by a
    // little over 0.35 mm so staggered rows stay clear of each other.
    let column_gap = ((3600 + pitch - 1) / pitch) * pitch;
    for (side, mut list) in [(-1_i64, left), (1_i64, right)] {
        list.sort_by_key(|&(_, target_y)| target_y);
        let outer_column = if side < 0 {
            grid_floor_x(grid, a_min_x - via_radius - pitch)
        } else {
            grid_ceil_x(grid, a_max_x + via_radius + pitch)
        };
        for (slot, &(index, target_y)) in list.iter().enumerate() {
            let Some(source_slot) = source_slots[index] else {
                continue;
            };
            let column = if slot % 2 == 0 { 1 } else { 2 };
            let slot_x = if column == 1 {
                outer_column
            } else {
                outer_column + side * column_gap
            };
            let Some(target_slot) = snap_to_cell(grid, Point::new(slot_x, target_y)) else {
                continue;
            };
            guides[index] = Some(ViaGuide {
                slots: [source_slot, target_slot],
                weight: VIA_GUIDE_WEIGHT,
            });
        }
    }
    guides
}

/// Phase orders tried by the structured dense-bus repair.
const DENSE_BUS_PHASE_ORDERS: [[BusOrderPhase; 4]; 6] = [
    [
        BusOrderPhase::LocalFront,
        BusOrderPhase::LocalBack,
        BusOrderPhase::WrapBack,
        BusOrderPhase::WrapFront,
    ],
    [
        BusOrderPhase::LocalFront,
        BusOrderPhase::WrapBack,
        BusOrderPhase::WrapFront,
        BusOrderPhase::LocalBack,
    ],
    [
        BusOrderPhase::WrapBack,
        BusOrderPhase::LocalFront,
        BusOrderPhase::LocalBack,
        BusOrderPhase::WrapFront,
    ],
    [
        BusOrderPhase::WrapFront,
        BusOrderPhase::WrapBack,
        BusOrderPhase::LocalFront,
        BusOrderPhase::LocalBack,
    ],
    [
        BusOrderPhase::LocalBack,
        BusOrderPhase::LocalFront,
        BusOrderPhase::WrapBack,
        BusOrderPhase::WrapFront,
    ],
    [
        BusOrderPhase::LocalBack,
        BusOrderPhase::WrapBack,
        BusOrderPhase::LocalFront,
        BusOrderPhase::WrapFront,
    ],
];

/// Routes one connection of a dense-bus window against the window's running
/// maps. Bus members are mandatory (a failure fails the window); foreign
/// connections may fall back to a protected soft path and end up open.
/// Routes one connection of a dense-bus window against the window's running
/// maps. Bus members are mandatory (a failure fails the window); foreign
/// connections that cannot be placed directly stay open for the recovery pass
/// after the window, so re-routing them can never disturb the committed routes.
fn route_window_connection(
    args: &RipupArgs<'_>,
    index: usize,
    members: &[usize],
    trial_connections: &[Connection],
    round_routes: &mut [Option<RouteCopper>],
    round_maps: &mut MapSet,
    searcher: &mut Searcher,
) -> bool {
    let member = members.contains(&index);
    let env = RouteEnv {
        board: args.board,
        maps: &*round_maps,
        via_links: args.via_links,
        pin_states: args.pin_states,
        planes_by_net: args.planes_by_net,
        connections: trial_connections,
        net_connections: args.net_connections,
        history: args.history,
        max_steps: args.options.max_steps,
        via_cost: args.options.via_cost,
        foreign_penalty: args.options.foreign_net_penalty,
        present_weight: args.options.soft_present_weight(),
        reachability_budget: args.options.reachability_budget_cells,
        angle_restriction: args.options.angle_restriction,
        coarse_guidance: args.options.gcell.repair_guidance,
        copper_attach: args.options.copper_attach_active(),
    };
    // Dense-bus trial windows stay pin-only like the rest of the repair stage.
    if let Some(copper) = route_connection(
        &env,
        searcher,
        &trial_connections[index],
        args.options.optimizer,
        &AttachSources::default(),
        None,
    ) {
        round_maps.add_copper(args.board, &copper.traces, &copper.vias);
        round_routes[index] = Some(copper);
        return true;
    }
    !member
}

/// True when `route` keeps the board's clearance to the routes already
/// committed in the dense-bus window. The old route was routed alongside the
/// fixed copper before the window, so only the window's own routes can newly
/// conflict; checking exact clearance instead of the rasterized map accepts a
/// route that was originally laid down before its neighbours (the map adds one
/// pitch of slack, which makes re-checking an old route order dependent).
fn route_stays_clear(
    args: &RipupArgs<'_>,
    round_routes: &[Option<RouteCopper>],
    skip: usize,
    net: usize,
    route: &RouteCopper,
) -> bool {
    let board = args.board;
    let Some(own_net) = board.nets.get(net) else {
        return false;
    };
    let own_item = board.via_clearance_item(net);
    let own_class = own_net.class;
    for (index, other) in round_routes.iter().enumerate() {
        if index == skip {
            continue;
        }
        let Some(other) = other else {
            continue;
        };
        let Some(other_connection) = args.connections.get(index) else {
            continue;
        };
        if other_connection.net == net {
            continue;
        }
        let Some(other_net) = board.nets.get(other_connection.net) else {
            continue;
        };
        let other_via_item = board.via_clearance_item(other_connection.net);
        let trace_via = board.clearance_to_item(own_class, other_via_item);
        let via_trace = board.clearance_to_item(other_net.class, own_item);
        let via_via = board.clearance_between(own_item, other_via_item);
        let trace_trace = board.clearance(own_class, other_net.class);
        for trace in &route.traces {
            for other_via in &other.vias {
                let Some(definition) = board.vias.get(other_via.def) else {
                    continue;
                };
                let reach = trace.width / 2 + trace_via + definition.radius;
                for pair in trace.points.windows(2) {
                    if let [start, end] = pair
                        && point_segment_within(other_via.center, *start, *end, reach)
                    {
                        return false;
                    }
                }
            }
            for other_trace in &other.traces {
                if other_trace.layer != trace.layer {
                    continue;
                }
                let reach = i64::midpoint(trace.width, other_trace.width) + trace_trace;
                for pair in trace.points.windows(2) {
                    let [start, end] = pair else {
                        continue;
                    };
                    for other_pair in other_trace.points.windows(2) {
                        let [other_start, other_end] = other_pair else {
                            continue;
                        };
                        if segments_within(*start, *end, *other_start, *other_end, reach) {
                            return false;
                        }
                    }
                }
            }
        }
        for via in &route.vias {
            let Some(definition) = board.vias.get(via.def) else {
                return false;
            };
            for other_via in &other.vias {
                let Some(other_definition) = board.vias.get(other_via.def) else {
                    continue;
                };
                let reach = definition.radius + other_definition.radius + via_via;
                if via.center.distance_sq(other_via.center) < i128::from(reach) * i128::from(reach)
                {
                    return false;
                }
                if args
                    .options
                    .dfm
                    .vias_conflict_hole_spacing(board, via, other_via)
                {
                    return false;
                }
            }
            for other_trace in &other.traces {
                let reach = definition.radius + other_trace.width / 2 + via_trace;
                for pair in other_trace.points.windows(2) {
                    if let [start, end] = pair
                        && point_segment_within(via.center, *start, *end, reach)
                    {
                        return false;
                    }
                }
            }
        }
    }
    true
}
/// Tries one dense-bus re-routing window over the structured variants. A
/// window commits once every member of the bus group routed; foreign
/// connections that already fit keep their old routes, and those that cannot
/// be placed stay open for the recovery pass, so a foreign detour can never
/// keep the bus from closing and the committed state never loses a member.
#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "one trial threads the window state and keeps variant setup, lane ordering and commit in a single deterministic pass"
)]
fn try_dense_bus_window(
    args: &RipupArgs<'_>,
    window: &[usize],
    members: &[usize],
    routes: &[Option<RouteCopper>],
    searcher: &mut Searcher,
    control: &RouteControl,
    guides: &[Option<LaneGuide>],
    via_guides: &[Option<ViaGuide>],
) -> Option<(Vec<Option<RouteCopper>>, MapSet)> {
    let mut fixed_traces = args.extra_traces.to_vec();
    let mut fixed_vias = args.extra_vias.to_vec();
    for (index, route) in routes.iter().enumerate() {
        if window.contains(&index) {
            continue;
        }
        if let Some(route) = route {
            fixed_traces.extend(route.traces.iter().cloned());
            fixed_vias.extend(route.vias.iter().cloned());
        }
    }
    let mut base_maps = build_maps(
        args.board,
        &args.options.map,
        args.workers,
        &args.options.dfm,
    );
    base_maps.add_copper(args.board, &fixed_traces, &fixed_vias);
    let grid = base_maps.grid;
    let cells = grid.cells();
    let direct_lengths: Vec<i64> = args
        .connections
        .iter()
        .map(|connection| {
            let from = args
                .pin_states
                .get(&connection.from)
                .and_then(|states| pin_center_from_states(&grid, states, cells));
            let to = match &connection.to {
                ConnectionTarget::Pin(pin) => args
                    .pin_states
                    .get(pin)
                    .and_then(|states| pin_center_from_states(&grid, states, cells)),
                ConnectionTarget::Plane => None,
            };
            match (from, to) {
                (Some(first), Some(second)) => {
                    (first.x - second.x).abs() + (first.y - second.y).abs()
                }
                _ => i64::MAX,
            }
        })
        .collect();
    // Structured variants first: strict layer lanes with the reference-like
    // colouring, several phase orders (back crossing lanes first, so the
    // pad-layer links cannot consume the channel first) and both lane-sort
    // directions. A non-strict ordering is kept last as a fallback for buses
    // whose geometry rejects the locks.
    let variants: [(bool, bool, usize); 10] = [
        (true, true, 4),
        (false, true, 4),
        (true, true, 0),
        (false, true, 0),
        (true, true, 5),
        (false, true, 5),
        (true, true, 2),
        (false, true, 2),
        (true, false, 4),
        (true, false, 0),
    ];
    let mut trial_connections = args.connections.to_vec();
    for (ascending_x, strict, order_index) in variants {
        if control.check_stop().is_some() {
            return None;
        }
        for &index in window {
            let member = members.contains(&index);
            if let (Some(connection), Some(source)) = (
                trial_connections.get_mut(index),
                args.connections.get(index),
            ) {
                connection.layer_bias = if member {
                    bus_repair_bias(source, strict)
                } else {
                    source.layer_bias
                };
                connection.lane_guide = if strict && member {
                    guides.get(index).cloned().flatten()
                } else {
                    None
                };
                connection.via_guide = if strict && member {
                    via_guides.get(index).copied().flatten()
                } else {
                    None
                };
            }
        }
        let order = dense_bus_plan_order(
            args.connections,
            window,
            members,
            ascending_x,
            DENSE_BUS_PHASE_ORDERS[order_index],
            &direct_lengths,
        );
        let mut round_maps = base_maps.clone();
        let mut round_routes: Vec<Option<RouteCopper>> = vec![None; args.connections.len()];
        let mut members_ok = true;
        // Route the bus members first. Foreign routes that already exist and
        // are still clear of the bus keep their old path; the foreign routes
        // whose old path crosses the new bus are deferred and re-routed after
        // them, so a displaced detour cannot take the corridor an existing
        // neighbouring route depends on.
        let mut deferred: Vec<usize> = Vec::new();
        for &index in &order {
            if !members.contains(&index) {
                if let Some(old) = routes.get(index).and_then(Option::as_ref)
                    && route_stays_clear(
                        args,
                        &round_routes,
                        index,
                        trial_connections[index].net,
                        old,
                    )
                {
                    round_maps.add_copper(args.board, &old.traces, &old.vias);
                    round_routes[index] = Some(old.clone());
                    continue;
                }
                deferred.push(index);
                continue;
            }
            if !route_window_connection(
                args,
                index,
                members,
                &trial_connections,
                &mut round_routes,
                &mut round_maps,
                searcher,
            ) {
                members_ok = false;
                break;
            }
        }
        if members_ok {
            for index in deferred {
                route_window_connection(
                    args,
                    index,
                    members,
                    &trial_connections,
                    &mut round_routes,
                    &mut round_maps,
                    searcher,
                );
            }
        }
        if members_ok {
            return Some((round_routes, round_maps));
        }
    }
    None
}

/// Re-plans a dense-bus group as ordered lanes when the negotiation rounds and
/// the local window repair still leave connections open.
///
/// The group is ripped up and routed on planned lane guides (pad-layer front
/// links, opposite-layer trunk links and wraps, staggered via slots) in lane
/// order with strict layer locks, trying both colourings of the crossing pair
/// and several phase orders. Foreign routes that still clear the new bus keep
/// their exact routes; the displaced ones are routed around it, and any that
/// still fail are left open and handed to a recovery pass: first a protected
/// window repair and soft-path retry that treat the committed bus links as
/// hard obstacles, then an unprotected re-negotiation that may move a bus link
/// too. A group window commits once every member of the group routed; the
/// whole repair is rolled back unless the board ends with fewer open
/// connections than before it started.
#[expect(
    clippy::too_many_lines,
    reason = "one repair keeps group planning, window selection, recovery and the regression guard together"
)]
fn repair_unrouted_dense_bus(
    args: &RipupArgs<'_>,
    maps: &mut MapSet,
    routes: &mut [Option<RouteCopper>],
    searcher: &mut Searcher,
    control: &RouteControl,
) -> bool {
    let mut groups: BTreeMap<u16, Vec<usize>> = BTreeMap::new();
    for (index, connection) in args.connections.iter().enumerate() {
        if let Some(group) = connection.bus_group
            && connection.bus_crossing
        {
            groups.entry(group).or_default().push(index);
        }
    }
    if groups.is_empty() {
        return false;
    }
    let units_per_micrometer = args.board.resolution.units_per_micrometer();
    let grid = maps.grid;
    let saved_max_steps = searcher.max_steps;
    searcher.max_steps = 0;
    // Window expansion: the bus group alone first, then the nearest foreign
    // routes that may be blocking its lanes.
    // A foreign route only has to be ripped up when its copper enters the
    // planned corridor; the ranking below already measures that, so the
    // window takes every route inside the radius instead of an arbitrary
    // nearest-N cut (a truncated list leaves the (N+1)-th crossing route
    // fixed on top of a lane and can never commit).
    // The first attempt keeps every foreign route fixed and only re-plans the
    // bus; if that cannot close, the second attempt takes every routed
    // connection into the window. The bus claims its lanes first, then the
    // rest of the board re-routes around it from a clean map: a partial
    // window leaves the corridor-adjacent foreign nets boxed in by fixed
    // copper, while a full window lets them move out of the way.
    let expansions: [(f64, usize); 2] = [(0.0, 0), (50_000.0, 512)];
    let open_before = routes.iter().filter(|route| route.is_none()).count();
    let saved_routes = routes.to_vec();
    let saved_maps = maps.clone();
    let mut repaired = false;
    let mut protected: Vec<usize> = Vec::new();
    for mut members in groups.into_values() {
        members.sort_unstable();
        if control.check_stop().is_some() {
            break;
        }
        let open_total = routes.iter().filter(|route| route.is_none()).count();
        if open_total == 0 || open_total > DENSE_BUS_REPAIR_MAX_OPEN {
            continue;
        }
        if members
            .iter()
            .all(|&index| routes.get(index).is_some_and(Option::is_some))
        {
            continue;
        }
        let via_guides = plan_dense_bus_via_guides(args, &members, &grid);
        let guides = plan_dense_bus_lane_guides(args, &members, &grid, &via_guides);
        for (radius_um, foreign_limit) in expansions {
            if control.check_stop().is_some() {
                break;
            }
            let mut window = members.clone();
            if foreign_limit > 0 {
                let radius = i64_from_f64(radius_um * units_per_micrometer);
                window.extend(ranked_foreign_for_bus(
                    args,
                    &members,
                    routes,
                    &grid,
                    &guides,
                    &via_guides,
                    radius,
                    foreign_limit,
                ));
            }
            window.sort_unstable();
            window.dedup();
            if let Some((trial_routes, trial_maps)) = try_dense_bus_window(
                args,
                &window,
                &members,
                routes,
                searcher,
                control,
                &guides,
                &via_guides,
            ) {
                for &index in &window {
                    routes[index].clone_from(&trial_routes[index]);
                }
                *maps = trial_maps;
                repaired = true;
                protected.extend(members.iter().copied());
                break;
            }
        }
    }
    if repaired {
        // Recover the foreign connections the bus window displaced. The first
        // rounds keep the committed bus members fixed: the local window repair
        // re-negotiates the failed pins' corridors and a soft path rips the
        // foreign routes it crosses, so a corridor net can claim the space it
        // needs while the shorter routes settle around it. A last unprotected
        // round lets the re-negotiation move a bus member as well.
        let direct = |index: usize| -> i64 {
            let Some(connection) = args.connections.get(index) else {
                return i64::MAX;
            };
            let cells = grid.cells();
            let center = |pin: &PinKey| -> Option<Point> {
                args.pin_states
                    .get(pin)
                    .and_then(|states| pin_center_from_states(&grid, states, cells))
            };
            let from = center(&connection.from);
            let to = match &connection.to {
                ConnectionTarget::Pin(pin) => center(pin),
                ConnectionTarget::Plane => None,
            };
            match (from, to) {
                (Some(first), Some(second)) => {
                    (first.x - second.x).abs() + (first.y - second.y).abs()
                }
                _ => i64::MAX,
            }
        };
        let mut ripups = 0_u32;
        for _ in 0..6 {
            let open_before_recovery = routes.iter().filter(|route| route.is_none()).count();
            if open_before_recovery == 0 {
                break;
            }
            repair_unrouted_window(
                args, maps, routes, searcher, control, &protected, 2_000.0, 8,
            );
            for _ in 0..3 {
                let mut failed: Vec<usize> = routes
                    .iter()
                    .enumerate()
                    .filter_map(|(index, route)| route.is_none().then_some(index))
                    .filter(|index| !protected.contains(index))
                    .collect();
                failed.sort_by_key(|&index| (std::cmp::Reverse(direct(index)), index));
                if failed.is_empty() {
                    break;
                }
                let mut progress = false;
                for index in failed {
                    if control.check_stop().is_some() {
                        break;
                    }
                    if routes.get(index).is_some_and(Option::is_some) {
                        continue;
                    }
                    if soft_retry_protected(
                        args,
                        index,
                        routes,
                        maps,
                        searcher,
                        &mut ripups,
                        &protected,
                        false,
                    ) {
                        progress = true;
                    }
                }
                if !progress {
                    break;
                }
            }
            let open_now = routes.iter().filter(|route| route.is_none()).count();
            if open_now >= open_before_recovery {
                break;
            }
        }
        // Last resort: allow the re-negotiation to move committed bus members
        // too. The regression guard below still decides whether the result
        // commits, so this only runs when it can improve the routed count.
        for _ in 0..2 {
            let open = routes.iter().filter(|route| route.is_none()).count();
            if open == 0 {
                break;
            }
            repair_unrouted_window(args, maps, routes, searcher, control, &[], 2_000.0, 8);
            let mut ripups = 0_u32;
            for _ in 0..2 {
                let failed: Vec<usize> = routes
                    .iter()
                    .enumerate()
                    .filter_map(|(index, route)| route.is_none().then_some(index))
                    .collect();
                if failed.is_empty() {
                    break;
                }
                let mut progress = false;
                for index in failed {
                    if control.check_stop().is_some() {
                        break;
                    }
                    if routes.get(index).is_some_and(Option::is_some) {
                        continue;
                    }
                    if soft_retry(args, index, routes, maps, searcher, &mut ripups, false) {
                        progress = true;
                    }
                }
                if !progress {
                    break;
                }
            }
            let open_now = routes.iter().filter(|route| route.is_none()).count();
            if open_now >= open {
                break;
            }
        }
        // Never regress the routed count: the window is only worth it when the
        // board ends with fewer open connections than before the repair.
        let open_after = routes.iter().filter(|route| route.is_none()).count();
        if open_after >= open_before {
            routes.clone_from_slice(&saved_routes);
            *maps = saved_maps;
            repaired = false;
        }
    }
    searcher.max_steps = saved_max_steps;
    repaired
}

/// Largest distinct-net optimizer batch evaluated against one map snapshot.
///
/// The sequential optimizer routes every candidate against the maps settled by
/// the candidates before it, so evaluating a large batch against one stale
/// snapshot can change which improvements win. Capping the batch at four kept
/// the sampled D2/D3-A/D3-B/D3-C outputs identical to the sequential pass (or
/// strictly lower weighted cost), while batches of eight or more changed
/// accepted via/wirelength outcomes on hard D3-C boards. Normal and no-via
/// variants still run as separate pool tasks, so four candidates can use up to
/// eight searches at once.
const OPTIMIZER_BATCH_CANDIDATES: usize = 4;

struct OptimizerContext<'a> {
    board: &'a Board,
    options: &'a RouterOptions,
    connections: &'a [Connection],
    net_connections: &'a [Vec<usize>],
    direct_lengths: &'a [Option<i64>],
    pin_states: &'a HashMap<PinKey, Vec<usize>>,
    planes_by_net: &'a HashMap<usize, Vec<usize>>,
    via_links: &'a [ViaLinks],
    pitch: i64,
    extra_traces: &'a [Trace],
    extra_vias: &'a [Via],
    workers: Option<&'a ParallelWorkers>,
    control: &'a RouteControl,
}

impl OptimizerContext<'_> {
    fn route_env<'b>(&'b self, maps: &'b MapSet, via_links: &'b [ViaLinks]) -> RouteEnv<'b> {
        RouteEnv {
            board: self.board,
            maps,
            via_links,
            pin_states: self.pin_states,
            planes_by_net: self.planes_by_net,
            connections: self.connections,
            net_connections: self.net_connections,
            history: &[],
            max_steps: self.options.max_steps,
            via_cost: self.options.via_cost,
            foreign_penalty: self.options.foreign_net_penalty,
            present_weight: self.options.soft_present_weight(),
            reachability_budget: self.options.reachability_budget_cells,
            angle_restriction: self.options.angle_restriction,
            coarse_guidance: false,
            copper_attach: self.options.copper_attach_active(),
        }
    }

    /// Selects the connections the sequential optimizer would consider in one
    /// pass: those with vias or over the detour threshold. Only the route at a
    /// candidate's own index can change while it is processed, so this set
    /// stays fixed for the whole pass and can be prefetched before batching.
    fn pass_candidates(&self, routes: &[Option<RouteCopper>]) -> Vec<usize> {
        let mut candidates = Vec::new();
        for (index, route) in routes.iter().enumerate() {
            let Some(current) = route.as_ref() else {
                continue;
            };
            // A route that owns copper-attached branches cannot move: it would
            // strand them. This is re-checked at acceptance because a child can
            // attach to a parent midway through a pass.
            if route_has_copper_dependents(routes, index) {
                continue;
            }
            let has_vias = !current.vias.is_empty();
            let too_long = self
                .direct_lengths
                .get(index)
                .copied()
                .flatten()
                .is_some_and(|direct| {
                    route_exceeds_detour_threshold(
                        route_length(current),
                        direct,
                        self.options.optimizer_detour_threshold_percent,
                    )
                });
            if has_vias || too_long {
                candidates.push(index);
            }
        }
        candidates
    }

    /// Accepts one evaluated candidate against the evolving maps and routes.
    /// A batch candidate may conflict with an earlier accepted improvement from
    /// the same batch because it was searched against the batch-start map
    /// snapshot; when that happens the candidate is deterministically retried
    /// sequentially against the settled maps and route view (or skipped when
    /// the retry still conflicts or does not improve), matching a sequential
    /// pass as closely as possible.
    #[expect(
        clippy::too_many_arguments,
        reason = "one candidate acceptance threads the evolving maps, routes, searcher and summary"
    )]
    fn try_accept_optimizer_candidate(
        &self,
        index: usize,
        candidate: Option<RouteCopper>,
        maps: &mut MapSet,
        routes: &mut [Option<RouteCopper>],
        searcher: &mut Searcher,
        summary: &mut OptimizerSummary,
        via_penalty: i64,
        retry_on_conflict: bool,
    ) -> bool {
        let Some(current) = routes.get(index).and_then(Option::as_ref).cloned() else {
            return false;
        };
        // A route with a copper-attached dependent may have acquired it after
        // the candidate list was built; moving it now would strand the child.
        if route_has_copper_dependents(routes, index) {
            return false;
        }
        let Some(mut candidate) = candidate else {
            return false;
        };
        let current_cost = route_cost(&current, via_penalty);
        if route_cost(&candidate, via_penalty) >= current_cost {
            return false;
        }
        let Some(connection) = self.connections.get(index) else {
            return false;
        };
        if route_conflicts(self.board, maps, connection.net, &candidate) {
            if !retry_on_conflict {
                return false;
            }
            let has_vias = !current.vias.is_empty();
            let retried = {
                let env = self.route_env(maps, self.via_links);
                optimizer_route_candidate(
                    &env,
                    searcher,
                    index,
                    connection,
                    has_vias,
                    routes,
                    via_penalty,
                    self.options.optimizer_no_via_retry,
                )
            };
            let Some(retried) = retried else {
                return false;
            };
            if route_cost(&retried, via_penalty) >= current_cost
                || route_conflicts(self.board, maps, connection.net, &retried)
            {
                return false;
            }
            candidate = retried;
        }
        summary.vias_saved = summary
            .vias_saved
            .saturating_add(current.vias.len().saturating_sub(candidate.vias.len()));
        maps.add_copper(self.board, &candidate.traces, &candidate.vias);
        routes[index] = Some(candidate);
        debug_assert_copper_dependencies(self.board, &maps.grid, routes);
        summary.improved += 1;
        true
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one optimizer loop keeps route improvement and map rebuild in order"
    )]
    fn optimize(
        &self,
        routes: &mut [Option<RouteCopper>],
        searcher: &mut Searcher,
        mut initial_maps: Option<MapSet>,
    ) -> (OptimizerSummary, Option<MapSet>, Option<RouteStatus>) {
        let via_penalty = self
            .pitch
            .saturating_mul(i64::from(self.options.optimizer_via_penalty_pitches));
        let mut summary = OptimizerSummary::default();
        summary.cost_before = total_route_cost(routes, via_penalty);
        summary.cost_after = summary.cost_before;
        let mut final_maps = None;
        let mut stop = None;
        let threads = self.workers.map_or(1, |workers| workers.threads);
        for pass in 0..self.options.optimizer_passes.max(1) {
            if let Some(reason) = self.control.check_stop() {
                stop = Some(reason);
                break;
            }
            let before = total_route_cost(routes, via_penalty);
            let mut maps = if let Some(maps) = initial_maps.take() {
                maps
            } else {
                let mut maps = build_maps(
                    self.board,
                    &self.options.map,
                    self.workers,
                    &self.options.dfm,
                );
                summary.gpu_maps = summary.gpu_maps.saturating_add(maps.gpu_maps);
                maps.add_copper(self.board, self.extra_traces, self.extra_vias);
                for route in routes.iter().flatten() {
                    maps.add_copper(self.board, &route.traces, &route.vias);
                }
                maps
            };
            if let Some(reason) = self.control.check_stop() {
                final_maps = Some(maps);
                stop = Some(reason);
                break;
            }
            let mut pass_improved = 0_usize;
            let candidates = self.pass_candidates(routes);
            if let Some(reason) = self.control.check_stop() {
                stop = Some(reason);
            } else if let Some(workers) = self.workers
                && threads > 1
            {
                // Distinct-net batches keep same-net attach sources stable
                // within a batch; each batch is evaluated against the maps and
                // routes settled by the previous batch.
                let mut remaining = candidates;
                while !remaining.is_empty() {
                    if let Some(reason) = self.control.check_stop() {
                        stop = Some(reason);
                        break;
                    }
                    let batch = next_distinct_batch(
                        &mut remaining,
                        self.connections,
                        threads.min(OPTIMIZER_BATCH_CANDIDATES),
                    );
                    summary.candidates = summary.candidates.saturating_add(batch.len());
                    let results = {
                        let env = self.route_env(&maps, self.via_links);
                        optimizer_parallel_batch(
                            &env,
                            self.connections,
                            &batch,
                            routes,
                            self.options.optimizer_no_via_retry,
                            via_penalty,
                            workers,
                        )
                    };
                    for result in results {
                        searcher.nodes = searcher.nodes.saturating_add(result.nodes);
                        if let Some(reason) = self.control.check_stop() {
                            stop = Some(reason);
                            break;
                        }
                        if self.try_accept_optimizer_candidate(
                            result.index,
                            result.candidate,
                            &mut maps,
                            routes,
                            searcher,
                            &mut summary,
                            via_penalty,
                            true,
                        ) {
                            pass_improved += 1;
                        }
                        if let Some(reason) = self.control.check_stop() {
                            stop = Some(reason);
                            break;
                        }
                    }
                    if stop.is_some() {
                        break;
                    }
                }
            } else {
                for index in candidates {
                    if let Some(reason) = self.control.check_stop() {
                        stop = Some(reason);
                        break;
                    }
                    summary.candidates = summary.candidates.saturating_add(1);
                    let has_vias = routes
                        .get(index)
                        .and_then(Option::as_ref)
                        .is_some_and(|route| !route.vias.is_empty());
                    let candidate = {
                        let env = self.route_env(&maps, self.via_links);
                        optimizer_route_candidate(
                            &env,
                            searcher,
                            index,
                            &self.connections[index],
                            has_vias,
                            routes,
                            via_penalty,
                            self.options.optimizer_no_via_retry,
                        )
                    };
                    if self.try_accept_optimizer_candidate(
                        index,
                        candidate,
                        &mut maps,
                        routes,
                        searcher,
                        &mut summary,
                        via_penalty,
                        false,
                    ) {
                        pass_improved += 1;
                    }
                    if let Some(reason) = self.control.check_stop() {
                        stop = Some(reason);
                        break;
                    }
                }
            }
            let after = total_route_cost(routes, via_penalty);
            summary.cost_after = after;
            final_maps = Some(maps);
            if stop.is_some() {
                break;
            }
            self.control.report(
                RoutePhase::Optimizer,
                None,
                Some(pass.saturating_add(1)),
                None,
                Some(routes.iter().filter(|route| route.is_some()).count()),
                Some(routes.iter().filter(|route| route.is_some()).count()),
                Some(self.connections.len()),
            );
            if pass_improved == 0 {
                break;
            }
            if before > 0 {
                let improvement = f64_from_i64(before - after) * 100.0 / f64_from_i64(before);
                if improvement < self.options.optimizer_improvement_threshold_pct {
                    break;
                }
            }
        }
        (summary, final_maps, stop)
    }
}

fn octilinear_style_cleanup(
    board: &Board,
    routes: &mut [Option<RouteCopper>],
    maps: Option<&mut MapSet>,
    control: &RouteControl,
    max_iterations: u32,
    angle_restriction: AngleRestriction,
) -> (usize, Option<RouteStatus>) {
    let Some(maps) = maps else {
        return (0, None);
    };
    let mut changed = 0_usize;
    let mut stop = None;
    // A route that owns copper-attached branches is not rewritten: its child
    // starts on the parent trace, and while simplification preserves endpoints
    // a parent shortcut could bypass the child's join point. Leaf traces keep
    // their endpoints fixed, so simplifying them cannot detach them.
    let copper_parents: BTreeSet<usize> = routes
        .iter()
        .flatten()
        .filter_map(|route| route.copper_dep.map(|dependency| dependency.owner))
        .collect();
    for (index, route) in routes.iter_mut().enumerate() {
        let Some(route) = route.as_mut() else {
            continue;
        };
        if copper_parents.contains(&index) {
            continue;
        }
        if control.hard_cancelled() {
            stop = Some(RouteStatus::Cancelled);
            break;
        }
        for trace in &mut route.traces {
            let Some(net) = board.nets.get(trace.net) else {
                continue;
            };
            let map = maps.for_class(net.class);
            let mut points = trace.points.clone();
            for _ in 0..max_iterations {
                let simplified = match angle_restriction {
                    AngleRestriction::NinetyDegree => simplify_path_axis_aligned(
                        points.clone(),
                        &maps.grid,
                        map,
                        trace.layer,
                        trace.net,
                    ),
                    AngleRestriction::AnyAngle | AngleRestriction::FortyFiveDegree => {
                        simplify_path_octilinear(
                            points.clone(),
                            &maps.grid,
                            map,
                            trace.layer,
                            trace.net,
                        )
                    }
                };
                if simplified == points {
                    break;
                }
                points = simplified;
            }
            if points != trace.points {
                changed += 1;
                trace.points = points;
                let updated = trace.clone();
                maps.add_copper(board, std::slice::from_ref(&updated), &[]);
            }
        }
    }
    debug_assert_copper_dependencies(board, &maps.grid, routes);
    (changed, stop)
}

fn route_length(route: &RouteCopper) -> i64 {
    route
        .traces
        .iter()
        .map(|trace| polyline_length(&trace.points))
        .fold(0_i64, i64::saturating_add)
}

fn polyline_length(points: &[Point]) -> i64 {
    points
        .windows(2)
        .filter_map(|pair| {
            let [first, second] = pair else {
                return None;
            };
            Some(
                (first.x - second.x)
                    .abs()
                    .saturating_add((first.y - second.y).abs()),
            )
        })
        .fold(0_i64, i64::saturating_add)
}

fn route_cost(route: &RouteCopper, via_penalty: i64) -> i64 {
    let vias = i64::try_from(route.vias.len()).unwrap_or(0);
    route_length(route).saturating_add(vias.saturating_mul(via_penalty))
}

/// Weighted cost of a completed route result: total Manhattan trace length
/// plus the via count times `via_penalty`.
pub(crate) fn result_route_cost(traces: &[Trace], vias: &[Via], via_penalty: i64) -> i64 {
    let length = traces
        .iter()
        .map(|trace| polyline_length(&trace.points))
        .fold(0_i64, i64::saturating_add);
    let via_count = i64::try_from(vias.len()).unwrap_or(i64::MAX);
    length.saturating_add(via_count.saturating_mul(via_penalty))
}

fn total_route_cost(routes: &[Option<RouteCopper>], via_penalty: i64) -> i64 {
    routes
        .iter()
        .flatten()
        .map(|route| route_cost(route, via_penalty))
        .fold(0_i64, i64::saturating_add)
}

fn route_exceeds_detour_threshold(length: i64, direct: i64, percent: f64) -> bool {
    let limit = f64_from_i64(direct) * (1.0 + percent / 100.0);
    f64_from_i64(length) > limit
}

fn route_state_hash(routes: &[Option<RouteCopper>], pending: &[usize]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mix = |state: &mut u64, value: u64| {
        *state ^= value;
        *state = state.wrapping_mul(0x0000_0100_0000_01b3);
    };
    let mix_i64 = |state: &mut u64, value: i64| {
        mix(state, u64::from_ne_bytes(value.to_ne_bytes()));
    };
    for (index, route) in routes.iter().enumerate() {
        mix(&mut hash, u64::try_from(index).unwrap_or(u64::MAX));
        let Some(route) = route else {
            mix(&mut hash, 0);
            continue;
        };
        mix(&mut hash, 1);
        mix(
            &mut hash,
            u64::try_from(route.traces.len()).unwrap_or(u64::MAX),
        );
        for trace in &route.traces {
            mix(&mut hash, u64::try_from(trace.net).unwrap_or(u64::MAX));
            mix(&mut hash, u64::try_from(trace.layer).unwrap_or(u64::MAX));
            mix_i64(&mut hash, trace.width);
            mix(
                &mut hash,
                u64::try_from(trace.points.len()).unwrap_or(u64::MAX),
            );
            for point in &trace.points {
                mix_i64(&mut hash, point.x);
                mix_i64(&mut hash, point.y);
            }
        }
        mix(
            &mut hash,
            u64::try_from(route.vias.len()).unwrap_or(u64::MAX),
        );
        for via in &route.vias {
            mix(&mut hash, u64::try_from(via.net).unwrap_or(u64::MAX));
            mix(&mut hash, u64::try_from(via.def).unwrap_or(u64::MAX));
            mix_i64(&mut hash, via.center.x);
            mix_i64(&mut hash, via.center.y);
        }
        match route.copper_dep {
            Some(dependency) => {
                mix(&mut hash, 1);
                mix(
                    &mut hash,
                    u64::try_from(dependency.owner).unwrap_or(u64::MAX),
                );
                mix(
                    &mut hash,
                    u64::try_from(dependency.cell).unwrap_or(u64::MAX),
                );
            }
            None => mix(&mut hash, 0),
        }
    }
    mix(&mut hash, u64::MAX);
    mix(&mut hash, u64::try_from(pending.len()).unwrap_or(u64::MAX));
    for &index in pending {
        mix(&mut hash, u64::try_from(index).unwrap_or(u64::MAX));
    }
    hash
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RouteCopper {
    traces: Vec<Trace>,
    vias: Vec<Via>,
    /// Pin that physically anchors this route in its net's connected component
    /// when it is not the declared `from`: either the pad that actually started
    /// the path, or the endpoint pin of the route whose copper the path joined.
    /// `None` means the declared `from` is the anchor.
    attach_source: Option<PinKey>,
    /// Copper dependency of a mid-trace attach: the owning committed route and
    /// the grid state on that route's copper where this route starts. `None`
    /// for pad-started routes.
    copper_dep: Option<CopperDependency>,
}

/// One route's mid-trace attachment to another committed route's copper.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CopperDependency {
    /// Index of the committed route whose copper this route starts on.
    owner: usize,
    /// Linear grid state `(layer, cell)` where the route joins the owner.
    cell: usize,
}

/// Builds the lightweight connection views consumed by the coarse planner.
fn coarse_connection_views(connections: &[Connection]) -> Vec<crate::gcell::GcellConnectionView> {
    connections
        .iter()
        .map(|connection| crate::gcell::GcellConnectionView {
            net: connection.net,
            from: connection.from.clone(),
            to: match &connection.to {
                ConnectionTarget::Pin(pin) => crate::gcell::GcellTarget::Pin(pin.clone()),
                ConnectionTarget::Plane => crate::gcell::GcellTarget::Plane,
            },
            bus: connection.bus_group.is_some() || connection.layer_bias != LayerBias::None,
            bus_crossing: connection.bus_crossing,
        })
        .collect()
}

/// Shared structural G-Cell gate for the router and portfolio auto policy.
///
/// The portfolio auto policy calls this before launching the gcell variant;
/// G-Cell calls the same predicate internally as defense in depth.
#[allow(dead_code)]
///
/// `fine_cells` is the fine obstacle-map grid area, `connections` the route
/// connection count and `bus_crossing_links` the number of links crossing a
/// dense component bus. Returns the skip reason when G-Cell would not plan.
#[must_use]
pub(crate) fn gcell_auto_gate(
    fine_cells: usize,
    connections: usize,
    bus_crossing_links: usize,
    options: &RouterOptions,
) -> Option<&'static str> {
    crate::gcell::gate_reason(
        u64::try_from(fine_cells).unwrap_or(u64::MAX),
        connections,
        bus_crossing_links,
        &options.gcell,
    )
}

fn build_connections(
    board: &Board,
    pin_pads: &HashMap<PinKey, Vec<usize>>,
    options: &RouterOptions,
) -> Vec<Connection> {
    let ignore_classes = &options.ignore_net_classes;
    let routing_intent = &options.routing_intent;
    let mut result = Vec::new();
    for (net_index, net) in board.nets.iter().enumerate() {
        let class_name = board
            .classes
            .get(net.class)
            .map_or("", |class| class.name.as_str());
        if ignore_classes
            .iter()
            .any(|name| name.eq_ignore_ascii_case(class_name))
        {
            continue;
        }
        if routing_intent.is_do_not_route(net.name.as_str()) {
            continue;
        }
        let mut pins: Vec<PinKey> = net
            .pins
            .iter()
            .filter(|pin| has_pads(pin_pads, pin))
            .cloned()
            .collect();
        for (from, to) in &net.fromto {
            pins.push(from.clone());
            pins.push(to.clone());
        }
        pins.retain(|pin| has_pads(pin_pads, pin));
        pins.sort();
        pins.dedup();
        if pins.is_empty() {
            continue;
        }
        let analysis = analyze_net(board, net_index);
        if analysis.has_planes() {
            result.extend(plane_connections(net_index, &analysis, pins));
            continue;
        }
        if pins.len() < 2 {
            continue;
        }
        if !net.fromto.is_empty() {
            result.extend(fromto_connections(net_index, net, pin_pads, &analysis));
            continue;
        }
        result.extend(mst_connections(board, net_index, pin_pads, &analysis, pins));
    }
    assign_bus_layer_biases(board, &mut result);
    result
}

/// Groups connection indices by net in ascending index order. The multi-source
/// attach lookup walks only the same-net connections, so it stays linear in the
/// net's pin count instead of scanning every routed connection.
fn connection_indices_by_net(connections: &[Connection], nets: usize) -> Vec<Vec<usize>> {
    let mut result = vec![Vec::new(); nets];
    for (index, connection) in connections.iter().enumerate() {
        if let Some(entry) = result.get_mut(connection.net) {
            entry.push(index);
        }
    }
    result
}

fn build_pin_states(
    board: &Board,
    pin_pads: &HashMap<PinKey, Vec<usize>>,
    grid: crate::grid::Grid,
    connections: &[Connection],
) -> HashMap<PinKey, Vec<usize>> {
    let mut pin_states = HashMap::new();
    for connection in connections {
        pin_states
            .entry(connection.from.clone())
            .or_insert_with(|| pin_cells(board, pin_pads, grid, &connection.from));
        if let ConnectionTarget::Pin(pin) = &connection.to {
            pin_states
                .entry(pin.clone())
                .or_insert_with(|| pin_cells(board, pin_pads, grid, pin));
        }
    }
    pin_states
}

/// Builds the pin-escape preflight summary using the same obstacle maps and
/// passable-pin filter as routing.
///
/// This is used by `inspect`/`layout_profile`/`review` to explain connections
/// that cannot start or end at the current class rules. It does not route and
/// does not change any default policy.
#[must_use]
pub(crate) fn pin_escape_summary(board: &Board, options: &RouterOptions) -> PinEscapeSummary {
    let pin_pads = board.pin_pads();
    let connections = build_connections(board, &pin_pads, options);
    let (grid, _) = build_grid_with_reason(board, &options.map);
    let units_per_um = board.resolution.units_per_micrometer();
    let grid_pitch_um = if units_per_um.is_finite() && units_per_um > 0.0 {
        f64_from_i64(grid.pitch) / units_per_um
    } else {
        0.0
    };
    let mut summary = PinEscapeSummary {
        grid_pitch_um,
        grid_width: grid.width,
        grid_height: grid.height,
        connections: connections.len(),
        ..PinEscapeSummary::default()
    };
    let escape_width_um = options
        .pad_escape_width
        .filter(|width| *width > 0)
        .map(|width| {
            if units_per_um.is_finite() && units_per_um > 0.0 {
                f64_from_i64(width) / units_per_um
            } else {
                0.0
            }
        });
    if connections.is_empty() {
        if let Some(width_um) = escape_width_um {
            summary.pad_escape = Some(PinEscapePadEscape {
                width_um,
                connections: 0,
                reachable_connections: 0,
                unreachable_connections: 0,
                unreachable_pins: 0,
                recoverable_connections: 0,
                by_class: Vec::new(),
            });
        }
        return summary;
    }
    let maps = build_maps(board, &options.map, None, &options.dfm);
    let pin_states = build_pin_states(board, &pin_pads, grid, &connections);
    fill_pin_escape_summary(&mut summary, board, &connections, &pin_states, &maps, &grid);
    if let (Some(escape_width), Some(width_um)) = (options.pad_escape_width, escape_width_um)
        && escape_width > 0
    {
        let mut escape_board = board.clone();
        escape_board.default_width = escape_board.default_width.min(escape_width).max(1);
        let mut changed = false;
        for class in &mut escape_board.classes {
            let target = class.width.min(escape_width).max(1);
            if target < class.width {
                class.width = target;
                changed = true;
            }
        }
        let preview = if changed {
            let escape_maps = build_maps(&escape_board, &options.map, None, &options.dfm);
            let mut preview = PinEscapeSummary {
                grid_pitch_um,
                grid_width: grid.width,
                grid_height: grid.height,
                connections: connections.len(),
                ..PinEscapeSummary::default()
            };
            fill_pin_escape_summary(
                &mut preview,
                &escape_board,
                &connections,
                &pin_states,
                &escape_maps,
                &grid,
            );
            preview
        } else {
            summary.clone()
        };
        summary.pad_escape = Some(PinEscapePadEscape {
            width_um,
            connections: preview.connections,
            reachable_connections: preview.reachable_connections,
            unreachable_connections: preview.unreachable_connections,
            unreachable_pins: preview.unreachable_pins,
            recoverable_connections: summary
                .unreachable_connections
                .saturating_sub(preview.unreachable_connections),
            by_class: preview.by_class,
        });
    }
    summary
}

fn pin_escape_summary_from_maps(
    board: &Board,
    connections: &[Connection],
    pin_states: &HashMap<PinKey, Vec<usize>>,
    maps: &MapSet,
    grid: crate::grid::Grid,
) -> PinEscapeSummary {
    let units_per_um = board.resolution.units_per_micrometer();
    let grid_pitch_um = if units_per_um.is_finite() && units_per_um > 0.0 {
        f64_from_i64(grid.pitch) / units_per_um
    } else {
        0.0
    };
    let mut summary = PinEscapeSummary {
        grid_pitch_um,
        grid_width: grid.width,
        grid_height: grid.height,
        connections: connections.len(),
        ..PinEscapeSummary::default()
    };
    fill_pin_escape_summary(&mut summary, board, connections, pin_states, maps, &grid);
    summary
}

#[expect(
    clippy::too_many_lines,
    reason = "the pin-escape preflight aggregates per-class, per-component and per-connection failures in one pass"
)]
fn fill_pin_escape_summary(
    summary: &mut PinEscapeSummary,
    board: &Board,
    connections: &[Connection],
    pin_states: &HashMap<PinKey, Vec<usize>>,
    maps: &MapSet,
    grid: &crate::grid::Grid,
) {
    const EXAMPLE_LIMIT: usize = 16;
    const COMPONENT_LIMIT: usize = 16;
    let mut by_class: BTreeMap<String, PinEscapeClass> = BTreeMap::new();
    let mut components: BTreeMap<String, usize> = BTreeMap::new();
    let mut unreachable_pins: BTreeSet<PinKey> = BTreeSet::new();
    let mut unreachable_connections = 0_usize;
    let mut reachable_connections = 0_usize;
    let mut unreachable_sources = 0_usize;
    let mut unreachable_targets = 0_usize;
    let mut unreachable_both = 0_usize;
    let mut examples = Vec::new();
    for connection in connections {
        let Some(net) = board.nets.get(connection.net) else {
            continue;
        };
        let class_name = board
            .classes
            .get(net.class)
            .map_or("default", |class| class.name.as_str());
        let map = maps.for_class(net.class);
        let source_states = pin_states
            .get(&connection.from)
            .map_or(&[][..], Vec::as_slice);
        let source_ok = !passable_pin_states(map, grid, connection.net, source_states).is_empty();
        let (target_ok, target_pin) = match &connection.to {
            ConnectionTarget::Pin(pin) => {
                let states = pin_states.get(pin).map_or(&[][..], Vec::as_slice);
                (
                    !passable_pin_states(map, grid, connection.net, states).is_empty(),
                    Some(pin),
                )
            }
            ConnectionTarget::Plane => (true, None),
        };
        let entry = by_class
            .entry(class_name.to_string())
            .or_insert_with(|| PinEscapeClass {
                class: class_name.to_string(),
                connections: 0,
                reachable: 0,
                unreachable: 0,
            });
        entry.connections += 1;
        if source_ok && target_ok {
            entry.reachable += 1;
            reachable_connections += 1;
            continue;
        }
        entry.unreachable += 1;
        unreachable_connections += 1;
        let source_bad = !source_ok;
        let target_bad = target_pin.is_some() && !target_ok;
        if source_bad {
            unreachable_sources += 1;
            *components
                .entry(connection.from.component.clone())
                .or_default() += 1;
            unreachable_pins.insert(connection.from.clone());
        }
        if let Some(pin) = target_pin
            && target_bad
        {
            unreachable_targets += 1;
            *components.entry(pin.component.clone()).or_default() += 1;
            unreachable_pins.insert(pin.clone());
        }
        if source_bad && target_bad {
            unreachable_both += 1;
        }
        if examples.len() < EXAMPLE_LIMIT {
            let reason = match (source_bad, target_bad) {
                (true, true) => "both_endpoints_no_passable_pin_cell",
                (true, false) => "source_no_passable_pin_cell",
                (false, true) => "target_no_passable_pin_cell",
                (false, false) => "unreachable",
            };
            examples.push(PinEscapeExample {
                net: net.name.clone(),
                class: class_name.to_string(),
                from: format!("{}-{}", connection.from.component, connection.from.pin),
                to: match &connection.to {
                    ConnectionTarget::Pin(pin) => format!("{}-{}", pin.component, pin.pin),
                    ConnectionTarget::Plane => "plane".to_string(),
                },
                reason,
            });
        }
    }
    let mut top_components: Vec<PinEscapeComponent> = components
        .into_iter()
        .map(|(component, unreachable_endpoints)| PinEscapeComponent {
            component,
            unreachable_endpoints,
        })
        .collect();
    top_components.sort_by(|first, second| {
        second
            .unreachable_endpoints
            .cmp(&first.unreachable_endpoints)
            .then_with(|| first.component.cmp(&second.component))
    });
    top_components.truncate(COMPONENT_LIMIT);
    summary.reachable_connections = reachable_connections;
    summary.unreachable_connections = unreachable_connections;
    summary.unreachable_sources = unreachable_sources;
    summary.unreachable_targets = unreachable_targets;
    summary.unreachable_both = unreachable_both;
    summary.unreachable_pins = unreachable_pins.len();
    summary.unreachable_pin_refs = unreachable_pins
        .iter()
        .map(|pin| format!("{}-{}", pin.component, pin.pin))
        .collect();
    summary.unreachable_pin_refs.sort();
    summary.by_class = by_class.into_values().collect();
    summary.top_components = top_components;
    summary.examples = examples;
}

fn plane_connections(
    net_index: usize,
    analysis: &crate::connectivity::NetAnalysis,
    pins: Vec<PinKey>,
) -> Vec<Connection> {
    let mut groups: BTreeMap<usize, Vec<PinKey>> = BTreeMap::new();
    for pin in pins {
        if let Some(root) = analysis.root(&pin) {
            groups.entry(root).or_default().push(pin);
        }
    }
    let mut result = Vec::new();
    for (root, group) in groups {
        if analysis.is_plane_root(root) {
            continue;
        }
        if let Some(from) = group.into_iter().next() {
            result.push(Connection {
                net: net_index,
                from,
                to: ConnectionTarget::Plane,
                layer_bias: LayerBias::None,
                bus_group: None,
                bus_lane: 0,
                bus_wrap: false,
                bus_crossing: false,
                lane_guide: None,
                via_guide: None,
                coarse_guide: None,
                trace_width: None,
                pair_link: None,
            });
        }
    }
    result
}

fn fromto_connections(
    net_index: usize,
    net: &crate::model::Net,
    pin_pads: &HashMap<PinKey, Vec<usize>>,
    analysis: &crate::connectivity::NetAnalysis,
) -> Vec<Connection> {
    let mut result = Vec::new();
    for (from, to) in &net.fromto {
        if !has_pads(pin_pads, from) || !has_pads(pin_pads, to) {
            continue;
        }
        let already_connected = match (analysis.root(from), analysis.root(to)) {
            (Some(first), Some(second)) => first == second,
            _ => false,
        };
        if !already_connected {
            result.push(Connection {
                net: net_index,
                from: from.clone(),
                to: ConnectionTarget::Pin(to.clone()),
                layer_bias: LayerBias::None,
                bus_group: None,
                bus_lane: 0,
                bus_wrap: false,
                bus_crossing: false,
                lane_guide: None,
                via_guide: None,
                coarse_guide: None,
                trace_width: None,
                pair_link: None,
            });
        }
    }
    result
}

fn mst_connections(
    board: &Board,
    net_index: usize,
    pin_pads: &HashMap<PinKey, Vec<usize>>,
    analysis: &crate::connectivity::NetAnalysis,
    pins: Vec<PinKey>,
) -> Vec<Connection> {
    let mut groups: BTreeMap<usize, Vec<PinKey>> = BTreeMap::new();
    for pin in pins {
        if let Some(root) = analysis.root(&pin) {
            groups.entry(root).or_default().push(pin);
        }
    }
    let representatives: Vec<PinKey> = groups
        .into_values()
        .filter_map(|group| group.into_iter().next())
        .collect();
    if representatives.len() < 2 {
        return Vec::new();
    }
    let centers: Vec<Option<Point>> = representatives
        .iter()
        .map(|pin| pin_center(board, pin_pads, pin))
        .collect();
    let mut result = Vec::new();
    let mut in_tree = vec![false; representatives.len()];
    in_tree[0] = true;
    for _ in 1..representatives.len() {
        let mut best: Option<(usize, usize, i128)> = None;
        for (from_index, from_center) in centers.iter().enumerate() {
            if in_tree[from_index] {
                continue;
            }
            let Some(from_center) = from_center else {
                continue;
            };
            for (to_index, to_center) in centers.iter().enumerate() {
                if !in_tree[to_index] {
                    continue;
                }
                let Some(to_center) = to_center else {
                    continue;
                };
                let distance = from_center.distance_sq(*to_center);
                if best.is_none_or(|(_, _, current)| distance < current) {
                    best = Some((from_index, to_index, distance));
                }
            }
        }
        let Some((from_index, to_index, _)) = best else {
            break;
        };
        in_tree[from_index] = true;
        result.push(Connection {
            net: net_index,
            from: representatives[to_index].clone(),
            to: ConnectionTarget::Pin(representatives[from_index].clone()),
            layer_bias: LayerBias::None,
            bus_group: None,
            bus_lane: 0,
            bus_wrap: false,
            bus_crossing: false,
            lane_guide: None,
            via_guide: None,
            coarse_guide: None,
            trace_width: None,
            pair_link: None,
        });
    }
    result
}

fn has_pads(pin_pads: &HashMap<PinKey, Vec<usize>>, pin: &PinKey) -> bool {
    pin_pads.get(pin).is_some_and(|pads| !pads.is_empty())
}

fn pin_center(
    board: &Board,
    pin_pads: &HashMap<PinKey, Vec<usize>>,
    pin: &PinKey,
) -> Option<Point> {
    let pad_index = pin_pads.get(pin)?.first()?;
    Some(board.pads.get(*pad_index)?.shape.report_center())
}

/// One residual connection in the router's connection model, with endpoint
/// centers for read-only layout analysis.
#[derive(Debug, Clone)]
pub(crate) struct ConnectionSummary {
    /// Net index.
    pub net: usize,
    /// Source pin.
    pub from: PinKey,
    /// Destination pin; `None` when the connection targets a plane.
    pub to: Option<PinKey>,
    /// Center of the source pin's first pad, when the pin has a placed pad.
    pub from_center: Option<Point>,
    /// Center of the destination pin's first pad; `None` for plane targets.
    pub to_center: Option<Point>,
}

/// Returns the residual connections of `board` using the same connection model
/// as routing: existing copper and planes are honored, `fromto` pairs are
/// preserved and multi-pin nets use a minimum spanning tree over copper
/// groups. `options.ignore_net_classes` matches net class names
/// case-insensitively, and `options.routing_intent` removes pour-deferred and
/// fixed-obstacle nets from the targets.
#[must_use]
pub(crate) fn connection_summaries(
    board: &Board,
    options: &RouterOptions,
) -> Vec<ConnectionSummary> {
    let pin_pads = board.pin_pads();
    build_connections(board, &pin_pads, options)
        .into_iter()
        .map(|connection| {
            let from_center = pin_center(board, &pin_pads, &connection.from);
            let (to, to_center) = match &connection.to {
                ConnectionTarget::Pin(pin) => {
                    (Some(pin.clone()), pin_center(board, &pin_pads, pin))
                }
                ConnectionTarget::Plane => (None, None),
            };
            ConnectionSummary {
                net: connection.net,
                from: connection.from,
                to,
                from_center,
                to_center,
            }
        })
        .collect()
}

fn pin_cells(
    board: &Board,
    pin_pads: &HashMap<PinKey, Vec<usize>>,
    grid: crate::grid::Grid,
    pin: &PinKey,
) -> Vec<usize> {
    let Some(pad_indices) = pin_pads.get(pin) else {
        return Vec::new();
    };
    let cells = grid.cells();
    let mut states = Vec::new();
    for &pad_index in pad_indices {
        let Some(pad) = board.pads.get(pad_index) else {
            continue;
        };
        let mut found = false;
        if let Some((x0, x1, y0, y1)) = grid.bbox_cells(pad.shape.bbox()) {
            for y in y0..=y1 {
                for x in x0..=x1 {
                    let cell = y * grid.width + x;
                    if pad.shape.contains_point(grid.center(cell)) {
                        states.push(pad.layer * cells + cell);
                        found = true;
                    }
                }
            }
        }
        if !found && let Some(cell) = grid.cell_of(pad.shape.report_center()) {
            states.push(pad.layer * cells + cell);
        }
    }
    states.sort_unstable();
    states.dedup();
    states
}

fn build_via_links(board: &Board) -> Vec<ViaLinks> {
    (0..board.classes.len().max(1))
        .map(|class| build_class_via_links(board, class))
        .collect()
}

fn build_class_via_links(board: &Board, class: usize) -> ViaLinks {
    let layers = board.layers.len();
    let mut links: Vec<Vec<ViaLink>> = vec![Vec::new(); layers];
    for (first, links_for_layer) in links.iter_mut().enumerate() {
        for second in 0..layers {
            if first == second {
                continue;
            }
            if let Some(definition) = selected_via(board, class, first, second) {
                if let Some(link) = links_for_layer
                    .iter_mut()
                    .find(|link| link.definition == definition)
                {
                    link.other_layers.push(second);
                } else {
                    links_for_layer.push(ViaLink {
                        definition,
                        other_layers: vec![second],
                    });
                }
            }
        }
    }
    links
}

fn selected_via(board: &Board, class: usize, first: usize, second: usize) -> Option<usize> {
    if let Some(definition) = board.classes.get(class).and_then(|entry| entry.use_via) {
        return board
            .vias
            .get(definition)
            .filter(|via| via.spans(first, second))
            .map(|_| definition);
    }
    board.vias_between(first, second).first().copied()
}

fn via_links_for_class(links: &[ViaLinks], class: usize) -> &[Vec<ViaLink>] {
    links.get(class).map_or(&[], Vec::as_slice)
}

fn plane_indices_by_net(board: &Board) -> HashMap<usize, Vec<usize>> {
    let mut result: HashMap<usize, Vec<usize>> = HashMap::new();
    for (index, plane) in board.planes.iter().enumerate() {
        result.entry(plane.net).or_default().push(index);
    }
    result
}

fn fanout_offsets(minimum: u32, maximum: u32) -> Vec<(i64, i64)> {
    let minimum = i64::from(minimum);
    let maximum = i64::from(maximum).max(minimum);
    let mut offsets = Vec::new();
    for dy in -maximum..=maximum {
        for dx in -maximum..=maximum {
            let distance = dx.abs().max(dy.abs());
            if (minimum..=maximum).contains(&distance) {
                offsets.push((dx, dy));
            }
        }
    }
    offsets.sort_by_key(|&(dx, dy)| (dx * dx + dy * dy, dy.abs(), dx.abs(), dy, dx));
    offsets
}

#[expect(
    clippy::too_many_lines,
    reason = "fanout placement scans deterministic via and offset candidates"
)]
fn create_fanout(
    board: &Board,
    maps: &mut MapSet,
    options: &RouterOptions,
    control: &RouteControl,
    skip_pads: &HashSet<usize>,
    diff_plan: &ResolvedDiffPairs,
) -> (Vec<Trace>, Vec<Via>, usize, usize) {
    let minimum_pins = options.fanout_min_pins.max(2);
    let mut component_pins: HashMap<&str, HashSet<&str>> = HashMap::new();
    for pad in &board.pads {
        component_pins
            .entry(pad.pin.component.as_str())
            .or_default()
            .insert(pad.pin.pin.as_str());
    }
    let mut candidates: Vec<usize> = board
        .pads
        .iter()
        .enumerate()
        .filter_map(|(index, pad)| {
            if !pad.is_smd || pad.net.is_none() || skip_pads.contains(&index) {
                return None;
            }
            let pin_count = component_pins
                .get(pad.pin.component.as_str())
                .map_or(0, HashSet::len);
            (pin_count >= minimum_pins).then_some(index)
        })
        .collect();
    candidates.sort_by(|&first, &second| {
        let first_pad = &board.pads[first];
        let second_pad = &board.pads[second];
        (
            first_pad.pin.component.as_str(),
            first_pad.pin.pin.as_str(),
            first_pad.layer,
        )
            .cmp(&(
                second_pad.pin.component.as_str(),
                second_pad.pin.pin.as_str(),
                second_pad.layer,
            ))
    });
    let grid = maps.grid;
    let offsets = fanout_offsets(
        options.fanout_min_distance_cells,
        options.fanout_max_distance_cells,
    );
    let candidate_count = candidates.len();
    let mut seen_pins: HashSet<(PinKey, usize)> = HashSet::new();
    let mut traces = Vec::new();
    let mut vias = Vec::new();
    for index in candidates {
        if control.check_stop().is_some() {
            break;
        }
        let Some(pad) = board.pads.get(index) else {
            continue;
        };
        let Some(net) = pad.net else {
            continue;
        };
        if !seen_pins.insert((pad.pin.clone(), pad.layer)) {
            continue;
        }
        let Some(net_entry) = board.nets.get(net) else {
            continue;
        };
        let class = net_entry.class;
        let pad_center = pad.shape.report_center();
        let Some(pad_cell) = grid.cell_of(pad_center) else {
            continue;
        };
        let (pad_x, pad_y) = grid.cell_xy(pad_cell);
        let width = diff_plan
            .width_for_net(net)
            .unwrap_or_else(|| board.class_width(class))
            .max(1);
        let class_via = board.classes.get(class).and_then(|entry| entry.use_via);
        let mut via_candidates: Vec<usize> = board
            .vias
            .iter()
            .enumerate()
            .filter_map(|(via_index, definition)| {
                if class_via.is_some_and(|selected| selected != via_index) {
                    return None;
                }
                let has_pad_layer = definition
                    .shapes
                    .iter()
                    .any(|(layer, _)| *layer == pad.layer);
                let has_other_signal_layer = definition.shapes.iter().any(|(layer, _)| {
                    *layer != pad.layer && board.layers.get(*layer).is_none_or(|entry| entry.signal)
                });
                (definition.radius > 0 && has_pad_layer && has_other_signal_layer)
                    .then_some(via_index)
            })
            .collect();
        via_candidates.sort_by_key(|&via_index| (board.vias[via_index].radius, via_index));
        let placement = (|| {
            for &via_index in &via_candidates {
                let definition = board.vias.get(via_index)?;
                for &(dx, dy) in &offsets {
                    let cell_x = i64::try_from(pad_x).ok()? + dx;
                    let cell_y = i64::try_from(pad_y).ok()? + dy;
                    if cell_x < 0 || cell_y < 0 {
                        continue;
                    }
                    let cell_x = usize::try_from(cell_x).ok()?;
                    let cell_y = usize::try_from(cell_y).ok()?;
                    if cell_x >= grid.width || cell_y >= grid.height {
                        continue;
                    }
                    let cell = cell_y * grid.width + cell_x;
                    let center = grid.center(cell);
                    let map = maps.for_class(class);
                    if definition
                        .shapes
                        .iter()
                        .any(|(layer, _)| !map.via_passable(*layer, cell, net))
                    {
                        continue;
                    }
                    if !options.angle_restriction.allows(pad_center, center) {
                        continue;
                    }
                    if !line_clear(&grid, map, pad.layer, net, pad_center, center) {
                        continue;
                    }
                    return Some((via_index, center));
                }
            }
            None
        })();
        let Some((via_index, center)) = placement else {
            continue;
        };
        let trace = Trace {
            net,
            layer: pad.layer,
            width,
            points: vec![pad_center, center],
            protected: false,
        };
        let via = Via {
            net,
            def: via_index,
            center,
            protected: false,
        };
        maps.add_trace(board, &trace);
        maps.add_via(board, &via);
        traces.push(trace);
        vias.push(via);
    }
    let skipped = candidate_count.saturating_sub(vias.len());
    (traces, vias, candidate_count, skipped)
}

/// Via definitions usable for escaping a pad on `pad_layer` in `class`, ordered
/// by radius then definition index for deterministic selection.
fn fanout_via_candidates(board: &Board, class: usize, pad_layer: usize) -> Vec<usize> {
    let class_via = board.classes.get(class).and_then(|entry| entry.use_via);
    let mut candidates: Vec<usize> = board
        .vias
        .iter()
        .enumerate()
        .filter_map(|(via_index, definition)| {
            if class_via.is_some_and(|selected| selected != via_index) {
                return None;
            }
            let has_pad_layer = definition
                .shapes
                .iter()
                .any(|(layer, _)| *layer == pad_layer);
            let has_other_signal_layer = definition.shapes.iter().any(|(layer, _)| {
                *layer != pad_layer && board.layers.get(*layer).is_none_or(|entry| entry.signal)
            });
            (definition.radius > 0 && has_pad_layer && has_other_signal_layer).then_some(via_index)
        })
        .collect();
    candidates.sort_by_key(|&via_index| (board.vias[via_index].radius, via_index));
    candidates
}

/// Geometry-based BGA escape/fanout.
///
/// For every detected (or forced) BGA-like array, outer-ring pads are processed
/// first and each pad places a short stub plus a legal via in the most outward
/// direction that the exact map allows. Vias therefore sit outside the pad
/// field for the outer rings and in adjacent interstitial sites for inner rings,
/// leaving the escape corridors between pads open. Every candidate is checked
/// with `via_passable` on all via layers, the board angle policy and
/// `line_clear` before it is committed to the maps, so subsequent pads see the
/// copper already placed.
///
/// Returns the added traces and vias, candidate/skip counts, and the set of pad
/// indices that belong to the BGA arrays (generic fanout skips them).
#[expect(
    clippy::too_many_lines,
    reason = "BGA escape keeps detection ordering, radial offset ranking and exact legality checks together"
)]
fn create_bga_escape(
    board: &Board,
    maps: &mut MapSet,
    options: &RouterOptions,
    control: &RouteControl,
    arrays: &[BgaArray],
    diff_plan: &ResolvedDiffPairs,
) -> (Vec<Trace>, Vec<Via>, usize, usize, HashSet<usize>) {
    let grid = maps.grid;
    let mut traces = Vec::new();
    let mut vias = Vec::new();
    let mut candidates = 0_usize;
    let mut escaped_pads: HashSet<usize> = HashSet::new();
    for array in arrays {
        for &pad_index in &array.pads {
            escaped_pads.insert(pad_index);
        }
        let pad_layer = array.layer;
        // The escape window reaches 1.5 array pitches so an outer-ring pad can
        // place its via beyond a nearby keepout band (for example the In1
        // keepout that seals an inner BGA via field) instead of failing the
        // whole ring at the generic fanout radius.
        let escape_pitch = array.pitch_x.max(array.pitch_y).max(1);
        let pitch_cells =
            i64_from_f64(f64_from_i64(escape_pitch) * 1.5 / f64_from_i64(grid.pitch.max(1))).max(1);
        let extra_cells = u32::try_from(pitch_cells.saturating_add(2)).unwrap_or(u32::MAX);
        let max_cells = options.fanout_max_distance_cells.max(extra_cells).min(128);
        let min_cells = options.fanout_min_distance_cells.min(max_cells);
        let base_offsets = fanout_offsets(min_cells, max_cells);
        // Outer-ring-first; inside one ring sweep by angle so radial escapes do
        // not fight for the same adjacent sites.
        let mut order: Vec<(usize, usize, i64)> = array
            .pads
            .iter()
            .enumerate()
            .filter_map(|(position, &pad_index)| {
                let pad = board.pads.get(pad_index)?;
                if !pad.is_smd || pad.net.is_none() || pad.layer != pad_layer {
                    return None;
                }
                let center = pad.shape.report_center();
                let angle = f64_from_i64(center.y - array.center.y)
                    .atan2(f64_from_i64(center.x - array.center.x));
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "angle bucket fits comfortably in i64 for deterministic ordering"
                )]
                let bucket = (angle * 1_000.0).round() as i64;
                Some((
                    position,
                    array.ring.get(position).copied().unwrap_or(0),
                    bucket,
                ))
            })
            .collect();
        order.sort_by(|first, second| {
            let pad_of = |position: usize| board.pads.get(array.pads[position]);
            (
                first.1,
                first.2,
                pad_of(first.0).map(|pad| pad.pin.pin.as_str()),
                pad_of(first.0).map(|pad| pad.pin.component.as_str()),
            )
                .cmp(&(
                    second.1,
                    second.2,
                    pad_of(second.0).map(|pad| pad.pin.pin.as_str()),
                    pad_of(second.0).map(|pad| pad.pin.component.as_str()),
                ))
        });
        let mut seen_pins: HashSet<(PinKey, usize)> = HashSet::new();
        for (position, _, _) in order {
            if control.check_stop().is_some() {
                let skipped = candidates.saturating_sub(vias.len());
                return (traces, vias, candidates, skipped, escaped_pads);
            }
            let Some(&pad_index) = array.pads.get(position) else {
                continue;
            };
            let Some(pad) = board.pads.get(pad_index) else {
                continue;
            };
            let Some(net) = pad.net else {
                continue;
            };
            let Some(net_entry) = board.nets.get(net) else {
                continue;
            };
            let net_name = net_entry.name.as_str();
            let class_name = board
                .classes
                .get(net_entry.class)
                .map_or("", |class| class.name.as_str());
            if options.routing_intent.is_do_not_route(net_name)
                || options
                    .ignore_net_classes
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(class_name))
            {
                continue;
            }
            if !seen_pins.insert((pad.pin.clone(), pad.layer)) {
                continue;
            }
            candidates += 1;
            let class = net_entry.class;
            let via_candidates = fanout_via_candidates(board, class, pad.layer);
            if via_candidates.is_empty() {
                continue;
            }
            let pad_center = pad.shape.report_center();
            let Some(pad_cell) = grid.cell_of(pad_center) else {
                continue;
            };
            let (pad_x, pad_y) = grid.cell_xy(pad_cell);
            let Ok(pad_x) = i64::try_from(pad_x) else {
                continue;
            };
            let Ok(pad_y) = i64::try_from(pad_y) else {
                continue;
            };
            let width = diff_plan
                .width_for_net(net)
                .unwrap_or_else(|| board.class_width(class))
                .max(1);
            let outward_x = f64_from_i64(pad_center.x - array.center.x);
            let outward_y = f64_from_i64(pad_center.y - array.center.y);
            let outward_len = (outward_x * outward_x + outward_y * outward_y).sqrt();
            let mut offsets = base_offsets.clone();
            offsets.sort_by(|first, second| {
                let alignment = |dx: i64, dy: i64| -> f64 {
                    if outward_len <= 0.0 {
                        return 0.0;
                    }
                    let ox = f64_from_i64(dx) * f64_from_i64(array.pitch_x.max(1));
                    let oy = f64_from_i64(dy) * f64_from_i64(array.pitch_y.max(1));
                    let length = (ox * ox + oy * oy).sqrt().max(1.0);
                    (ox * outward_x + oy * outward_y) / outward_len / length
                };
                alignment(second.0, second.1)
                    .total_cmp(&alignment(first.0, first.1))
                    .then_with(|| {
                        let first_dist = first.0 * first.0 + first.1 * first.1;
                        let second_dist = second.0 * second.0 + second.1 * second.1;
                        first_dist.cmp(&second_dist)
                    })
                    .then_with(|| first.1.abs().cmp(&second.1.abs()))
                    .then_with(|| first.0.abs().cmp(&second.0.abs()))
                    .then_with(|| first.1.cmp(&second.1))
                    .then_with(|| first.0.cmp(&second.0))
            });
            let placement = (|| {
                let map = maps.for_class(class);
                for &via_index in &via_candidates {
                    let definition = board.vias.get(via_index)?;
                    for &(dx, dy) in &offsets {
                        let cell_x = pad_x + dx;
                        let cell_y = pad_y + dy;
                        if cell_x < 0 || cell_y < 0 {
                            continue;
                        }
                        let Ok(cell_x) = usize::try_from(cell_x) else {
                            continue;
                        };
                        let Ok(cell_y) = usize::try_from(cell_y) else {
                            continue;
                        };
                        if cell_x >= grid.width || cell_y >= grid.height {
                            continue;
                        }
                        let cell = cell_y * grid.width + cell_x;
                        let center = grid.center(cell);
                        if center == pad_center {
                            continue;
                        }
                        if definition
                            .shapes
                            .iter()
                            .any(|(layer, _)| !map.via_passable(*layer, cell, net))
                        {
                            continue;
                        }
                        if !options.angle_restriction.allows(pad_center, center) {
                            continue;
                        }
                        if !line_clear(&grid, map, pad.layer, net, pad_center, center) {
                            continue;
                        }
                        return Some((via_index, center));
                    }
                }
                None
            })();
            let Some((via_index, center)) = placement else {
                continue;
            };
            let trace = Trace {
                net,
                layer: pad.layer,
                width,
                points: vec![pad_center, center],
                protected: false,
            };
            let via = Via {
                net,
                def: via_index,
                center,
                protected: false,
            };
            maps.add_trace(board, &trace);
            maps.add_via(board, &via);
            traces.push(trace);
            vias.push(via);
        }
    }
    let skipped = candidates.saturating_sub(vias.len());
    (traces, vias, candidates, skipped, escaped_pads)
}

#[expect(
    clippy::too_many_lines,
    reason = "teardrop generation keeps geometry, ratios and clearance checks together"
)]
fn create_teardrops(
    board: &Board,
    traces: &[Trace],
    vias: &[Via],
    pitch: i64,
    options: &RouterOptions,
) -> (Vec<Trace>, usize) {
    let mut all_traces: Vec<Trace> = traces.to_vec();
    let mut result = Vec::new();
    let mut skipped = 0_usize;
    let mut seen: HashSet<(usize, usize, Point, Point)> = HashSet::new();
    let tolerance = pitch.max(1);
    let units_per_micrometre = board.resolution.units_per_micrometer();
    let width_ratio =
        if options.teardrop_width_ratio.is_finite() && options.teardrop_width_ratio > 0.0 {
            options.teardrop_width_ratio
        } else {
            2.0
        };
    let length_ratio =
        if options.teardrop_length_ratio.is_finite() && options.teardrop_length_ratio > 0.0 {
            options.teardrop_length_ratio
        } else {
            2.0
        };
    let micrometres = |value: f64| {
        if value > 0.0 && units_per_micrometre > 0.0 {
            i64_from_f64(value * units_per_micrometre).max(1)
        } else {
            0
        }
    };
    let min_length = micrometres(options.teardrop_min_length_um);
    let max_length = micrometres(options.teardrop_max_length_um);
    let min_width = micrometres(options.teardrop_min_width_um);
    let max_width = micrometres(options.teardrop_max_width_um);
    for trace in traces {
        if trace.points.len() < 2 {
            continue;
        }
        let width = trace.width.max(1);
        let mut desired = i64_from_f64(f64_from_i64(width) * length_ratio).max(tolerance);
        if min_length > 0 {
            desired = desired.max(min_length);
        }
        if max_length > 0 {
            desired = desired.min(max_length).max(1);
        }
        let mut teardrop_width = i64_from_f64(f64_from_i64(width) * width_ratio).max(1);
        if min_width > 0 {
            teardrop_width = teardrop_width.max(min_width);
        }
        if max_width > 0 {
            teardrop_width = teardrop_width.min(max_width).max(1);
        }
        let endpoints = [
            (0_usize, 1_usize),
            (trace.points.len() - 1, trace.points.len() - 2),
        ];
        for (endpoint_index, neighbor_index) in endpoints {
            let Some(&endpoint) = trace.points.get(endpoint_index) else {
                continue;
            };
            let Some(&neighbor) = trace.points.get(neighbor_index) else {
                continue;
            };
            let touches_pad = board.pads.iter().any(|pad| {
                pad.net == Some(trace.net)
                    && pad.layer == trace.layer
                    && pad.shape.contains_inflated(endpoint, tolerance)
            });
            if !touches_pad {
                continue;
            }
            let dx = neighbor.x - endpoint.x;
            let dy = neighbor.y - endpoint.y;
            let distance = dx.abs().max(dy.abs());
            if distance == 0 {
                skipped = skipped.saturating_add(1);
                continue;
            }
            let length = desired.min(distance);
            let tip = Point::new(
                endpoint.x.saturating_add(interpolate(dx, length, distance)),
                endpoint.y.saturating_add(interpolate(dy, length, distance)),
            );
            if tip == endpoint || !seen.insert((trace.net, trace.layer, endpoint, tip)) {
                skipped = skipped.saturating_add(1);
                continue;
            }
            let shape = Shape::Path {
                points: vec![endpoint, tip],
                radius: teardrop_width / 2,
            };
            if !drc::shape_is_clear(board, &all_traces, vias, trace.net, trace.layer, &shape) {
                skipped = skipped.saturating_add(1);
                continue;
            }
            let teardrop = Trace {
                net: trace.net,
                layer: trace.layer,
                width: teardrop_width,
                points: vec![endpoint, tip],
                protected: false,
            };
            all_traces.push(teardrop.clone());
            result.push(teardrop);
        }
    }
    (result, skipped)
}

fn interpolate(delta: i64, length: i64, distance: i64) -> i64 {
    if distance == 0 {
        return 0;
    }
    let value = i128::from(delta) * i128::from(length) / i128::from(distance);
    i64::try_from(value).unwrap_or(0)
}

/// Assigns layer biases to dense-component bus connections.
///
/// Two dense components (at least eight pins each) that face each other fan
/// out through a narrow channel. Connections whose endpoints are on the facing
/// rows but whose order is reversed cross each other; a two-colouring of that
/// crossing graph splits them between the pad layer and the opposite layer,
/// the way a bus is routed in parallel lanes. When such a crossing dense bus
/// is present, a connection between two dense components whose endpoint sits
/// on the far half of its component from the other component is a wrap on the
/// opposite layer; an endpoint on the near half stays on the pad layer, so
/// links that fan out beside the package are not sent around the back. Long
/// links from a dense component to a non-dense part of the board (6 mm or
/// more) still prefer the opposite layer. Boards without a crossing dense bus
/// are left unchanged.
#[expect(
    clippy::too_many_lines,
    reason = "bus detection, crossing colouring and bias assignment stay in one ordered pass"
)]
fn assign_bus_layer_biases(board: &Board, connections: &mut [Connection]) {
    let units_per_um = board.resolution.units_per_micrometer();
    let wrap_min_um = 6000.0_f64;
    let wrap_min = i64_from_f64(wrap_min_um * units_per_um);
    let wrap_min_sq = i128::from(wrap_min) * i128::from(wrap_min);
    let tolerance = i64_from_f64(1200.0 * units_per_um);
    let min_pins = 8_usize;

    for connection in connections.iter_mut() {
        connection.bus_group = None;
        connection.bus_lane = 0;
        connection.bus_wrap = false;
        connection.bus_crossing = false;
    }

    let mut component_pins: HashMap<&str, HashMap<&str, Point>> = HashMap::new();
    for pad in &board.pads {
        component_pins
            .entry(pad.pin.component.as_str())
            .or_default()
            .entry(pad.pin.pin.as_str())
            .or_insert_with(|| pad.shape.report_center());
    }
    let dense = |component: &str| {
        component_pins
            .get(component)
            .is_some_and(|pins| pins.len() >= min_pins)
    };
    let pin_center = |component: &str, pin: &str| -> Option<Point> {
        component_pins
            .get(component)
            .and_then(|pins| pins.get(pin))
            .copied()
    };

    let build_frame = |a: &str, b: &str| -> Option<BusPairFrame> {
        let pins_a = component_pins.get(a)?;
        let pins_b = component_pins.get(b)?;
        let centroid = |pins: &HashMap<&str, Point>| -> (f64, f64) {
            let count = f64_from_i64(i64::try_from(pins.len()).unwrap_or(0)).max(1.0);
            let mut x = 0.0_f64;
            let mut y = 0.0_f64;
            for point in pins.values() {
                x += f64_from_i64(point.x);
                y += f64_from_i64(point.y);
            }
            (x / count, y / count)
        };
        let pa = centroid(pins_a);
        let pb = centroid(pins_b);
        let dx = pb.0 - pa.0;
        let dy = pb.1 - pa.1;
        let length = (dx * dx + dy * dy).sqrt();
        if length <= 0.0 {
            return None;
        }
        let (ux, uy) = (dx / length, dy / length);
        let (px, py) = (-uy, ux);
        let facing = |pins: &HashMap<&str, Point>, dir_x: f64, dir_y: f64, origin: (f64, f64)| {
            let mut best = f64::NEG_INFINITY;
            let mut projections: Vec<(String, f64)> = Vec::with_capacity(pins.len());
            for (name, point) in pins {
                let projection = (f64_from_i64(point.x) - origin.0) * dir_x
                    + (f64_from_i64(point.y) - origin.1) * dir_y;
                if projection > best {
                    best = projection;
                }
                projections.push(((*name).to_string(), projection));
            }
            let tolerance = f64_from_i64(tolerance);
            projections
                .into_iter()
                .filter(|(_, projection)| best - *projection <= tolerance)
                .map(|(name, _)| name)
                .collect::<HashSet<String>>()
        };
        Some(BusPairFrame {
            facing_a: facing(pins_a, ux, uy, pa),
            facing_b: facing(pins_b, -ux, -uy, pb),
            perp_x: px,
            perp_y: py,
            origin_x: pa.0,
            origin_y: pa.1,
            centroid_a: pa,
            centroid_b: pb,
        })
    };

    let mut frames: HashMap<DenseBusPair, BusPairFrame> = HashMap::new();
    let mut local_groups: HashMap<DenseBusPair, DenseBusGroup> = HashMap::new();
    for (index, connection) in connections.iter().enumerate() {
        let from = connection.from.clone();
        let ConnectionTarget::Pin(to_pin) = &connection.to else {
            continue;
        };
        let to_pin = to_pin.clone();
        if from.component == to_pin.component
            || !dense(from.component.as_str())
            || !dense(to_pin.component.as_str())
        {
            continue;
        }
        let (Some(from_center), Some(to_center)) = (
            pin_center(&from.component, &from.pin),
            pin_center(&to_pin.component, &to_pin.pin),
        ) else {
            continue;
        };
        let (a, b, from_is_a) = if from.component <= to_pin.component {
            (from.component.clone(), to_pin.component.clone(), true)
        } else {
            (to_pin.component.clone(), from.component.clone(), false)
        };
        let frame_key = (a.clone(), b.clone());
        if !frames.contains_key(&frame_key) {
            let Some(frame) = build_frame(&a, &b) else {
                continue;
            };
            frames.insert(frame_key.clone(), frame);
        }
        let Some(frame) = frames.get(&frame_key) else {
            continue;
        };
        let local = if from_is_a {
            frame.facing_a.contains(&from.pin) && frame.facing_b.contains(&to_pin.pin)
        } else {
            frame.facing_b.contains(&from.pin) && frame.facing_a.contains(&to_pin.pin)
        };
        if local {
            let (source_pin, target_pin) = if from_is_a {
                (&from_center, &to_center)
            } else {
                (&to_center, &from_center)
            };
            let s = (f64_from_i64(source_pin.x) - frame.origin_x) * frame.perp_x
                + (f64_from_i64(source_pin.y) - frame.origin_y) * frame.perp_y;
            let t = (f64_from_i64(target_pin.x) - frame.origin_x) * frame.perp_x
                + (f64_from_i64(target_pin.y) - frame.origin_y) * frame.perp_y;
            local_groups
                .entry(frame_key)
                .or_default()
                .push((index, s, t));
        }
    }

    let mut has_crossing = false;
    for group in local_groups.values() {
        for (first, &(_, first_s, first_t)) in group.iter().enumerate() {
            for &(_, second_s, second_t) in group.iter().skip(first + 1) {
                if (first_s - second_s) * (first_t - second_t) < 0.0 {
                    has_crossing = true;
                }
            }
        }
    }
    if !has_crossing {
        return;
    }

    // Deterministic group ids for the dense pairs that own facing-row links.
    let mut group_keys: Vec<DenseBusPair> = local_groups.keys().cloned().collect();
    group_keys.sort();
    let mut group_ids: HashMap<DenseBusPair, u16> = HashMap::new();
    for (slot, key) in group_keys.iter().enumerate() {
        group_ids.insert(key.clone(), u16::try_from(slot).unwrap_or(u16::MAX));
    }
    // Lane coordinate of a link: projection of the endpoint on the
    // higher-named component onto the facing axis when that pin is on its
    // facing row, otherwise the endpoint on the lower-named component.
    let lane_coordinate = |frame: &BusPairFrame,
                           from: &PinKey,
                           to: &PinKey,
                           from_center: Point,
                           to_center: Point|
     -> i64 {
        let from_is_a = from.component <= to.component;
        let (b_point, b_pin) = if from_is_a {
            (to_center, to.pin.as_str())
        } else {
            (from_center, from.pin.as_str())
        };
        let point = if frame.facing_b.contains(b_pin) {
            b_point
        } else if from_is_a {
            from_center
        } else {
            to_center
        };
        let value = (f64_from_i64(point.x) - frame.origin_x) * frame.perp_x
            + (f64_from_i64(point.y) - frame.origin_y) * frame.perp_y;
        i64_from_f64(value)
    };

    let mut assigned: Vec<Option<LayerBias>> = vec![None; connections.len()];
    for key in &group_keys {
        let Some(mut group) = local_groups.remove(key) else {
            continue;
        };
        let group_id = group_ids.get(key).copied();
        group.sort_by(|first, second| {
            first
                .1
                .total_cmp(&second.1)
                .then_with(|| first.2.total_cmp(&second.2))
                .then_with(|| first.0.cmp(&second.0))
        });
        let mut crossing = vec![false; group.len()];
        for first in 0..group.len() {
            for second in first + 1..group.len() {
                let (first_s, first_t) = (group[first].1, group[first].2);
                let (second_s, second_t) = (group[second].1, group[second].2);
                if (first_s - second_s) * (first_t - second_t) < 0.0 {
                    crossing[first] = true;
                    crossing[second] = true;
                }
            }
        }
        let mut colored: Vec<(bool, f64, f64)> = Vec::with_capacity(group.len());
        for (slot, (index, s, t)) in group.into_iter().enumerate() {
            let mut conflicts_front = 0_usize;
            let mut conflicts_back = 0_usize;
            for &(prefer_back, other_s, other_t) in &colored {
                if (s - other_s) * (t - other_t) < 0.0 {
                    if prefer_back {
                        conflicts_back += 1;
                    } else {
                        conflicts_front += 1;
                    }
                }
            }
            let prefer_back = if conflicts_front == 0 {
                false
            } else if conflicts_back == 0 {
                true
            } else {
                conflicts_front > conflicts_back
            };
            assigned[index] = Some(if prefer_back {
                LayerBias::PreferBack
            } else {
                LayerBias::PreferFront
            });
            if let Some(connection) = connections.get_mut(index) {
                connection.bus_group = group_id;
                connection.bus_lane = i64_from_f64(t);
                connection.bus_wrap = false;
                connection.bus_crossing = crossing.get(slot).copied().unwrap_or(false);
            }
            colored.push((prefer_back, s, t));
        }
    }

    for (index, connection) in connections.iter_mut().enumerate() {
        if let Some(bias) = assigned[index] {
            connection.layer_bias = bias;
            continue;
        }
        let from = connection.from.clone();
        let ConnectionTarget::Pin(to_pin) = &connection.to else {
            continue;
        };
        let to_pin = to_pin.clone();
        if from.component == to_pin.component {
            continue;
        }
        let from_dense = dense(from.component.as_str());
        let to_dense = dense(to_pin.component.as_str());
        if from_dense && to_dense {
            let (a, b) = if from.component <= to_pin.component {
                (from.component.clone(), to_pin.component.clone())
            } else {
                (to_pin.component.clone(), from.component.clone())
            };
            let frame = frames.get(&(a.clone(), b.clone()));
            let from_center = pin_center(&from.component, &from.pin);
            let to_center = pin_center(&to_pin.component, &to_pin.pin);
            let group_id = group_ids.get(&(a.clone(), b)).copied();
            if let Some(group_id) = group_id {
                connection.bus_group = Some(group_id);
                connection.bus_wrap = true;
                if let (Some(frame), Some(from_center), Some(to_center)) =
                    (frame, from_center, to_center)
                {
                    connection.bus_lane =
                        lane_coordinate(frame, &from, &to_pin, from_center, to_center);
                }
            }
            let far = match (frame, from_center, to_center) {
                (Some(frame), Some(from_center), Some(to_center)) => {
                    let pin_far = |point: Point, own: &str| -> bool {
                        let (own_centroid, other_centroid) = if own == a.as_str() {
                            (frame.centroid_a, frame.centroid_b)
                        } else {
                            (frame.centroid_b, frame.centroid_a)
                        };
                        let dx = other_centroid.0 - own_centroid.0;
                        let dy = other_centroid.1 - own_centroid.1;
                        let px = f64_from_i64(point.x) - own_centroid.0;
                        let py = f64_from_i64(point.y) - own_centroid.1;
                        px * dx + py * dy < 0.0
                    };
                    pin_far(from_center, from.component.as_str())
                        || pin_far(to_center, to_pin.component.as_str())
                }
                _ => true,
            };
            connection.layer_bias = if far {
                LayerBias::PreferBack
            } else {
                LayerBias::PreferFront
            };
            connection.bus_crossing = group_id.is_some() && far;
            continue;
        }
        if !from_dense && !to_dense {
            continue;
        }
        let (Some(from_center), Some(to_center)) = (
            pin_center(&from.component, &from.pin),
            pin_center(&to_pin.component, &to_pin.pin),
        ) else {
            continue;
        };
        if from_center.distance_sq(to_center) >= wrap_min_sq {
            connection.layer_bias = LayerBias::PreferBack;
        }
    }
}

/// Applies the connection's layer bias to the search's per-layer step cost.
fn apply_bus_layer_penalty(env: &RouteEnv<'_>, connection: &Connection, searcher: &mut Searcher) {
    // Structured dense-bus locks trade a bounded amount of extra search cost
    // for a clean escape: pad-layer links stay planar and wrap links leave the
    // pad layer at the nearest legal via. The penalties stay finite, so an
    // impossible planar route can still fall back to a via instead of failing.
    const STRICT_PAD_STEP_PENALTY: u32 = 400;
    const STRICT_LAYER_STEP_PENALTY: u32 = 40;
    const STRICT_VIA_EXTRA: u32 = 20_000;
    searcher.layer_penalty.fill(0);
    searcher.lane_guide.clone_from(&connection.lane_guide);
    searcher.via_guide = connection.via_guide;
    searcher.forbid_vias = false;
    if connection.layer_bias == LayerBias::None {
        return;
    }
    let cells = env.maps.grid.cells();
    let mut pad_layers: Vec<usize> = Vec::new();
    let pins: [Option<&PinKey>; 2] = [
        Some(&connection.from),
        match &connection.to {
            ConnectionTarget::Pin(pin) => Some(pin),
            ConnectionTarget::Plane => None,
        },
    ];
    for pin in pins.into_iter().flatten() {
        if let Some(states) = env.pin_states.get(pin) {
            for state in states {
                let layer = state / cells;
                if !pad_layers.contains(&layer) {
                    pad_layers.push(layer);
                }
            }
        }
    }
    match connection.layer_bias {
        LayerBias::None => {}
        LayerBias::PreferBack => {
            let penalty = 2_u32;
            for layer in pad_layers {
                if let Some(slot) = searcher.layer_penalty.get_mut(layer) {
                    *slot = penalty;
                }
            }
        }
        LayerBias::PreferFront => {
            let penalty = 1_u32;
            for (layer, entry) in env.board.layers.iter().enumerate() {
                if entry.signal
                    && !pad_layers.contains(&layer)
                    && let Some(slot) = searcher.layer_penalty.get_mut(layer)
                {
                    *slot = penalty;
                }
            }
        }
        LayerBias::StrictBack => {
            for layer in pad_layers {
                if let Some(slot) = searcher.layer_penalty.get_mut(layer) {
                    *slot = STRICT_PAD_STEP_PENALTY;
                }
            }
        }
        LayerBias::StrictFront => {
            searcher.via_cost = env.via_cost.saturating_add(STRICT_VIA_EXTRA);
            searcher.forbid_vias = true;
            for (layer, entry) in env.board.layers.iter().enumerate() {
                if entry.signal
                    && !pad_layers.contains(&layer)
                    && let Some(slot) = searcher.layer_penalty.get_mut(layer)
                {
                    *slot = STRICT_LAYER_STEP_PENALTY;
                }
            }
        }
    }
}

/// Installs dense-bus and coarse G-Cell guidance for one connection search.
///
/// An existing lane or via guide takes precedence over the coarse corridor,
/// and stages whose `RouteEnv::coarse_guidance` is false never see coarse
/// penalties. The corridor only adds finite per-entry costs; it never changes
/// passability or via rules.
fn apply_connection_guidance(env: &RouteEnv<'_>, connection: &Connection, searcher: &mut Searcher) {
    apply_bus_layer_penalty(env, connection, searcher);
    let guide =
        if env.coarse_guidance && connection.lane_guide.is_none() && connection.via_guide.is_none()
        {
            connection.coarse_guide.clone()
        } else {
            None
        };
    searcher.install_coarse(guide);
}

/// Penalty for entering a coarse cell and layer outside a corridor or near ring.
fn coarse_cell_penalty(
    corridor: &[u64],
    near: &[u64],
    gcell: usize,
    layer: usize,
    off_penalty: u32,
    near_penalty: u32,
    layer_agnostic: bool,
) -> u32 {
    let corridor_mask = corridor.get(gcell).copied().unwrap_or(0);
    let near_mask = near.get(gcell).copied().unwrap_or(0);
    if layer_agnostic {
        if corridor_mask != 0 {
            return 0;
        }
        if near_mask != 0 {
            return near_penalty;
        }
        return off_penalty;
    }
    let Some(bit) = 1_u64.checked_shl(u32::try_from(layer).unwrap_or(u32::MAX)) else {
        return 0;
    };
    if corridor_mask & bit != 0 {
        return 0;
    }
    if near_mask & bit != 0 {
        return near_penalty;
    }
    off_penalty
}

/// Penalty for a cell that lies off its link's guided lane. Cells before or
/// after the guide's longitudinal span are free, so the pad escape and the
/// drop into the target pad are not pulled onto the lane.
/// Soft lane guide for one dense-bus link: a polyline from the source-side
/// escape, along the planned lane, to the target via or target pad edge.
/// Cells deviating perpendicularly from the guide pay a per-cell penalty, so
/// the A* path follows its assigned lane and turns at its planned drop column;
/// points before the first point or past the last are free, which keeps the
/// short source and target escapes unconstrained.
fn lane_guide_penalty(guide: &LaneGuide, point: Point, pitch: i64) -> u32 {
    if pitch <= 0 || guide.points.len() < 2 {
        return 0;
    }
    let pitch_f = f64_from_i64(pitch);
    let mut best: Option<f64> = None;
    for pair in guide.points.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        let dx = f64_from_i64(end.x - start.x);
        let dy = f64_from_i64(end.y - start.y);
        let length_sq = dx * dx + dy * dy;
        if length_sq <= 0.0 {
            continue;
        }
        let px = f64_from_i64(point.x - start.x);
        let py = f64_from_i64(point.y - start.y);
        let along = px * dx + py * dy;
        let distance = if along <= 0.0 {
            (px * px + py * py).sqrt()
        } else if along >= length_sq {
            let qx = f64_from_i64(point.x - end.x);
            let qy = f64_from_i64(point.y - end.y);
            (qx * qx + qy * qy).sqrt()
        } else {
            (px * dy - py * dx).abs() / length_sq.sqrt()
        };
        best = Some(best.map_or(distance, |current: f64| current.min(distance)));
    }
    let Some(distance) = best else {
        return 0;
    };
    // Only the single nearest grid row is free (within half a pitch); the next
    // row over already pays one deviation cell, so a lane stays on its row
    // instead of drifting a pitch toward its neighbour. An offset guide (a
    // differential-pair follower) is free on the row at the target centre
    // distance and pays for every pitch it deviates from that band.
    let deviation = if guide.offset > 0 {
        (distance - f64_from_i64(guide.offset)).abs()
    } else {
        distance
    };
    let deviation_cells = i64_from_f64((deviation / pitch_f + 0.5 - 1e-9).floor());
    u32::try_from(deviation_cells.max(0))
        .unwrap_or(u32::MAX)
        .saturating_mul(guide.weight)
}

/// Read-only view of the routes committed on the current map. The connection
/// being routed and any ripped-up connections are excluded.
struct CommittedCopper<'a> {
    base: &'a [Option<RouteCopper>],
    exclude_one: usize,
    excluded: &'a [usize],
}

impl<'a> CommittedCopper<'a> {
    const fn new(
        base: &'a [Option<RouteCopper>],
        exclude_one: usize,
        excluded: &'a [usize],
    ) -> Self {
        Self {
            base,
            exclude_one,
            excluded,
        }
    }

    fn route(&self, index: usize) -> Option<&RouteCopper> {
        if index == self.exclude_one || self.excluded.contains(&index) {
            return None;
        }
        self.base.get(index).and_then(Option::as_ref)
    }
}

/// Pad cells of the pins in `connection.from`'s connected component, plus the
/// component pins in deterministic order (`from` first, then discovery order).
/// With copper attach active, `states` also carries passable grid cells of the
/// component routes' own copper and `copper_owners` maps each such state to the
/// lowest-index owning route that covers it. `owner_anchors` gives the
/// component endpoint pin that a route's copper physically anchors to.
#[derive(Default)]
struct AttachSources {
    states: Vec<usize>,
    pins: Vec<PinKey>,
    copper_owners: Vec<(usize, usize)>,
    owner_anchors: Vec<(usize, PinKey)>,
}

impl AttachSources {
    /// Lowest-index owner route whose copper covers `state`, when the state is
    /// a copper source.
    fn copper_owner(&self, state: usize) -> Option<usize> {
        self.copper_owners
            .binary_search_by_key(&state, |&(candidate, _)| candidate)
            .ok()
            .map(|index| self.copper_owners[index].1)
    }

    /// Component pin that the given owner route's copper physically connects
    /// to; the chosen anchor is always an endpoint pin of the owner route that
    /// is already in the component.
    fn owner_anchor(&self, owner: usize) -> Option<&PinKey> {
        self.owner_anchors
            .binary_search_by_key(&owner, |&(candidate, _)| candidate)
            .ok()
            .map(|index| &self.owner_anchors[index].1)
    }
}

/// Boards with at least this many crossing dense-bus links keep the baseline
/// pin-only routing: a wide crossing bus depends on the lane planner and
/// last-mile repair, and attach sources in the main rounds can stop the window
/// repair from closing the last links (0496). Selected by the dense-bus model,
/// not by board identity.
pub(crate) const WIDE_CROSSING_BUS_LINKS: usize = 8;

/// Returns true when the board has a structured crossing dense-bus group.
///
/// Present-congestion cost and overuse history are disabled on these boards
/// when the option is requested: the dense-bus lane planner and last-mile
/// repair are sensitive to added soft-path and corridor-history cost, and
/// `0496` regressed from 83/83 to 79/83 (four unconnected connections and four
/// DRC errors) with the feature active. The criterion is the dense-bus model
/// (`bus_group`, set for crossing-group links and their wraps), not board
/// identity, and is a superset of the wide-crossing-bus attach gate.
fn present_congestion_dense_bus_gate(connections: &[Connection]) -> bool {
    connections
        .iter()
        .any(|connection| connection.bus_group.is_some())
}

/// Returns the pad cells of every pin currently in `connection.from`'s connected
/// component on the same net, or an empty list when the extension does not
/// apply.
///
/// Only a multi-pin net decomposed by the MST (no explicit `fromto` pairs and no
/// plane target) uses this extension, and guided dense-bus links are skipped so
/// their lane plans stay untouched. The component is found over the committed
/// routes only, and each route contributes the edge
/// `(actual source pin, declared target pin)` rather than its declared
/// `from`/`to` pair: a route that attached to another pin's pad physically
/// connects that pad, and using the declared pair would overstate connectivity
/// and could strand its declared source after a later rip-up. Pads are permanent
/// copper and every committed route preserves the connection between its actual
/// source pad and target pad across later rip-up or optimizer re-routes, so
/// attaching a branch to any pin pad in the component can never be stranded on
/// copper that a later pass removes. By default only pads are used. With
/// `copper_attach` active, cells inside routed same-net trace/via copper of the
/// component are also sources; those routes record a copper dependency and
/// every later pass keeps it valid (see `RouteCopper::copper_dep`).
/// Last-mile repair and dense-bus recovery route with an empty attach source
/// set, so their renegotiation stays pin-only while the main rounds, retries and
/// optimizer use this extension.
#[expect(
    clippy::too_many_lines,
    reason = "component discovery and copper source collection stay in one deterministic pass"
)]
fn attach_source_states(
    env: &RouteEnv<'_>,
    connection_index: usize,
    connection: &Connection,
    trial_routes: &[Option<RouteCopper>],
    excluded_routes: &[usize],
) -> AttachSources {
    let Some(net) = env.board.nets.get(connection.net) else {
        return AttachSources::default();
    };
    if connection.lane_guide.is_some() || connection.via_guide.is_some() {
        return AttachSources::default();
    }
    if !matches!(connection.to, ConnectionTarget::Pin(_)) {
        return AttachSources::default();
    }
    if !net.fromto.is_empty() || net.pins.len() <= 2 {
        return AttachSources::default();
    }
    if env
        .connections
        .iter()
        .filter(|connection| connection.bus_crossing)
        .count()
        >= WIDE_CROSSING_BUS_LINKS
    {
        return AttachSources::default();
    }
    let Some(indices) = env.net_connections.get(connection.net) else {
        return AttachSources::default();
    };
    let committed = CommittedCopper::new(trial_routes, connection_index, excluded_routes);
    let mut component: Vec<PinKey> = vec![connection.from.clone()];
    loop {
        let mut grew = false;
        for &index in indices {
            let Some(peer) = env.connections.get(index) else {
                continue;
            };
            if peer.net != connection.net {
                continue;
            }
            let ConnectionTarget::Pin(to_pin) = &peer.to else {
                continue;
            };
            let Some(route) = committed.route(index) else {
                continue;
            };
            // A route that started on another pad connects that pad, not its
            // declared `from` pin.
            let actual_from = route.attach_source.as_ref().unwrap_or(&peer.from);
            let source_seen = component.contains(actual_from);
            let target_seen = component.contains(to_pin);
            if !source_seen && !target_seen {
                continue;
            }
            if !source_seen {
                component.push(actual_from.clone());
                grew = true;
            }
            if !target_seen {
                component.push(to_pin.clone());
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    // Copper-cell mid-trace attach. Disabled on every board with a dense-bus
    // link: the lane planner and dense-bus windows expect their copper to stay
    // untouched, and those boards keep the existing pad-only attachment. The
    // component loop above is closed over pin-target routes; a committed route
    // whose actual source pin is in the component also joins the component
    // through its own copper (including plane-target trunks, whose plane end is
    // not a pin). Its copper cells become attach sources, and the owning route
    // index is recorded so rip-up, repair and the optimizer can track the
    // dependency.
    let copper_allowed = env.copper_attach
        && !env
            .connections
            .iter()
            .any(|candidate| candidate.bus_crossing || candidate.bus_group.is_some());
    let mut copper_owners: Vec<(usize, usize)> = Vec::new();
    let mut owner_anchors: Vec<(usize, PinKey)> = Vec::new();
    if copper_allowed {
        let mut owner_by_state: BTreeMap<usize, usize> = BTreeMap::new();
        for &index in indices {
            let Some(peer) = env.connections.get(index) else {
                continue;
            };
            if peer.net != connection.net || peer.lane_guide.is_some() || peer.via_guide.is_some() {
                continue;
            }
            let Some(route) = committed.route(index) else {
                continue;
            };
            // A route that starts on another pad or on component copper is
            // anchored to that pin; its copper connects that anchor to its
            // target. Routes whose actual source is outside the component do
            // not belong to it.
            let actual_from = route.attach_source.as_ref().unwrap_or(&peer.from);
            if !component.contains(actual_from) {
                continue;
            }
            let target = match &peer.to {
                ConnectionTarget::Pin(pin) => Some(pin),
                ConnectionTarget::Plane => None,
            };
            // The anchor is an owner endpoint pin already in the component;
            // prefer the declared `from` when it is one of them so the route
            // records no separate attach source.
            let anchor = if actual_from == &connection.from || target == Some(&connection.from) {
                connection.from.clone()
            } else {
                actual_from.clone()
            };
            owner_anchors.push((index, anchor));
            for state in route_copper_states(env.board, &env.maps.grid, route, connection.net) {
                owner_by_state
                    .entry(state)
                    .and_modify(|owner| *owner = (*owner).min(index))
                    .or_insert(index);
            }
        }
        owner_anchors.sort_by_key(|&(index, _)| index);
        copper_owners = owner_by_state.into_iter().collect();
        copper_owners.sort_unstable();
    }
    let mut states = Vec::new();
    for pin in &component {
        if let Some(cells) = env.pin_states.get(pin) {
            states.extend(cells.iter().copied());
        }
    }
    states.extend(copper_owners.iter().map(|&(state, _)| state));
    states.sort_unstable();
    states.dedup();
    AttachSources {
        states,
        pins: component,
        copper_owners,
        owner_anchors,
    }
}

/// Maps a chosen source state back to the pin pad that contains it. The
/// declared `from` pin wins when its pad holds the state; otherwise the first
/// component pin in deterministic order that contains it is the actual source.
/// Returns `None` when the state is copper rather than a component pin pad.
fn source_pin_for_state(
    env: &RouteEnv<'_>,
    connection: &Connection,
    attach: &AttachSources,
    state: usize,
) -> Option<PinKey> {
    if env
        .pin_states
        .get(&connection.from)
        .is_some_and(|states| states.binary_search(&state).is_ok())
    {
        return Some(connection.from.clone());
    }
    for pin in &attach.pins {
        if env
            .pin_states
            .get(pin)
            .is_some_and(|states| states.binary_search(&state).is_ok())
        {
            return Some(pin.clone());
        }
    }
    None
}

/// Grid states covered by the copper of one route on its net: trace copper
/// cells strictly inside the trace width and via copper cells on every layer of
/// the via shape. Sorted and deduplicated.
fn route_copper_states(
    board: &Board,
    grid: &crate::grid::Grid,
    route: &RouteCopper,
    net: usize,
) -> Vec<usize> {
    let cells = grid.cells();
    let layers = board.layers.len();
    let mut states = Vec::new();
    for trace in &route.traces {
        if trace.net != net || trace.layer >= layers || trace.points.len() < 2 {
            continue;
        }
        let reach = trace_reach(trace);
        let mut bbox = BBox::new(trace.points[0], trace.points[0]);
        for &point in &trace.points[1..] {
            bbox = bbox.union(BBox::new(point, point));
        }
        let Some((x0, x1, y0, y1)) = grid.bbox_cells(bbox.expanded(reach)) else {
            continue;
        };
        for y in y0..=y1 {
            for x in x0..=x1 {
                let cell = y * grid.width + x;
                if trace_covers_point(trace, grid.center(cell)) {
                    states.push(trace.layer * cells + cell);
                }
            }
        }
    }
    for via in &route.vias {
        if via.net != net {
            continue;
        }
        let Some(definition) = board.vias.get(via.def) else {
            continue;
        };
        for (layer, shape) in &definition.shapes {
            if *layer >= layers {
                continue;
            }
            let Some((x0, x1, y0, y1)) = grid.bbox_cells(via_shape_bbox(shape, via.center)) else {
                continue;
            };
            for y in y0..=y1 {
                for x in x0..=x1 {
                    let cell = y * grid.width + x;
                    if via_shape_contains(shape, via.center, grid.center(cell)) {
                        states.push(*layer * cells + cell);
                    }
                }
            }
        }
    }
    states.sort_unstable();
    states.dedup();
    states
}

/// Strict interior reach of a trace: the copper edge itself is excluded so a
/// mid-trace attach point is always inside the owner's copper, not merely
/// touching its boundary. A trace narrower than one grid cell keeps its
/// centerline cells.
fn trace_reach(trace: &Trace) -> i64 {
    let half = trace.width.max(1) / 2;
    if trace.width >= 2 {
        (half - 1).max(0)
    } else {
        0
    }
}

fn trace_covers_point(trace: &Trace, point: Point) -> bool {
    if trace.points.len() < 2 {
        return false;
    }
    let reach = trace_reach(trace);
    trace.points.windows(2).any(|pair| match pair {
        [first, second] => point_segment_within(point, *first, *second, reach),
        _ => false,
    })
}

/// True when the point lies strictly inside a via copper shape. The padstack
/// shapes are relative to the via center. Polygon via shapes keep their filled
/// area (the router models them as pads).
fn via_shape_contains(shape: &Shape, center: Point, point: Point) -> bool {
    shape.contains_inflated(Point::new(point.x - center.x, point.y - center.y), -1)
}

/// Bounding box of a via padstack shape translated to the via center.
fn via_shape_bbox(shape: &Shape, center: Point) -> BBox {
    let bbox = shape.bbox();
    BBox::new(
        Point::new(bbox.min.x + center.x, bbox.min.y + center.y),
        Point::new(bbox.max.x + center.x, bbox.max.y + center.y),
    )
}

/// True when the route's own copper covers the linear grid state (layer, cell).
fn route_covers_state(
    board: &Board,
    grid: &crate::grid::Grid,
    route: &RouteCopper,
    state: usize,
) -> bool {
    let cells = grid.cells();
    if cells == 0 {
        return false;
    }
    let layer = state / cells;
    let cell = state % cells;
    if layer >= board.layers.len() || cell >= cells {
        return false;
    }
    let point = grid.center(cell);
    if route
        .traces
        .iter()
        .any(|trace| trace.layer == layer && trace_covers_point(trace, point))
    {
        return true;
    }
    route.vias.iter().any(|via| {
        board.vias.get(via.def).is_some_and(|definition| {
            definition.shapes.iter().any(|(via_layer, shape)| {
                *via_layer == layer && via_shape_contains(shape, via.center, point)
            })
        })
    })
}

/// Transitive closure of roots under copper dependencies: every route in the
/// result is a root or depends directly or transitively on a route in the
/// result. Sorted and deduplicated.
fn copper_dependent_closure(routes: &[Option<RouteCopper>], roots: &[usize]) -> Vec<usize> {
    let mut closure: BTreeSet<usize> = roots.iter().copied().collect();
    loop {
        let mut grew = false;
        for (index, route) in routes.iter().enumerate() {
            let Some(owner) = route
                .as_ref()
                .and_then(|route| route.copper_dep.map(|dependency| dependency.owner))
            else {
                continue;
            };
            if closure.contains(&owner) && closure.insert(index) {
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    closure.into_iter().collect()
}

/// True when any committed route is copper-attached to the given route's copper.
fn route_has_copper_dependents(routes: &[Option<RouteCopper>], index: usize) -> bool {
    routes.iter().flatten().any(|route| {
        route
            .copper_dep
            .is_some_and(|dependency| dependency.owner == index)
    })
}

/// Verifies the copper-dependency invariant: every `copper_dep` points to a
/// distinct committed owner whose copper still covers the recorded attach cell,
/// and the child's own copper covers that cell too. A violation means a branch
/// would be stranded on copper that a later pass removed.
fn validate_copper_dependencies(
    board: &Board,
    grid: &crate::grid::Grid,
    routes: &[Option<RouteCopper>],
) -> Result<(), String> {
    for (index, route) in routes.iter().enumerate() {
        let Some(route) = route else {
            continue;
        };
        let Some(dependency) = route.copper_dep else {
            continue;
        };
        if dependency.owner == index || dependency.owner >= routes.len() {
            return Err(format!(
                "route {index} depends on invalid owner {}",
                dependency.owner
            ));
        }
        let Some(owner) = routes[dependency.owner].as_ref() else {
            return Err(format!(
                "route {index} depends on uncommitted route {}",
                dependency.owner
            ));
        };
        if !route_covers_state(board, grid, owner, dependency.cell) {
            return Err(format!(
                "route {index} attach cell {} is not covered by owner {}",
                dependency.cell, dependency.owner
            ));
        }
        if !route_covers_state(board, grid, route, dependency.cell) {
            return Err(format!(
                "route {index} attach cell {} is not covered by its own copper",
                dependency.cell
            ));
        }
    }
    Ok(())
}

/// Removes every route whose copper dependency is invalid, plus every route
/// that transitively depends on one, so a stranded branch can never be emitted
/// even if a future mutation path breaks the invariant. Returns the number of
/// dropped routes. With a correct construction this is always zero.
fn drop_invalid_copper_attachments(
    board: &Board,
    grid: &crate::grid::Grid,
    routes: &mut [Option<RouteCopper>],
) -> usize {
    let mut invalid: Vec<usize> = Vec::new();
    for (index, route) in routes.iter().enumerate() {
        let Some(route) = route else {
            continue;
        };
        let Some(dependency) = route.copper_dep else {
            continue;
        };
        let owner_valid = dependency.owner != index
            && dependency.owner < routes.len()
            && routes[dependency.owner]
                .as_ref()
                .is_some_and(|owner| route_covers_state(board, grid, owner, dependency.cell));
        let child_valid = route_covers_state(board, grid, route, dependency.cell);
        if !owner_valid || !child_valid {
            invalid.push(index);
        }
    }
    if invalid.is_empty() {
        return 0;
    }
    let closure = copper_dependent_closure(routes, &invalid);
    let mut dropped = 0_usize;
    for index in closure {
        if let Some(route) = routes.get_mut(index)
            && route.take().is_some()
        {
            dropped += 1;
        }
    }
    dropped
}

/// Debug-gated invariant check for route-set commits. Construction keeps the
/// invariant, so release builds do not pay for geometric re-validation; tests
/// and debug runs catch any regression.
fn debug_assert_copper_dependencies(
    board: &Board,
    grid: &crate::grid::Grid,
    routes: &[Option<RouteCopper>],
) {
    debug_assert_eq!(
        validate_copper_dependencies(board, grid, routes),
        Ok(()),
        "copper attach dependency invariant violated"
    );
}

/// Routes one connection with the multi-source attach extension. The trial
/// routes describe the committed routes visible to this attempt; see
/// `attach_source_states`.
fn route_connection_with_attach(
    env: &RouteEnv<'_>,
    searcher: &mut Searcher,
    connection_index: usize,
    connection: &Connection,
    optimizer: bool,
    trial_routes: &[Option<RouteCopper>],
    excluded_routes: &[usize],
) -> Option<RouteCopper> {
    let attach = attach_source_states(
        env,
        connection_index,
        connection,
        trial_routes,
        excluded_routes,
    );
    let pair_guide = diff_pair_guide(env, connection, trial_routes, excluded_routes);
    route_connection(
        env,
        searcher,
        connection,
        optimizer,
        &attach,
        pair_guide.as_ref(),
    )
}

/// Builds the soft coupling guide of a differential-pair follower from the
/// leader's already routed copper.
///
/// The guide is the leader's plan-view polyline and carries the pair's target
/// centre-to-centre pitch as its offset, so the follower is free on the row at
/// the target distance and pays for every grid pitch it deviates. When the
/// partner has no committed route yet the follower routes unguided and the
/// pair still gets its width, exact clearance and length equalization.
fn diff_pair_guide(
    env: &RouteEnv<'_>,
    connection: &Connection,
    trial_routes: &[Option<RouteCopper>],
    excluded_routes: &[usize],
) -> Option<LaneGuide> {
    let link = connection.pair_link.as_ref()?;
    if link.role != PairRole::Follower {
        return None;
    }
    let cells = env.maps.grid.cells();
    let pin_point = |pin: &PinKey| -> Option<Point> {
        let states = env.pin_states.get(pin)?;
        pin_center_from_states(&env.maps.grid, states, cells)
    };
    let own_start = pin_point(&connection.from);
    let own_end = match &connection.to {
        ConnectionTarget::Pin(pin) => pin_point(pin),
        ConnectionTarget::Plane => None,
    };
    let partner_connections = env.net_connections.get(link.partner_net)?;
    let mut best: Option<(f64, LaneGuide)> = None;
    for &index in partner_connections {
        if excluded_routes.contains(&index) {
            continue;
        }
        let Some(route) = trial_routes.get(index).and_then(Option::as_ref) else {
            continue;
        };
        let mut points: Vec<Point> = Vec::new();
        let mut layer = route.traces.first().map_or(0, |trace| trace.layer);
        for trace in &route.traces {
            layer = trace.layer;
            for &point in &trace.points {
                if points.last().copied() != Some(point) {
                    points.push(point);
                }
            }
        }
        if points.len() < 2 {
            continue;
        }
        let (Some(first), Some(last)) = (points.first().copied(), points.last().copied()) else {
            continue;
        };
        let mut score = f64::MAX;
        for own in [own_start, own_end].into_iter().flatten() {
            let d0 = point_distance_f64(own, first);
            let d1 = point_distance_f64(own, last);
            score = score.min(d0.min(d1));
        }
        if best.as_ref().is_none_or(|(current, _)| score < *current) {
            best = Some((
                score,
                LaneGuide {
                    points,
                    layer,
                    weight: DIFF_PAIR_GUIDE_WEIGHT,
                    offset: link.pitch,
                },
            ));
        }
    }
    best.map(|(_, guide)| guide)
}

fn point_distance_f64(first: Point, second: Point) -> f64 {
    let dx = f64_from_i64(first.x - second.x);
    let dy = f64_from_i64(first.y - second.y);
    (dx * dx + dy * dy).sqrt()
}

/// Routes a connection inside a rip-up trial. Main-round retries allow attach
/// sources; repair paths pass false so their soft reroutes stay pin-only.
#[expect(
    clippy::too_many_arguments,
    reason = "the routing environment, active route view and attach mode travel together"
)]
fn route_connection_for_attempt(
    env: &RouteEnv<'_>,
    searcher: &mut Searcher,
    connection_index: usize,
    connection: &Connection,
    optimizer: bool,
    trial_routes: &[Option<RouteCopper>],
    excluded_routes: &[usize],
    attach_allowed: bool,
) -> Option<RouteCopper> {
    if attach_allowed {
        route_connection_with_attach(
            env,
            searcher,
            connection_index,
            connection,
            optimizer,
            trial_routes,
            excluded_routes,
        )
    } else {
        route_connection(
            env,
            searcher,
            connection,
            optimizer,
            &AttachSources::default(),
            None,
        )
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "source/target sets, hard search and attach metadata are resolved in one routing attempt"
)]
fn route_connection(
    env: &RouteEnv<'_>,
    searcher: &mut Searcher,
    connection: &Connection,
    optimizer: bool,
    attach: &AttachSources,
    pair_guide: Option<&LaneGuide>,
) -> Option<RouteCopper> {
    searcher.via_cost = env.via_cost;
    searcher.foreign_penalty = env.foreign_penalty;
    // Hard search keeps legal-only routing: present congestion is charged in
    // soft/rip-up searches only.
    searcher.present_weight = 0;
    searcher.reachability_budget = env.reachability_budget;
    apply_connection_guidance(env, connection, searcher);
    // Dense-bus lane/via guides take precedence; the differential-pair follower
    // guide only fills an otherwise empty soft-guide slot.
    if searcher.lane_guide.is_none()
        && let Some(guide) = pair_guide
    {
        searcher.lane_guide = Some(guide.clone());
    }
    let board = env.board;
    let net = board.nets.get(connection.net)?;
    let map = env.maps.for_class(net.class);
    let cells = env.maps.grid.cells();
    let mut sources = passable_pin_states(
        map,
        &env.maps.grid,
        connection.net,
        env.pin_states.get(&connection.from)?,
    );
    let attach_states: Vec<usize> = attach
        .states
        .iter()
        .copied()
        .filter(|state| map.trace_passable(state / cells, state % cells, connection.net))
        .collect();
    if !attach_states.is_empty() {
        sources.extend(attach_states);
        sources.sort_unstable();
        sources.dedup();
    }
    if sources.is_empty() {
        // Every source pad cell is inside a foreign clearance halo. Starting a
        // trace there would create a DRC violation, so leave the connection
        // unrouted instead of exiting from an illegal cell.
        return None;
    }
    let empty: [usize; 0] = [];
    let (target_cells, target_planes): (Vec<usize>, &[usize]) = match &connection.to {
        ConnectionTarget::Pin(pin) => (
            passable_pin_states(
                map,
                &env.maps.grid,
                connection.net,
                env.pin_states.get(pin)?,
            ),
            &empty,
        ),
        ConnectionTarget::Plane => (
            Vec::new(),
            env.planes_by_net
                .get(&connection.net)
                .map_or(&empty, Vec::as_slice),
        ),
    };
    let via_links = via_links_for_class(env.via_links, net.class);
    searcher.gpu_map = Some(GpuMapRef {
        snapshot_id: env.maps.snapshot_id,
        snapshot_version: env.maps.snapshot_version,
        class: net.class.min(env.maps.maps.len().saturating_sub(1)),
    });
    let path = searcher.find_path(
        map,
        board,
        connection.net,
        &sources,
        &target_cells,
        target_planes,
        env.history,
        false,
        via_links,
    )?;
    // An optimizer candidate that spans a single fine cell would replace a
    // routed connection with empty copper: multi-pin attach sources can include
    // the other endpoint's pad cells, so treat a trivial path as no candidate
    // instead of accepting zero cost.
    if optimizer && path.len() < 2 {
        return None;
    }
    // Remember which pad or copper anchor actually starts the path. A path that
    // starts on routed copper of an owner route records a copper dependency so
    // later rip-up, repair and optimizer passes carry its children with it.
    // Later component lookups must use this real anchor, not the declared
    // `from`, or they would overstate which pins this copper connects.
    let first_state = *path.first()?;
    let (actual_source, copper_dep) =
        match source_pin_for_state(env, connection, attach, first_state) {
            Some(pin) => (pin, None),
            None => match attach.copper_owner(first_state) {
                Some(owner) => {
                    let anchor = attach
                        .owner_anchor(owner)
                        .cloned()
                        .unwrap_or_else(|| connection.from.clone());
                    (
                        anchor,
                        Some(CopperDependency {
                            owner,
                            cell: first_state,
                        }),
                    )
                }
                // Sources are either component pads or owner copper; this
                // fallback keeps the declared pin when neither matches.
                None => (connection.from.clone(), None),
            },
        };
    // Guided dense-bus links keep their grid path: the geometric shortcut pass
    // knows nothing about the planned lanes, so simplifying would cut across
    // lanes that are routed later. Collinear reduction is still applied inside
    // `path_to_copper`, so the wire stays compact without leaving the lane.
    let optimize = optimizer
        && connection.lane_guide.is_none()
        && connection.via_guide.is_none()
        && pair_guide.is_none();
    let mut copper = path_to_copper(
        board,
        &env.maps.grid,
        &path,
        connection.net,
        map,
        optimize,
        env.angle_restriction,
        connection.trace_width,
    )?;
    copper.attach_source = if actual_source == connection.from {
        None
    } else {
        Some(actual_source)
    };
    copper.copper_dep = copper_dep;
    for (index, first) in copper.vias.iter().enumerate() {
        for second in copper.vias.iter().skip(index + 1) {
            if env
                .maps
                .dfm()
                .vias_conflict_hole_spacing(board, first, second)
            {
                return None;
            }
        }
    }
    Some(copper)
}

fn passable_pin_states(
    map: &crate::grid::ObstacleMap,
    grid: &crate::grid::Grid,
    net: usize,
    states: &[usize],
) -> Vec<usize> {
    let cells = grid.cells();
    states
        .iter()
        .copied()
        .filter(|state| map.trace_passable(state / cells, state % cells, net))
        .collect()
}

fn soft_path(
    env: &RouteEnv<'_>,
    searcher: &mut Searcher,
    connection: &Connection,
    attach_sources: &[usize],
) -> Option<Vec<usize>> {
    searcher.via_cost = env.via_cost;
    searcher.foreign_penalty = env.foreign_penalty;
    searcher.present_weight = env.present_weight;
    searcher.reachability_budget = env.reachability_budget;
    apply_connection_guidance(env, connection, searcher);
    let board = env.board;
    let net = board.nets.get(connection.net)?;
    let map = env.maps.for_class(net.class);
    let pin_sources = env.pin_states.get(&connection.from)?;
    // The soft probe still starts from unfiltered pin cells, but attached pads
    // must be passable on the current map like any hard-search source.
    let merged;
    let sources: &[usize] = if attach_sources.is_empty() {
        pin_sources
    } else {
        let cells = env.maps.grid.cells();
        let mut states = pin_sources.clone();
        states.extend(
            attach_sources
                .iter()
                .copied()
                .filter(|state| map.trace_passable(state / cells, state % cells, connection.net)),
        );
        states.sort_unstable();
        states.dedup();
        merged = states;
        &merged
    };
    let empty: [usize; 0] = [];
    let (target_cells, target_planes): (&[usize], &[usize]) = match &connection.to {
        ConnectionTarget::Pin(pin) => (env.pin_states.get(pin)?, &empty),
        ConnectionTarget::Plane => (
            &empty,
            env.planes_by_net
                .get(&connection.net)
                .map_or(&empty, Vec::as_slice),
        ),
    };
    let via_links = via_links_for_class(env.via_links, net.class);
    searcher.gpu_map = Some(GpuMapRef {
        snapshot_id: env.maps.snapshot_id,
        snapshot_version: env.maps.snapshot_version,
        class: net.class.min(env.maps.maps.len().saturating_sub(1)),
    });
    let path = searcher.find_path(
        map,
        board,
        connection.net,
        sources,
        target_cells,
        target_planes,
        env.history,
        true,
        via_links,
    )?;
    Some(path)
}

#[expect(
    clippy::too_many_lines,
    reason = "blocking-connection detection keeps path geometry and route matching in one pass"
)]
fn soft_blocking_connections(
    args: &RipupArgs<'_>,
    map: &ObstacleMap,
    grid: &crate::grid::Grid,
    connection_index: usize,
    path: &[usize],
    routes: &[Option<RouteCopper>],
) -> HashSet<usize> {
    let Some(connection) = args.connections.get(connection_index) else {
        return HashSet::new();
    };
    let Some(failed_net) = args.board.nets.get(connection.net) else {
        return HashSet::new();
    };
    let failed_width = args
        .board
        .class_width(failed_net.class)
        .max(args.board.default_width)
        .max(1);
    let cells = grid.cells();
    let layers = args.board.layers.len().max(1);
    let mut foreign_nets = HashSet::new();
    let mut centers_by_layer: Vec<Vec<Point>> = vec![Vec::new(); layers];
    for &state in path {
        let layer = state / cells;
        let cell = state % cells;
        if let Some(net) = value_net(map.value(layer, cell))
            && net != connection.net
        {
            foreign_nets.insert(net);
            if let Some(centers) = centers_by_layer.get_mut(layer) {
                centers.push(grid.center(cell));
            }
        }
    }
    if foreign_nets.is_empty() {
        return HashSet::new();
    }
    let mut rip = HashSet::new();
    for (index, route) in routes.iter().enumerate() {
        let Some(route) = route else {
            continue;
        };
        let Some(entry) = args.connections.get(index) else {
            continue;
        };
        if !foreign_nets.contains(&entry.net) {
            continue;
        }
        let Some(route_net) = args.board.nets.get(entry.net) else {
            continue;
        };
        let mut near = false;
        for trace in &route.traces {
            let Some(centers) = centers_by_layer.get(trace.layer) else {
                continue;
            };
            if centers.is_empty() {
                continue;
            }
            let clearance = args.board.clearance(failed_net.class, route_net.class);
            let reach = clearance
                .saturating_add(failed_width / 2)
                .saturating_add(trace.width / 2)
                .saturating_add(grid.pitch);
            for pair in trace.points.windows(2) {
                if let [start, end] = pair
                    && centers
                        .iter()
                        .any(|center| point_segment_within(*center, *start, *end, reach))
                {
                    near = true;
                    break;
                }
            }
            if near {
                break;
            }
        }
        if !near {
            let route_via = args.board.via_clearance_item(entry.net);
            let clearance = args
                .board
                .clearance_between(ClearanceItem::Trace(failed_net.class), route_via);
            let reach = clearance
                .saturating_add(failed_width / 2)
                .saturating_add(grid.pitch);
            'vias: for via in &route.vias {
                let Some(definition) = args.board.vias.get(via.def) else {
                    continue;
                };
                let via_reach = reach.saturating_add(definition.radius);
                let via_reach_sq = i128::from(via_reach) * i128::from(via_reach);
                for (layer, _) in &definition.shapes {
                    let Some(centers) = centers_by_layer.get(*layer) else {
                        continue;
                    };
                    if centers
                        .iter()
                        .any(|center| center.distance_sq(via.center) <= via_reach_sq)
                    {
                        near = true;
                        break 'vias;
                    }
                }
            }
        }
        if near {
            rip.insert(index);
        }
    }
    rip
}

#[expect(
    clippy::too_many_arguments,
    reason = "the copper converter needs board, grid, path, net, map, rules and width override"
)]
fn path_to_copper(
    board: &Board,
    grid: &crate::grid::Grid,
    path: &[usize],
    net: usize,
    map: &ObstacleMap,
    optimizer: bool,
    angle_restriction: AngleRestriction,
    trace_width: Option<i64>,
) -> Option<RouteCopper> {
    let cells = grid.cells();
    let mut runs: Vec<(usize, Vec<Point>)> = Vec::new();
    let mut vias = Vec::new();
    for (index, &state) in path.iter().enumerate() {
        let layer = state / cells;
        let cell = state % cells;
        let point = grid.center(cell);
        if index > 0 {
            let previous_layer = path[index - 1] / cells;
            if previous_layer != layer {
                let class = board.nets.get(net)?.class;
                let definition = selected_via(board, class, previous_layer, layer)?;
                vias.push(Via {
                    net,
                    def: definition,
                    center: point,
                    protected: false,
                });
                runs.push((layer, vec![point]));
                continue;
            }
        }
        if let Some((run_layer, points)) = runs.last_mut() {
            if *run_layer == layer {
                points.push(point);
            } else {
                runs.push((layer, vec![point]));
            }
        } else {
            runs.push((layer, vec![point]));
        }
    }
    let width = trace_width.unwrap_or_else(|| {
        board
            .class_width(board.nets.get(net).map_or(0, |entry| entry.class))
            .max(board.default_width)
    });
    let width = width.max(1);
    let mut traces = Vec::new();
    for (layer, points) in runs {
        let points = if optimizer {
            match angle_restriction {
                AngleRestriction::AnyAngle => simplify_path(points, grid, map, layer, net),
                AngleRestriction::FortyFiveDegree => {
                    simplify_path_octilinear(points, grid, map, layer, net)
                }
                AngleRestriction::NinetyDegree => {
                    simplify_path_axis_aligned(points, grid, map, layer, net)
                }
            }
        } else {
            remove_collinear(deduplicate_points(points))
        };
        if points.len() >= 2 {
            traces.push(Trace {
                net,
                layer,
                width,
                points,
                protected: false,
            });
        }
    }
    Some(RouteCopper {
        traces,
        vias,
        attach_source: None,
        copper_dep: None,
    })
}

fn deduplicate_points(points: Vec<Point>) -> Vec<Point> {
    let mut result: Vec<Point> = Vec::with_capacity(points.len());
    for point in points {
        if result.last().copied() != Some(point) {
            result.push(point);
        }
    }
    result
}

fn simplify_path(
    points: Vec<Point>,
    grid: &crate::grid::Grid,
    map: &ObstacleMap,
    layer: usize,
    net: usize,
) -> Vec<Point> {
    let points = deduplicate_points(points);
    if points.len() <= 2 {
        return remove_collinear(points);
    }
    let mut result = vec![points[0]];
    let mut index = 0;
    while index + 1 < points.len() {
        let mut candidate = points.len() - 1;
        while candidate > index + 1
            && !line_clear(grid, map, layer, net, points[index], points[candidate])
        {
            candidate -= 1;
        }
        result.push(points[candidate]);
        index = candidate;
    }
    remove_collinear(result)
}

fn simplify_path_octilinear(
    points: Vec<Point>,
    grid: &crate::grid::Grid,
    map: &ObstacleMap,
    layer: usize,
    net: usize,
) -> Vec<Point> {
    let points = deduplicate_points(points);
    if points.len() <= 1 {
        return points;
    }
    let mut result = vec![points[0]];
    let mut index = 0;
    while index + 1 < points.len() {
        let mut candidate = points.len() - 1;
        let shortcut = loop {
            let shortcut =
                octilinear_shortcut(grid, map, layer, net, points[index], points[candidate]);
            if shortcut.is_some() || candidate == index + 1 {
                break shortcut;
            }
            candidate -= 1;
        };
        if let Some(OctilinearShortcut::Corner(corner)) = shortcut {
            result.push(corner);
        }
        result.push(points[candidate]);
        index = candidate;
    }
    remove_collinear(result)
}

fn simplify_path_axis_aligned(
    points: Vec<Point>,
    grid: &crate::grid::Grid,
    map: &ObstacleMap,
    layer: usize,
    net: usize,
) -> Vec<Point> {
    let points = deduplicate_points(points);
    if points.len() <= 1 {
        return points;
    }
    let mut result = vec![points[0]];
    let mut index = 0;
    while index + 1 < points.len() {
        let mut candidate = points.len() - 1;
        let shortcut = loop {
            let shortcut =
                axis_aligned_shortcut(grid, map, layer, net, points[index], points[candidate]);
            if shortcut.is_some() || candidate == index + 1 {
                break shortcut;
            }
            candidate -= 1;
        };
        if let Some(AxisAlignedShortcut::Corner(corner)) = shortcut {
            result.push(corner);
        }
        result.push(points[candidate]);
        index = candidate;
    }
    remove_collinear(result)
}

fn octilinear(start: Point, end: Point) -> bool {
    let dx = (end.x - start.x).abs();
    let dy = (end.y - start.y).abs();
    dx == 0 || dy == 0 || dx == dy
}

/// Counts existing input traces that do not satisfy an angle policy. Fixed
/// copper is never rewritten by the router, so callers report it separately.
#[must_use]
pub fn non_compliant_fixed_trace_count(board: &Board, angle: AngleRestriction) -> usize {
    board
        .traces
        .iter()
        .filter(|trace| {
            trace.points.windows(2).any(|pair| {
                pair.first()
                    .zip(pair.get(1))
                    .is_some_and(|(start, end)| !angle.allows(*start, *end))
            })
        })
        .count()
}

/// Counts routed traces that are narrower than their net class's nominal width.
#[must_use]
pub fn reduced_width_trace_count(board: &Board, traces: &[Trace]) -> usize {
    traces
        .iter()
        .filter(|trace| {
            board.nets.get(trace.net).is_some_and(|net| {
                let nominal = board.class_width(net.class).max(board.default_width).max(1);
                trace.width < nominal
            })
        })
        .count()
}

enum AxisAlignedShortcut {
    Direct,
    Corner(Point),
}

/// Returns the shape of a clear one- or two-segment axis-aligned connection,
/// or `None` when no such connection exists.
fn axis_aligned_shortcut(
    grid: &crate::grid::Grid,
    map: &ObstacleMap,
    layer: usize,
    net: usize,
    start: Point,
    end: Point,
) -> Option<AxisAlignedShortcut> {
    if (start.x == end.x || start.y == end.y) && line_clear(grid, map, layer, net, start, end) {
        return Some(AxisAlignedShortcut::Direct);
    }
    let corners = [Point::new(end.x, start.y), Point::new(start.x, end.y)];
    let mut best = None;
    let mut best_cost = i64::MAX;
    for corner in corners {
        if corner == start || corner == end {
            continue;
        }
        if !line_clear(grid, map, layer, net, start, corner)
            || !line_clear(grid, map, layer, net, corner, end)
        {
            continue;
        }
        let cost = axis_aligned_cost(start, corner).saturating_add(axis_aligned_cost(corner, end));
        if cost < best_cost {
            best_cost = cost;
            best = Some(corner);
        }
    }
    best.map(AxisAlignedShortcut::Corner)
}

fn axis_aligned_cost(start: Point, end: Point) -> i64 {
    (end.x - start.x)
        .abs()
        .saturating_add((end.y - start.y).abs())
}

enum OctilinearShortcut {
    Direct,
    Corner(Point),
}

/// Returns the shape of a clear one- or two-segment octilinear connection, or
/// `None` when no such connection exists.
fn octilinear_shortcut(
    grid: &crate::grid::Grid,
    map: &ObstacleMap,
    layer: usize,
    net: usize,
    start: Point,
    end: Point,
) -> Option<OctilinearShortcut> {
    if octilinear(start, end) && line_clear(grid, map, layer, net, start, end) {
        return Some(OctilinearShortcut::Direct);
    }
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let ax = dx.abs();
    let ay = dy.abs();
    let sx = dx.signum();
    let sy = dy.signum();
    let mut candidates = Vec::with_capacity(4);
    if ax > ay {
        candidates.push(Point::new(start.x + sx * ay, start.y + sy * ay));
        candidates.push(Point::new(start.x + sx * (ax - ay), start.y));
    } else if ay > ax {
        candidates.push(Point::new(start.x + sx * ax, start.y + sy * ax));
        candidates.push(Point::new(start.x, start.y + sy * (ay - ax)));
    }
    candidates.push(Point::new(end.x, start.y));
    candidates.push(Point::new(start.x, end.y));
    let mut best = None;
    let mut best_cost = i64::MAX;
    for corner in candidates {
        if corner == start || corner == end {
            continue;
        }
        if !line_clear(grid, map, layer, net, start, corner)
            || !line_clear(grid, map, layer, net, corner, end)
        {
            continue;
        }
        let cost = octilinear_cost(start, corner).saturating_add(octilinear_cost(corner, end));
        if cost < best_cost {
            best_cost = cost;
            best = Some(corner);
        }
    }
    best.map(OctilinearShortcut::Corner)
}

fn octilinear_cost(start: Point, end: Point) -> i64 {
    let dx = (end.x - start.x).abs();
    let dy = (end.y - start.y).abs();
    let diagonal = dx.min(dy);
    let straight = dx.max(dy) - diagonal;
    diagonal
        .saturating_mul(14)
        .saturating_add(straight.saturating_mul(10))
}

fn remove_collinear(points: Vec<Point>) -> Vec<Point> {
    let mut result: Vec<Point> = Vec::with_capacity(points.len());
    for point in points {
        if result.len() >= 2 {
            let first = result[result.len() - 2];
            let second = result[result.len() - 1];
            let cross = i128::from(second.x - first.x) * i128::from(point.y - first.y)
                - i128::from(second.y - first.y) * i128::from(point.x - first.x);
            if cross == 0 {
                result.pop();
            }
        }
        result.push(point);
    }
    result
}

fn line_clear(
    grid: &crate::grid::Grid,
    map: &ObstacleMap,
    layer: usize,
    net: usize,
    start: Point,
    end: Point,
) -> bool {
    let Some(start_cell) = grid.cell_of(start) else {
        return false;
    };
    let Some(end_cell) = grid.cell_of(end) else {
        return false;
    };
    let (start_x, start_y) = grid.cell_xy(start_cell);
    let (end_x, end_y) = grid.cell_xy(end_cell);
    let mut x = i64::try_from(start_x).unwrap_or(0);
    let mut y = i64::try_from(start_y).unwrap_or(0);
    let target_x = i64::try_from(end_x).unwrap_or(0);
    let target_y = i64::try_from(end_y).unwrap_or(0);
    let dx = (target_x - x).abs();
    let dy = (target_y - y).abs();
    let step_x = if target_x >= x { 1 } else { -1 };
    let step_y = if target_y >= y { 1 } else { -1 };
    let mut error = dx - dy;
    loop {
        let Some(cell) = cell_at(grid, x, y) else {
            return false;
        };
        if !map.trace_passable(layer, cell, net) {
            return false;
        }
        if x == target_x && y == target_y {
            return true;
        }
        let twice = error * 2;
        let mut next_x = x;
        let mut next_y = y;
        if twice > -dy {
            error -= dy;
            next_x += step_x;
        }
        if twice < dx {
            error += dx;
            next_y += step_y;
        }
        if next_x != x && next_y != y {
            let Some(side_x) = cell_at(grid, next_x, y) else {
                return false;
            };
            let Some(side_y) = cell_at(grid, x, next_y) else {
                return false;
            };
            if !map.trace_passable(layer, side_x, net) || !map.trace_passable(layer, side_y, net) {
                return false;
            }
        }
        x = next_x;
        y = next_y;
    }
}

fn cell_at(grid: &crate::grid::Grid, x: i64, y: i64) -> Option<usize> {
    let x = usize::try_from(x).ok()?;
    let y = usize::try_from(y).ok()?;
    if x >= grid.width || y >= grid.height {
        return None;
    }
    Some(y * grid.width + x)
}

struct Searcher {
    grid: crate::grid::Grid,
    cells: usize,
    data: Vec<u64>,
    parent: Vec<usize>,
    heap: SearchHeap,
    reach_queue: Vec<usize>,
    generation: u32,
    nodes: u64,
    max_steps: u64,
    search_steps: u64,
    via_cost: u32,
    foreign_penalty: u32,
    present_weight: u32,
    reachability_budget: usize,
    angle_restriction: AngleRestriction,
    layer_penalty: Vec<u32>,
    lane_guide: Option<LaneGuide>,
    via_guide: Option<ViaGuide>,
    forbid_vias: bool,
    coarse: Option<Arc<crate::gcell::GcellGuide>>,
    coarse_corridor: Vec<u64>,
    coarse_near: Vec<u64>,
    coarse_touched: Vec<u32>,
    control: Option<RouteControl>,
    gpu: Option<Arc<GpuSearchRuntime>>,
    gpu_map: Option<GpuMapRef>,
    gpu_mode: GpuSearchMode,
    gpu_prune: Option<(Vec<u32>, u32)>,
}

impl Searcher {
    fn new(grid: crate::grid::Grid, layers: usize) -> Self {
        let size = grid.cells().saturating_mul(layers.max(1));
        Self {
            grid,
            cells: grid.cells(),
            data: vec![0; size],
            parent: vec![0; size],
            heap: RadixHeapMap::new(),
            reach_queue: Vec::new(),
            generation: 0,
            nodes: 0,
            max_steps: 0,
            search_steps: 0,
            via_cost: 80,
            foreign_penalty: 200,
            present_weight: 0,
            reachability_budget: 100_000,
            angle_restriction: AngleRestriction::FortyFiveDegree,
            layer_penalty: vec![0; layers.max(1)],
            lane_guide: None,
            via_guide: None,
            forbid_vias: false,
            coarse: None,
            coarse_corridor: Vec::new(),
            coarse_near: Vec::new(),
            coarse_touched: Vec::new(),
            control: None,
            gpu: None,
            gpu_map: None,
            gpu_mode: GpuSearchMode::Prune,
            gpu_prune: None,
        }
    }

    fn begin(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.data.fill(0);
            self.generation = 1;
        }
    }

    /// Installs a coarse corridor guide, or clears the previous one.
    fn install_coarse(&mut self, guide: Option<Arc<crate::gcell::GcellGuide>>) {
        for &cell in &self.coarse_touched {
            let index = usize::try_from(cell).unwrap_or(usize::MAX);
            if let Some(slot) = self.coarse_corridor.get_mut(index) {
                *slot = 0;
            }
            if let Some(slot) = self.coarse_near.get_mut(index) {
                *slot = 0;
            }
        }
        self.coarse_touched.clear();
        let Some(guide) = guide else {
            self.coarse = None;
            return;
        };
        let gcells = guide.gcells();
        if self.coarse_corridor.len() != gcells {
            self.coarse_corridor = vec![0; gcells];
            self.coarse_near = vec![0; gcells];
        }
        for &(cell, mask) in guide.corridor() {
            let index = usize::try_from(cell).unwrap_or(usize::MAX);
            if index >= gcells {
                continue;
            }
            if self.coarse_corridor[index] == 0 && self.coarse_near[index] == 0 {
                self.coarse_touched.push(cell);
            }
            self.coarse_corridor[index] |= mask;
        }
        for &(cell, mask) in guide.near() {
            let index = usize::try_from(cell).unwrap_or(usize::MAX);
            if index >= gcells {
                continue;
            }
            if self.coarse_corridor[index] == 0 && self.coarse_near[index] == 0 {
                self.coarse_touched.push(cell);
            }
            self.coarse_near[index] |= mask;
        }
        self.coarse = Some(guide);
    }

    /// Whether present-congestion cost is active for this search. Callers that
    /// prepare an accelerated search request (for example the GPU hybrid
    /// pathfinder) must fall back to the CPU search when this returns true,
    /// because the present surface is not modelled in their cost field.
    pub(crate) fn present_congestion_active(&self, map: &ObstacleMap, soft: bool) -> bool {
        soft && self.present_weight > 0 && !map.present.is_empty()
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the search needs the board, maps, pins and via topology"
    )]
    fn find_path(
        &mut self,
        map: &ObstacleMap,
        board: &Board,
        net: usize,
        sources: &[usize],
        targets: &[usize],
        target_planes: &[usize],
        history: &[u32],
        soft: bool,
        via_links: &[Vec<ViaLink>],
    ) -> Option<Vec<usize>> {
        if sources.is_empty() || (targets.is_empty() && target_planes.is_empty()) {
            return None;
        }
        let mut heap = std::mem::take(&mut self.heap);
        heap.clear();
        self.gpu_prune = None;
        let result = self.search(
            map,
            board,
            net,
            sources,
            targets,
            target_planes,
            history,
            soft,
            via_links,
            &mut heap,
        );
        self.heap = heap;
        self.gpu_map = None;
        self.gpu_prune = None;
        result
    }

    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "the search needs the board, maps, pins and via topology"
    )]
    fn search(
        &mut self,
        map: &ObstacleMap,
        board: &Board,
        net: usize,
        sources: &[usize],
        targets: &[usize],
        target_planes: &[usize],
        history: &[u32],
        soft: bool,
        via_links: &[Vec<ViaLink>],
        heap: &mut SearchHeap,
    ) -> Option<Vec<usize>> {
        if self
            .control
            .as_ref()
            .is_some_and(|control| control.check_stop().is_some())
        {
            return None;
        }
        if target_planes.is_empty()
            && !self.target_reachable(map, board, net, sources, targets, soft, via_links)
        {
            return None;
        }
        let plane_targets: Vec<(usize, &Shape)> = target_planes
            .iter()
            .filter_map(|index| {
                board
                    .planes
                    .get(*index)
                    .map(|plane| (plane.layer, &plane.shape))
            })
            .collect();
        let mut target_boxes =
            target_boxes(&self.grid, self.cells, targets, board.layers.len().max(1));
        target_boxes.extend(plane_target_boxes(&self.grid, board, target_planes));
        self.begin();
        self.search_steps = 0;
        let own = net_value(net);
        let history_active = !history.is_empty();
        let coarse_guide = self.coarse.clone();
        let present_active = self.present_congestion_active(map, soft);
        let generation_bits = u64::from(self.generation) << 32;
        for &source in sources {
            let cell = source % self.cells;
            let (x, y) = self.grid.cell_xy(cell);
            let heuristic = heuristic(x, y, &target_boxes);
            self.data[source] = generation_bits;
            self.parent[source] = usize::MAX;
            heap.push(Reverse(u64::from(heuristic) << 32), source);
        }
        let mut gpu_tried = false;
        while let Some((Reverse(key), state)) = heap.pop() {
            let g_cost = low_u32(key);
            let data = self.data[state];
            if data >> 32 != u64::from(self.generation) || low_u32(data) < g_cost {
                continue;
            }
            self.nodes += 1;
            self.search_steps = self.search_steps.saturating_add(1);
            if self.max_steps > 0 && self.search_steps > self.max_steps {
                return None;
            }
            if self.search_steps.trailing_zeros() >= 8
                && self
                    .control
                    .as_ref()
                    .is_some_and(|control| control.check_stop().is_some())
            {
                return None;
            }
            let layer = state / self.cells;
            let cell = state % self.cells;
            if targets.binary_search(&state).is_ok()
                || plane_target_hit(&self.grid, &plane_targets, layer, cell)
            {
                let path = self.reconstruct(state);
                return Some(path);
            }
            // Hybrid policy: after `gpu_search_min_nodes` CPU A* expansions, ask
            // the exact GPU field once. `searcher.nodes` and `search_steps`
            // keep counting CPU pops only; GPU work is reported separately in
            // `RouteStats::gpu_search`. On fallback the CPU loop continues with
            // its existing heap, parent and generation state untouched.
            if !gpu_tried
                && let Some(runtime) = self.gpu.as_ref()
                && let Some(map_ref) = self.gpu_map
                && self.search_steps >= runtime.min_nodes()
                && (self.max_steps == 0 || self.search_steps < self.max_steps)
            {
                gpu_tried = true;
                if self
                    .control
                    .as_ref()
                    .is_some_and(|control| control.check_stop().is_some())
                {
                    return None;
                }
                let remaining_steps = if self.max_steps == 0 {
                    0
                } else {
                    self.max_steps.saturating_sub(self.search_steps)
                };
                let request = AttemptRequest {
                    map_ref,
                    map,
                    board,
                    net,
                    sources,
                    targets,
                    target_planes,
                    history,
                    soft,
                    via_links,
                    layer_penalty: &self.layer_penalty,
                    via_cost: self.via_cost,
                    foreign_penalty: self.foreign_penalty,
                    angle_restriction: self.angle_restriction,
                    forbid_vias: self.forbid_vias,
                    lane_guided: self.lane_guide.is_some(),
                    via_guided: self.via_guide.is_some(),
                    coarse_guided: self.coarse.is_some(),
                    present_congestion: self.present_congestion_active(map, soft),
                    mode: self.gpu_mode,
                    remaining_steps,
                    control: self.control.as_ref(),
                };
                match crate::gpu_search::attempt(runtime, &request) {
                    AttemptOutcome::Found(path) => return Some(path),
                    AttemptOutcome::Prune { dist, bound } => {
                        self.gpu_prune = Some((dist, bound));
                    }
                    AttemptOutcome::NotFound => return None,
                    AttemptOutcome::Fallback => {}
                }
                if self
                    .control
                    .as_ref()
                    .is_some_and(|control| control.check_stop().is_some())
                {
                    return None;
                }
            }
            // Prune-mode field: a state whose best known cost plus the exact
            // cost-to-go exceeds the optimal bound cannot be on an optimal
            // path. Keeping the CPU heap, heuristic and parent order preserves
            // the CPU route; target pops stay optimal first.
            if self.gpu_prune_prunes(state, g_cost) {
                continue;
            }
            let (cell_x, cell_y) = self.grid.cell_xy(cell);
            let gcur = coarse_guide
                .as_ref()
                .map_or(0, |guide| guide.coarse_cell(cell_x, cell_y));
            let layer_base = layer * self.cells;
            let width = self.grid.width;
            let height = self.grid.height;
            let row_base = cell_y * width;
            let routable_layer = board.layers.get(layer).is_none_or(|entry| entry.signal);
            if routable_layer {
                for &(step_x, step_y, step_cost) in &DIRECTIONS {
                    if step_x != 0 && step_y != 0 && !self.angle_restriction.allows_diagonal() {
                        continue;
                    }
                    let next_x = match step_x {
                        -1 => {
                            if cell_x == 0 {
                                continue;
                            }
                            cell_x - 1
                        }
                        1 => {
                            let value = cell_x + 1;
                            if value >= width {
                                continue;
                            }
                            value
                        }
                        _ => cell_x,
                    };
                    let next_y = match step_y {
                        -1 => {
                            if cell_y == 0 {
                                continue;
                            }
                            cell_y - 1
                        }
                        1 => {
                            let value = cell_y + 1;
                            if value >= height {
                                continue;
                            }
                            value
                        }
                        _ => cell_y,
                    };
                    let next_row = next_y * width;
                    let next_cell = next_row + next_x;
                    let value = map.blocked[layer_base + next_cell];
                    let foreign = value != 0 && value != own;
                    if foreign && (!soft || value == HARD_BLOCK || value == EDGE_BLOCK) {
                        continue;
                    }
                    if step_x != 0 && step_y != 0 {
                        let side_x = row_base + next_x;
                        let side_y = next_row + cell_x;
                        let value_x = map.blocked[layer_base + side_x];
                        let value_y = map.blocked[layer_base + side_y];
                        if !passable(value_x, own, soft) || !passable(value_y, own, soft) {
                            continue;
                        }
                    }
                    let extra = if foreign { self.foreign_penalty } else { 0 };
                    // Present congestion is charged only on foreign-occupied
                    // cells, so own-net copper and open cells stay free. The
                    // load approximates local congestion pressure, not an
                    // exact per-resource occupancy count.
                    let present_extra = if present_active && foreign {
                        present_cost(
                            self.present_weight,
                            u32::from(
                                map.present
                                    .get(layer_base + next_cell)
                                    .copied()
                                    .unwrap_or(0),
                            ),
                        )
                    } else {
                        0
                    };
                    let history_cost = if history_active {
                        history.get(next_cell).copied().unwrap_or(0)
                    } else {
                        0
                    };
                    let layer_extra = self.layer_penalty.get(layer).copied().unwrap_or(0);
                    // The guide is followed in plan view: a path that leaves
                    // the planned lane for another layer (for example a wrap
                    // escaping on the pad layer around the whole board) still
                    // pays the perpendicular distance, so the lane lock cannot
                    // be bypassed by dropping or keeping the wrong layer.
                    let lane_extra = self.lane_guide.as_ref().map_or(0, |guide| {
                        lane_guide_penalty(guide, self.grid.center(next_cell), self.grid.pitch)
                    });
                    let coarse_extra = if let Some(guide) = coarse_guide.as_ref() {
                        let entered_gcell = guide.coarse_cell(next_x, next_y);
                        if entered_gcell == gcur {
                            0
                        } else {
                            coarse_cell_penalty(
                                &self.coarse_corridor,
                                &self.coarse_near,
                                entered_gcell,
                                layer,
                                guide.off_penalty(),
                                guide.near_penalty(),
                                guide.layer_agnostic(),
                            )
                        }
                    } else {
                        0
                    };
                    let next_g = g_cost
                        .saturating_add(step_cost)
                        .saturating_add(layer_extra)
                        .saturating_add(lane_extra)
                        .saturating_add(extra)
                        .saturating_add(present_extra)
                        .saturating_add(history_cost)
                        .saturating_add(coarse_extra);
                    let next_state = layer_base + next_cell;
                    if self.gpu_prune_prunes(next_state, next_g) {
                        continue;
                    }
                    let heuristic = heuristic(next_x, next_y, &target_boxes);
                    self.relax(heap, next_state, next_g, heuristic, state);
                }
            }
            let layer_vias = via_links.get(layer).map_or(&[][..], Vec::as_slice);
            // A dense-bus link with planned via slots may only change layers at
            // those slots: a via anywhere else seals the narrow escape corridor
            // of a neighbouring target pad.
            let slot_ok = self.via_guide.is_none_or(|guide| {
                let center = self.grid.center(cell);
                let tolerance = self.grid.pitch.max(1);
                guide.slots.iter().any(|slot| {
                    (slot.x - center.x).abs() <= tolerance && (slot.y - center.y).abs() <= tolerance
                })
            });
            if !layer_vias.is_empty() && slot_ok && !self.forbid_vias {
                let via_cell_value = map.blocked.get(layer_base + cell).copied().unwrap_or(0);
                let via_foreign = via_cell_value != 0 && via_cell_value != own;
                let present_extra = if present_active && via_foreign {
                    present_cost(
                        self.present_weight,
                        u32::from(map.present.get(layer_base + cell).copied().unwrap_or(0)),
                    )
                } else {
                    0
                };
                let history_cost = if history_active {
                    history.get(cell).copied().unwrap_or(0)
                } else {
                    0
                };
                let via_guide_extra = self.via_guide.map_or(0, |guide| {
                    let center = self.grid.center(cell);
                    let nearest = guide
                        .slots
                        .iter()
                        .map(|slot| slot.distance_sq(center))
                        .min()
                        .unwrap_or(i128::MAX);
                    let squared = i64::try_from(nearest).unwrap_or(i64::MAX);
                    let distance_cells = i64_from_f64(
                        f64_from_i64(squared).sqrt() / f64_from_i64(self.grid.pitch.max(1)),
                    );
                    u32::try_from(distance_cells.max(0))
                        .unwrap_or(u32::MAX)
                        .saturating_mul(guide.weight)
                });
                let via_g = g_cost
                    .saturating_add(self.via_cost)
                    .saturating_add(history_cost)
                    .saturating_add(via_guide_extra)
                    .saturating_add(present_extra);
                let via_heuristic = heuristic(cell_x, cell_y, &target_boxes);
                for link in layer_vias {
                    let Some(definition) = board.vias.get(link.definition) else {
                        continue;
                    };
                    if !definition.shapes.iter().all(|(via_layer, _)| {
                        via_passable_at(map, self.cells, *via_layer, cell, own)
                    }) {
                        continue;
                    }
                    for &other_layer in &link.other_layers {
                        // The trace on the destination layer starts at this
                        // cell. If it is blocked for the trace map (a pad
                        // halo larger than the via's own clearance), leaving
                        // the via there would start an illegal segment.
                        if !map.trace_passable(other_layer, cell, net) {
                            continue;
                        }
                        let coarse_extra = if let Some(guide) = coarse_guide.as_ref() {
                            coarse_cell_penalty(
                                &self.coarse_corridor,
                                &self.coarse_near,
                                gcur,
                                other_layer,
                                guide.off_penalty(),
                                guide.near_penalty(),
                                guide.layer_agnostic(),
                            )
                        } else {
                            0
                        };
                        let next_state = other_layer * self.cells + cell;
                        let via_cost = via_g.saturating_add(coarse_extra);
                        if self.gpu_prune_prunes(next_state, via_cost) {
                            continue;
                        }
                        self.relax(heap, next_state, via_cost, via_heuristic, state);
                    }
                }
            }
        }
        None
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "reverse reachability mirrors the forward neighbor rules"
    )]
    fn target_reachable(
        &mut self,
        map: &ObstacleMap,
        board: &Board,
        net: usize,
        sources: &[usize],
        targets: &[usize],
        soft: bool,
        via_links: &[Vec<ViaLink>],
    ) -> bool {
        if targets.is_empty() || sources.is_empty() {
            return true;
        }
        if self.reachability_budget == 0 || targets.len() > self.reachability_budget {
            return true;
        }
        let own = net_value(net);
        let cells = self.cells;
        let width = self.grid.width;
        let height = self.grid.height;
        self.begin();
        let generation = self.generation;
        let mut queue = std::mem::take(&mut self.reach_queue);
        queue.clear();
        for &target in targets {
            if self.data[target] >> 32 != u64::from(generation) {
                self.data[target] = u64::from(generation) << 32;
                queue.push(target);
            }
        }
        let mut head = 0_usize;
        let mut expanded = 0_usize;
        let mut reachable = false;
        while head < queue.len() {
            let state = queue[head];
            head += 1;
            // Sources are sorted and deduplicated by the routing callers; a
            // multi-source attach can make this list large, so keep membership
            // logarithmic instead of scanning it per expanded state.
            if sources.binary_search(&state).is_ok() {
                reachable = true;
                break;
            }
            if expanded >= self.reachability_budget {
                reachable = true;
                break;
            }
            expanded += 1;
            let layer = state / cells;
            let cell = state % cells;
            let layer_base = layer * cells;
            let (x, y) = self.grid.cell_xy(cell);
            if passable(map.blocked[layer_base + cell], own, soft) {
                for &(dx, dy, _) in &DIRECTIONS {
                    if dx != 0 && dy != 0 && !self.angle_restriction.allows_diagonal() {
                        continue;
                    }
                    let prev_x = match dx {
                        -1 => x.checked_add(1),
                        1 => x.checked_sub(1),
                        _ => Some(x),
                    };
                    let prev_y = match dy {
                        -1 => y.checked_add(1),
                        1 => y.checked_sub(1),
                        _ => Some(y),
                    };
                    let (Some(prev_x), Some(prev_y)) = (prev_x, prev_y) else {
                        continue;
                    };
                    if prev_x >= width || prev_y >= height {
                        continue;
                    }
                    if dx != 0 && dy != 0 {
                        let side_x = y * width + prev_x;
                        let side_y = prev_y * width + x;
                        if !passable(map.blocked[layer_base + side_x], own, soft)
                            || !passable(map.blocked[layer_base + side_y], own, soft)
                        {
                            continue;
                        }
                    }
                    let prev_cell = prev_y * width + prev_x;
                    let prev_state = layer_base + prev_cell;
                    if self.data[prev_state] >> 32 != u64::from(generation) {
                        self.data[prev_state] = u64::from(generation) << 32;
                        queue.push(prev_state);
                    }
                }
            }
            for link in via_links.get(layer).map_or(&[][..], Vec::as_slice) {
                let Some(definition) = board.vias.get(link.definition) else {
                    continue;
                };
                if !definition
                    .shapes
                    .iter()
                    .all(|(via_layer, _)| via_passable_at(map, cells, *via_layer, cell, own))
                {
                    continue;
                }
                for &other_layer in &link.other_layers {
                    let prev_state = other_layer * cells + cell;
                    if self.data[prev_state] >> 32 != u64::from(generation) {
                        self.data[prev_state] = u64::from(generation) << 32;
                        queue.push(prev_state);
                    }
                }
            }
        }
        self.reach_queue = queue;
        reachable
    }

    fn relax(
        &mut self,
        heap: &mut SearchHeap,
        state: usize,
        cost: u32,
        heuristic: u32,
        parent: usize,
    ) {
        let data = self.data[state];
        let known = data >> 32 == u64::from(self.generation);
        if !known || cost < low_u32(data) {
            self.data[state] = (u64::from(self.generation) << 32) | u64::from(cost);
            self.parent[state] = parent;
            let key = (u64::from(cost.saturating_add(heuristic)) << 32) | u64::from(cost);
            heap.push(Reverse(key), state);
        }
    }

    /// Returns true when the installed prune-mode field proves `state` at
    /// `cost` cannot lie on an optimal source-to-target route.
    fn gpu_prune_prunes(&self, state: usize, cost: u32) -> bool {
        self.gpu_prune.as_ref().is_some_and(|(dist, bound)| {
            dist.get(state)
                .is_some_and(|&remaining| cost.saturating_add(remaining) > *bound)
        })
    }

    fn reconstruct(&self, state: usize) -> Vec<usize> {
        let mut path = Vec::new();
        let mut current = state;
        while current != usize::MAX {
            path.push(current);
            current = self.parent[current];
        }
        path.reverse();
        path
    }
}

fn passable(value: u32, own: u32, soft: bool) -> bool {
    value == 0 || value == own || (soft && value != HARD_BLOCK && value != EDGE_BLOCK)
}

/// Non-negative present-congestion cost for one cell load. The load is capped
/// so a very dense cluster keeps a bounded, non-saturating price.
fn present_cost(weight: u32, load: u32) -> u32 {
    weight.saturating_mul(load.min(PRESENT_LOAD_CAP))
}

fn via_passable_at(map: &ObstacleMap, cells: usize, layer: usize, cell: usize, own: u32) -> bool {
    let index = layer.saturating_mul(cells).saturating_add(cell);
    let value = map.via_blocked.get(index).copied().unwrap_or(HARD_BLOCK);
    value == 0 || value == own
}

fn target_boxes(
    grid: &crate::grid::Grid,
    cells: usize,
    targets: &[usize],
    layers: usize,
) -> Vec<(usize, usize, usize, usize)> {
    let mut boxes: Vec<Option<(usize, usize, usize, usize)>> = vec![None; layers.max(1)];
    let mut result = Vec::new();
    for &target in targets {
        let layer = target / cells;
        let cell = target % cells;
        let (x, y) = grid.cell_xy(cell);
        let box_count = boxes.len();
        let entry = boxes.get_mut(layer % box_count);
        if let Some(entry) = entry {
            *entry = Some(match *entry {
                Some((min_x, min_y, max_x, max_y)) => {
                    (min_x.min(x), min_y.min(y), max_x.max(x), max_y.max(y))
                }
                None => (x, y, x, y),
            });
        }
    }
    for entry in boxes.into_iter().flatten() {
        result.push(entry);
    }
    result
}

fn plane_target_boxes(
    grid: &crate::grid::Grid,
    board: &Board,
    target_planes: &[usize],
) -> Vec<(usize, usize, usize, usize)> {
    let mut result = Vec::new();
    for &index in target_planes {
        let Some(plane) = board.planes.get(index) else {
            continue;
        };
        if let Some((x0, x1, y0, y1)) = grid.bbox_cells(plane.shape.bbox()) {
            result.push((x0, y0, x1, y1));
        }
    }
    result
}

fn plane_target_hit(
    grid: &crate::grid::Grid,
    target_planes: &[(usize, &Shape)],
    layer: usize,
    cell: usize,
) -> bool {
    if target_planes.is_empty() {
        return false;
    }
    let center = grid.center(cell);
    target_planes
        .iter()
        .any(|&(plane_layer, shape)| plane_layer == layer && shape.contains_point(center))
}

fn heuristic(cell_x: usize, cell_y: usize, boxes: &[(usize, usize, usize, usize)]) -> u32 {
    let Some(&first) = boxes.first() else {
        return 0;
    };
    let mut best = box_heuristic(cell_x, cell_y, first);
    for &(min_x, min_y, max_x, max_y) in boxes.iter().skip(1) {
        best = best.min(box_heuristic(cell_x, cell_y, (min_x, min_y, max_x, max_y)));
    }
    best
}

fn box_heuristic(
    cell_x: usize,
    cell_y: usize,
    (min_x, min_y, max_x, max_y): (usize, usize, usize, usize),
) -> u32 {
    let dx = if cell_x < min_x {
        min_x - cell_x
    } else {
        cell_x.saturating_sub(max_x)
    };
    let dy = if cell_y < min_y {
        min_y - cell_y
    } else {
        cell_y.saturating_sub(max_y)
    };
    u32::try_from(dx.max(dy) * 10 + dx.min(dy) * 4).unwrap_or(u32::MAX)
}

fn low_u32(value: u64) -> u32 {
    u32::try_from(value & 0xffff_ffff).unwrap_or(0)
}

#[expect(
    clippy::cast_precision_loss,
    reason = "route costs are bounded by the board size"
)]
fn f64_from_i64(value: i64) -> f64 {
    value as f64
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "grid pitches are small positive board-unit lengths that fit in i64"
)]
fn i64_from_f64(value: f64) -> i64 {
    value.round() as i64
}

#[cfg(test)]
mod tests {
    use crate::bga::BgaEscapeMode;
    use crate::dfm::DfmOptions;
    use crate::geom::{Point, Shape};
    use crate::intent::{IntentNet, NO_CONNECT_OBSTACLE_NET, RoutingIntent};
    use crate::model::{
        Board, Keepout, Layer, Net, NetClass, Pad, PinKey, Plane, Resolution, Trace, Unit, Via,
        ViaDef,
    };

    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::{
        AngleRestriction, Connection, ConnectionTarget, GpuSearchMode, GpuSearchPolicy, LaneGuide,
        LayerBias, OptimizerContext, OptimizerSummary, OscillationPattern, ParallelWorkers,
        RipupArgs, RoundGuardCounters, RoundStats, RoundStopReason, RouteControl, RouteCopper,
        RouteEnv, RoutePhase, RouteProgress, RouteSnapshot, RouteStatus, RouterOptions,
        RoutingResult, Searcher, WIDE_CROSSING_BUS_LINKS, WindowOrder, adopt_best_pass,
        assign_bus_layer_biases, attach_source_states, build_connections, build_maps,
        build_pin_states, build_via_links, connection_indices_by_net, connection_priority,
        create_teardrops, direct_lengths, fanout_offsets, non_compliant_fixed_trace_count,
        octilinear, pin_center, plan_dense_bus_lane_guides, plan_dense_bus_via_guides,
        plane_indices_by_net, repair_unrouted_dense_bus, repair_unrouted_window,
        repair_unrouted_window_alternates, round_guard_reason, round_state_seen, route_board,
        route_board_with_control, route_conflicts, route_connection_with_attach,
        route_exceeds_detour_threshold, route_state_hash, via_links_for_class, window_trial_orders,
    };
    use crate::grid::{MapSet, ObstacleMap, net_value};

    fn two_pin_board() -> Board {
        let first = PinKey {
            component: "U1".to_string(),
            pin: "1".to_string(),
        };
        let second = PinKey {
            component: "U2".to_string(),
            pin: "1".to_string(),
        };
        Board {
            name: "two-pin".to_string(),
            resolution: Resolution {
                unit: Unit::Um,
                value: 10,
            },
            layers: vec![Layer {
                name: "F.Cu".to_string(),
                signal: true,
            }],
            outlines: vec![vec![
                Point::new(0, 0),
                Point::new(20_000, 0),
                Point::new(20_000, 20_000),
                Point::new(0, 20_000),
            ]],
            pads: vec![
                Pad {
                    net: Some(0),
                    pin: first.clone(),
                    layer: 0,
                    is_smd: true,
                    shape: Shape::Circle {
                        center: Point::new(3_000, 5_000),
                        radius: 500,
                    },
                },
                Pad {
                    net: Some(0),
                    pin: second.clone(),
                    layer: 0,
                    is_smd: true,
                    shape: Shape::Circle {
                        center: Point::new(17_000, 5_000),
                        radius: 500,
                    },
                },
            ],
            nets: vec![Net {
                name: "SIG".to_string(),
                class: 0,
                pins: vec![first, second],
                fromto: Vec::new(),
            }],
            classes: vec![NetClass {
                name: "default".to_string(),
                width: 250,
                clearance: 200,
                nets: vec![0],
                explicit_clearance: false,
                use_via: None,
                via_drill: None,
            }],
            clearance_matrix: crate::model::ClearanceMatrix::default(),
            vias: Vec::new(),
            keepouts: Vec::new(),
            planes: Vec::new(),
            traces: Vec::new(),
            placed_vias: Vec::new(),
            components: Vec::new(),
            default_width: 250,
            default_clearance: 200,
            pad_local_clearances: std::collections::HashMap::new(),
        }
    }

    fn many_net_board(count: usize) -> Board {
        let mut board = two_pin_board();
        let height = i64::try_from(count)
            .unwrap_or(0)
            .saturating_mul(500)
            .saturating_add(1_000);
        board.outlines = vec![vec![
            Point::new(0, 0),
            Point::new(20_000, 0),
            Point::new(20_000, height),
            Point::new(0, height),
        ]];
        board.pads.clear();
        board.nets.clear();
        board.classes[0].nets.clear();
        board.classes[0].width = 80;
        board.classes[0].clearance = 80;
        board.default_width = 80;
        board.default_clearance = 80;
        for index in 0..count {
            let component = format!("U{index}");
            let y = i64::try_from(index)
                .unwrap_or(0)
                .saturating_mul(500)
                .saturating_add(500);
            let from = PinKey {
                component: component.clone(),
                pin: "1".to_string(),
            };
            let to = PinKey {
                component: component.clone(),
                pin: "2".to_string(),
            };
            board.pads.push(Pad {
                net: Some(index),
                pin: from.clone(),
                layer: 0,
                is_smd: true,
                shape: Shape::Circle {
                    center: Point::new(3_000, y),
                    radius: 80,
                },
            });
            board.pads.push(Pad {
                net: Some(index),
                pin: to.clone(),
                layer: 0,
                is_smd: true,
                shape: Shape::Circle {
                    center: Point::new(17_000, y),
                    radius: 80,
                },
            });
            board.nets.push(Net {
                name: format!("N{index}"),
                class: 0,
                pins: vec![from, to],
                fromto: Vec::new(),
            });
            board.classes[0].nets.push(index);
        }
        board
    }

    fn rect_shape(x0: i64, y0: i64, x1: i64, y1: i64) -> Shape {
        Shape::Polygon {
            points: vec![
                Point::new(x0, y0),
                Point::new(x1, y0),
                Point::new(x1, y1),
                Point::new(x0, y1),
            ],
        }
    }

    fn smd_pad(net: usize, pin: PinKey, shape: Shape) -> Pad {
        Pad {
            net: Some(net),
            pin,
            layer: 0,
            is_smd: true,
            shape,
        }
    }

    fn neckdown_board() -> Board {
        let source = PinKey {
            component: "MIC1".to_string(),
            pin: "1".to_string(),
        };
        let target = PinKey {
            component: "P3".to_string(),
            pin: "1".to_string(),
        };
        let mut pads = vec![
            smd_pad(
                0,
                source.clone(),
                rect_shape(339_020, 339_820, 348_520, 344_320),
            ),
            smd_pad(
                0,
                target.clone(),
                rect_shape(322_580, 381_160, 337_820, 401_160),
            ),
        ];
        let guards = [
            (352_520, 331_320, 362_020, 335_820),
            (339_020, 331_320, 348_520, 335_820),
            (352_520, 339_820, 362_020, 344_320),
            (339_020, 323_320, 362_020, 327_820),
            (339_020, 348_320, 362_020, 352_820),
            (330_520, 331_320, 335_020, 344_320),
            (366_020, 331_320, 370_520, 344_320),
        ];
        let mut nets = vec![Net {
            name: "SIG".to_string(),
            class: 1,
            pins: vec![source, target],
            fromto: Vec::new(),
        }];
        let mut default_nets = Vec::new();
        for (index, (x0, y0, x1, y1)) in guards.into_iter().enumerate() {
            let net = index + 1;
            let pin = PinKey {
                component: format!("G{net}"),
                pin: "1".to_string(),
            };
            pads.push(smd_pad(net, pin.clone(), rect_shape(x0, y0, x1, y1)));
            nets.push(Net {
                name: format!("G{net}"),
                class: 0,
                pins: vec![pin],
                fromto: Vec::new(),
            });
            default_nets.push(net);
        }
        Board {
            name: "neckdown".to_string(),
            resolution: Resolution {
                unit: Unit::Um,
                value: 10,
            },
            layers: vec![Layer {
                name: "F.Cu".to_string(),
                signal: true,
            }],
            outlines: vec![vec![
                Point::new(300_000, 310_000),
                Point::new(380_000, 310_000),
                Point::new(380_000, 410_000),
                Point::new(300_000, 410_000),
            ]],
            pads,
            nets,
            classes: vec![
                NetClass {
                    name: "default".to_string(),
                    width: 1_524,
                    clearance: 1_524,
                    nets: default_nets,
                    explicit_clearance: false,
                    use_via: None,
                    via_drill: None,
                },
                NetClass {
                    name: "guide_W0.254".to_string(),
                    width: 2_540,
                    clearance: 1_524,
                    nets: vec![0],
                    explicit_clearance: false,
                    use_via: None,
                    via_drill: None,
                },
            ],
            clearance_matrix: crate::model::ClearanceMatrix::default(),
            vias: Vec::new(),
            keepouts: Vec::new(),
            planes: Vec::new(),
            traces: Vec::new(),
            placed_vias: Vec::new(),
            components: Vec::new(),
            default_width: 1_524,
            default_clearance: 1_524,
            pad_local_clearances: std::collections::HashMap::new(),
        }
    }

    fn blocked_round_board() -> Board {
        let mut board = two_pin_board();
        let from = PinKey {
            component: "U3".to_string(),
            pin: "1".to_string(),
        };
        let to = PinKey {
            component: "U4".to_string(),
            pin: "1".to_string(),
        };
        board.pads.push(Pad {
            net: Some(1),
            pin: from.clone(),
            layer: 0,
            is_smd: true,
            shape: Shape::Circle {
                center: Point::new(3_000, 15_000),
                radius: 500,
            },
        });
        board.pads.push(Pad {
            net: Some(1),
            pin: to.clone(),
            layer: 0,
            is_smd: true,
            shape: Shape::Circle {
                center: Point::new(17_000, 15_000),
                radius: 500,
            },
        });
        board.nets.push(Net {
            name: "BLOCKED".to_string(),
            class: 0,
            pins: vec![from, to],
            fromto: Vec::new(),
        });
        board.classes[0].nets = vec![0, 1];
        board.keepouts.push(Keepout {
            name: String::new(),
            layers: vec![0],
            shape: Shape::Polygon {
                points: vec![
                    Point::new(14_000, 12_000),
                    Point::new(20_000, 12_000),
                    Point::new(20_000, 18_000),
                    Point::new(14_000, 18_000),
                ],
            },
        });
        board
    }

    #[test]
    fn routes_two_pins_on_one_layer() {
        let board = two_pin_board();
        let result = route_board(
            &board,
            &RouterOptions {
                map: crate::grid::MapOptions {
                    gpu: false,
                    pitch: Some(100),
                    copper_to_edge: 0,
                    plane_as_obstacle: false,
                    max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                    adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                    adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                    adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                    gpu_adapter: None,
                    gpu_backend: crate::grid::GpuBackend::Auto,
                    gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                    gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                    gpu_policy: crate::grid::GpuPolicy::Auto,
                    gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                    gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                    gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                    present_congestion: false,
                },
                ..RouterOptions::default()
            },
        );
        assert_eq!(result.stats.routed, 1, "unrouted: {:?}", result.unrouted);
        assert_ne!(result.traces.len(), 0);
        assert_eq!(result.vias.len(), 0);
    }

    #[test]
    fn auto_gpu_policy_matches_cpu_routing_and_stays_deterministic() {
        let board = two_pin_board();
        let cpu_options = RouterOptions {
            map: crate::grid::MapOptions {
                gpu: false,
                ..crate::grid::MapOptions::default()
            },
            ..RouterOptions::default()
        };
        let auto_options = RouterOptions {
            map: crate::grid::MapOptions {
                gpu: true,
                gpu_policy: crate::grid::GpuPolicy::Auto,
                ..crate::grid::MapOptions::default()
            },
            ..RouterOptions::default()
        };
        let cpu = route_board(&board, &cpu_options);
        let auto = route_board(&board, &auto_options);
        assert_eq!(cpu.traces, auto.traces);
        assert_eq!(cpu.vias, auto.vias);
        assert_eq!(cpu.stats.routed, auto.stats.routed);
        assert_eq!(auto.stats.gpu_maps, 0, "early builds must stay on CPU");
        assert_eq!(auto.stats.gpu_status.policy, crate::grid::GpuPolicy::Auto);
        assert!(!auto.stats.gpu_status.attempted);
        assert!(!auto.stats.gpu_status.used);
        assert!(
            auto.stats.gpu_status.policy_skips >= 1,
            "the auto policy must record the CPU builds"
        );
        assert!(
            auto.stats
                .gpu_status
                .policy_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("gpu_min_builds"))
        );
        let again = route_board(&board, &auto_options);
        assert_eq!(auto.traces, again.traces);
        assert_eq!(auto.vias, again.vias);
        assert_eq!(
            auto.stats.gpu_status.policy_skips,
            again.stats.gpu_status.policy_skips
        );
    }

    #[test]
    fn routes_unconnected_pin_to_plane() {
        let mut board = two_pin_board();
        board.planes.push(Plane {
            net: 0,
            layer: 0,
            shape: Shape::Polygon {
                points: vec![
                    Point::new(0, 0),
                    Point::new(6_000, 0),
                    Point::new(6_000, 10_000),
                    Point::new(0, 10_000),
                ],
            },
        });
        let result = route_board(
            &board,
            &RouterOptions {
                map: crate::grid::MapOptions {
                    gpu: false,
                    pitch: Some(100),
                    copper_to_edge: 0,
                    plane_as_obstacle: false,
                    max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                    adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                    adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                    adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                    gpu_adapter: None,
                    gpu_backend: crate::grid::GpuBackend::Auto,
                    gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                    gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                    gpu_policy: crate::grid::GpuPolicy::Auto,
                    gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                    gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                    gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                    present_congestion: false,
                },
                ..RouterOptions::default()
            },
        );
        assert_eq!(result.stats.connections, 1);
        assert_eq!(result.stats.routed, 1, "unrouted: {:?}", result.unrouted);
        assert!(result.traces.iter().any(|trace| trace.net == 0));
    }

    #[test]
    fn skips_pins_already_connected_by_existing_copper() {
        let mut board = two_pin_board();
        board.traces.push(Trace {
            net: 0,
            layer: 0,
            width: 250,
            points: vec![Point::new(3_000, 5_000), Point::new(17_000, 5_000)],
            protected: false,
        });
        let result = route_board(
            &board,
            &RouterOptions {
                map: crate::grid::MapOptions {
                    gpu: false,
                    pitch: Some(100),
                    copper_to_edge: 0,
                    plane_as_obstacle: false,
                    max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                    adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                    adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                    adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                    gpu_adapter: None,
                    gpu_backend: crate::grid::GpuBackend::Auto,
                    gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                    gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                    gpu_policy: crate::grid::GpuPolicy::Auto,
                    gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                    gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                    gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                    present_congestion: false,
                },
                ..RouterOptions::default()
            },
        );
        assert_eq!(result.stats.connections, 0);
    }

    #[test]
    fn parallel_routing_is_deterministic() {
        let mut board = two_pin_board();
        for net_index in 1..3 {
            let component_a = format!("U{}", net_index * 2 + 1);
            let component_b = format!("U{}", net_index * 2 + 2);
            let y = 5_000 + i64::try_from(net_index).unwrap_or(0) * 4_000;
            let from = PinKey {
                component: component_a,
                pin: "1".to_string(),
            };
            let to = PinKey {
                component: component_b,
                pin: "1".to_string(),
            };
            board.pads.push(Pad {
                net: Some(net_index),
                pin: from.clone(),
                layer: 0,
                is_smd: true,
                shape: Shape::Circle {
                    center: Point::new(3_000, y),
                    radius: 500,
                },
            });
            board.pads.push(Pad {
                net: Some(net_index),
                pin: to.clone(),
                layer: 0,
                is_smd: true,
                shape: Shape::Circle {
                    center: Point::new(17_000, y),
                    radius: 500,
                },
            });
            board.nets.push(Net {
                name: format!("SIG{net_index}"),
                class: 0,
                pins: vec![from, to],
                fromto: Vec::new(),
            });
        }
        board.classes[0].nets = vec![0, 1, 2];
        let options = RouterOptions {
            map: crate::grid::MapOptions {
                gpu: false,
                pitch: Some(100),
                copper_to_edge: 0,
                plane_as_obstacle: false,
                max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                gpu_adapter: None,
                gpu_backend: crate::grid::GpuBackend::Auto,
                gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                gpu_policy: crate::grid::GpuPolicy::Auto,
                gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                present_congestion: false,
            },
            max_threads: 2,
            ..RouterOptions::default()
        };
        let first = route_board(&board, &options);
        let second = route_board(&board, &options);
        assert_eq!(first.stats.routed, 3);
        assert_eq!(first.traces, second.traces);
        assert_eq!(first.vias, second.vias);
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one fixture builds a dense fanout board and compares both modes"
    )]
    fn fanout_places_vias_for_dense_component() {
        let mut board = two_pin_board();
        board.outlines = vec![vec![
            Point::new(0, 0),
            Point::new(120_000, 0),
            Point::new(120_000, 120_000),
            Point::new(0, 120_000),
        ]];
        board.layers.push(Layer {
            name: "B.Cu".to_string(),
            signal: true,
        });
        board.vias.push(ViaDef {
            name: "Via".to_string(),
            shapes: vec![
                (
                    0,
                    Shape::Circle {
                        center: Point::new(0, 0),
                        radius: 4_000,
                    },
                ),
                (
                    1,
                    Shape::Circle {
                        center: Point::new(0, 0),
                        radius: 4_000,
                    },
                ),
            ],
            radius: 4_000,
            drill: None,
        });
        board.pads.clear();
        board.nets.clear();
        for index in 0..16 {
            let row = index / 4;
            let column = index % 4;
            let pin = PinKey {
                component: "BGA".to_string(),
                pin: format!("{index}"),
            };
            board.pads.push(Pad {
                net: Some(index),
                pin: pin.clone(),
                layer: 0,
                is_smd: true,
                shape: Shape::Circle {
                    center: Point::new(
                        20_000 + i64::try_from(column).unwrap_or(0) * 20_000,
                        20_000 + i64::try_from(row).unwrap_or(0) * 20_000,
                    ),
                    radius: 4_000,
                },
            });
            board.nets.push(Net {
                name: format!("N{index}"),
                class: 0,
                pins: vec![pin],
                fromto: Vec::new(),
            });
        }
        board.classes[0].nets = (0..16).collect();
        let without = route_board(
            &board,
            &RouterOptions {
                map: crate::grid::MapOptions {
                    gpu: false,
                    pitch: Some(500),
                    copper_to_edge: 0,
                    plane_as_obstacle: false,
                    max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                    adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                    adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                    adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                    gpu_adapter: None,
                    gpu_backend: crate::grid::GpuBackend::Auto,
                    gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                    gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                    gpu_policy: crate::grid::GpuPolicy::Auto,
                    gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                    gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                    gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                    present_congestion: false,
                },
                max_threads: 1,
                bga_escape: BgaEscapeMode::Off,
                ..RouterOptions::default()
            },
        );
        assert_eq!(without.stats.fanout_vias, 0);
        let with = route_board(
            &board,
            &RouterOptions {
                map: crate::grid::MapOptions {
                    gpu: false,
                    pitch: Some(500),
                    copper_to_edge: 0,
                    plane_as_obstacle: false,
                    max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                    adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                    adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                    adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                    gpu_adapter: None,
                    gpu_backend: crate::grid::GpuBackend::Auto,
                    gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                    gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                    gpu_policy: crate::grid::GpuPolicy::Auto,
                    gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                    gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                    gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                    present_congestion: false,
                },
                max_threads: 1,
                fanout: true,
                fanout_min_pins: 8,
                ..RouterOptions::default()
            },
        );
        assert_ne!(with.stats.fanout_vias, 0);
        assert_eq!(with.vias.len(), with.stats.fanout_vias);
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one fixture builds a 4x4 BGA pad array and checks radial escape vias"
    )]
    fn bga_escape_places_radial_vias_for_detected_array() -> Result<(), String> {
        let mut board = two_pin_board();
        board.outlines = vec![vec![
            Point::new(0, 0),
            Point::new(120_000, 0),
            Point::new(120_000, 120_000),
            Point::new(0, 120_000),
        ]];
        board.layers.push(Layer {
            name: "B.Cu".to_string(),
            signal: true,
        });
        board.vias.push(ViaDef {
            name: "Via".to_string(),
            shapes: vec![
                (
                    0,
                    Shape::Circle {
                        center: Point::new(0, 0),
                        radius: 4_000,
                    },
                ),
                (
                    1,
                    Shape::Circle {
                        center: Point::new(0, 0),
                        radius: 4_000,
                    },
                ),
            ],
            radius: 4_000,
            drill: None,
        });
        board.pads.clear();
        board.nets.clear();
        for index in 0..16 {
            let row = index / 4;
            let column = index % 4;
            let pin = PinKey {
                component: "U9".to_string(),
                pin: format!("{index}"),
            };
            board.pads.push(Pad {
                net: Some(index),
                pin: pin.clone(),
                layer: 0,
                is_smd: true,
                shape: Shape::Circle {
                    center: Point::new(
                        20_000 + i64::try_from(column).unwrap_or(0) * 20_000,
                        20_000 + i64::try_from(row).unwrap_or(0) * 20_000,
                    ),
                    radius: 4_000,
                },
            });
            board.nets.push(Net {
                name: format!("N{index}"),
                class: 0,
                pins: vec![pin],
                fromto: Vec::new(),
            });
        }
        board.classes[0].nets = (0..16).collect();
        let options = RouterOptions {
            map: crate::grid::MapOptions {
                gpu: false,
                pitch: Some(500),
                copper_to_edge: 0,
                plane_as_obstacle: false,
                max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                gpu_adapter: None,
                gpu_backend: crate::grid::GpuBackend::Auto,
                gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                gpu_policy: crate::grid::GpuPolicy::Auto,
                gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                present_congestion: false,
            },
            max_threads: 1,
            fanout: false,
            bga_escape: BgaEscapeMode::Auto,
            ..RouterOptions::default()
        };
        let result = route_board(&board, &options);
        let stats = result
            .stats
            .bga_escape
            .as_ref()
            .ok_or("missing bga escape stats")?;
        assert_eq!(stats.mode, "auto");
        assert_eq!(stats.arrays, 1);
        assert_eq!(stats.components, vec!["U9".to_string()]);
        assert_eq!(stats.candidates, 16);
        assert_eq!(stats.vias, 16);
        assert_eq!(stats.skipped, 0);
        assert_eq!(result.vias.len(), 16);
        assert_eq!(result.stats.fanout_vias, 16);
        assert_eq!(result.traces.len(), 16);
        // Radial outward escape: at least the four corners place their vias
        // outside the pad-array bounding box instead of inward.
        let outside = result.vias.iter().filter(|via| {
            via.center.x < 20_000
                || via.center.x > 80_000
                || via.center.y < 20_000
                || via.center.y > 80_000
        });
        assert!(
            outside.count() >= 4,
            "expected outer-ring vias outside the array; got {:?}",
            result.vias
        );
        // Forced mode accepts dense groups and off mode never runs the stage.
        let forced = route_board(
            &board,
            &RouterOptions {
                bga_escape: BgaEscapeMode::On,
                ..options.clone()
            },
        );
        assert_eq!(
            forced.stats.bga_escape.as_ref().map(|stats| stats.vias),
            Some(16)
        );
        let disabled = route_board(
            &board,
            &RouterOptions {
                bga_escape: BgaEscapeMode::Off,
                ..options
            },
        );
        assert!(disabled.stats.bga_escape.is_none());
        assert_eq!(disabled.vias, Vec::<Via>::new());
        Ok(())
    }

    #[test]
    fn fanout_distance_bounds_control_ring_offsets() {
        let offsets = fanout_offsets(2, 4);
        assert!(
            offsets
                .iter()
                .all(|&(dx, dy)| (2..=4).contains(&dx.abs().max(dy.abs())))
        );
        assert_eq!(offsets.len(), 72);
        assert_eq!(fanout_offsets(0, 0), vec![(0, 0)]);
    }

    #[test]
    fn teardrops_add_stubs_at_pad_junctions() {
        let board = two_pin_board();
        let result = route_board(
            &board,
            &RouterOptions {
                map: crate::grid::MapOptions {
                    gpu: false,
                    pitch: Some(100),
                    copper_to_edge: 0,
                    plane_as_obstacle: false,
                    max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                    adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                    adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                    adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                    gpu_adapter: None,
                    gpu_backend: crate::grid::GpuBackend::Auto,
                    gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                    gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                    gpu_policy: crate::grid::GpuPolicy::Auto,
                    gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                    gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                    gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                    present_congestion: false,
                },
                max_threads: 1,
                teardrops: true,
                ..RouterOptions::default()
            },
        );
        assert_eq!(result.stats.routed, 1);
        assert_ne!(result.stats.teardrops, 0);
        let report = crate::drc::check_board_with_options(
            &board,
            &result.traces,
            &result.vias,
            0,
            &crate::dfm::DfmOptions::default(),
        );
        assert!(report.is_clean(), "violations: {:?}", report.violations);
    }

    #[test]
    fn teardrop_ratios_and_limits_control_geometry() {
        let board = two_pin_board();
        let trace = Trace {
            net: 0,
            layer: 0,
            width: 250,
            points: vec![Point::new(3_000, 5_000), Point::new(8_000, 5_000)],
            protected: false,
        };
        let base = RouterOptions {
            teardrop_width_ratio: 4.0,
            teardrop_length_ratio: 1.0,
            ..RouterOptions::default()
        };
        let (teardrops, _) =
            create_teardrops(&board, std::slice::from_ref(&trace), &[], 100, &base);
        assert_eq!(teardrops.len(), 1);
        assert_eq!(teardrops[0].width, 1_000);
        assert_eq!(teardrops[0].points[1].x - teardrops[0].points[0].x, 250);

        let capped = RouterOptions {
            teardrop_max_width_um: 30.0,
            teardrop_min_length_um: 30.0,
            ..base
        };
        let (teardrops, _) = create_teardrops(&board, &[trace], &[], 100, &capped);
        assert_eq!(teardrops.len(), 1);
        assert_eq!(teardrops[0].width, 300);
        assert_eq!(teardrops[0].points[1].x - teardrops[0].points[0].x, 300);
    }

    #[test]
    fn optimizer_detour_threshold_matches_percent_option() {
        assert!(!route_exceeds_detour_threshold(150, 100, 50.0));
        assert!(route_exceeds_detour_threshold(151, 100, 50.0));
        assert!(!route_exceeds_detour_threshold(101, 100, 50.0));
        assert!(route_exceeds_detour_threshold(121, 100, 20.0));
    }

    #[test]
    fn reachability_budget_zero_disables_pruning() {
        let mut board = two_pin_board();
        board.keepouts.push(Keepout {
            name: String::new(),
            layers: vec![0],
            shape: Shape::Polygon {
                points: vec![
                    Point::new(14_000, 2_000),
                    Point::new(20_000, 2_000),
                    Point::new(20_000, 8_000),
                    Point::new(14_000, 8_000),
                ],
            },
        });
        let result = route_board(
            &board,
            &RouterOptions {
                map: crate::grid::MapOptions {
                    gpu: false,
                    pitch: Some(100),
                    copper_to_edge: 0,
                    plane_as_obstacle: false,
                    max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                    adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                    adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                    adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                    gpu_adapter: None,
                    gpu_backend: crate::grid::GpuBackend::Auto,
                    gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                    gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                    gpu_policy: crate::grid::GpuPolicy::Auto,
                    gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                    gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                    gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                    present_congestion: false,
                },
                max_threads: 1,
                max_steps: 500,
                reachability_budget_cells: 0,
                negotiation_rounds: 1,
                ..RouterOptions::default()
            },
        );
        assert_eq!(result.stats.routed, 0);
        assert!(
            result.stats.nodes >= 500,
            "disabling pruning should exhaust the per-search step limit: {}",
            result.stats.nodes
        );
    }

    #[test]
    fn max_steps_bounds_each_search() {
        let board = two_pin_board();
        let result = route_board(
            &board,
            &RouterOptions {
                map: crate::grid::MapOptions {
                    gpu: false,
                    pitch: Some(100),
                    copper_to_edge: 0,
                    plane_as_obstacle: false,
                    max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                    adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                    adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                    adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                    gpu_adapter: None,
                    gpu_backend: crate::grid::GpuBackend::Auto,
                    gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                    gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                    gpu_policy: crate::grid::GpuPolicy::Auto,
                    gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                    gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                    gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                    present_congestion: false,
                },
                max_threads: 1,
                max_steps: 1,
                ..RouterOptions::default()
            },
        );
        assert_eq!(result.stats.routed, 0);
        assert_eq!(result.stats.unrouted, 1);
    }

    #[test]
    fn default_reachability_budget_is_wide_enough_for_exact_pruning() {
        assert_eq!(RouterOptions::default().reachability_budget_cells, 100_000);
        assert_eq!(
            Searcher::new(
                crate::grid::build_grid(&two_pin_board(), &crate::grid::MapOptions::default()),
                1
            )
            .reachability_budget,
            100_000
        );
    }

    #[test]
    fn unreachable_target_is_pruned_quickly() {
        let mut board = two_pin_board();
        board.keepouts.push(Keepout {
            name: String::new(),
            layers: vec![0],
            shape: Shape::Polygon {
                points: vec![
                    Point::new(14_000, 2_000),
                    Point::new(20_000, 2_000),
                    Point::new(20_000, 8_000),
                    Point::new(14_000, 8_000),
                ],
            },
        });
        let result = route_board(
            &board,
            &RouterOptions {
                map: crate::grid::MapOptions {
                    gpu: false,
                    pitch: Some(100),
                    copper_to_edge: 0,
                    plane_as_obstacle: false,
                    max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                    adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                    adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                    adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                    gpu_adapter: None,
                    gpu_backend: crate::grid::GpuBackend::Auto,
                    gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                    gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                    gpu_policy: crate::grid::GpuPolicy::Auto,
                    gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                    gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                    gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                    present_congestion: false,
                },
                max_threads: 1,
                negotiation_rounds: 1,
                ..RouterOptions::default()
            },
        );
        assert_eq!(result.stats.routed, 0);
        assert_eq!(result.stats.unrouted, 1);
        assert!(
            result.stats.nodes < 100,
            "reachability precheck should avoid exploring the open source component: {} nodes",
            result.stats.nodes
        );
    }

    #[test]
    fn round_stops_after_no_ripup_pass() {
        let board = blocked_round_board();
        let result = route_board(
            &board,
            &RouterOptions {
                map: crate::grid::MapOptions {
                    gpu: false,
                    pitch: Some(100),
                    copper_to_edge: 0,
                    plane_as_obstacle: false,
                    max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                    adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                    adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                    adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                    gpu_adapter: None,
                    gpu_backend: crate::grid::GpuBackend::Auto,
                    gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                    gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                    gpu_policy: crate::grid::GpuPolicy::Auto,
                    gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                    gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                    gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                    present_congestion: false,
                },
                optimizer: false,
                max_threads: 1,
                negotiation_rounds: 2,
                max_passes: 10,
                ..RouterOptions::default()
            },
        );
        assert_eq!(result.stats.routed, 1);
        assert_eq!(result.stats.unrouted, 1);
        assert_eq!(result.stats.passes, 2);
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one test covers all guard stop reasons and pass ceilings"
    )]
    fn configurable_round_guards_report_stop_reasons() {
        let board = blocked_round_board();
        let base = RouterOptions {
            map: crate::grid::MapOptions {
                gpu: false,
                pitch: Some(100),
                copper_to_edge: 0,
                plane_as_obstacle: false,
                max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                gpu_adapter: None,
                gpu_backend: crate::grid::GpuBackend::Auto,
                gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                gpu_policy: crate::grid::GpuPolicy::Auto,
                gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                present_congestion: false,
            },
            optimizer: false,
            max_threads: 1,
            negotiation_rounds: 1,
            max_passes: 10,
            ..RouterOptions::default()
        };
        let cases = [
            ("default", base.clone()),
            (
                "no_progress",
                RouterOptions {
                    pass_no_ripup_limit: 0,
                    ..base.clone()
                },
            ),
            (
                "no_ripup",
                RouterOptions {
                    pass_no_progress_limit: 0,
                    ..base.clone()
                },
            ),
            (
                "no_improvement",
                RouterOptions {
                    pass_no_progress_limit: 0,
                    pass_no_ripup_limit: 0,
                    pass_no_improvement_limit: 1,
                    ..base.clone()
                },
            ),
            (
                "cycle",
                RouterOptions {
                    pass_no_progress_limit: 0,
                    pass_no_ripup_limit: 0,
                    ..base.clone()
                },
            ),
            (
                "max_passes",
                RouterOptions {
                    pass_no_progress_limit: 0,
                    pass_no_ripup_limit: 0,
                    cycle_detection: false,
                    max_passes: 1,
                    ..base.clone()
                },
            ),
            (
                "unlimited_cycle",
                RouterOptions {
                    pass_no_progress_limit: 0,
                    pass_no_ripup_limit: 0,
                    max_passes: 0,
                    ..base.clone()
                },
            ),
        ];
        for (name, options) in cases {
            let result = route_board(&board, &options);
            assert_eq!(result.stats.rounds.len(), 1, "{name}");
            let round = &result.stats.rounds[0];
            assert!(round.best_routed >= round.end_routed, "{name}");
            match name {
                "default" | "no_ripup" => {
                    assert_eq!(round.stopped_by, RoundStopReason::NoRipup, "{name}");
                    assert_eq!(round.passes, 1, "{name}");
                }
                "no_progress" => {
                    assert_eq!(round.stopped_by, RoundStopReason::NoProgress, "{name}");
                    assert_eq!(round.passes, 2, "{name}");
                }
                "no_improvement" => {
                    assert_eq!(round.stopped_by, RoundStopReason::NoImprovement, "{name}");
                    assert_eq!(round.passes, 2, "{name}");
                }
                "cycle" | "unlimited_cycle" => {
                    assert_eq!(round.stopped_by, RoundStopReason::Cycle, "{name}");
                    assert_eq!(round.passes, 2, "{name}");
                }
                "max_passes" => {
                    assert_eq!(round.stopped_by, RoundStopReason::MaxPasses, "{name}");
                    assert_eq!(round.passes, 1, "{name}");
                }
                other => panic!("unexpected case {other}"),
            }
        }
    }

    #[test]
    fn round_guard_priority_covers_ripup_cap_and_progress_separation() {
        let options = RouterOptions {
            max_ripups: 1,
            pass_no_progress_limit: 1,
            pass_no_ripup_limit: 1,
            pass_no_improvement_limit: 1,
            ..RouterOptions::default()
        };
        let counters = RoundGuardCounters {
            stalled: 1,
            unripped: 1,
            plateau: 1,
        };
        assert_eq!(
            round_guard_reason(&options, &counters, true, false, false),
            Some(RoundStopReason::MaxRipups)
        );
        let unlimited = RouterOptions {
            max_ripups: 0,
            ..options.clone()
        };
        assert_eq!(
            round_guard_reason(&unlimited, &counters, false, false, false),
            Some(RoundStopReason::NoProgress)
        );
        let plateau = RoundGuardCounters {
            stalled: 0,
            unripped: 0,
            plateau: 1,
        };
        assert_eq!(
            round_guard_reason(&unlimited, &plateau, false, true, true),
            Some(RoundStopReason::NoImprovement),
            "progress=true with a non-improving routed count is still a plateau"
        );
        let disabled = RouterOptions {
            max_ripups: 0,
            pass_no_progress_limit: 0,
            pass_no_ripup_limit: 0,
            pass_no_improvement_limit: 0,
            ..options
        };
        assert_eq!(
            round_guard_reason(&disabled, &counters, false, true, true),
            None
        );
    }

    #[test]
    fn unlimited_passes_ends_on_completion() {
        let board = two_pin_board();
        let result = route_board(
            &board,
            &RouterOptions {
                map: crate::grid::MapOptions {
                    gpu: false,
                    pitch: Some(100),
                    copper_to_edge: 0,
                    plane_as_obstacle: false,
                    max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                    adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                    adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                    adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                    gpu_adapter: None,
                    gpu_backend: crate::grid::GpuBackend::Auto,
                    gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                    gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                    gpu_policy: crate::grid::GpuPolicy::Auto,
                    gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                    gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                    gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                    present_congestion: false,
                },
                optimizer: false,
                max_threads: 1,
                negotiation_rounds: 1,
                max_passes: 0,
                ..RouterOptions::default()
            },
        );
        assert_eq!(result.stats.routed, 1);
        assert_eq!(result.stats.rounds.len(), 1);
        let round = &result.stats.rounds[0];
        assert_eq!(round.stopped_by, RoundStopReason::Completed);
        assert_eq!(round.passes, 1);
        assert_eq!(round.end_routed, 1);
        assert_eq!(round.best_routed, 1);
    }

    #[test]
    fn cycle_state_includes_remaining_ripup_budget() {
        let routes = vec![None];
        let mut seen = Vec::new();
        assert!(!round_state_seen(&mut seen, &routes, &[0], Some(2)));
        assert!(
            !round_state_seen(&mut seen, &routes, &[0], Some(1)),
            "a different remaining rip-up budget is a different state"
        );
        assert!(round_state_seen(&mut seen, &routes, &[0], Some(2)));
        assert!(
            !round_state_seen(&mut seen, &routes, &[0], None),
            "unlimited rip-ups are a distinct state"
        );
        assert!(round_state_seen(&mut seen, &routes, &[0], None));
    }

    #[test]
    fn best_pass_retention_replaces_a_regressed_final_state() {
        let route = |x: i64| RouteCopper {
            traces: vec![Trace {
                net: 0,
                layer: 0,
                width: 250,
                points: vec![Point::new(x, 0), Point::new(x + 100, 0)],
                protected: false,
            }],
            vias: Vec::new(),
            attach_source: None,
            copper_dep: None,
        };
        let mut routes = vec![Some(route(0)), None];
        let best = vec![Some(route(0)), Some(route(1000))];
        assert!(adopt_best_pass(&mut routes, Some(best), 2, 1));
        assert_eq!(routes.iter().filter(|route| route.is_some()).count(), 2);

        let mut unchanged = vec![Some(route(0)), None];
        assert!(!adopt_best_pass(
            &mut unchanged,
            Some(vec![Some(route(0)), None]),
            1,
            1
        ));
        assert_eq!(unchanged.iter().filter(|route| route.is_some()).count(), 1);
    }

    #[test]
    fn route_state_hash_tracks_routes_and_pending() {
        let empty = vec![None, None];
        assert_eq!(
            route_state_hash(&empty, &[0]),
            route_state_hash(&empty, &[0])
        );
        assert_ne!(
            route_state_hash(&empty, &[0]),
            route_state_hash(&empty, &[1])
        );
        let route = RouteCopper {
            traces: vec![Trace {
                net: 0,
                layer: 0,
                width: 250,
                points: vec![Point::new(0, 0), Point::new(100, 0)],
                protected: false,
            }],
            vias: Vec::new(),
            attach_source: None,
            copper_dep: None,
        };
        let routed = vec![Some(route.clone()), None];
        assert_eq!(
            route_state_hash(&routed, &[1]),
            route_state_hash(&routed, &[1])
        );
        let mut other = routed.clone();
        other[0] = Some(RouteCopper {
            traces: vec![Trace {
                net: 0,
                layer: 0,
                width: 250,
                points: vec![Point::new(0, 0), Point::new(200, 0)],
                protected: false,
            }],
            vias: Vec::new(),
            attach_source: None,
            copper_dep: None,
        });
        assert_ne!(
            route_state_hash(&routed, &[1]),
            route_state_hash(&other, &[1])
        );
    }

    #[test]
    fn stop_priority_is_deterministic() {
        let stop = Arc::new(AtomicBool::new(true));
        let control = RouteControl::unlimited().with_stop(Some(Arc::clone(&stop)));
        assert_eq!(control.check_stop(), Some(RouteStatus::Stopped));

        let cancel = Arc::new(AtomicBool::new(true));
        let control =
            RouteControl::new(None, Some(cancel), None).with_stop(Some(Arc::clone(&stop)));
        assert_eq!(control.check_stop(), Some(RouteStatus::Cancelled));

        let control = RouteControl::new(Some(Duration::ZERO), None, None)
            .with_stop(Some(Arc::new(AtomicBool::new(true))));
        assert_eq!(control.check_stop(), Some(RouteStatus::Stopped));
    }

    #[test]
    fn snapshot_sink_only_reports_strict_global_best_gains() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&seen);
        let sink: super::RouteSnapshotSink = Arc::new(move |snapshot: &RouteSnapshot| {
            if let Ok(mut entries) = captured.lock() {
                entries.push(snapshot.routed);
            }
        });
        let control = RouteControl::unlimited().with_snapshot_sink(Some(sink));
        for routed in [3_usize, 2, 3, 4] {
            control.report_snapshot(&RouteSnapshot {
                traces: Vec::new(),
                vias: Vec::new(),
                connections: 5,
                routed,
                round: Some(1),
                pass: Some(1),
                elapsed_ms: 0,
            });
        }
        let entries = seen
            .lock()
            .map_err(|_| "lock poisoned".to_string())
            .map(|guard| guard.clone());
        assert_eq!(entries.unwrap_or_default(), vec![3, 4]);
    }

    #[test]
    fn snapshots_are_offered_inside_the_round_before_round_completion() {
        let board = blocked_round_board();
        let events = Arc::new(Mutex::new(Vec::new()));
        let snapshot_events = Arc::clone(&events);
        let sink: super::RouteSnapshotSink = Arc::new(move |snapshot: &RouteSnapshot| {
            if let Ok(mut entries) = snapshot_events.lock() {
                entries.push(format!(
                    "snapshot:{}:{}:{}",
                    snapshot.round.unwrap_or(0),
                    snapshot.pass.unwrap_or(0),
                    snapshot.routed
                ));
            }
        });
        let round_events = Arc::clone(&events);
        let control = RouteControl::unlimited()
            .with_snapshot_sink(Some(sink))
            .with_round_progress(Arc::new(move |round: RoundStats| {
                if let Ok(mut entries) = round_events.lock() {
                    entries.push(format!(
                        "round:{}:{}:{}",
                        round.round, round.best_routed, round.end_routed
                    ));
                }
            }));
        let mut options = RouterOptions::default();
        options.map.gpu = false;
        options.map.pitch = Some(100);
        options.optimizer = false;
        options.max_threads = 1;
        options.negotiation_rounds = 1;
        options.portfolio.enabled = false;
        options.portfolio.auto = false;
        let result = route_board_with_control(&board, &options, &control);
        assert_eq!(result.stats.routed, 1);
        assert!(
            result
                .stats
                .rounds
                .iter()
                .all(|round| { round.best_routed >= round.end_routed })
        );
        let entries = events.lock().map_or_default(|guard| guard.clone());
        let snapshot_index = entries
            .iter()
            .position(|entry| entry.starts_with("snapshot:1:1:1"))
            .unwrap_or_else(|| panic!("expected a pass-level snapshot: {entries:?}"));
        let round_index = entries
            .iter()
            .position(|entry| entry.starts_with("round:"))
            .unwrap_or_else(|| panic!("expected a round summary: {entries:?}"));
        assert!(
            snapshot_index < round_index,
            "pass snapshot must be offered before the round summary: {entries:?}"
        );
    }

    #[test]
    fn time_budget_inside_pass_keeps_best_routed_at_least_end_routed() {
        let board = many_net_board(1_000);
        let mut options = RouterOptions::default();
        options.map.gpu = false;
        options.map.pitch = Some(100);
        options.optimizer = false;
        options.max_threads = 1;
        options.negotiation_rounds = 1;
        let pin_pads = board.pin_pads();
        let connections = super::build_connections(&board, &pin_pads, &options);
        assert_eq!(connections.len(), 1_000);
        let net_connections = super::connection_indices_by_net(&connections, board.nets.len());
        let via_links = super::build_via_links(&board);
        let planes_by_net = super::plane_indices_by_net(&board);
        let maps = super::build_maps(&board, &options.map, None, &options.dfm);
        // Keep the budget above process-startup jitter; the 500-connection
        // board still cannot finish inside it.
        let control = RouteControl::new(Some(Duration::from_millis(200)), None, None);
        let context = super::RoundContext {
            board: &board,
            options: &options,
            connections: &connections,
            net_connections: &net_connections,
            via_links: &via_links,
            pin_states: &pin_pads,
            planes_by_net: &planes_by_net,
            fanout_traces: &[],
            fanout_vias: &[],
            workers: None,
            control: &control,
        };
        let mut searcher = super::Searcher::new(maps.grid, board.layers.len());
        searcher.max_steps = options.max_steps;
        searcher.via_cost = options.via_cost;
        searcher.foreign_penalty = options.foreign_net_penalty;
        searcher.reachability_budget = options.reachability_budget_cells;
        searcher.angle_restriction = options.angle_restriction;
        let order: Vec<usize> = (0..connections.len()).collect();
        let outcome = context.route_round(0, &order, &[], &mut searcher, Some(maps));
        assert_eq!(outcome.stop, Some(RouteStatus::TimeBudgetExceeded));
        assert!(
            outcome.end_routed > 0,
            "expected time budget to expire after some routing work"
        );
        assert!(
            outcome.best_routed >= outcome.end_routed,
            "best {} < end {}",
            outcome.best_routed,
            outcome.end_routed
        );
    }

    #[test]
    fn routing_intent_excludes_pour_and_no_connect_nets_from_targets() {
        let mut board = many_net_board(3);
        board.nets[0].name = "GND".to_string();
        board.nets[1].name = NO_CONNECT_OBSTACLE_NET.to_string();
        board.nets[2].name = "SIG".to_string();
        let intent = RoutingIntent {
            schema: Some("easyeda-routing-intent/1".to_string()),
            pour_nets: vec![IntentNet {
                net: "GND".to_string(),
                router_action: "do-not-route".to_string(),
                connection: None,
                unrouted_status: None,
                drc: None,
            }],
            fixed_obstacle_nets: Vec::new(),
        };
        let options = RouterOptions {
            routing_intent: intent,
            ..RouterOptions::default()
        };
        let pin_pads = board.pin_pads();
        let connections = super::build_connections(&board, &pin_pads, &options);
        assert_eq!(connections.len(), 1);
        assert_eq!(connections[0].net, 2);
        let summaries = super::connection_summaries(&board, &options);
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].net, 2);
    }

    #[test]
    fn partial_snapshot_honors_octilinear_style() {
        let mut board = blocked_round_board();
        board.pads[1].shape = Shape::Circle {
            center: Point::new(17_000, 11_000),
            radius: 500,
        };
        let base = RouterOptions {
            map: crate::grid::MapOptions {
                gpu: false,
                pitch: Some(100),
                copper_to_edge: 0,
                plane_as_obstacle: false,
                max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                gpu_adapter: None,
                gpu_backend: crate::grid::GpuBackend::Auto,
                gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                gpu_policy: crate::grid::GpuPolicy::Auto,
                gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                present_congestion: false,
            },
            max_threads: 1,
            negotiation_rounds: 1,
            pass_no_progress_limit: 0,
            pass_no_ripup_limit: 0,
            pass_no_improvement_limit: 0,
            cycle_detection: false,
            angle_restriction: super::AngleRestriction::AnyAngle,
            portfolio: crate::portfolio::PortfolioOptions {
                enabled: false,
                auto: false,
                ..crate::portfolio::PortfolioOptions::default()
            },
            ..RouterOptions::default()
        };
        let run_partial = |octilinear_style: bool| {
            let stop = Arc::new(AtomicBool::new(false));
            let stop_callback = Arc::clone(&stop);
            let progress: Arc<dyn Fn(RouteProgress) + Send + Sync> =
                Arc::new(move |progress: RouteProgress| {
                    if progress.phase == RoutePhase::Routing && progress.routed.unwrap_or(0) > 0 {
                        stop_callback.store(true, Ordering::Relaxed);
                    }
                });
            let control = RouteControl::new(None, None, Some(progress)).with_stop(Some(stop));
            route_board_with_control(
                &board,
                &RouterOptions {
                    octilinear_style,
                    ..base.clone()
                },
                &control,
            )
        };
        let raw = run_partial(false);
        assert_eq!(raw.status, RouteStatus::Stopped);
        assert_eq!(raw.stats.routed, 1);
        assert!(
            raw.traces
                .iter()
                .flat_map(|trace| trace.points.windows(2))
                .any(|pair| pair
                    .first()
                    .zip(pair.get(1))
                    .is_some_and(|(start, end)| !octilinear(*start, *end))),
            "expected a non-octilinear raw segment: {:?}",
            raw.traces
        );
        let styled = run_partial(true);
        assert_eq!(styled.status, RouteStatus::Stopped);
        assert_eq!(styled.stats.routed, raw.stats.routed);
        assert!(
            styled.stats.style_traces > 0,
            "expected the partial snapshot to be rewritten"
        );
        for trace in &styled.traces {
            for pair in trace.points.windows(2) {
                if let [start, end] = pair {
                    assert!(
                        octilinear(*start, *end),
                        "partial trace segment {start:?} -> {end:?} is not octilinear"
                    );
                }
            }
        }
    }

    #[test]
    fn routed_traces_are_rewritten_to_octilinear_segments() {
        let mut board = two_pin_board();
        board.pads[1].shape = Shape::Circle {
            center: Point::new(17_000, 11_000),
            radius: 500,
        };
        let result = route_board(
            &board,
            &RouterOptions {
                map: crate::grid::MapOptions {
                    gpu: false,
                    pitch: Some(100),
                    copper_to_edge: 0,
                    plane_as_obstacle: false,
                    max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                    adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                    adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                    adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                    gpu_adapter: None,
                    gpu_backend: crate::grid::GpuBackend::Auto,
                    gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                    gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                    gpu_policy: crate::grid::GpuPolicy::Auto,
                    gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                    gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                    gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                    present_congestion: false,
                },
                max_threads: 1,
                octilinear_style: true,
                ..RouterOptions::default()
            },
        );
        assert_eq!(result.stats.routed, 1);
        assert_ne!(result.traces, []);
        for trace in &result.traces {
            for pair in trace.points.windows(2) {
                if let [start, end] = pair {
                    assert!(
                        octilinear(*start, *end),
                        "trace segment {start:?} -> {end:?} is not octilinear"
                    );
                }
            }
        }
    }

    fn offset_pad_options(angle_restriction: AngleRestriction) -> RouterOptions {
        let mut options = RouterOptions::default();
        options.map.gpu = false;
        options.map.pitch = Some(100);
        options.max_threads = 1;
        options.angle_restriction = angle_restriction;
        options
    }

    #[test]
    fn default_angle_restriction_emits_only_octilinear_router_copper() {
        let mut board = two_pin_board();
        board.pads[1].shape = Shape::Circle {
            center: Point::new(17_000, 11_000),
            radius: 500,
        };
        let result = route_board(
            &board,
            &offset_pad_options(AngleRestriction::FortyFiveDegree),
        );
        assert_eq!(result.stats.routed, 1, "unrouted: {:?}", result.unrouted);
        assert_ne!(result.traces.len(), 0);
        for trace in &result.traces {
            for pair in trace.points.windows(2) {
                if let [start, end] = pair {
                    assert!(
                        octilinear(*start, *end),
                        "default router segment {start:?} -> {end:?} is not octilinear"
                    );
                }
            }
        }
    }

    #[test]
    fn ninety_degree_restriction_emits_only_axis_aligned_copper() {
        let mut board = two_pin_board();
        board.pads[1].shape = Shape::Circle {
            center: Point::new(17_000, 11_000),
            radius: 500,
        };
        let result = route_board(&board, &offset_pad_options(AngleRestriction::NinetyDegree));
        assert_eq!(result.stats.routed, 1, "unrouted: {:?}", result.unrouted);
        assert_ne!(result.traces.len(), 0);
        for trace in &result.traces {
            for pair in trace.points.windows(2) {
                if let [start, end] = pair {
                    assert!(
                        start.x == end.x || start.y == end.y,
                        "90-degree segment {start:?} -> {end:?} is diagonal"
                    );
                }
            }
        }
    }

    #[test]
    fn any_angle_restriction_keeps_arbitrary_angle_shortcuts() {
        let mut board = two_pin_board();
        board.pads[1].shape = Shape::Circle {
            center: Point::new(17_000, 11_000),
            radius: 500,
        };
        let result = route_board(&board, &offset_pad_options(AngleRestriction::AnyAngle));
        assert_eq!(result.stats.routed, 1, "unrouted: {:?}", result.unrouted);
        assert!(
            result
                .traces
                .iter()
                .flat_map(|trace| trace.points.windows(2))
                .any(|pair| pair
                    .first()
                    .zip(pair.get(1))
                    .is_some_and(|(start, end)| !octilinear(*start, *end))),
            "any_angle should retain arbitrary-angle shortcuts: {:?}",
            result.traces
        );
    }

    #[test]
    fn fixed_non_octilinear_copper_is_counted_but_not_rewritten() {
        let mut board = two_pin_board();
        board.traces.push(Trace {
            net: 0,
            layer: 0,
            width: 250,
            points: vec![Point::new(1_000, 1_000), Point::new(1_200, 1_050)],
            protected: true,
        });
        assert_eq!(
            non_compliant_fixed_trace_count(&board, AngleRestriction::FortyFiveDegree),
            1
        );
        assert_eq!(
            non_compliant_fixed_trace_count(&board, AngleRestriction::AnyAngle),
            0
        );
    }

    fn via_dfm_board() -> Board {
        let mut board = two_pin_board();
        board.resolution = Resolution {
            unit: Unit::Um,
            value: 1,
        };
        board.outlines = vec![vec![
            Point::new(0, 0),
            Point::new(2_000, 0),
            Point::new(2_000, 2_000),
            Point::new(0, 2_000),
        ]];
        board.layers.push(Layer {
            name: "B.Cu".to_string(),
            signal: true,
        });
        board.pads[0].shape = Shape::Circle {
            center: Point::new(300, 500),
            radius: 50,
        };
        board.pads[1].layer = 1;
        board.pads[1].is_smd = true;
        board.pads[1].shape = Shape::Circle {
            center: Point::new(1_500, 500),
            radius: 50,
        };
        board.classes[0].width = 20;
        board.classes[0].clearance = 20;
        board.classes[0].use_via = Some(0);
        board.default_width = 20;
        board.default_clearance = 20;
        board.vias.push(ViaDef {
            name: "via_pwr".to_string(),
            shapes: vec![
                (
                    0,
                    Shape::Circle {
                        center: Point::new(0, 0),
                        radius: 80,
                    },
                ),
                (
                    1,
                    Shape::Circle {
                        center: Point::new(0, 0),
                        radius: 80,
                    },
                ),
            ],
            radius: 80,
            drill: Some(40),
        });
        board.placed_vias.push(crate::model::Via {
            net: 0,
            def: 0,
            center: Point::new(700, 500),
            protected: false,
        });
        board
    }

    #[test]
    fn via_in_pad_and_touching_pad_rules_are_enforced_during_routing() {
        let board = via_dfm_board();
        let mut options = RouterOptions::default();
        options.map.gpu = false;
        options.map.pitch = Some(20);
        options.max_threads = 1;
        options.negotiation_rounds = 1;
        options.optimizer = false;
        options.dfm = DfmOptions {
            via_in_pad: false,
            via_touching_pad: false,
            hole_to_hole_clearance: 100,
            hole_clearance: 0,
            via_drills: vec![Some(40)],
            fixed_copper_policy: crate::dfm::FixedInputDfmPolicy::Warn,
        };
        let result = route_board(&board, &options);
        assert_eq!(result.stats.routed, 1, "unrouted: {:?}", result.unrouted);
        assert!(!result.vias.is_empty(), "expected a layer-change via");
        for via in &result.vias {
            let definition = &board.vias[via.def];
            let via_shape = Shape::Circle {
                center: via.center,
                radius: definition.radius,
            };
            for pad in &board.pads {
                if !pad.is_smd || pad.net != Some(via.net) {
                    continue;
                }
                if !definition
                    .shapes
                    .iter()
                    .any(|(layer, _)| *layer == pad.layer)
                {
                    continue;
                }
                assert!(
                    !pad.shape.contains_point(via.center),
                    "routed via center {via:?} is inside SMD pad {:?}",
                    pad.pin
                );
                assert!(
                    !via_shape.violates(&pad.shape, 0),
                    "routed via {via:?} touches SMD pad {:?}",
                    pad.pin
                );
            }
        }
        for (index, first) in board
            .placed_vias
            .iter()
            .chain(result.vias.iter())
            .enumerate()
        {
            for second in board
                .placed_vias
                .iter()
                .chain(result.vias.iter())
                .skip(index + 1)
            {
                assert!(
                    !options
                        .dfm
                        .vias_conflict_hole_spacing(&board, first, second),
                    "routed vias violate hole spacing: {first:?} {second:?}"
                );
            }
        }
    }

    #[test]
    fn neckdown_fallback_routes_trapped_smd_pad_and_widens_the_rest() {
        let board = neckdown_board();
        let mut options = RouterOptions::default();
        options.map.gpu = false;
        options.map.pitch = Some(90);
        options.max_threads = 1;
        options.negotiation_rounds = 4;
        let result = route_board(&board, &options);
        assert_eq!(result.stats.unrouted, 0, "unrouted: {:?}", result.unrouted);
        assert_eq!(result.stats.routed, 1);
        assert!(
            result
                .traces
                .iter()
                .filter(|trace| trace.net == 0)
                .any(|trace| trace.width < 2_540),
            "expected a reduced escape width: {:?}",
            result.traces
        );
        assert!(
            result
                .traces
                .iter()
                .filter(|trace| trace.net == 0)
                .any(|trace| trace.width == 2_540),
            "expected nominal-width copper outside the escape: {:?}",
            result.traces
        );
        assert!(super::reduced_width_trace_count(&board, &result.traces) > 0);
        let report = crate::drc::check_board_with_options(
            &board,
            &result.traces,
            &result.vias,
            0,
            &options.dfm,
        );
        assert!(report.is_clean(), "violations: {:?}", report.violations);
    }

    #[test]
    fn configured_pad_escape_width_caps_the_neckdown_trace() {
        let board = neckdown_board();
        let mut options = RouterOptions::default();
        options.map.gpu = false;
        options.map.pitch = Some(90);
        options.max_threads = 1;
        options.negotiation_rounds = 4;
        options.pad_escape_width = Some(1_000);
        let result = route_board(&board, &options);
        assert_eq!(result.stats.unrouted, 0, "unrouted: {:?}", result.unrouted);
        assert_eq!(result.stats.routed, 1);
        assert!(
            result
                .traces
                .iter()
                .filter(|trace| trace.net == 0)
                .any(|trace| trace.width <= 1_000),
            "expected a trace at the configured escape width: {:?}",
            result.traces
        );
        let report = crate::drc::check_board_with_options(
            &board,
            &result.traces,
            &result.vias,
            0,
            &options.dfm,
        );
        assert!(report.is_clean(), "violations: {:?}", report.violations);
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one fixture builds the edge geometry, options and assertions for the trapped wide trace"
    )]
    fn wide_trace_does_not_start_from_a_pin_cell_inside_a_foreign_halo() {
        let source = PinKey {
            component: "R1".to_string(),
            pin: "1".to_string(),
        };
        let target = PinKey {
            component: "R2".to_string(),
            pin: "1".to_string(),
        };
        let neighbour = PinKey {
            component: "R1".to_string(),
            pin: "0".to_string(),
        };
        let board = Board {
            name: "wide-escape".to_string(),
            resolution: Resolution {
                unit: Unit::Um,
                value: 10,
            },
            layers: vec![Layer {
                name: "F.Cu".to_string(),
                signal: true,
            }],
            outlines: vec![vec![
                Point::new(0, 0),
                Point::new(60_000, 0),
                Point::new(60_000, 60_000),
                Point::new(0, 60_000),
            ]],
            pads: vec![
                smd_pad(
                    0,
                    neighbour.clone(),
                    rect_shape(27_460, 27_460, 32_540, 32_540),
                ),
                smd_pad(
                    1,
                    source.clone(),
                    rect_shape(27_460, 37_620, 32_540, 42_700),
                ),
                smd_pad(
                    1,
                    target.clone(),
                    rect_shape(42_460, 42_460, 47_540, 47_540),
                ),
            ],
            nets: vec![
                Net {
                    name: "SIG".to_string(),
                    class: 0,
                    pins: vec![neighbour],
                    fromto: Vec::new(),
                },
                Net {
                    name: "PWR".to_string(),
                    class: 1,
                    pins: vec![source, target],
                    fromto: Vec::new(),
                },
            ],
            classes: vec![
                NetClass {
                    name: "default".to_string(),
                    width: 2_540,
                    clearance: 5_080,
                    nets: vec![0],
                    explicit_clearance: false,
                    use_via: None,
                    via_drill: None,
                },
                NetClass {
                    name: "PWR".to_string(),
                    width: 10_160,
                    clearance: 5_080,
                    nets: vec![1],
                    explicit_clearance: true,
                    use_via: None,
                    via_drill: None,
                },
            ],
            clearance_matrix: crate::model::ClearanceMatrix::default(),
            vias: Vec::new(),
            keepouts: Vec::new(),
            planes: Vec::new(),
            traces: Vec::new(),
            placed_vias: Vec::new(),
            components: Vec::new(),
            default_width: 2_540,
            default_clearance: 5_080,
            pad_local_clearances: std::collections::HashMap::new(),
        };
        let options = RouterOptions {
            map: crate::grid::MapOptions {
                gpu: false,
                pitch: Some(100),
                copper_to_edge: 0,
                plane_as_obstacle: false,
                max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                gpu_adapter: None,
                gpu_backend: crate::grid::GpuBackend::Auto,
                gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                gpu_policy: crate::grid::GpuPolicy::Auto,
                gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                present_congestion: false,
            },
            max_threads: 1,
            max_grid_refinements: 0,
            sequential_retry_enabled: false,
            optimizer: false,
            negotiation_rounds: 1,
            ..RouterOptions::default()
        };
        let result = route_board(&board, &options);
        assert_eq!(result.stats.routed, 1, "traces: {:?}", result.traces);
        assert_eq!(result.stats.unrouted, 0);
        let summary = super::pin_escape_summary(&board, &options);
        assert_eq!(summary.connections, 1);
        assert_eq!(summary.reachable_connections, 0);
        assert_eq!(summary.unreachable_connections, 1);
        assert_eq!(summary.unreachable_sources, 1);
        assert_eq!(summary.unreachable_targets, 0);
        assert_eq!(summary.unreachable_both, 0);
        assert_eq!(summary.unreachable_pins, 1);
        assert_eq!(
            summary
                .top_components
                .first()
                .map(|entry| (entry.component.as_str(), entry.unreachable_endpoints)),
            Some(("R1", 1))
        );
        assert_eq!(
            summary.examples.first().map(|entry| entry.reason),
            Some("source_no_passable_pin_cell")
        );
        assert_eq!(summary.unreachable_pin_refs, vec!["R1-1".to_string()]);
        let mut escape_options = options.clone();
        escape_options.pad_escape_width = Some(2_540);
        let escape_summary = super::pin_escape_summary(&board, &escape_options);
        let Some(preview) = escape_summary.pad_escape.as_ref() else {
            panic!("configured pad-escape width must add a preview");
        };
        assert_eq!(preview.width_um, 254.0);
        assert_eq!(preview.reachable_connections, 1);
        assert_eq!(preview.unreachable_connections, 0);
        assert_eq!(preview.recoverable_connections, 1);
        assert_eq!(
            result
                .pin_escape
                .as_ref()
                .map(|entry| entry.unreachable_connections),
            Some(0),
            "the accepted escape-width recovery map should be passable"
        );
        assert!(
            super::reduced_width_trace_count(&board, &result.traces) > 0,
            "full-width routing must not start from an illegal pin cell; only a narrower escape is legal: {:?}",
            result.traces
        );
        let report = crate::drc::check_board_with_options(
            &board,
            &result.traces,
            &result.vias,
            0,
            &options.dfm,
        );
        assert!(report.is_clean(), "violations: {:?}", report.violations);
    }

    #[test]
    fn refined_options_tries_two_adaptive_finer_levels() -> Result<(), String> {
        let board = two_pin_board();
        let options = RouterOptions::default();
        let base_pitch = crate::grid::build_grid(&board, &options.map).pitch;
        let fine = super::refined_options(&board, &options, base_pitch, 0, base_pitch);
        assert!(
            fine.is_some(),
            "two-pin board should allow one refinement step"
        );
        if let Some(fine) = fine {
            assert!(fine.map.pitch.is_some());
            assert!(fine.map.pitch.unwrap_or(base_pitch) < base_pitch);
            assert_eq!(
                fine.map.pitch.unwrap_or(base_pitch) % 10,
                0,
                "refinement pitches snap down to whole micrometres"
            );
        }
        assert!(
            super::refined_options(&board, &options, base_pitch, 1, base_pitch).is_some(),
            "a second, quarter-pitch level should remain available"
        );
        assert!(super::refined_options(&board, &options, base_pitch, 2, base_pitch).is_none());
        let factor_three = RouterOptions {
            grid_refinement_factor: 3,
            ..options.clone()
        };
        let default_fine = super::refined_options(&board, &options, base_pitch, 0, base_pitch)
            .and_then(|options| options.map.pitch)
            .ok_or_else(|| "default refinement pitch missing".to_string())?;
        let factor_fine = super::refined_options(&board, &factor_three, base_pitch, 0, base_pitch)
            .and_then(|options| options.map.pitch)
            .ok_or_else(|| "factor-3 refinement pitch missing".to_string())?;
        assert!(
            factor_fine < default_fine,
            "grid_refinement_factor=3 should produce a finer first level: {factor_fine} vs {default_fine}"
        );
        let explicit = RouterOptions {
            map: crate::grid::MapOptions {
                gpu: false,
                pitch: Some(100),
                copper_to_edge: 0,
                plane_as_obstacle: false,
                max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                gpu_adapter: None,
                gpu_backend: crate::grid::GpuBackend::Auto,
                gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                gpu_policy: crate::grid::GpuPolicy::Auto,
                gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                present_congestion: false,
            },
            ..options.clone()
        };
        assert!(super::refined_options(&board, &explicit, base_pitch, 0, base_pitch).is_none());
        Ok(())
    }

    #[test]
    fn refinement_selects_finest_feasible_pitch_under_cell_cap() -> Result<(), String> {
        let mut board = two_pin_board();
        board.outlines = vec![vec![
            Point::new(0, 0),
            Point::new(310_000, 0),
            Point::new(310_000, 450_000),
            Point::new(0, 450_000),
        ]];
        let options = RouterOptions {
            map: crate::grid::MapOptions {
                pitch: None,
                copper_to_edge: 0,
                plane_as_obstacle: false,
                gpu: false,
                max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                gpu_adapter: None,
                gpu_backend: crate::grid::GpuBackend::Auto,
                gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                gpu_policy: crate::grid::GpuPolicy::Auto,
                gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                present_congestion: false,
            },
            ..RouterOptions::default()
        };
        let base_pitch = crate::grid::build_grid(&board, &options.map).pitch;
        assert_eq!(base_pitch, 250);
        let refined = super::refined_options(&board, &options, base_pitch, 0, base_pitch)
            .ok_or_else(|| "expected a feasible intermediate refinement pitch".to_string())?;
        let pitch = refined
            .map
            .pitch
            .ok_or_else(|| "refinement pitch missing".to_string())?;
        assert_eq!(pitch, 190, "expected the finest whole-micrometre pitch");
        assert!(
            pitch < base_pitch,
            "pitch {pitch} is not finer than {base_pitch}"
        );
        assert!(
            crate::grid::pitch_fits_cell_limit(
                &board,
                pitch,
                crate::grid::DEFAULT_MAX_CELLS_PER_LAYER
            ),
            "pitch {pitch} exceeds the configured cell limit"
        );
        assert!(
            !crate::grid::pitch_fits_cell_limit(
                &board,
                pitch - 10,
                crate::grid::DEFAULT_MAX_CELLS_PER_LAYER
            ),
            "a finer whole-micrometre pitch should exceed the cell limit"
        );
        let disabled = RouterOptions {
            max_grid_refinements: 0,
            ..options.clone()
        };
        assert!(
            super::refined_options(&board, &disabled, base_pitch, 0, base_pitch).is_none(),
            "max_grid_refinements=0 must disable refinement"
        );
        Ok(())
    }

    #[test]
    fn negotiation_is_noop_when_round_zero_succeeds() {
        let board = two_pin_board();
        let base = RouterOptions {
            map: crate::grid::MapOptions {
                gpu: false,
                pitch: Some(100),
                copper_to_edge: 0,
                plane_as_obstacle: false,
                max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                gpu_adapter: None,
                gpu_backend: crate::grid::GpuBackend::Auto,
                gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                gpu_policy: crate::grid::GpuPolicy::Auto,
                gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                present_congestion: false,
            },
            max_threads: 1,
            negotiation_rounds: 1,
            ..RouterOptions::default()
        };
        let negotiated = RouterOptions {
            negotiation_rounds: 4,
            ..base.clone()
        };
        let first = route_board(&board, &base);
        let second = route_board(&board, &negotiated);
        assert_eq!(first.stats.negotiation_rounds, 1);
        assert_eq!(second.stats.negotiation_rounds, 1);
        assert_eq!(first.traces, second.traces);
        assert_eq!(first.vias, second.vias);
    }

    #[test]
    fn negotiation_stops_after_stagnant_rounds() {
        let board = two_pin_board();
        let result = route_board(
            &board,
            &RouterOptions {
                map: crate::grid::MapOptions {
                    gpu: false,
                    pitch: Some(100),
                    copper_to_edge: 0,
                    plane_as_obstacle: false,
                    max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                    adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                    adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                    adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                    gpu_adapter: None,
                    gpu_backend: crate::grid::GpuBackend::Auto,
                    gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                    gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                    gpu_policy: crate::grid::GpuPolicy::Auto,
                    gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                    gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                    gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                    present_congestion: false,
                },
                max_threads: 1,
                max_steps: 1,
                negotiation_rounds: 4,
                ..RouterOptions::default()
            },
        );
        assert_eq!(result.stats.routed, 0);
        assert_eq!(result.stats.negotiation_rounds, 3);
        assert_eq!(
            result.stats.negotiation_stopped.as_deref(),
            Some("stagnation")
        );
    }

    #[test]
    fn zero_stagnation_limit_uses_all_negotiation_rounds() {
        let board = two_pin_board();
        let result = route_board(
            &board,
            &RouterOptions {
                map: crate::grid::MapOptions {
                    gpu: false,
                    pitch: Some(100),
                    copper_to_edge: 0,
                    plane_as_obstacle: false,
                    max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                    adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                    adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                    adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                    gpu_adapter: None,
                    gpu_backend: crate::grid::GpuBackend::Auto,
                    gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                    gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                    gpu_policy: crate::grid::GpuPolicy::Auto,
                    gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                    gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                    gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                    present_congestion: false,
                },
                max_threads: 1,
                max_steps: 1,
                negotiation_rounds: 4,
                stagnation_round_limit: 0,
                oscillation_detection: false,
                ..RouterOptions::default()
            },
        );
        assert_eq!(result.stats.routed, 0);
        assert_eq!(result.stats.negotiation_rounds, 4);
        assert_eq!(result.stats.negotiation_stopped, None);
    }

    #[test]
    fn oscillation_tracker_detects_repeated_and_alternating_failed_sets() {
        let defaults = RouterOptions::default();
        assert!(defaults.oscillation_detection);
        assert_eq!(defaults.oscillation_round_limit, 2);
        assert!(!defaults.window_repair_alternates);

        let mut tracker = super::OscillationTracker::default();
        assert!(tracker.observe(&[1], true, 1, 2).is_none());
        assert!(tracker.observe(&[1], false, 2, 2).is_none());
        let Some(repeated) = tracker.observe(&[1], false, 3, 2) else {
            panic!("repeated pattern not detected");
        };
        assert_eq!(repeated.pattern, OscillationPattern::Repeated);
        assert_eq!(repeated.round, 3);
        assert_eq!(repeated.matches, 2);
        assert_eq!(repeated.failed_connections, 1);
        assert_eq!(repeated.rounds_without_improvement, 2);

        let mut tracker = super::OscillationTracker::default();
        assert!(tracker.observe(&[1], true, 1, 2).is_none());
        assert!(tracker.observe(&[2], false, 2, 2).is_none());
        assert!(tracker.observe(&[1], false, 3, 2).is_none());
        let Some(alternating) = tracker.observe(&[2], false, 4, 2) else {
            panic!("alternating pattern not detected");
        };
        assert_eq!(alternating.pattern, OscillationPattern::Alternating);
        assert_eq!(alternating.round, 4);
        assert_eq!(alternating.matches, 2);

        // An improvement clears the pattern and match count.
        let mut tracker = super::OscillationTracker::default();
        assert!(tracker.observe(&[1], true, 1, 2).is_none());
        assert!(tracker.observe(&[1], false, 2, 2).is_none());
        assert!(tracker.observe(&[1], true, 3, 2).is_none());
        assert!(tracker.observe(&[1], false, 4, 2).is_none());
        let Some(after_reset) = tracker.observe(&[1], false, 5, 2) else {
            panic!("repeated pattern after an improvement not detected");
        };
        assert_eq!(after_reset.pattern, OscillationPattern::Repeated);
        assert_eq!(after_reset.round, 5);
        assert_eq!(after_reset.rounds_without_improvement, 2);

        // A different failed set breaks both match sequences.
        let mut tracker = super::OscillationTracker::default();
        assert!(tracker.observe(&[1], true, 1, 2).is_none());
        assert!(tracker.observe(&[1], false, 2, 2).is_none());
        assert!(tracker.observe(&[2], false, 3, 2).is_none());
        assert!(tracker.observe(&[3], false, 4, 2).is_none());
        assert!(tracker.observe(&[4], false, 5, 2).is_none());

        // A zero limit disables the early stop.
        let mut tracker = super::OscillationTracker::default();
        assert!(tracker.observe(&[1], true, 1, 0).is_none());
        assert!(tracker.observe(&[1], false, 2, 0).is_none());
        assert!(tracker.observe(&[1], false, 3, 0).is_none());
    }

    #[test]
    fn oscillation_detection_stops_spinning_negotiation_rounds() {
        let board = two_pin_board();
        let mut base = RouterOptions::default();
        base.map.gpu = false;
        base.map.pitch = Some(100);
        base.map.copper_to_edge = 0;
        base.map.present_congestion = false;
        base.optimizer = false;
        base.max_threads = 1;
        base.max_steps = 1;
        base.negotiation_rounds = 6;
        base.stagnation_round_limit = 0;

        let detected = route_board(&board, &base);
        assert_eq!(detected.stats.negotiation_rounds, 3);
        assert_eq!(
            detected.stats.negotiation_stopped.as_deref(),
            Some("oscillation")
        );
        let Some(oscillation) = detected.stats.oscillation.as_ref() else {
            panic!("oscillation stats missing");
        };
        assert_eq!(oscillation.pattern, OscillationPattern::Repeated);
        assert_eq!(oscillation.round, 3);
        assert_eq!(oscillation.matches, 2);
        assert_eq!(oscillation.failed_connections, 1);
        assert_eq!(oscillation.rounds_without_improvement, 2);

        let disabled = route_board(
            &board,
            &RouterOptions {
                oscillation_detection: false,
                ..base.clone()
            },
        );
        assert_eq!(disabled.stats.negotiation_rounds, 6);
        assert_eq!(disabled.stats.negotiation_stopped, None);
        assert!(disabled.stats.oscillation.is_none());
        assert_eq!(disabled.stats.routed, detected.stats.routed);
        assert_eq!(disabled.traces, detected.traces);
        assert_eq!(disabled.vias, detected.vias);

        let unlimited = route_board(
            &board,
            &RouterOptions {
                oscillation_round_limit: 0,
                ..base.clone()
            },
        );
        assert_eq!(unlimited.stats.negotiation_rounds, 6);
        assert_eq!(unlimited.stats.negotiation_stopped, None);

        let stagnant = route_board(
            &board,
            &RouterOptions {
                stagnation_round_limit: 2,
                ..base
            },
        );
        assert_eq!(
            stagnant.stats.negotiation_stopped.as_deref(),
            Some("stagnation")
        );
        assert!(stagnant.stats.oscillation.is_none());
        assert_eq!(stagnant.stats.routed, detected.stats.routed);
    }

    #[test]
    fn explicit_pitch_still_retries_the_same_grid_sequentially() {
        let mut board = two_pin_board();
        board.keepouts.push(Keepout {
            name: String::new(),
            layers: vec![0],
            shape: Shape::Polygon {
                points: vec![
                    Point::new(14_000, 0),
                    Point::new(20_000, 0),
                    Point::new(20_000, 20_000),
                    Point::new(14_000, 20_000),
                ],
            },
        });
        let options = RouterOptions {
            map: crate::grid::MapOptions {
                gpu: false,
                pitch: Some(100),
                copper_to_edge: 0,
                plane_as_obstacle: false,
                max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                gpu_adapter: None,
                gpu_backend: crate::grid::GpuBackend::Auto,
                gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                gpu_policy: crate::grid::GpuPolicy::Auto,
                gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                present_congestion: false,
            },
            max_threads: 1,
            negotiation_rounds: 1,
            ..RouterOptions::default()
        };
        let single = route_board(&board, &options);
        let parallel = route_board(
            &board,
            &RouterOptions {
                max_threads: 2,
                ..options.clone()
            },
        );
        let no_retry = route_board(
            &board,
            &RouterOptions {
                max_threads: 2,
                sequential_retry_enabled: false,
                ..options
            },
        );
        assert_eq!(single.stats.routed, 0);
        assert_eq!(parallel.stats.routed, 0);
        assert!(
            parallel.stats.passes > single.stats.passes,
            "explicit pitch must still take the sequential retry: single={} parallel={}",
            single.stats.passes,
            parallel.stats.passes
        );
        assert_eq!(
            no_retry.stats.passes, single.stats.passes,
            "sequential_retry_enabled=false must skip the extra retry"
        );
    }

    #[test]
    fn priority_net_class_matches_by_name() {
        let mut board = two_pin_board();
        board.classes.push(NetClass {
            name: "Power".to_string(),
            width: 250,
            clearance: 200,
            nets: vec![0],
            explicit_clearance: false,
            use_via: None,
            via_drill: None,
        });
        board.nets[0].class = 1;
        let from = PinKey {
            component: "A".to_string(),
            pin: "1".to_string(),
        };
        let connection = Connection {
            net: 0,
            from: from.clone(),
            to: ConnectionTarget::Pin(PinKey {
                component: "B".to_string(),
                pin: "1".to_string(),
            }),
            layer_bias: LayerBias::None,
            bus_group: None,
            bus_lane: 0,
            bus_wrap: false,
            bus_crossing: false,
            lane_guide: None,
            via_guide: None,
            coarse_guide: None,
            trace_width: None,
            pair_link: None,
        };
        let priority = RouterOptions {
            priority_net_classes: vec!["power".to_string()],
            ..RouterOptions::default()
        };
        assert!(connection_priority(&board, &priority, &connection));
        assert!(!connection_priority(
            &board,
            &RouterOptions::default(),
            &connection
        ));
        let other = RouterOptions {
            priority_net_classes: vec!["default".to_string()],
            ..RouterOptions::default()
        };
        assert!(!connection_priority(&board, &other, &connection));
    }

    #[test]
    fn routes_with_the_net_class_via() {
        let mut board = two_pin_board();
        board.layers.push(Layer {
            name: "B.Cu".to_string(),
            signal: true,
        });
        board.pads[1].layer = 1;
        let via = |name: &str| ViaDef {
            name: name.to_string(),
            shapes: vec![
                (
                    0,
                    Shape::Circle {
                        center: Point::new(0, 0),
                        radius: 200,
                    },
                ),
                (
                    1,
                    Shape::Circle {
                        center: Point::new(0, 0),
                        radius: 200,
                    },
                ),
            ],
            radius: 200,
            drill: None,
        };
        board.vias = vec![via("via_first"), via("via_sig")];
        board.classes[0].nets.clear();
        board.classes.push(NetClass {
            name: "SIG".to_string(),
            width: 250,
            clearance: 200,
            nets: vec![0],
            explicit_clearance: false,
            use_via: Some(1),
            via_drill: None,
        });
        board.nets[0].class = 1;
        let result = route_board(
            &board,
            &RouterOptions {
                map: crate::grid::MapOptions {
                    gpu: false,
                    pitch: Some(100),
                    copper_to_edge: 0,
                    plane_as_obstacle: false,
                    max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                    adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                    adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                    adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                    gpu_adapter: None,
                    gpu_backend: crate::grid::GpuBackend::Auto,
                    gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                    gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                    gpu_policy: crate::grid::GpuPolicy::Auto,
                    gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                    gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                    gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                    present_congestion: false,
                },
                max_threads: 1,
                ..RouterOptions::default()
            },
        );
        assert_eq!(result.stats.routed, 1, "unrouted: {:?}", result.unrouted);
        assert_ne!(result.vias.len(), 0);
        assert!(
            result.vias.iter().all(|via| via.def == 1),
            "unexpected via definitions: {:?}",
            result.vias
        );
    }

    #[test]
    fn via_cost_changes_the_chosen_path() {
        let mut board = two_pin_board();
        board.layers.push(Layer {
            name: "B.Cu".to_string(),
            signal: true,
        });
        board.vias.push(ViaDef {
            name: "Via".to_string(),
            shapes: vec![
                (
                    0,
                    Shape::Circle {
                        center: Point::new(0, 0),
                        radius: 200,
                    },
                ),
                (
                    1,
                    Shape::Circle {
                        center: Point::new(0, 0),
                        radius: 200,
                    },
                ),
            ],
            radius: 200,
            drill: None,
        });
        board.keepouts.push(Keepout {
            name: String::new(),
            layers: vec![0],
            shape: Shape::Polygon {
                points: vec![
                    Point::new(8_000, 0),
                    Point::new(12_000, 0),
                    Point::new(12_000, 15_000),
                    Point::new(8_000, 15_000),
                ],
            },
        });
        let base = RouterOptions {
            map: crate::grid::MapOptions {
                gpu: false,
                pitch: Some(100),
                copper_to_edge: 0,
                plane_as_obstacle: false,
                max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                gpu_adapter: None,
                gpu_backend: crate::grid::GpuBackend::Auto,
                gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                gpu_policy: crate::grid::GpuPolicy::Auto,
                gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                present_congestion: false,
            },
            max_threads: 1,
            negotiation_rounds: 1,
            optimizer: false,
            ..RouterOptions::default()
        };
        let cheap = route_board(
            &board,
            &RouterOptions {
                via_cost: 0,
                ..base.clone()
            },
        );
        assert_eq!(cheap.stats.routed, 1, "unrouted: {:?}", cheap.unrouted);
        assert_ne!(cheap.vias.len(), 0, "cheap vias should be used");
        let expensive = route_board(
            &board,
            &RouterOptions {
                via_cost: 20_000,
                ..base
            },
        );
        assert_eq!(
            expensive.stats.routed, 1,
            "unrouted: {:?}",
            expensive.unrouted
        );
        assert_eq!(
            expensive.vias.len(),
            0,
            "expensive vias should make the detour preferable"
        );
    }
    fn bus_test_board() -> Board {
        let mut pads = Vec::new();
        let mut push = |component: &str, pin: &str, x: i64, y: i64| {
            pads.push(smd_pad(
                0,
                PinKey {
                    component: component.to_string(),
                    pin: pin.to_string(),
                },
                rect_shape(x, y, x + 3_000, y + 3_000),
            ));
        };
        for index in 0..8 {
            push(
                "A",
                &(index + 1).to_string(),
                10_000 + index * 5_000,
                10_000,
            );
            push(
                "B",
                &(index + 1).to_string(),
                10_000 + index * 5_000,
                40_000,
            );
        }
        push("B", "9", 10_000, 60_000);
        for index in 0..2 {
            push(
                "C",
                &(index + 1).to_string(),
                10_000 + index * 5_000,
                100_000,
            );
            push(
                "D",
                &(index + 1).to_string(),
                10_000 + index * 5_000,
                180_000,
            );
        }
        Board {
            name: "bus-layers".to_string(),
            resolution: Resolution {
                unit: Unit::Um,
                value: 10,
            },
            layers: vec![
                Layer {
                    name: "F.Cu".to_string(),
                    signal: true,
                },
                Layer {
                    name: "B.Cu".to_string(),
                    signal: true,
                },
            ],
            outlines: vec![vec![
                Point::new(0, 0),
                Point::new(200_000, 0),
                Point::new(200_000, 200_000),
                Point::new(0, 200_000),
            ]],
            pads,
            nets: Vec::new(),
            classes: Vec::new(),
            clearance_matrix: crate::model::ClearanceMatrix::default(),
            vias: Vec::new(),
            keepouts: Vec::new(),
            planes: Vec::new(),
            traces: Vec::new(),
            placed_vias: Vec::new(),
            components: Vec::new(),
            default_width: 1_524,
            default_clearance: 1_524,
            pad_local_clearances: std::collections::HashMap::new(),
        }
    }

    fn bus_connection(from: (&str, &str), to: (&str, &str)) -> Connection {
        Connection {
            net: 0,
            from: PinKey {
                component: from.0.to_string(),
                pin: from.1.to_string(),
            },
            to: ConnectionTarget::Pin(PinKey {
                component: to.0.to_string(),
                pin: to.1.to_string(),
            }),
            layer_bias: LayerBias::None,
            bus_group: None,
            bus_lane: 0,
            bus_wrap: false,
            bus_crossing: false,
            lane_guide: None,
            via_guide: None,
            coarse_guide: None,
            trace_width: None,
            pair_link: None,
        }
    }

    #[test]
    fn crossing_dense_bus_splits_connections_between_layers() {
        let board = bus_test_board();
        let mut connections = vec![
            bus_connection(("A", "1"), ("B", "2")),
            bus_connection(("A", "2"), ("B", "1")),
            bus_connection(("A", "3"), ("B", "3")),
            bus_connection(("A", "4"), ("B", "9")),
            bus_connection(("C", "1"), ("D", "1")),
        ];
        assign_bus_layer_biases(&board, &mut connections);
        assert_ne!(
            connections[0].layer_bias, connections[1].layer_bias,
            "crossing connections must use opposite layers"
        );
        for connection in &connections[..2] {
            assert_ne!(connection.layer_bias, LayerBias::None);
        }
        assert_eq!(connections[2].layer_bias, LayerBias::PreferFront);
        assert!(
            connections
                .iter()
                .take(4)
                .filter(|connection| connection.layer_bias == LayerBias::PreferBack)
                .count()
                >= 1,
            "the bus must keep a back-layer trunk"
        );
        assert_eq!(connections[3].layer_bias, LayerBias::PreferBack);
        assert_eq!(connections[4].layer_bias, LayerBias::None);
        assert_eq!(
            connections[0].bus_group, connections[1].bus_group,
            "crossing links share one dense-bus group"
        );
        assert!(connections[0].bus_group.is_some());
        assert!(!connections[0].bus_wrap, "a facing-row link is local");
        assert!(
            connections[3].bus_wrap,
            "a link to a non-facing pin is a wrap of the same group"
        );
        assert_eq!(connections[3].bus_group, connections[0].bus_group);
        assert!(
            connections[4].bus_group.is_none(),
            "unrelated connections stay out of the bus group"
        );
    }

    #[test]
    fn dense_bus_without_crossing_keeps_layer_defaults() {
        let board = bus_test_board();
        let mut connections = vec![
            bus_connection(("A", "1"), ("B", "2")),
            bus_connection(("A", "3"), ("B", "3")),
            bus_connection(("A", "4"), ("B", "9")),
            bus_connection(("C", "1"), ("D", "1")),
        ];
        assign_bus_layer_biases(&board, &mut connections);
        for connection in &connections {
            assert_eq!(
                connection.layer_bias,
                LayerBias::None,
                "a board without a crossing dense bus keeps the default layers"
            );
        }
    }
    fn near_far_bus_board() -> Board {
        let mut pads = Vec::new();
        let mut push = |component: &str, pin: &str, x: i64, y: i64| {
            pads.push(smd_pad(
                0,
                PinKey {
                    component: component.to_string(),
                    pin: pin.to_string(),
                },
                rect_shape(x, y, x + 3_000, y + 3_000),
            ));
        };
        for index in 0..8 {
            push(
                "A",
                &(index + 1).to_string(),
                10_000 + index * 5_000,
                10_000,
            );
        }
        for index in 0..4 {
            push(
                "B",
                &(index + 1).to_string(),
                20_000 + index * 5_000,
                40_000,
            );
            // Column pins sit more than the facing-row tolerance below the
            // row; the first one is still on the near half towards component A.
            push(
                "B",
                &(index + 5).to_string(),
                35_000,
                53_000 + index * 11_000,
            );
        }
        Board {
            name: "near-far-bus".to_string(),
            resolution: Resolution {
                unit: Unit::Um,
                value: 10,
            },
            layers: vec![
                Layer {
                    name: "F.Cu".to_string(),
                    signal: true,
                },
                Layer {
                    name: "B.Cu".to_string(),
                    signal: true,
                },
            ],
            outlines: vec![vec![
                Point::new(0, 0),
                Point::new(200_000, 0),
                Point::new(200_000, 200_000),
                Point::new(0, 200_000),
            ]],
            pads,
            nets: Vec::new(),
            classes: Vec::new(),
            clearance_matrix: crate::model::ClearanceMatrix::default(),
            vias: Vec::new(),
            keepouts: Vec::new(),
            planes: Vec::new(),
            traces: Vec::new(),
            placed_vias: Vec::new(),
            components: Vec::new(),
            default_width: 1_524,
            default_clearance: 1_524,
            pad_local_clearances: std::collections::HashMap::new(),
        }
    }

    #[test]
    fn dense_bus_routes_far_pins_on_the_back_layer_only() {
        let board = near_far_bus_board();
        let mut connections = vec![
            bus_connection(("A", "1"), ("B", "2")),
            bus_connection(("A", "2"), ("B", "1")),
            bus_connection(("A", "3"), ("B", "3")),
            bus_connection(("A", "4"), ("B", "4")),
            bus_connection(("A", "5"), ("B", "5")),
            bus_connection(("A", "6"), ("B", "8")),
        ];
        assign_bus_layer_biases(&board, &mut connections);
        assert_ne!(
            connections[0].layer_bias, connections[1].layer_bias,
            "crossing connections must use opposite layers"
        );
        assert_eq!(connections[2].layer_bias, LayerBias::PreferFront);
        assert_eq!(connections[3].layer_bias, LayerBias::PreferFront);
        assert_eq!(
            connections[4].layer_bias,
            LayerBias::PreferFront,
            "a link to the near half of the facing component stays on the pad layer"
        );
        assert_eq!(
            connections[5].layer_bias,
            LayerBias::PreferBack,
            "a link to the far half of the facing component wraps on the back layer"
        );
    }
    /// A board with two dense eight-pin components facing each other and two
    /// crossing links (A1-B2 and A2-B1). The remaining pads belong to
    /// single-pin nets, so only the crossing pair is routed. Via definitions
    /// make a back-layer trunk available.
    #[expect(
        clippy::too_many_lines,
        reason = "the synthetic dense-bus board spells out every pad, net and via definition"
    )]
    fn dense_bus_repair_board() -> Board {
        let mut pads = Vec::new();
        let mut pins_by_net: Vec<Vec<PinKey>> = vec![Vec::new(); 18];
        let mut push = |component: &str, pin: &str, net: usize, x: i64, y: i64| {
            pads.push(smd_pad(
                net,
                PinKey {
                    component: component.to_string(),
                    pin: pin.to_string(),
                },
                rect_shape(x - 1_000, y - 1_000, x + 1_000, y + 1_000),
            ));
            pins_by_net[net].push(PinKey {
                component: component.to_string(),
                pin: pin.to_string(),
            });
        };
        for index in 0..8 {
            let x = 20_000 + i64::try_from(index).unwrap_or(0) * 10_000;
            let name = (index + 1).to_string();
            let (net_a, net_b) = match index {
                0 => (0, 1),
                1 => (1, 0),
                other => (other * 2, other * 2 + 1),
            };
            push("A", &name, net_a, x, 20_000);
            push("B", &name, net_b, x, 60_000);
        }
        let nets = pins_by_net
            .into_iter()
            .enumerate()
            .map(|(net, pins)| Net {
                name: format!("N{net}"),
                class: 0,
                pins,
                fromto: Vec::new(),
            })
            .collect();
        Board {
            name: "dense-bus-repair".to_string(),
            resolution: Resolution {
                unit: Unit::Um,
                value: 10,
            },
            layers: vec![
                Layer {
                    name: "F.Cu".to_string(),
                    signal: true,
                },
                Layer {
                    name: "B.Cu".to_string(),
                    signal: true,
                },
            ],
            outlines: vec![vec![
                Point::new(0, 0),
                Point::new(200_000, 0),
                Point::new(200_000, 100_000),
                Point::new(0, 100_000),
            ]],
            pads,
            nets,
            classes: vec![NetClass {
                name: "default".to_string(),
                width: 2_000,
                clearance: 1_524,
                nets: (0..18).collect(),
                explicit_clearance: false,
                use_via: None,
                via_drill: None,
            }],
            clearance_matrix: crate::model::ClearanceMatrix::default(),
            vias: vec![ViaDef {
                name: "Via[0-1]_460:300_um".to_string(),
                shapes: vec![
                    (
                        0,
                        Shape::Circle {
                            center: Point::new(0, 0),
                            radius: 2_300,
                        },
                    ),
                    (
                        1,
                        Shape::Circle {
                            center: Point::new(0, 0),
                            radius: 2_300,
                        },
                    ),
                ],
                radius: 2_300,
                drill: None,
            }],
            keepouts: Vec::new(),
            planes: Vec::new(),
            traces: Vec::new(),
            placed_vias: Vec::new(),
            components: Vec::new(),
            default_width: 2_000,
            default_clearance: 1_524,
            pad_local_clearances: std::collections::HashMap::new(),
        }
    }

    #[test]
    fn dense_bus_repair_plans_ordered_lanes_with_layer_locks() {
        let board = dense_bus_repair_board();
        let options = RouterOptions {
            negotiation_rounds: 1,
            max_grid_refinements: 0,
            sequential_retry_enabled: false,
            optimizer: false,
            ..RouterOptions::default()
        };
        let pin_pads = board.pin_pads();
        let connections = build_connections(&board, &pin_pads, &options);
        assert_eq!(connections.len(), 2);
        assert!(
            connections
                .iter()
                .all(|connection| connection.bus_group.is_some()),
            "both crossing links belong to the dense-bus group"
        );
        assert!(
            connections
                .iter()
                .any(|connection| connection.layer_bias == LayerBias::PreferFront)
                && connections
                    .iter()
                    .any(|connection| connection.layer_bias == LayerBias::PreferBack),
            "the crossing pair must split between the pad layer and the back layer"
        );
        let via_links = build_via_links(&board);
        let planes_by_net = plane_indices_by_net(&board);
        let grid = crate::grid::build_grid(&board, &options.map);
        let pin_states = build_pin_states(&board, &pin_pads, grid, &connections);
        let history = vec![0_u32; grid.cells()];
        let mut maps = build_maps(&board, &options.map, None, &options.dfm);
        let mut routes: Vec<Option<RouteCopper>> = vec![None; connections.len()];
        let net_connections = connection_indices_by_net(&connections, board.nets.len());
        let args = RipupArgs {
            board: &board,
            options: &options,
            connections: &connections,
            net_connections: &net_connections,
            via_links: &via_links,
            pin_states: &pin_states,
            planes_by_net: &planes_by_net,
            extra_traces: &[],
            extra_vias: &[],
            history: &history,
            workers: None,
        };
        let control = RouteControl::unlimited();
        let mut searcher = Searcher::new(grid, board.layers.len());
        searcher.max_steps = options.max_steps;
        searcher.via_cost = options.via_cost;
        searcher.foreign_penalty = options.foreign_net_penalty;
        searcher.reachability_budget = options.reachability_budget_cells;
        searcher.angle_restriction = options.angle_restriction;
        searcher.control = Some(control.clone());
        let repaired =
            repair_unrouted_dense_bus(&args, &mut maps, &mut routes, &mut searcher, &control);
        assert!(repaired, "dense-bus repair should route the crossing pair");
        assert!(routes.iter().all(Option::is_some));
        let mut front = 0_usize;
        let mut back = 0_usize;
        for (index, connection) in connections.iter().enumerate() {
            let Some(route) = routes[index].as_ref() else {
                panic!("connection {index} was not routed");
            };
            match connection.layer_bias {
                LayerBias::PreferFront => {
                    front += 1;
                    assert!(
                        route.vias.is_empty(),
                        "front-biased lane must stay on the pad layer"
                    );
                    assert!(route.traces.iter().all(|trace| trace.layer == 0));
                }
                LayerBias::PreferBack => {
                    back += 1;
                    assert!(
                        !route.vias.is_empty(),
                        "back-biased lane must change layers at a via"
                    );
                    assert!(route.traces.iter().any(|trace| trace.layer == 1));
                }
                other => panic!("unexpected dense-bus bias {other:?}"),
            }
        }
        assert_eq!((front, back), (1, 1));
        let mut traces = Vec::new();
        let mut vias = Vec::new();
        for route in routes.iter().flatten() {
            traces.extend(route.traces.clone());
            vias.extend(route.vias.clone());
        }
        let report = crate::drc::check_board_with_options(&board, &traces, &vias, 0, &options.dfm);
        assert!(report.is_clean(), "violations: {:?}", report.violations);
    }

    #[expect(
        clippy::too_many_lines,
        reason = "the synthetic fan board spells out every pad, net and via definition"
    )]
    fn dense_bus_fan_board() -> Board {
        let mut pads = Vec::new();
        let mut pins_by_net: Vec<Vec<PinKey>> = vec![Vec::new(); 9];
        let mut push = |component: &str, pin: &str, net: usize, x: i64, y: i64| {
            pads.push(smd_pad(
                net,
                PinKey {
                    component: component.to_string(),
                    pin: pin.to_string(),
                },
                rect_shape(x - 1_000, y - 1_000, x + 1_000, y + 1_000),
            ));
            pins_by_net[net].push(PinKey {
                component: component.to_string(),
                pin: pin.to_string(),
            });
        };
        // Three links run from the left of the lower row to the right of the
        // upper row; four run straight through the right half. The crossing
        // colouring makes the four straight links back-biased.
        for (slot, offset) in [(0_i64, 70_000_i64), (1, 80_000), (2, 90_000)] {
            let pin = format!("c{}", slot + 1);
            let net = usize::try_from(slot).unwrap_or(0);
            push("A", &pin, net, offset, 40_000);
            push("B", &pin, net, 30_000 + slot * 10_000, 80_000);
        }
        for slot in 0..4_i64 {
            let pin = format!("s{}", slot + 1);
            let net = usize::try_from(3 + slot).unwrap_or(3);
            push("A", &pin, net, 30_000 + slot * 10_000, 40_000);
            push("B", &pin, net, 60_000 + slot * 10_000, 80_000);
        }
        // One unconnected pin per row keeps both components at eight pins so
        // the dense-component layer planner treats the pair as a bus.
        push("A", "d0", 7, 10_000, 40_000);
        push("B", "d1", 8, 10_000, 80_000);
        let nets = pins_by_net
            .into_iter()
            .enumerate()
            .map(|(net, pins)| Net {
                name: format!("N{net}"),
                class: 0,
                pins,
                fromto: Vec::new(),
            })
            .collect();
        Board {
            name: "dense-bus-fan".to_string(),
            resolution: Resolution {
                unit: Unit::Um,
                value: 10,
            },
            layers: vec![
                Layer {
                    name: "F.Cu".to_string(),
                    signal: true,
                },
                Layer {
                    name: "B.Cu".to_string(),
                    signal: true,
                },
            ],
            outlines: vec![vec![
                Point::new(0, 0),
                Point::new(200_000, 0),
                Point::new(200_000, 100_000),
                Point::new(0, 100_000),
            ]],
            pads,
            nets,
            classes: vec![NetClass {
                name: "default".to_string(),
                width: 2_000,
                clearance: 1_524,
                nets: (0..9).collect(),
                explicit_clearance: false,
                use_via: None,
                via_drill: None,
            }],
            clearance_matrix: crate::model::ClearanceMatrix::default(),
            vias: vec![ViaDef {
                name: "Via[0-1]_460:300_um".to_string(),
                shapes: vec![
                    (
                        0,
                        Shape::Circle {
                            center: Point::new(0, 0),
                            radius: 2_300,
                        },
                    ),
                    (
                        1,
                        Shape::Circle {
                            center: Point::new(0, 0),
                            radius: 2_300,
                        },
                    ),
                ],
                radius: 2_300,
                drill: None,
            }],
            keepouts: Vec::new(),
            planes: Vec::new(),
            traces: Vec::new(),
            placed_vias: Vec::new(),
            components: Vec::new(),
            default_width: 2_000,
            default_clearance: 1_524,
            pad_local_clearances: std::collections::HashMap::new(),
        }
    }

    #[test]
    fn dense_bus_four_facing_back_links_pack_as_a_nested_fan() {
        let board = dense_bus_fan_board();
        let options = RouterOptions {
            negotiation_rounds: 1,
            max_grid_refinements: 0,
            sequential_retry_enabled: false,
            optimizer: false,
            ..RouterOptions::default()
        };
        let pin_pads = board.pin_pads();
        let connections = build_connections(&board, &pin_pads, &options);
        assert_eq!(connections.len(), 7);
        let mut back: Vec<usize> = connections
            .iter()
            .enumerate()
            .filter(|(_, connection)| {
                connection.layer_bias == LayerBias::PreferBack && !connection.bus_wrap
            })
            .map(|(index, _)| index)
            .collect();
        assert_eq!(back.len(), 4, "four facing-row back links");
        let members: Vec<usize> = connections
            .iter()
            .enumerate()
            .filter(|(_, connection)| connection.bus_group.is_some() && connection.bus_crossing)
            .map(|(index, _)| index)
            .collect();
        assert_eq!(members.len(), 7);
        let via_links = build_via_links(&board);
        let planes_by_net = plane_indices_by_net(&board);
        let grid = crate::grid::build_grid(&board, &options.map);
        let pin_states = build_pin_states(&board, &pin_pads, grid, &connections);
        let history = vec![0_u32; grid.cells()];
        let net_connections = connection_indices_by_net(&connections, board.nets.len());
        let args = RipupArgs {
            board: &board,
            options: &options,
            connections: &connections,
            net_connections: &net_connections,
            via_links: &via_links,
            pin_states: &pin_states,
            planes_by_net: &planes_by_net,
            extra_traces: &[],
            extra_vias: &[],
            history: &history,
            workers: None,
        };
        let via_guides = plan_dense_bus_via_guides(&args, &members, &grid);
        let guides = plan_dense_bus_lane_guides(&args, &members, &grid, &via_guides);
        let source_x = |index: usize| -> i64 {
            let connection = &connections[index];
            let pin = if connection.from.component == "B" {
                &connection.from
            } else {
                match &connection.to {
                    ConnectionTarget::Pin(pin) => pin,
                    ConnectionTarget::Plane => panic!("fan link must end on a pin"),
                }
            };
            let Some(center) = pin_center(&board, &pin_pads, pin) else {
                panic!("fan link pin has a centre");
            };
            center.x
        };
        back.sort_by_key(|&index| source_x(index));
        let via_at = |index: usize| -> Point {
            match via_guides[index] {
                Some(guide) => guide.slots[0],
                None => panic!("back link has a via guide"),
            }
        };
        let outer = via_at(back[0]);
        let middle = via_at(back[1]);
        let inner = via_at(back[3]);
        assert!(
            outer.y > middle.y,
            "the outer source via drops toward its lane row"
        );
        assert_eq!(
            middle.y,
            via_at(back[2]).y,
            "the middle links share the source-via row"
        );
        assert!(
            inner.y < middle.y,
            "the innermost source via moves into the target row"
        );
        assert!(
            inner.x < source_x(back[3]),
            "the innermost source via sits left of its pin"
        );
        for &index in &back {
            let Some(guide) = guides[index].as_ref() else {
                panic!("back link has a lane guide");
            };
            assert_eq!(guide.layer, 1, "the fan runs on the opposite layer");
            assert!(
                guide.points.len() > 4,
                "the fan guide carries its lane and dips"
            );
        }
    }
    fn window_repair_board() -> Board {
        let mut pads = Vec::new();
        let mut push = |component: &str, pin: &str, net: usize, cx: i64, cy: i64| {
            pads.push(Pad {
                net: Some(net),
                pin: PinKey {
                    component: component.to_string(),
                    pin: pin.to_string(),
                },
                layer: 0,
                is_smd: true,
                shape: rect_shape(cx - 1_500, cy - 1_500, cx + 1_500, cy + 1_500),
            });
        };
        push("U1", "1", 0, 20_000, 45_000);
        push("U1", "2", 0, 20_000, 55_000);
        push("U2", "1", 1, 15_000, 66_000);
        push("U2", "2", 1, 25_000, 66_000);
        Board {
            name: "window-repair".to_string(),
            resolution: Resolution {
                unit: Unit::Um,
                value: 10,
            },
            layers: vec![
                Layer {
                    name: "F.Cu".to_string(),
                    signal: true,
                },
                Layer {
                    name: "B.Cu".to_string(),
                    signal: true,
                },
            ],
            outlines: vec![vec![
                Point::new(0, 0),
                Point::new(40_000, 0),
                Point::new(40_000, 68_000),
                Point::new(0, 68_000),
            ]],
            pads,
            nets: vec![
                Net {
                    name: "A".to_string(),
                    class: 0,
                    pins: vec![
                        PinKey {
                            component: "U1".to_string(),
                            pin: "1".to_string(),
                        },
                        PinKey {
                            component: "U1".to_string(),
                            pin: "2".to_string(),
                        },
                    ],
                    fromto: Vec::new(),
                },
                Net {
                    name: "B".to_string(),
                    class: 0,
                    pins: vec![
                        PinKey {
                            component: "U2".to_string(),
                            pin: "1".to_string(),
                        },
                        PinKey {
                            component: "U2".to_string(),
                            pin: "2".to_string(),
                        },
                    ],
                    fromto: Vec::new(),
                },
            ],
            classes: vec![NetClass {
                name: "default".to_string(),
                width: 2_000,
                clearance: 1_524,
                nets: vec![0, 1],
                explicit_clearance: false,
                use_via: None,
                via_drill: None,
            }],
            clearance_matrix: crate::model::ClearanceMatrix::default(),
            vias: Vec::new(),
            keepouts: Vec::new(),
            planes: Vec::new(),
            traces: Vec::new(),
            placed_vias: Vec::new(),
            components: Vec::new(),
            default_width: 2_000,
            default_clearance: 1_524,
            pad_local_clearances: std::collections::HashMap::new(),
        }
    }

    #[test]
    fn window_repair_recovers_a_blocked_connection() {
        let board = window_repair_board();
        let options = RouterOptions {
            negotiation_rounds: 1,
            max_grid_refinements: 0,
            sequential_retry_enabled: false,
            optimizer: false,
            ..RouterOptions::default()
        };
        let pin_pads = board.pin_pads();
        let connections = build_connections(&board, &pin_pads, &options);
        assert_eq!(connections.len(), 2);
        let via_links = build_via_links(&board);
        let planes_by_net = plane_indices_by_net(&board);
        let grid = crate::grid::build_grid(&board, &options.map);
        let pin_states = build_pin_states(&board, &pin_pads, grid, &connections);
        let history = vec![0_u32; grid.cells()];
        let blocking = Trace {
            net: 1,
            layer: 0,
            width: 2_000,
            points: vec![
                Point::new(15_000, 66_000),
                Point::new(15_000, 50_000),
                Point::new(25_000, 50_000),
                Point::new(25_000, 66_000),
            ],
            protected: false,
        };
        let mut maps = build_maps(&board, &options.map, None, &options.dfm);
        maps.add_trace(&board, &blocking);
        let mut routes: Vec<Option<RouteCopper>> = vec![
            None,
            Some(RouteCopper {
                traces: vec![blocking],
                vias: Vec::new(),
                attach_source: None,
                copper_dep: None,
            }),
        ];
        let net_connections = connection_indices_by_net(&connections, board.nets.len());
        let args = RipupArgs {
            board: &board,
            options: &options,
            connections: &connections,
            net_connections: &net_connections,
            via_links: &via_links,
            pin_states: &pin_states,
            planes_by_net: &planes_by_net,
            extra_traces: &[],
            extra_vias: &[],
            history: &history,
            workers: None,
        };
        let control = RouteControl::unlimited();
        let mut searcher = Searcher::new(grid, board.layers.len());
        searcher.max_steps = options.max_steps;
        searcher.via_cost = options.via_cost;
        searcher.foreign_penalty = options.foreign_net_penalty;
        searcher.reachability_budget = options.reachability_budget_cells;
        searcher.angle_restriction = options.angle_restriction;
        searcher.control = Some(control.clone());
        let repaired = repair_unrouted_window(
            &args,
            &mut maps,
            &mut routes,
            &mut searcher,
            &control,
            &[],
            2_000.0,
            8,
        );
        assert!(repaired, "window repair should recover net A");
        assert!(
            routes.iter().all(Option::is_some),
            "window repair must leave both connections routed"
        );
    }
    #[test]
    fn window_repair_trial_orders_are_deterministic_and_bounded() {
        let window_all = [2_usize, 0, 1, 3];
        let direct_length = |i: usize| match i {
            0 => 10,
            1 => 40,
            2 => 5,
            3 => 20,
            _ => i64::MAX,
        };
        assert_eq!(
            window_trial_orders(WindowOrder::FailedFirst, &window_all, 2, &direct_length),
            vec![vec![2, 0, 3, 1]]
        );
        assert_eq!(
            window_trial_orders(WindowOrder::ForeignFirst, &window_all, 2, &direct_length),
            vec![vec![0, 3, 1, 2]]
        );
        assert_eq!(
            window_trial_orders(WindowOrder::ReverseLength, &window_all, 2, &direct_length),
            vec![vec![2, 1, 3, 0]]
        );
        assert_eq!(
            window_trial_orders(WindowOrder::RankedFirst, &window_all, 2, &direct_length),
            vec![vec![2, 0, 1, 3]]
        );
        let exact = window_trial_orders(WindowOrder::Exact, &window_all, 2, &direct_length);
        assert!((2..=12).contains(&exact.len()));
        assert_eq!(exact[0], vec![2, 0, 3, 1]);
        for order in &exact {
            let mut sorted = order.clone();
            sorted.sort_unstable();
            assert_eq!(sorted, vec![0, 1, 2, 3]);
        }
        let mut unique = exact.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), exact.len());
        assert_eq!(
            exact,
            window_trial_orders(WindowOrder::Exact, &window_all, 2, &direct_length)
        );
    }

    fn window_repair_alternate_trial() -> (
        usize,
        Vec<super::WindowRepairVariantStats>,
        Vec<Option<RouteCopper>>,
        u64,
    ) {
        let board = window_repair_board();
        let options = RouterOptions {
            negotiation_rounds: 1,
            max_grid_refinements: 0,
            sequential_retry_enabled: false,
            optimizer: false,
            ..RouterOptions::default()
        };
        let pin_pads = board.pin_pads();
        let connections = build_connections(&board, &pin_pads, &options);
        assert_eq!(connections.len(), 2);
        let via_links = build_via_links(&board);
        let planes_by_net = plane_indices_by_net(&board);
        let grid = crate::grid::build_grid(&board, &options.map);
        let pin_states = build_pin_states(&board, &pin_pads, grid, &connections);
        let history = vec![0_u32; grid.cells()];
        let blocking = Trace {
            net: 1,
            layer: 0,
            width: 2_000,
            points: vec![
                Point::new(15_000, 66_000),
                Point::new(15_000, 50_000),
                Point::new(25_000, 50_000),
                Point::new(25_000, 66_000),
            ],
            protected: false,
        };
        let mut maps = build_maps(&board, &options.map, None, &options.dfm);
        maps.add_trace(&board, &blocking);
        let mut routes: Vec<Option<RouteCopper>> = vec![
            None,
            Some(RouteCopper {
                traces: vec![blocking],
                vias: Vec::new(),
                attach_source: None,
                copper_dep: None,
            }),
        ];
        let net_connections = connection_indices_by_net(&connections, board.nets.len());
        let args = RipupArgs {
            board: &board,
            options: &options,
            connections: &connections,
            net_connections: &net_connections,
            via_links: &via_links,
            pin_states: &pin_states,
            planes_by_net: &planes_by_net,
            extra_traces: &[],
            extra_vias: &[],
            history: &history,
            workers: None,
        };
        let control = RouteControl::unlimited();
        let mut searcher = Searcher::new(grid, board.layers.len());
        searcher.max_steps = options.max_steps;
        searcher.via_cost = options.via_cost;
        searcher.foreign_penalty = options.foreign_net_penalty;
        searcher.reachability_budget = options.reachability_budget_cells;
        searcher.angle_restriction = options.angle_restriction;
        searcher.control = Some(control.clone());
        let baseline = repair_unrouted_window(
            &args,
            &mut maps,
            &mut routes,
            &mut searcher,
            &control,
            &[],
            1.0,
            8,
        );
        assert!(!baseline, "a 1 um window cannot see the blocking route");
        let mut variants = Vec::new();
        let recovered = repair_unrouted_window_alternates(
            &args,
            &mut maps,
            &mut routes,
            &mut searcher,
            &control,
            &[],
            &mut variants,
        );
        (recovered, variants, routes, searcher.nodes)
    }

    #[test]
    fn window_repair_alternates_recover_after_baseline_fails() {
        let (recovered, variants, routes, nodes) = window_repair_alternate_trial();
        assert!(
            recovered >= 1,
            "an alternate window configuration should recover net A"
        );
        assert!(routes.iter().all(Option::is_some));
        assert!(variants.iter().any(|variant| variant.recovered > 0));
        let attempts: usize = variants.iter().map(|variant| variant.attempts).sum();
        assert!((1..=20).contains(&attempts));
        assert_eq!(
            variants
                .iter()
                .map(|variant| variant.recovered)
                .sum::<usize>(),
            recovered
        );
        let (again_recovered, again_variants, again_routes, again_nodes) =
            window_repair_alternate_trial();
        assert_eq!(again_recovered, recovered);
        assert_eq!(again_variants, variants);
        assert_eq!(again_routes, routes);
        assert_eq!(again_nodes, nodes);
    }

    #[test]
    fn window_repair_alternates_are_inert_when_baseline_recovers() {
        let board = window_repair_board();
        let options = RouterOptions {
            negotiation_rounds: 1,
            max_grid_refinements: 0,
            sequential_retry_enabled: false,
            optimizer: false,
            ..RouterOptions::default()
        };
        let pin_pads = board.pin_pads();
        let connections = build_connections(&board, &pin_pads, &options);
        let via_links = build_via_links(&board);
        let planes_by_net = plane_indices_by_net(&board);
        let grid = crate::grid::build_grid(&board, &options.map);
        let pin_states = build_pin_states(&board, &pin_pads, grid, &connections);
        let history = vec![0_u32; grid.cells()];
        let blocking = Trace {
            net: 1,
            layer: 0,
            width: 2_000,
            points: vec![
                Point::new(15_000, 66_000),
                Point::new(15_000, 50_000),
                Point::new(25_000, 50_000),
                Point::new(25_000, 66_000),
            ],
            protected: false,
        };
        let mut maps = build_maps(&board, &options.map, None, &options.dfm);
        maps.add_trace(&board, &blocking);
        let mut routes: Vec<Option<RouteCopper>> = vec![
            None,
            Some(RouteCopper {
                traces: vec![blocking],
                vias: Vec::new(),
                attach_source: None,
                copper_dep: None,
            }),
        ];
        let net_connections = connection_indices_by_net(&connections, board.nets.len());
        let args = RipupArgs {
            board: &board,
            options: &options,
            connections: &connections,
            net_connections: &net_connections,
            via_links: &via_links,
            pin_states: &pin_states,
            planes_by_net: &planes_by_net,
            extra_traces: &[],
            extra_vias: &[],
            history: &history,
            workers: None,
        };
        let control = RouteControl::unlimited();
        let mut searcher = Searcher::new(grid, board.layers.len());
        searcher.max_steps = options.max_steps;
        searcher.via_cost = options.via_cost;
        searcher.foreign_penalty = options.foreign_net_penalty;
        searcher.reachability_budget = options.reachability_budget_cells;
        searcher.angle_restriction = options.angle_restriction;
        searcher.control = Some(control.clone());
        assert!(repair_unrouted_window(
            &args,
            &mut maps,
            &mut routes,
            &mut searcher,
            &control,
            &[],
            2_000.0,
            8,
        ));
        let mut variants = Vec::new();
        let recovered = repair_unrouted_window_alternates(
            &args,
            &mut maps,
            &mut routes,
            &mut searcher,
            &control,
            &[],
            &mut variants,
        );
        assert_eq!(recovered, 0);
        assert_eq!(variants, Vec::new());
        assert!(routes.iter().all(Option::is_some));
    }

    fn steiner_test_options() -> RouterOptions {
        RouterOptions {
            map: crate::grid::MapOptions {
                gpu: false,
                pitch: Some(100),
                copper_to_edge: 0,
                plane_as_obstacle: false,
                max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                gpu_adapter: None,
                gpu_backend: crate::grid::GpuBackend::Auto,
                gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                gpu_policy: crate::grid::GpuPolicy::Auto,
                gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                present_congestion: false,
            },
            optimizer: false,
            max_threads: 1,
            negotiation_rounds: 1,
            sequential_retry_enabled: false,
            max_grid_refinements: 0,
            ..RouterOptions::default()
        }
    }

    fn steiner_board(pins: &[(&str, i64, i64)], keepouts: Vec<Keepout>) -> Board {
        let mut pads = Vec::new();
        let mut net_pins = Vec::new();
        for &(component, x, y) in pins {
            let pin = PinKey {
                component: component.to_string(),
                pin: "1".to_string(),
            };
            pads.push(Pad {
                net: Some(0),
                pin: pin.clone(),
                layer: 0,
                is_smd: true,
                shape: Shape::Circle {
                    center: Point::new(x, y),
                    radius: 300,
                },
            });
            net_pins.push(pin);
        }
        Board {
            name: "steiner".to_string(),
            resolution: Resolution {
                unit: Unit::Um,
                value: 10,
            },
            layers: vec![Layer {
                name: "F.Cu".to_string(),
                signal: true,
            }],
            outlines: vec![vec![
                Point::new(0, 0),
                Point::new(20_000, 0),
                Point::new(20_000, 20_000),
                Point::new(0, 20_000),
            ]],
            pads,
            nets: vec![Net {
                name: "SIG".to_string(),
                class: 0,
                pins: net_pins,
                fromto: Vec::new(),
            }],
            classes: vec![NetClass {
                name: "default".to_string(),
                width: 250,
                clearance: 200,
                nets: vec![0],
                explicit_clearance: false,
                use_via: None,
                via_drill: None,
            }],
            clearance_matrix: crate::model::ClearanceMatrix::default(),
            vias: Vec::new(),
            keepouts,
            planes: Vec::new(),
            traces: Vec::new(),
            placed_vias: Vec::new(),
            components: Vec::new(),
            default_width: 250,
            default_clearance: 200,
            pad_local_clearances: std::collections::HashMap::new(),
        }
    }

    fn net_wirelength(traces: &[Trace], net: usize) -> i64 {
        traces
            .iter()
            .filter(|trace| trace.net == net)
            .map(|trace| {
                trace
                    .points
                    .windows(2)
                    .map(|pair| (pair[1].x - pair[0].x).abs() + (pair[1].y - pair[0].y).abs())
                    .sum::<i64>()
            })
            .sum()
    }

    fn pad_of<'a>(board: &'a Board, component: &str) -> &'a Pad {
        board
            .pads
            .iter()
            .find(|pad| pad.pin.component == component)
            .unwrap_or_else(|| panic!("missing pad for {component}"))
    }

    fn trace_joins_pads(trace: &Trace, first: &Pad, second: &Pad) -> bool {
        let (Some(start), Some(end)) = (trace.points.first(), trace.points.last()) else {
            return false;
        };
        (first.shape.contains_point(*start) && second.shape.contains_point(*end))
            || (first.shape.contains_point(*end) && second.shape.contains_point(*start))
    }

    fn assert_net_pins_connected(board: &Board, result: &RoutingResult, net: usize) {
        let mut complete = board.clone();
        complete.traces.extend(result.traces.iter().cloned());
        complete.placed_vias.extend(result.vias.iter().cloned());
        let analysis = crate::connectivity::analyze_net(&complete, net);
        let pins = &board.nets[net].pins;
        let root = analysis
            .root(&pins[0])
            .unwrap_or_else(|| panic!("pin {}-{} has no copper", pins[0].component, pins[0].pin));
        for pin in pins {
            assert_eq!(
                analysis.root(pin),
                Some(root),
                "pin {}-{} must be connected to the net component",
                pin.component,
                pin.pin
            );
        }
    }

    #[test]
    fn multi_pin_branch_attaches_to_routed_pin_pad_and_shortens() {
        // A and B are joined by the first MST branch; the wall forces a detour
        // from A to C, so the second branch is shorter when it starts at the
        // already-connected B pad instead of A's pad.
        let wall = Keepout {
            name: String::new(),
            layers: vec![0],
            shape: rect_shape(6_000, 0, 6_400, 3_000),
        };
        let board = steiner_board(
            &[
                ("A", 2_000, 2_000),
                ("B", 2_000, 4_200),
                ("C", 10_000, 2_000),
            ],
            vec![wall.clone()],
        );
        let options = steiner_test_options();
        let result = route_board(&board, &options);
        assert_eq!(result.stats.connections, 2);
        assert_eq!(result.stats.routed, 2, "unrouted: {:?}", result.unrouted);
        assert_net_pins_connected(&board, &result, 0);

        let pad_b = pad_of(&board, "B");
        let pad_c = pad_of(&board, "C");
        let branch = result
            .traces
            .iter()
            .find(|trace| trace.net == 0 && trace_joins_pads(trace, pad_b, pad_c))
            .unwrap_or_else(|| {
                panic!(
                    "expected the A-C branch to start at B's pad: {:?}",
                    result.traces
                )
            });
        let branch_length = net_wirelength(std::slice::from_ref(branch), 0);

        let pin_only = steiner_board(&[("A", 2_000, 2_000), ("C", 10_000, 2_000)], vec![wall]);
        let pin_only_result = route_board(&pin_only, &options);
        assert_eq!(pin_only_result.stats.routed, 1);
        let pin_only_length = net_wirelength(&pin_only_result.traces, 0);
        assert!(
            branch_length < pin_only_length,
            "attached branch {branch_length} should be shorter than pin-only {pin_only_length}"
        );
    }

    #[test]
    fn optimizer_rejects_trivial_attach_candidate() {
        // Multi-pin attach can offer the target pad among the sources, which
        // makes the A* path a single cell. Accepting that as an optimizer
        // candidate would replace a routed connection with empty copper at
        // zero cost; optimizer passes must reject it.
        let board = steiner_board(
            &[
                ("A", 2_000, 2_000),
                ("B", 3_000, 2_000),
                ("C", 9_000, 2_000),
            ],
            Vec::new(),
        );
        let options = steiner_test_options();
        let grid = crate::grid::build_grid(&board, &options.map);
        let mut searcher = steiner_searcher(grid, board.layers.len(), &options);
        let harness = steiner_harness(board, options);
        let (index, target) = harness
            .connections
            .iter()
            .enumerate()
            .find_map(|(index, connection)| match &connection.to {
                ConnectionTarget::Pin(pin) if pin.component == "C" => Some((index, pin.clone())),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing connection to C"));
        let target_states = harness
            .pin_states
            .get(&target)
            .unwrap_or_else(|| panic!("missing target pin states"));
        let attach = super::AttachSources {
            states: target_states.clone(),
            pins: vec![harness.connections[index].from.clone(), target],
            ..super::AttachSources::default()
        };
        let env = harness.env_with_maps(&harness.maps);
        let candidate = super::route_connection(
            &env,
            &mut searcher,
            &harness.connections[index],
            true,
            &attach,
            None,
        );
        assert!(
            candidate.is_none(),
            "optimizer must reject a single-cell attach candidate"
        );
    }

    #[test]
    fn multi_pin_branch_never_uses_an_unconnected_same_net_component() {
        // A-B and C-D are routed before the B-C bridge. A source set that used
        // every same-net routed pad could start/end the bridge on C's own pad
        // and mark it routed without ever connecting B to C.
        let board = steiner_board(
            &[
                ("A", 2_000, 2_000),
                ("B", 3_000, 2_000),
                ("C", 9_000, 2_000),
                ("D", 10_000, 2_000),
            ],
            Vec::new(),
        );
        let options = steiner_test_options();
        let pin_pads = board.pin_pads();
        let connections = build_connections(&board, &pin_pads, &options);
        assert_eq!(connections.len(), 3);
        let result = route_board(&board, &options);
        assert_eq!(result.stats.connections, 3);
        assert_eq!(result.stats.routed, 3, "unrouted: {:?}", result.unrouted);
        assert_net_pins_connected(&board, &result, 0);
        let length = net_wirelength(&result.traces, 0);
        assert!(
            length >= 6_000,
            "the bridge copper is missing from the routed net: {length}"
        );
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "component-pad source assertions stay in one scenario"
    )]
    fn attach_sources_use_only_from_component_pads_and_skip_guided_links() {
        let board = steiner_board(
            &[
                ("A", 2_000, 2_000),
                ("B", 3_000, 2_000),
                ("C", 9_000, 2_000),
                ("D", 10_000, 2_000),
            ],
            Vec::new(),
        );
        let options = steiner_test_options();
        let pin_pads = board.pin_pads();
        let connections = build_connections(&board, &pin_pads, &options);
        assert_eq!(connections.len(), 3);
        assert_eq!(connections[1].from.component, "B");
        assert!(matches!(
            &connections[1].to,
            ConnectionTarget::Pin(pin) if pin.component == "C"
        ));
        let net_connections = connection_indices_by_net(&connections, board.nets.len());
        let grid = crate::grid::build_grid(&board, &options.map);
        let pin_states = build_pin_states(&board, &pin_pads, grid, &connections);
        let maps = build_maps(&board, &options.map, None, &options.dfm);
        let via_links = build_via_links(&board);
        let planes_by_net = plane_indices_by_net(&board);
        let trace = |points: Vec<Point>| Trace {
            net: 0,
            layer: 0,
            width: 250,
            points,
            protected: false,
        };
        let routes = vec![
            Some(RouteCopper {
                traces: vec![trace(vec![
                    Point::new(2_000, 2_000),
                    Point::new(3_000, 2_000),
                ])],
                vias: Vec::new(),
                attach_source: None,
                copper_dep: None,
            }),
            None,
            Some(RouteCopper {
                traces: vec![trace(vec![
                    Point::new(9_000, 2_000),
                    Point::new(10_000, 2_000),
                ])],
                vias: Vec::new(),
                attach_source: None,
                copper_dep: None,
            }),
        ];
        let env = RouteEnv {
            board: &board,
            maps: &maps,
            via_links: &via_links,
            pin_states: &pin_states,
            planes_by_net: &planes_by_net,
            connections: &connections,
            net_connections: &net_connections,
            history: &[],
            max_steps: options.max_steps,
            via_cost: options.via_cost,
            foreign_penalty: options.foreign_net_penalty,
            present_weight: options.soft_present_weight(),
            reachability_budget: options.reachability_budget_cells,
            angle_restriction: options.angle_restriction,
            coarse_guidance: false,
            copper_attach: options.copper_attach_active(),
        };
        let attached = attach_source_states(&env, 1, &connections[1], &routes, &[]);
        let mut expected = pin_states[&connections[0].from].clone();
        expected.extend(pin_states[&connections[1].from].clone());
        expected.sort_unstable();
        expected.dedup();
        assert_eq!(attached.states, expected);
        assert_eq!(
            attached.pins,
            vec![connections[1].from.clone(), connections[0].from.clone()]
        );
        for state in &attached.states {
            for component in ["C", "D"] {
                let pad = pad_of(&board, component);
                let cell = *state % grid.cells();
                assert!(
                    !pad.shape.contains_point(grid.center(cell)),
                    "unconnected {component} pad cell must not be a source"
                );
            }
        }

        let mut guided = connections[1].clone();
        guided.lane_guide = Some(LaneGuide {
            points: vec![Point::new(0, 0), Point::new(100, 0)],
            layer: 0,
            weight: 1,
            offset: 0,
        });
        assert!(
            attach_source_states(&env, 1, &guided, &routes, &[])
                .states
                .is_empty(),
            "guided dense-bus links must not gain attach sources"
        );
    }

    #[test]
    fn two_pin_routing_is_unchanged_by_multi_source_attach() {
        let board = two_pin_board();
        let options = steiner_test_options();
        let single = route_board(&board, &options);
        assert_eq!(single.stats.connections, 1);
        assert_eq!(single.stats.routed, 1);
        let mut threaded = steiner_test_options();
        threaded.max_threads = 2;
        let parallel = route_board(&board, &threaded);
        assert_eq!(single.traces, parallel.traces);
        assert_eq!(single.vias, parallel.vias);
        assert_eq!(single.traces.len(), 1);

        // A two-pin net never gains attach sources even when a crafted route
        // view holds a committed route: only the two declared pins exist.
        let pin_pads = board.pin_pads();
        let base_connections = build_connections(&board, &pin_pads, &options);
        assert_eq!(base_connections.len(), 1);
        let mut connections = base_connections.clone();
        connections.push(base_connections[0].clone());
        let net_connections = connection_indices_by_net(&connections, board.nets.len());
        let grid = crate::grid::build_grid(&board, &options.map);
        let pin_states = build_pin_states(&board, &pin_pads, grid, &connections);
        let maps = build_maps(&board, &options.map, None, &options.dfm);
        let via_links = build_via_links(&board);
        let planes_by_net = plane_indices_by_net(&board);
        let route = RouteCopper {
            traces: vec![Trace {
                net: 0,
                layer: 0,
                width: 250,
                points: vec![Point::new(3_000, 5_000), Point::new(17_000, 5_000)],
                protected: false,
            }],
            vias: Vec::new(),
            attach_source: None,
            copper_dep: None,
        };
        let routes = vec![Some(route.clone()), Some(route)];
        let env = RouteEnv {
            board: &board,
            maps: &maps,
            via_links: &via_links,
            pin_states: &pin_states,
            planes_by_net: &planes_by_net,
            connections: &connections,
            net_connections: &net_connections,
            history: &[],
            max_steps: options.max_steps,
            via_cost: options.via_cost,
            foreign_penalty: options.foreign_net_penalty,
            present_weight: options.soft_present_weight(),
            reachability_budget: options.reachability_budget_cells,
            angle_restriction: options.angle_restriction,
            coarse_guidance: false,
            copper_attach: options.copper_attach_active(),
        };
        assert!(
            attach_source_states(&env, 1, &connections[1], &routes, &[])
                .states
                .is_empty(),
            "two-pin nets must not gain attach sources"
        );
    }

    #[test]
    fn wide_crossing_bus_disables_multi_source_attach() {
        let board = steiner_board(
            &[
                ("A", 2_000, 2_000),
                ("B", 3_000, 2_000),
                ("C", 9_000, 2_000),
                ("D", 10_000, 2_000),
            ],
            Vec::new(),
        );
        let options = steiner_test_options();
        let harness = steiner_harness(board, options);
        assert_eq!(harness.connections.len(), 3);
        let trace = |points: Vec<Point>| Trace {
            net: 0,
            layer: 0,
            width: 250,
            points,
            protected: false,
        };
        let mut routes: Vec<Option<RouteCopper>> = vec![
            Some(RouteCopper {
                traces: vec![trace(vec![
                    Point::new(2_000, 2_000),
                    Point::new(3_000, 2_000),
                ])],
                vias: Vec::new(),
                attach_source: None,
                copper_dep: None,
            }),
            None,
            Some(RouteCopper {
                traces: vec![trace(vec![
                    Point::new(9_000, 2_000),
                    Point::new(10_000, 2_000),
                ])],
                vias: Vec::new(),
                attach_source: None,
                copper_dep: None,
            }),
        ];
        let mut wide = harness.connections.clone();
        let mut crossing = wide[0].clone();
        crossing.bus_crossing = true;
        for _ in 0..(WIDE_CROSSING_BUS_LINKS - 1) {
            wide.push(crossing.clone());
        }
        routes.resize(wide.len(), None);
        let net_connections = connection_indices_by_net(&wide, harness.board.nets.len());
        {
            let env = harness.env_with_connections(&harness.maps, &wide, &net_connections);
            assert_ne!(
                attach_source_states(&env, 1, &wide[1], &routes, &[])
                    .states
                    .len(),
                0,
                "fewer than the wide-bus threshold must still allow attach"
            );
        }
        wide.push(crossing);
        routes.push(None);
        let net_connections = connection_indices_by_net(&wide, harness.board.nets.len());
        let env = harness.env_with_connections(&harness.maps, &wide, &net_connections);
        assert!(
            attach_source_states(&env, 1, &wide[1], &routes, &[])
                .states
                .is_empty(),
            "a wide crossing dense bus must disable attach sources"
        );
    }

    fn copper_attach_options() -> RouterOptions {
        let mut options = steiner_test_options();
        options.copper_attach = true;
        options
    }

    fn copper_grid_cell(grid: &crate::grid::Grid, x: i64, y: i64) -> usize {
        grid.cell_of(Point::new(x, y))
            .unwrap_or_else(|| panic!("point ({x}, {y}) is outside the grid"))
    }

    fn copper_grid_point(grid: &crate::grid::Grid, x: i64, y: i64) -> Point {
        grid.center(copper_grid_cell(grid, x, y))
    }

    fn copper_attach_route(points: Vec<Point>, layer: usize, width: i64) -> Trace {
        Trace {
            net: 0,
            layer,
            width,
            points,
            protected: false,
        }
    }

    fn t_junction_board() -> Board {
        steiner_board(
            &[
                ("A", 2_000, 5_000),
                ("B", 6_000, 5_000),
                ("C", 4_000, 1_000),
            ],
            Vec::new(),
        )
    }

    fn connection_index(connections: &[Connection], from: &str, to: &str) -> usize {
        connections
            .iter()
            .position(|connection| {
                connection.from.component == from
                    && matches!(&connection.to, ConnectionTarget::Pin(pin) if pin.component == to)
            })
            .unwrap_or_else(|| panic!("missing connection {from}->{to}"))
    }

    #[test]
    fn copper_attach_is_opt_in_and_gated_by_dense_bus_and_octilinear() {
        let mut board = steiner_board(
            &[
                ("A", 2_000, 2_000),
                ("B", 3_000, 2_000),
                ("C", 9_000, 2_000),
                ("D", 10_000, 2_000),
            ],
            Vec::new(),
        );
        board.name = "copper-gate".to_string();
        let grid = crate::grid::build_grid(&board, &steiner_test_options().map);
        let p = |x, y| copper_grid_point(&grid, x, y);
        let route = RouteCopper {
            traces: vec![copper_attach_route(
                vec![p(2_000, 2_000), p(3_000, 2_000)],
                0,
                250,
            )],
            vias: Vec::new(),
            attach_source: None,
            copper_dep: None,
        };
        let routes = vec![Some(route), None, None];
        let off_harness = steiner_harness(board.clone(), steiner_test_options());
        let off_env = off_harness.env_with_maps(&off_harness.maps);
        let off = attach_source_states(&off_env, 1, &off_harness.connections[1], &routes, &[]);
        let mut expected = off_harness.pin_states[&off_harness.connections[1].from].clone();
        expected.extend(
            off_harness.pin_states[&off_harness.connections[0].from]
                .iter()
                .copied(),
        );
        expected.sort_unstable();
        expected.dedup();
        assert_eq!(off.states, expected, "copper attach must be opt-in");
        assert_eq!(off.copper_owners.len(), 0);

        let mut on_harness = steiner_harness(board.clone(), copper_attach_options());
        let on_env = on_harness.env_with_maps(&on_harness.maps);
        let on = attach_source_states(&on_env, 1, &on_harness.connections[1], &routes, &[]);
        assert!(
            !on.copper_owners.is_empty(),
            "trace copper must be offered when copper attach is enabled"
        );
        assert!(
            on.states.len() > expected.len(),
            "trace copper must add source states beyond the component pads"
        );
        let owner_pin = on
            .owner_anchor(0)
            .cloned()
            .unwrap_or_else(|| panic!("owner anchor"));
        assert_eq!(
            owner_pin, on_harness.connections[1].from,
            "the B-C branch starts at B, an endpoint of the A-B owner"
        );
        assert!(on.pins.contains(&owner_pin));

        // Any dense-bus link in the router model disables copper attach.
        on_harness.connections[0].bus_crossing = true;
        let gated_env = on_harness.env_with_maps(&on_harness.maps);
        let gated = attach_source_states(&gated_env, 1, &on_harness.connections[1], &routes, &[]);
        assert_eq!(gated.copper_owners.len(), 0);
        assert_eq!(gated.states, expected);

        let mut grouped_harness = steiner_harness(board.clone(), copper_attach_options());
        grouped_harness.connections[0].bus_group = Some(0);
        let grouped_env = grouped_harness.env_with_maps(&grouped_harness.maps);
        let grouped = attach_source_states(
            &grouped_env,
            1,
            &grouped_harness.connections[1],
            &routes,
            &[],
        );
        assert_eq!(grouped.copper_owners.len(), 0);
        assert_eq!(grouped.states, expected);

        // octilinear_style rewrites parent traces, so the two are mutually exclusive.
        let mut style_options = copper_attach_options();
        style_options.octilinear_style = true;
        assert!(!style_options.copper_attach_active());
        let style_harness = steiner_harness(board, style_options);
        let style_env = style_harness.env_with_maps(&style_harness.maps);
        let styled =
            attach_source_states(&style_env, 1, &style_harness.connections[1], &routes, &[]);
        assert_eq!(styled.copper_owners.len(), 0);
    }

    #[test]
    fn copper_rasterization_covers_trace_and_via_interior_only() {
        let board = optimizer_two_layer_board(&[(0, "A", 3_000, 3_000)]);
        let options = steiner_test_options();
        let grid = crate::grid::build_grid(&board, &options.map);
        let cells = grid.cells();
        let middle = copper_grid_cell(&grid, 5_000, 5_000);
        let y = middle / grid.width;
        let x0 = copper_grid_cell(&grid, 3_000, 5_000) % grid.width;
        let x1 = copper_grid_cell(&grid, 7_000, 5_000) % grid.width;
        let mid_x = x0.midpoint(x1);
        let trace = copper_attach_route(
            vec![
                grid.center(y * grid.width + x0),
                grid.center(y * grid.width + x1),
            ],
            0,
            600,
        );
        let via_center = grid.center(y * grid.width + mid_x);
        let route = RouteCopper {
            traces: vec![trace],
            vias: vec![Via {
                net: 0,
                def: 0,
                center: via_center,
                protected: false,
            }],
            attach_source: None,
            copper_dep: None,
        };
        let states = super::route_copper_states(&board, &grid, &route, 0);
        let cell = |x: usize, row: usize| row * grid.width + x;
        let probe_x = x0 + 1;
        assert!(states.contains(&cell(mid_x, y)));
        assert!(
            states.contains(&cell(probe_x, y + 2)),
            "200 board units from the centerline is inside a 600-wide trace"
        );
        assert!(
            !states.contains(&cell(probe_x, y + 3)),
            "the 300-unit trace boundary is excluded away from the via"
        );
        assert!(
            !states.contains(&(cells + cell(x0, y))),
            "trace copper must not leak onto other layers"
        );
        assert!(
            states.contains(&(cells + cell(mid_x, y + 3))),
            "via copper must be offered on its layer"
        );
        assert!(
            !states.contains(&(cells + cell(mid_x, y + 4))),
            "the via copper boundary is excluded"
        );
    }

    #[test]
    fn copper_owner_is_lowest_index_and_anchor_is_component_pin() {
        let board = steiner_board(
            &[
                ("A", 2_000, 2_000),
                ("B", 3_000, 2_000),
                ("C", 9_000, 2_000),
                ("D", 10_000, 2_000),
            ],
            Vec::new(),
        );
        let options = copper_attach_options();
        let grid = crate::grid::build_grid(&board, &options.map);
        let p = |x, y| copper_grid_point(&grid, x, y);
        let harness = steiner_harness(board, options);
        let ab = connection_index(&harness.connections, "A", "B");
        let bc = connection_index(&harness.connections, "B", "C");
        let cd = connection_index(&harness.connections, "C", "D");
        let route = |a: Point, b: Point| RouteCopper {
            traces: vec![copper_attach_route(vec![a, b], 0, 250)],
            vias: Vec::new(),
            attach_source: None,
            copper_dep: None,
        };
        let mut routes = vec![None; harness.connections.len()];
        routes[ab] = Some(route(p(2_000, 2_000), p(3_000, 2_000)));
        routes[bc] = Some(route(p(3_000, 2_000), p(9_000, 2_000)));
        let env = harness.env_with_maps(&harness.maps);
        let attached = attach_source_states(&env, cd, &harness.connections[cd], &routes, &[]);
        let shared = copper_grid_cell(&grid, 3_000, 2_000);
        assert_eq!(
            attached.copper_owner(shared),
            Some(ab),
            "the lowest route index must own a shared copper cell"
        );
        assert_eq!(
            attached.owner_anchor(ab).map(|pin| pin.component.as_str()),
            Some("A"),
            "C is not an endpoint of A-B, so A-B anchors at A"
        );
        assert_eq!(
            attached.owner_anchor(bc).map(|pin| pin.component.as_str()),
            Some("C"),
            "C is the target of B-C, so B-C anchors at C"
        );
        for owner in [ab, bc] {
            let anchor = attached
                .owner_anchor(owner)
                .unwrap_or_else(|| panic!("owner anchor"));
            assert!(
                attached.pins.contains(anchor),
                "owner anchor must be a component pin"
            );
        }
    }

    #[test]
    fn copper_dependency_closure_validator_and_drop_gate() {
        let board = steiner_board(
            &[
                ("A", 2_000, 2_000),
                ("B", 3_000, 2_000),
                ("C", 9_000, 2_000),
                ("D", 10_000, 2_000),
            ],
            Vec::new(),
        );
        let options = steiner_test_options();
        let grid = crate::grid::build_grid(&board, &options.map);
        let cells = grid.cells();
        let p = |x, y| copper_grid_point(&grid, x, y);
        let attach_state = copper_grid_cell(&grid, 2_500, 2_000);
        let attach_point = grid.center(attach_state % cells);
        let parent = RouteCopper {
            traces: vec![copper_attach_route(
                vec![p(2_000, 2_000), p(3_000, 2_000)],
                0,
                250,
            )],
            vias: Vec::new(),
            attach_source: None,
            copper_dep: None,
        };
        let child = RouteCopper {
            traces: vec![copper_attach_route(
                vec![attach_point, p(9_000, 2_000)],
                0,
                250,
            )],
            vias: Vec::new(),
            attach_source: None,
            copper_dep: Some(super::CopperDependency {
                owner: 0,
                cell: attach_state,
            }),
        };
        let grandchild = RouteCopper {
            traces: vec![copper_attach_route(
                vec![attach_point, p(10_000, 2_000)],
                0,
                250,
            )],
            vias: Vec::new(),
            attach_source: None,
            copper_dep: Some(super::CopperDependency {
                owner: 1,
                cell: attach_state,
            }),
        };
        let routes = vec![Some(parent), Some(child), Some(grandchild), None];
        assert_eq!(
            super::copper_dependent_closure(&routes, &[0]),
            vec![0, 1, 2]
        );
        assert_eq!(super::copper_dependent_closure(&routes, &[1]), vec![1, 2]);
        assert!(super::route_has_copper_dependents(&routes, 0));
        assert!(!super::route_has_copper_dependents(&routes, 2));
        assert_eq!(
            super::validate_copper_dependencies(&board, &grid, &routes),
            Ok(())
        );

        let mut broken = routes.clone();
        broken[0] = None;
        assert!(
            super::validate_copper_dependencies(&board, &grid, &broken).is_err(),
            "a missing owner must be detected"
        );

        let far_state = copper_grid_cell(&grid, 7_000, 8_000);
        let mut moved = routes.clone();
        if let Some(route) = moved[1].as_mut() {
            route.traces = vec![copper_attach_route(
                vec![grid.center(far_state % cells), p(9_000, 2_000)],
                0,
                250,
            )];
            route.copper_dep = Some(super::CopperDependency {
                owner: 0,
                cell: far_state,
            });
        }
        assert!(
            super::validate_copper_dependencies(&board, &grid, &moved).is_err(),
            "a child whose attach cell is off the owner copper must be detected"
        );
        let dropped = super::drop_invalid_copper_attachments(&board, &grid, &mut moved);
        assert_eq!(
            dropped, 2,
            "the invalid child and its grandchild are dropped"
        );
        assert!(moved[0].is_some());
        assert!(moved[1].is_none());
        assert!(moved[2].is_none());
        assert_eq!(
            super::validate_copper_dependencies(&board, &grid, &moved),
            Ok(())
        );
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "dependency tracking and the pin-only comparison share one T-junction setup"
    )]
    fn copper_attach_records_mid_trace_dependency_and_shortens_branch() {
        let board = t_junction_board();
        let grid = crate::grid::build_grid(&board, &steiner_test_options().map);
        let options = copper_attach_options();
        let mut harness = steiner_harness(board, options.clone());
        let mut searcher = steiner_searcher(grid, harness.board.layers.len(), &options);
        let ab = connection_index(&harness.connections, "A", "B");
        let branch = harness
            .connections
            .iter()
            .position(|connection| {
                matches!(&connection.to, ConnectionTarget::Pin(pin) if pin.component == "C")
            })
            .unwrap_or_else(|| panic!("missing branch to C"));
        let mut routes = vec![None; harness.connections.len()];
        let first = harness
            .route(&mut searcher, ab, &routes, &[])
            .unwrap_or_else(|| panic!("A-B should route"));
        assert_eq!(first.copper_dep, None);
        harness
            .maps
            .add_copper(&harness.board, &first.traces, &first.vias);
        routes[ab] = Some(first);
        let second = harness
            .route(&mut searcher, branch, &routes, &[])
            .unwrap_or_else(|| panic!("the C branch should route"));
        let dependency = second
            .copper_dep
            .unwrap_or_else(|| panic!("the C branch must start on the A-B trunk copper"));
        assert_eq!(dependency.owner, ab);
        assert!(
            super::route_covers_state(
                &harness.board,
                &grid,
                routes[ab]
                    .as_ref()
                    .unwrap_or_else(|| panic!("A-B route must be committed")),
                dependency.cell
            ),
            "the attach cell must lie on the owner copper"
        );
        assert!(super::route_covers_state(
            &harness.board,
            &grid,
            &second,
            dependency.cell
        ));
        assert_eq!(
            second.attach_source, None,
            "the branch starts at an owner endpoint and anchors to it"
        );
        routes[branch] = Some(second.clone());
        assert_eq!(
            super::validate_copper_dependencies(&harness.board, &grid, &routes),
            Ok(())
        );
        let mut complete = harness.board.clone();
        for route in routes.iter().flatten() {
            complete.traces.extend(route.traces.iter().cloned());
            complete.placed_vias.extend(route.vias.iter().cloned());
        }
        let analysis = crate::connectivity::analyze_net(&complete, 0);
        let pins = &harness.board.nets[0].pins;
        let root = analysis
            .root(&pins[0])
            .unwrap_or_else(|| panic!("A must have copper"));
        for pin in pins {
            assert_eq!(
                analysis.root(pin),
                Some(root),
                "pin {} must stay connected",
                pin.component
            );
        }

        // The same tree routed pin-only needs a longer C branch.
        let pin_options = steiner_test_options();
        let mut pin_harness = steiner_harness(harness.board.clone(), pin_options.clone());
        let mut pin_searcher = steiner_searcher(grid, pin_harness.board.layers.len(), &pin_options);
        let mut pin_routes = vec![None; pin_harness.connections.len()];
        let pin_first = pin_harness
            .route(&mut pin_searcher, ab, &pin_routes, &[])
            .unwrap_or_else(|| panic!("pin-only A-B should route"));
        pin_harness
            .maps
            .add_copper(&pin_harness.board, &pin_first.traces, &pin_first.vias);
        pin_routes[ab] = Some(pin_first);
        let pin_second = pin_harness
            .route(&mut pin_searcher, branch, &pin_routes, &[])
            .unwrap_or_else(|| panic!("pin-only C branch should route"));
        // `route_copper_length` is the Chebyshev search metric; compare the
        // physical Manhattan copper length here.
        let copper_length = |route: &RouteCopper| {
            route
                .traces
                .iter()
                .map(|trace| {
                    trace
                        .points
                        .windows(2)
                        .map(|pair| (pair[1].x - pair[0].x).abs() + (pair[1].y - pair[0].y).abs())
                        .sum::<i64>()
                })
                .sum::<i64>()
        };
        assert!(
            copper_length(&second) < copper_length(&pin_second),
            "mid-trace attach {} should be shorter than pin-only {}",
            copper_length(&second),
            copper_length(&pin_second)
        );
    }

    #[test]
    fn copper_attach_uses_via_copper_and_records_dependency() {
        let board = optimizer_two_layer_board(&[
            (0, "A", 2_000, 5_000),
            (0, "B", 6_000, 5_000),
            (0, "C", 4_000, 1_000),
        ]);
        let options = copper_attach_options();
        let grid = crate::grid::build_grid(&board, &options.map);
        let cells = grid.cells();
        let p = |x, y| copper_grid_point(&grid, x, y);
        let mut harness = steiner_harness(board, options.clone());
        let ab = connection_index(&harness.connections, "A", "B");
        let branch = harness
            .connections
            .iter()
            .position(|connection| {
                matches!(&connection.to, ConnectionTarget::Pin(pin) if pin.component == "C")
            })
            .unwrap_or_else(|| panic!("missing branch to C"));
        let a = p(2_000, 5_000);
        let b = p(6_000, 5_000);
        let v1 = p(4_000, 5_000);
        let v2 = p(5_000, 5_000);
        let owner_route = RouteCopper {
            traces: vec![
                copper_attach_route(vec![a, v1], 0, 250),
                copper_attach_route(vec![v1, v2], 1, 250),
                copper_attach_route(vec![v2, b], 0, 250),
            ],
            vias: vec![
                Via {
                    net: 0,
                    def: 0,
                    center: v1,
                    protected: false,
                },
                Via {
                    net: 0,
                    def: 0,
                    center: v2,
                    protected: false,
                },
            ],
            attach_source: None,
            copper_dep: None,
        };
        harness
            .maps
            .add_copper(&harness.board, &owner_route.traces, &owner_route.vias);
        let mut routes = vec![None; harness.connections.len()];
        routes[ab] = Some(owner_route);
        let mut searcher = steiner_searcher(grid, harness.board.layers.len(), &options);
        let second = harness
            .route(&mut searcher, branch, &routes, &[])
            .unwrap_or_else(|| panic!("the C branch should route"));
        let dependency = second
            .copper_dep
            .unwrap_or_else(|| panic!("the C branch must attach to via copper"));
        assert_eq!(dependency.owner, ab);
        let attach_point = grid.center(dependency.cell % cells);
        assert!(
            attach_point.y < v1.y,
            "the attach cell should be via copper below the trace centerline, got {attach_point:?}"
        );
        assert!(
            attach_point.distance_sq(v1) <= i128::from(399 * 399),
            "the attach cell must be inside the nearer via copper, got {attach_point:?}"
        );
        assert_eq!(
            dependency.cell / cells,
            0,
            "the attach must use the pad-layer copper of the via"
        );
        assert!(super::route_covers_state(
            &harness.board,
            &grid,
            routes[ab]
                .as_ref()
                .unwrap_or_else(|| panic!("A-B route must be committed")),
            dependency.cell
        ));
        assert!(super::route_covers_state(
            &harness.board,
            &grid,
            &second,
            dependency.cell
        ));
        routes[branch] = Some(second);
        assert_eq!(
            super::validate_copper_dependencies(&harness.board, &grid, &routes),
            Ok(())
        );
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "protect refusal and cascade restore are validated against one route tree"
    )]
    fn ripup_cascades_to_copper_attached_dependents() {
        let board = steiner_board(
            &[
                ("A", 2_000, 2_000),
                ("B", 3_000, 2_000),
                ("C", 9_000, 2_000),
                ("D", 10_000, 2_000),
            ],
            Vec::new(),
        );
        let options = copper_attach_options();
        let grid = crate::grid::build_grid(&board, &options.map);
        let cells = grid.cells();
        let p = |x, y| copper_grid_point(&grid, x, y);
        let mut harness = steiner_harness(board, options.clone());
        let ab = connection_index(&harness.connections, "A", "B");
        let bc = connection_index(&harness.connections, "B", "C");
        let cd = connection_index(&harness.connections, "C", "D");
        let attach_state = copper_grid_cell(&grid, 2_500, 2_000);
        let attach_point = grid.center(attach_state % cells);
        let parent = RouteCopper {
            traces: vec![copper_attach_route(
                vec![p(2_000, 2_000), p(3_000, 2_000)],
                0,
                250,
            )],
            vias: Vec::new(),
            attach_source: None,
            copper_dep: None,
        };
        let child = RouteCopper {
            traces: vec![copper_attach_route(
                vec![attach_point, p(9_000, 2_000)],
                0,
                250,
            )],
            vias: Vec::new(),
            attach_source: None,
            copper_dep: Some(super::CopperDependency {
                owner: ab,
                cell: attach_state,
            }),
        };
        let mut routes = vec![None; harness.connections.len()];
        routes[ab] = Some(parent.clone());
        routes[bc] = Some(child.clone());
        harness
            .maps
            .add_copper(&harness.board, &parent.traces, &parent.vias);
        harness
            .maps
            .add_copper(&harness.board, &child.traces, &child.vias);
        assert_eq!(
            super::validate_copper_dependencies(&harness.board, &grid, &routes),
            Ok(())
        );
        let extra_traces: [Trace; 0] = [];
        let extra_vias: [Via; 0] = [];
        let args = RipupArgs {
            board: &harness.board,
            options: &harness.options,
            connections: &harness.connections,
            net_connections: &harness.net_connections,
            via_links: &harness.via_links,
            pin_states: &harness.pin_states,
            planes_by_net: &harness.planes_by_net,
            extra_traces: &extra_traces,
            extra_vias: &extra_vias,
            history: &harness.history,
            workers: None,
        };
        let mut searcher = steiner_searcher(grid, harness.board.layers.len(), &options);
        let mut ripups = 0_u32;
        let mut guard_routes = routes.clone();
        let refused = super::apply_ripup_and_route(
            &args,
            cd,
            &std::collections::HashSet::from([ab]),
            &mut guard_routes,
            &mut harness.maps,
            &mut searcher,
            &mut ripups,
            true,
            &[bc],
        );
        assert!(
            !refused,
            "a protected copper-attached dependent must block the rip-up"
        );
        assert_eq!(ripups, 0);
        assert_eq!(guard_routes, routes);

        assert_eq!(
            super::copper_dependent_closure(&routes, &[ab]),
            vec![ab, bc]
        );
        let mut cascade_routes = routes.clone();
        let changed = super::apply_ripup_and_route(
            &args,
            cd,
            &std::collections::HashSet::from([ab]),
            &mut cascade_routes,
            &mut harness.maps,
            &mut searcher,
            &mut ripups,
            true,
            &[],
        );
        assert!(
            changed,
            "the cascade rip-up should route C-D and restore both ripped routes"
        );
        assert_eq!(ripups, 1);
        assert!(cascade_routes.iter().all(Option::is_some));
        assert_eq!(
            super::validate_copper_dependencies(&harness.board, &grid, &cascade_routes),
            Ok(())
        );
        assert!(
            cascade_routes[bc]
                .as_ref()
                .unwrap_or_else(|| panic!("B-C route must be restored"))
                .copper_dep
                .is_none(),
            "the old child dependency must not survive the rip-up"
        );
        let mut complete = harness.board.clone();
        for route in cascade_routes.iter().flatten() {
            complete.traces.extend(route.traces.iter().cloned());
            complete.placed_vias.extend(route.vias.iter().cloned());
        }
        let analysis = crate::connectivity::analyze_net(&complete, 0);
        let pins = &harness.board.nets[0].pins;
        let root = analysis
            .root(&pins[0])
            .unwrap_or_else(|| panic!("A must have copper"));
        for pin in pins {
            assert_eq!(
                analysis.root(pin),
                Some(root),
                "pin {} must stay connected",
                pin.component
            );
        }
    }

    #[test]
    fn optimizer_does_not_move_a_copper_parent() {
        let board = optimizer_two_layer_board(&[
            (0, "A", 3_000, 9_000),
            (0, "B", 9_000, 9_000),
            (0, "C", 15_000, 9_000),
        ]);
        let options = optimizer_test_options(1);
        let grid = crate::grid::build_grid(&board, &options.map);
        let pin_pads = board.pin_pads();
        let connections = build_connections(&board, &pin_pads, &options);
        let ab = connection_index(&connections, "A", "B");
        let bc = connection_index(&connections, "B", "C");
        let p = |x, y| copper_grid_point(&grid, x, y);
        let attach_cell = copper_grid_cell(&grid, 6_000, 9_000);
        let attach_point = grid.center(attach_cell);
        let parent = RouteCopper {
            traces: vec![copper_attach_route(
                vec![p(3_000, 9_000), p(9_000, 9_000)],
                0,
                250,
            )],
            vias: vec![optimizer_via(0, attach_point.x, attach_point.y)],
            attach_source: None,
            copper_dep: None,
        };
        let child = RouteCopper {
            traces: vec![copper_attach_route(
                vec![attach_point, p(15_000, 9_000)],
                0,
                250,
            )],
            vias: Vec::new(),
            attach_source: None,
            copper_dep: Some(super::CopperDependency {
                owner: ab,
                cell: attach_cell,
            }),
        };
        let mut routes = vec![None; connections.len()];
        routes[ab] = Some(parent.clone());
        routes[bc] = Some(child.clone());
        assert_eq!(
            super::validate_copper_dependencies(&board, &grid, &routes),
            Ok(())
        );
        let control = RouteControl::unlimited();
        let (summary, stop, _nodes) = optimizer_run(&board, &options, &mut routes, &control);
        assert_eq!(stop, None);
        assert_eq!(
            summary.candidates, 0,
            "a route with a copper-attached dependent must be skipped before routing"
        );
        assert_eq!(summary.improved, 0);
        assert_eq!(routes[ab].as_ref(), Some(&parent));
        assert_eq!(routes[bc].as_ref(), Some(&child));
        assert_eq!(
            super::validate_copper_dependencies(&board, &grid, &routes),
            Ok(())
        );
    }

    #[test]
    fn copper_attach_shortens_a_mid_trace_t_junction_tree() {
        let board = t_junction_board();
        let on_options = copper_attach_options();
        let off_options = steiner_test_options();
        let on = route_board(&board, &on_options);
        let off = route_board(&board, &off_options);
        assert_eq!(on.stats.connections, 2);
        assert_eq!(on.stats.routed, 2, "unrouted: {:?}", on.unrouted);
        assert_eq!(off.stats.routed, 2, "unrouted: {:?}", off.unrouted);
        assert_net_pins_connected(&board, &on, 0);
        assert_net_pins_connected(&board, &off, 0);
        let on_length = net_wirelength(&on.traces, 0);
        let off_length = net_wirelength(&off.traces, 0);
        assert!(
            on_length < off_length,
            "copper attach {on_length} should beat pin-only {off_length}"
        );
    }

    #[test]
    fn copper_attach_respects_45_and_90_degree_angles() {
        for restriction in [
            AngleRestriction::FortyFiveDegree,
            AngleRestriction::NinetyDegree,
        ] {
            let board = t_junction_board();
            let mut options = copper_attach_options();
            options.angle_restriction = restriction;
            let result = route_board(&board, &options);
            assert_eq!(
                result.stats.routed,
                2,
                "{}: unrouted {:?}",
                restriction.as_str(),
                result.unrouted
            );
            assert_net_pins_connected(&board, &result, 0);
            for trace in &result.traces {
                for pair in trace.points.windows(2) {
                    assert!(
                        restriction.allows(pair[0], pair[1]),
                        "{}: illegal segment {:?} -> {:?}",
                        restriction.as_str(),
                        pair[0],
                        pair[1]
                    );
                }
            }
        }
    }

    #[test]
    fn copper_attach_is_deterministic_across_thread_counts() {
        let board = t_junction_board();
        let mut single = copper_attach_options();
        single.max_threads = 1;
        let mut parallel = copper_attach_options();
        parallel.max_threads = 2;
        let first = route_board(&board, &single);
        let second = route_board(&board, &single);
        let threaded = route_board(&board, &parallel);
        assert_eq!(first.traces, second.traces);
        assert_eq!(first.vias, second.vias);
        assert_eq!(
            first.traces, threaded.traces,
            "same-net parent and child never share a parallel batch"
        );
        assert_eq!(first.vias, threaded.vias);
    }

    #[test]
    fn copper_attach_does_not_apply_to_plane_connections() {
        let mut board = steiner_board(&[("A", 2_000, 2_000), ("B", 2_000, 4_200)], Vec::new());
        board.planes.push(Plane {
            net: 0,
            layer: 0,
            shape: Shape::Polygon {
                points: vec![
                    Point::new(8_000, 0),
                    Point::new(12_000, 0),
                    Point::new(12_000, 6_000),
                    Point::new(8_000, 6_000),
                ],
            },
        });
        let on_options = copper_attach_options();
        let off_options = steiner_test_options();
        let pin_pads = board.pin_pads();
        let connections = build_connections(&board, &pin_pads, &on_options);
        assert!(!connections.is_empty());
        assert!(
            connections
                .iter()
                .all(|connection| matches!(connection.to, ConnectionTarget::Plane))
        );
        let harness = steiner_harness(board.clone(), on_options.clone());
        let grid = crate::grid::build_grid(&board, &on_options.map);
        let p = |x, y| copper_grid_point(&grid, x, y);
        let trunk = RouteCopper {
            traces: vec![copper_attach_route(
                vec![p(2_000, 2_000), p(8_000, 2_000)],
                0,
                250,
            )],
            vias: Vec::new(),
            attach_source: None,
            copper_dep: None,
        };
        let mut routes = vec![None; harness.connections.len()];
        routes[0] = Some(trunk);
        let env = harness.env_with_maps(&harness.maps);
        for (index, connection) in harness.connections.iter().enumerate() {
            let attached = attach_source_states(&env, index, connection, &routes, &[]);
            assert!(
                attached.states.is_empty(),
                "plane-target connections must not gain attach sources"
            );
        }
        let on = route_board(&board, &on_options);
        let off = route_board(&board, &off_options);
        assert_eq!(on.stats.routed, on.stats.connections);
        assert_eq!(off.traces, on.traces);
        assert_eq!(off.vias, on.vias);
    }

    struct SteinerHarness {
        board: Board,
        options: RouterOptions,
        connections: Vec<Connection>,
        net_connections: Vec<Vec<usize>>,
        pin_states: std::collections::HashMap<PinKey, Vec<usize>>,
        via_links: Vec<super::ViaLinks>,
        planes_by_net: std::collections::HashMap<usize, Vec<usize>>,
        history: Vec<u32>,
        maps: crate::grid::MapSet,
    }

    impl SteinerHarness {
        fn env_with_maps<'a>(&'a self, maps: &'a crate::grid::MapSet) -> RouteEnv<'a> {
            self.env_with_connections(maps, &self.connections, &self.net_connections)
        }

        fn env_with_connections<'a>(
            &'a self,
            maps: &'a crate::grid::MapSet,
            connections: &'a [Connection],
            net_connections: &'a [Vec<usize>],
        ) -> RouteEnv<'a> {
            RouteEnv {
                board: &self.board,
                maps,
                via_links: &self.via_links,
                pin_states: &self.pin_states,
                planes_by_net: &self.planes_by_net,
                connections,
                net_connections,
                history: &self.history,
                max_steps: self.options.max_steps,
                via_cost: self.options.via_cost,
                foreign_penalty: self.options.foreign_net_penalty,
                present_weight: self.options.soft_present_weight(),
                reachability_budget: self.options.reachability_budget_cells,
                angle_restriction: self.options.angle_restriction,
                coarse_guidance: false,
                copper_attach: self.options.copper_attach_active(),
            }
        }

        fn route(
            &self,
            searcher: &mut Searcher,
            connection_index: usize,
            routes: &[Option<RouteCopper>],
            excluded_routes: &[usize],
        ) -> Option<RouteCopper> {
            self.route_in(
                searcher,
                connection_index,
                routes,
                &self.maps,
                excluded_routes,
            )
        }

        fn route_in(
            &self,
            searcher: &mut Searcher,
            connection_index: usize,
            routes: &[Option<RouteCopper>],
            maps: &crate::grid::MapSet,
            excluded_routes: &[usize],
        ) -> Option<RouteCopper> {
            let env = self.env_with_maps(maps);
            route_connection_with_attach(
                &env,
                searcher,
                connection_index,
                &self.connections[connection_index],
                false,
                routes,
                excluded_routes,
            )
        }
    }

    fn steiner_harness(board: Board, options: RouterOptions) -> SteinerHarness {
        let pin_pads = board.pin_pads();
        let connections = build_connections(&board, &pin_pads, &options);
        let net_connections = connection_indices_by_net(&connections, board.nets.len());
        let grid = crate::grid::build_grid(&board, &options.map);
        let pin_states = build_pin_states(&board, &pin_pads, grid, &connections);
        let via_links = build_via_links(&board);
        let planes_by_net = plane_indices_by_net(&board);
        let history = vec![0_u32; grid.cells()];
        let maps = build_maps(&board, &options.map, None, &options.dfm);
        SteinerHarness {
            board,
            options,
            connections,
            net_connections,
            pin_states,
            via_links,
            planes_by_net,
            history,
            maps,
        }
    }

    fn steiner_searcher(
        grid: crate::grid::Grid,
        layers: usize,
        options: &RouterOptions,
    ) -> Searcher {
        let mut searcher = Searcher::new(grid, layers);
        searcher.max_steps = options.max_steps;
        searcher.via_cost = options.via_cost;
        searcher.foreign_penalty = options.foreign_net_penalty;
        searcher.reachability_budget = options.reachability_budget_cells;
        searcher.angle_restriction = options.angle_restriction;
        searcher
    }

    #[test]
    fn attached_branch_tracks_actual_source_pin_for_ripup() {
        let wall = Keepout {
            name: String::new(),
            layers: vec![0],
            shape: rect_shape(6_000, 0, 6_400, 3_000),
        };
        let board = steiner_board(
            &[
                ("A", 2_000, 2_000),
                ("B", 2_000, 4_200),
                ("C", 10_000, 2_000),
            ],
            vec![wall],
        );
        let options = steiner_test_options();
        let grid = crate::grid::build_grid(&board, &options.map);
        let mut searcher = steiner_searcher(grid, board.layers.len(), &options);
        let mut harness = steiner_harness(board, options);
        assert_eq!(harness.connections.len(), 2);
        let mut routes: Vec<Option<RouteCopper>> = vec![None; harness.connections.len()];

        // The first MST branch A-B routes honestly from A's pad.
        let first = harness
            .route(&mut searcher, 0, &routes, &[])
            .unwrap_or_else(|| panic!("A-B should route"));
        assert_eq!(first.attach_source, None);
        harness
            .maps
            .add_copper(&harness.board, &first.traces, &first.vias);
        routes[0] = Some(first);

        // A-C attaches to B's pad: its copper really joins B and C.
        let second = harness
            .route(&mut searcher, 1, &routes, &[])
            .unwrap_or_else(|| panic!("A-C should route"));
        assert_eq!(
            second
                .attach_source
                .as_ref()
                .map(|pin| pin.component.as_str()),
            Some("B"),
            "A-C should attach to B's pad"
        );
        routes[1] = Some(second);

        // Simulate ripping A-B with A-C still committed. A-C contributes the
        // real edge B-C, so A's component is only A and the re-route must start
        // from A, not from C's pad.
        let mut trial_maps = build_maps(
            &harness.board,
            &harness.options.map,
            None,
            &harness.options.dfm,
        );
        if let Some(route) = &routes[1] {
            trial_maps.add_copper(&harness.board, &route.traces, &route.vias);
        }
        let attach = {
            let env = harness.env_with_maps(&trial_maps);
            attach_source_states(&env, 0, &harness.connections[0], &routes, &[0])
        };
        assert_eq!(
            attach.pins,
            vec![harness.connections[0].from.clone()],
            "only A's pad is in A's component after A-B is ripped"
        );
        let rerouted = harness
            .route_in(&mut searcher, 0, &routes, &trial_maps, &[0])
            .unwrap_or_else(|| panic!("A-B should re-route"));
        assert_eq!(rerouted.attach_source, None);
        let mut complete = harness.board.clone();
        for route in [routes[1].as_ref(), Some(&rerouted)].into_iter().flatten() {
            complete.traces.extend(route.traces.iter().cloned());
            complete.placed_vias.extend(route.vias.iter().cloned());
        }
        let analysis = crate::connectivity::analyze_net(&complete, 0);
        let pins = &harness.board.nets[0].pins;
        let root = analysis
            .root(&pins[0])
            .unwrap_or_else(|| panic!("A must keep copper"));
        for pin in pins {
            assert_eq!(
                analysis.root(pin),
                Some(root),
                "pin {}-{} must stay connected after A-B is re-routed",
                pin.component,
                pin.pin
            );
        }
    }

    fn window_repair_multi_pin_board() -> Board {
        let wall = Keepout {
            name: String::new(),
            layers: vec![0],
            shape: rect_shape(6_000, 0, 6_400, 3_000),
        };
        let mut board = steiner_board(
            &[
                ("A", 2_000, 2_000),
                ("B", 2_000, 4_200),
                ("C", 10_000, 2_000),
            ],
            vec![wall],
        );
        let f1 = PinKey {
            component: "F".to_string(),
            pin: "1".to_string(),
        };
        let f2 = PinKey {
            component: "F".to_string(),
            pin: "2".to_string(),
        };
        board.pads.push(Pad {
            net: Some(1),
            pin: f1.clone(),
            layer: 0,
            is_smd: true,
            shape: Shape::Circle {
                center: Point::new(1_000, 3_000),
                radius: 300,
            },
        });
        board.pads.push(Pad {
            net: Some(1),
            pin: f2.clone(),
            layer: 0,
            is_smd: true,
            shape: Shape::Circle {
                center: Point::new(1_000, 4_000),
                radius: 300,
            },
        });
        board.nets.push(Net {
            name: "FOREIGN".to_string(),
            class: 0,
            pins: vec![f1, f2],
            fromto: Vec::new(),
        });
        board.classes[0].nets.push(1);
        board
    }

    #[test]
    fn window_repair_stays_pin_only_for_multi_pin_nets() {
        let board = window_repair_multi_pin_board();
        let options = steiner_test_options();
        let grid = crate::grid::build_grid(&board, &options.map);
        let mut searcher = steiner_searcher(grid, board.layers.len(), &options);
        let mut harness = steiner_harness(board, options);
        assert_eq!(harness.connections.len(), 3);
        let mut routes: Vec<Option<RouteCopper>> = vec![None; harness.connections.len()];
        let ab = harness
            .route(&mut searcher, 0, &routes, &[])
            .unwrap_or_else(|| panic!("A-B should route"));
        harness
            .maps
            .add_copper(&harness.board, &ab.traces, &ab.vias);
        routes[0] = Some(ab);
        let foreign = harness
            .route(&mut searcher, 2, &routes, &[])
            .unwrap_or_else(|| panic!("foreign route should route"));
        harness
            .maps
            .add_copper(&harness.board, &foreign.traces, &foreign.vias);
        routes[2] = Some(foreign);
        // Main-round attach would offer B's pad to the failed A-C connection.
        let attach = {
            let env = harness.env_with_maps(&harness.maps);
            attach_source_states(&env, 1, &harness.connections[1], &routes, &[])
        };
        assert_ne!(attach.states.len(), 0);
        let SteinerHarness {
            board,
            options,
            connections,
            net_connections,
            pin_states,
            via_links,
            planes_by_net,
            history,
            mut maps,
        } = harness;
        let args = RipupArgs {
            board: &board,
            options: &options,
            connections: &connections,
            net_connections: &net_connections,
            via_links: &via_links,
            pin_states: &pin_states,
            planes_by_net: &planes_by_net,
            extra_traces: &[],
            extra_vias: &[],
            history: &history,
            workers: None,
        };
        let repaired = repair_unrouted_window(
            &args,
            &mut maps,
            &mut routes,
            &mut searcher,
            &RouteControl::unlimited(),
            &[],
            2_000.0,
            8,
        );
        assert!(
            repaired,
            "window repair should route A-C and restore the foreign net"
        );
        let restored = routes[1]
            .as_ref()
            .unwrap_or_else(|| panic!("A-C should be routed"));
        assert_eq!(
            restored.attach_source, None,
            "window repair must stay pin-only"
        );
        let pad_a = pad_of(&board, "A");
        let pad_c = pad_of(&board, "C");
        assert!(
            restored
                .traces
                .iter()
                .any(|trace| trace_joins_pads(trace, pad_a, pad_c)),
            "window repair must route A-C from A's pad"
        );
    }

    fn optimizer_test_options(threads: usize) -> RouterOptions {
        RouterOptions {
            map: crate::grid::MapOptions {
                gpu: false,
                pitch: Some(100),
                copper_to_edge: 0,
                plane_as_obstacle: false,
                max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
                adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                gpu_adapter: None,
                gpu_backend: crate::grid::GpuBackend::Auto,
                gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
                gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
                gpu_policy: crate::grid::GpuPolicy::Auto,
                gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                present_congestion: false,
            },
            max_threads: threads,
            negotiation_rounds: 1,
            sequential_retry_enabled: false,
            optimizer: true,
            optimizer_passes: 2,
            ..RouterOptions::default()
        }
    }

    fn optimizer_trace(net: usize, layer: usize, points: &[(i64, i64)]) -> Trace {
        Trace {
            net,
            layer,
            width: 250,
            points: points.iter().map(|&(x, y)| Point::new(x, y)).collect(),
            protected: false,
        }
    }

    fn optimizer_via(net: usize, x: i64, y: i64) -> Via {
        Via {
            net,
            def: 0,
            center: Point::new(x, y),
            protected: false,
        }
    }

    fn optimizer_route(traces: Vec<Trace>, vias: Vec<Via>) -> RouteCopper {
        RouteCopper {
            traces,
            vias,
            attach_source: None,
            copper_dep: None,
        }
    }

    /// Two-layer test board with one through via definition and layer-0 pads.
    fn optimizer_two_layer_board(pads: &[(usize, &str, i64, i64)]) -> Board {
        let mut board = two_pin_board();
        board.name = "optimizer".to_string();
        board.outlines = vec![vec![
            Point::new(0, 0),
            Point::new(30_000, 0),
            Point::new(30_000, 30_000),
            Point::new(0, 30_000),
        ]];
        board.layers = vec![
            Layer {
                name: "F.Cu".to_string(),
                signal: true,
            },
            Layer {
                name: "B.Cu".to_string(),
                signal: true,
            },
        ];
        board.vias = vec![ViaDef {
            name: "Via".to_string(),
            shapes: vec![
                (
                    0,
                    Shape::Circle {
                        center: Point::new(0, 0),
                        radius: 400,
                    },
                ),
                (
                    1,
                    Shape::Circle {
                        center: Point::new(0, 0),
                        radius: 400,
                    },
                ),
            ],
            radius: 400,
            drill: None,
        }];
        board.pads.clear();
        board.nets.clear();
        board.classes[0].nets.clear();
        let net_count = pads.iter().map(|pad| pad.0).max().unwrap_or(0) + 1;
        let mut net_pins: Vec<Vec<PinKey>> = vec![Vec::new(); net_count];
        for &(net, component, x, y) in pads {
            let pin = PinKey {
                component: component.to_string(),
                pin: "1".to_string(),
            };
            board.pads.push(Pad {
                net: Some(net),
                pin: pin.clone(),
                layer: 0,
                is_smd: true,
                shape: Shape::Circle {
                    center: Point::new(x, y),
                    radius: 500,
                },
            });
            net_pins[net].push(pin);
        }
        for (net, pins) in net_pins.into_iter().enumerate() {
            board.nets.push(Net {
                name: format!("SIG{net}"),
                class: 0,
                pins,
                fromto: Vec::new(),
            });
            board.classes[0].nets.push(net);
        }
        board
    }

    fn optimizer_run(
        board: &Board,
        options: &RouterOptions,
        routes: &mut [Option<RouteCopper>],
        control: &RouteControl,
    ) -> (OptimizerSummary, Option<RouteStatus>, u64) {
        let pin_pads = board.pin_pads();
        let connections = build_connections(board, &pin_pads, options);
        let net_connections = connection_indices_by_net(&connections, board.nets.len());
        let direct_lengths = direct_lengths(board, &pin_pads, &connections);
        let grid = crate::grid::build_grid(board, &options.map);
        let pin_states = build_pin_states(board, &pin_pads, grid, &connections);
        let via_links = build_via_links(board);
        let planes_by_net = plane_indices_by_net(board);
        let threads = options.max_threads.max(1);
        let workers = (threads > 1)
            .then(|| {
                ParallelWorkers::new(
                    threads,
                    Some(control.clone()),
                    options.angle_restriction,
                    None,
                    GpuSearchMode::Prune,
                )
            })
            .flatten();
        let context = OptimizerContext {
            board,
            options,
            connections: &connections,
            net_connections: &net_connections,
            direct_lengths: &direct_lengths,
            pin_states: &pin_states,
            planes_by_net: &planes_by_net,
            via_links: &via_links,
            pitch: grid.pitch,
            extra_traces: &[],
            extra_vias: &[],
            workers: workers.as_ref(),
            control,
        };
        let mut searcher = Searcher::new(grid, board.layers.len().max(1));
        searcher.max_steps = options.max_steps;
        searcher.via_cost = options.via_cost;
        searcher.foreign_penalty = options.foreign_net_penalty;
        searcher.reachability_budget = options.reachability_budget_cells;
        searcher.angle_restriction = options.angle_restriction;
        searcher.control = Some(control.clone());
        let (summary, _maps, stop) = context.optimize(routes, &mut searcher, None);
        (summary, stop, searcher.nodes)
    }

    /// Two straight same-band nets whose committed routes need two vias each.
    fn via_removal_fixture() -> (Board, Vec<Option<RouteCopper>>) {
        let board = optimizer_two_layer_board(&[
            (0, "U0A", 3_000, 5_000),
            (0, "U0B", 17_000, 5_000),
            (1, "U1A", 3_000, 12_000),
            (1, "U1B", 17_000, 12_000),
        ]);
        let route = |net: usize, y: i64| {
            optimizer_route(
                vec![
                    optimizer_trace(net, 0, &[(3_000, y), (5_000, y)]),
                    optimizer_trace(net, 1, &[(5_000, y), (15_000, y)]),
                    optimizer_trace(net, 0, &[(15_000, y), (17_000, y)]),
                ],
                vec![optimizer_via(net, 5_000, y), optimizer_via(net, 15_000, y)],
            )
        };
        (board, vec![Some(route(0, 5_000)), Some(route(1, 12_000))])
    }

    /// Two crossing nets whose committed routes loop around on the back layer;
    /// their best front-layer reroutes share the board center.
    fn crossing_fixture() -> (Board, Vec<Option<RouteCopper>>) {
        let board = optimizer_two_layer_board(&[
            (0, "U0A", 4_000, 6_000),
            (0, "U0B", 26_000, 24_000),
            (1, "U1A", 4_000, 24_000),
            (1, "U1B", 26_000, 6_000),
        ]);
        let route0 = optimizer_route(
            vec![optimizer_trace(
                0,
                1,
                &[
                    (4_000, 6_000),
                    (4_000, 2_000),
                    (28_000, 2_000),
                    (28_000, 24_000),
                    (26_000, 24_000),
                ],
            )],
            vec![
                optimizer_via(0, 4_000, 6_000),
                optimizer_via(0, 26_000, 24_000),
            ],
        );
        let route1 = optimizer_route(
            vec![optimizer_trace(
                1,
                1,
                &[
                    (4_000, 24_000),
                    (4_000, 28_000),
                    (20_000, 28_000),
                    (20_000, 6_000),
                    (26_000, 6_000),
                ],
            )],
            vec![
                optimizer_via(1, 4_000, 24_000),
                optimizer_via(1, 26_000, 6_000),
            ],
        );
        (board, vec![Some(route0), Some(route1)])
    }

    /// Several independent same-band nets whose committed routes need two via
    /// pairs each; enough candidates to span more than one optimizer batch.
    fn via_removal_many_fixture(count: usize) -> (Board, Vec<Option<RouteCopper>>) {
        let mut owned: Vec<(usize, String, i64, i64)> = Vec::new();
        let mut routes = Vec::new();
        for index in 0..count {
            let net = index;
            let y = 3_000 + i64::try_from(index).unwrap_or(0) * 4_000;
            owned.push((net, format!("U{index}A"), 3_000, y));
            owned.push((net, format!("U{index}B"), 17_000, y));
            routes.push(Some(optimizer_route(
                vec![
                    optimizer_trace(net, 0, &[(3_000, y), (5_000, y)]),
                    optimizer_trace(net, 1, &[(5_000, y), (15_000, y)]),
                    optimizer_trace(net, 0, &[(15_000, y), (17_000, y)]),
                ],
                vec![optimizer_via(net, 5_000, y), optimizer_via(net, 15_000, y)],
            )));
        }
        let pads: Vec<(usize, &str, i64, i64)> = owned
            .iter()
            .map(|(net, component, x, y)| (*net, component.as_str(), *x, *y))
            .collect();
        (optimizer_two_layer_board(&pads), routes)
    }

    #[test]
    fn parallel_optimizer_removes_vias_deterministically() {
        let (board, initial) = via_removal_fixture();
        let options = optimizer_test_options(2);
        let control = RouteControl::unlimited();
        let mut parallel = initial.clone();
        let (summary, stop, _) = optimizer_run(&board, &options, &mut parallel, &control);
        assert_eq!(stop, None);
        assert_eq!(summary.improved, 2);
        assert_eq!(summary.vias_saved, 4);
        assert_eq!(summary.candidates, 2);
        assert_eq!(summary.cost_before, 32_000);
        assert!(
            summary.cost_after < summary.cost_before,
            "optimizer should lower the weighted cost"
        );
        assert_eq!(parallel.iter().filter(|route| route.is_some()).count(), 2);
        assert!(
            parallel.iter().flatten().all(|route| route.vias.is_empty()),
            "optimizer should remove the unnecessary vias"
        );

        let mut repeat = initial.clone();
        let (repeat_summary, repeat_stop, _) =
            optimizer_run(&board, &options, &mut repeat, &control);
        assert_eq!(repeat_stop, None);
        assert_eq!(repeat, parallel);
        assert_eq!(repeat_summary.improved, summary.improved);
        assert_eq!(repeat_summary.vias_saved, summary.vias_saved);
        assert_eq!(repeat_summary.candidates, summary.candidates);
        assert_eq!(repeat_summary.cost_after, summary.cost_after);

        let single_options = RouterOptions {
            max_threads: 1,
            ..options.clone()
        };
        let mut sequential = initial;
        let (sequential_summary, sequential_stop, _) =
            optimizer_run(&board, &single_options, &mut sequential, &control);
        assert_eq!(sequential_stop, None);
        assert_eq!(sequential, parallel);
        assert_eq!(sequential_summary.improved, summary.improved);
        assert_eq!(sequential_summary.vias_saved, summary.vias_saved);
        assert_eq!(sequential_summary.candidates, summary.candidates);
        assert_eq!(sequential_summary.cost_after, summary.cost_after);
    }

    #[test]
    fn parallel_optimizer_retries_conflicting_batch_candidates() {
        let (board, initial) = crossing_fixture();
        let mut options = optimizer_test_options(2);
        // Single pass: only the sequential retry can accept the second
        // candidate after the first one's new copper blocks its snapshot path.
        options.optimizer_passes = 1;
        let control = RouteControl::unlimited();
        let mut parallel = initial.clone();
        let (summary, stop, _) = optimizer_run(&board, &options, &mut parallel, &control);
        assert_eq!(stop, None);
        assert_eq!(summary.candidates, 2);
        assert_eq!(
            summary.improved, 2,
            "the conflicting batch candidate must be retried sequentially and accepted"
        );
        assert!(summary.cost_after < summary.cost_before);
        assert_eq!(parallel.iter().filter(|route| route.is_some()).count(), 2);

        // The retried candidate must satisfy the same acceptance check the
        // sequential optimizer applies: it may not conflict with the copper
        // already accepted in the batch.
        let fresh = build_maps(&board, &options.map, None, &options.dfm);
        let route0 = parallel[0].as_ref().unwrap_or_else(|| panic!("route 0"));
        let route1 = parallel[1].as_ref().unwrap_or_else(|| panic!("route 1"));
        let mut with_route0 = fresh.clone();
        with_route0.add_copper(&board, &route0.traces, &route0.vias);
        assert!(
            !route_conflicts(&board, &with_route0, 1, route1),
            "route 1 must not conflict with route 0 after the retry"
        );

        let mut repeat = initial.clone();
        let (repeat_summary, repeat_stop, _) =
            optimizer_run(&board, &options, &mut repeat, &control);
        assert_eq!(repeat_stop, None);
        assert_eq!(repeat, parallel);
        assert_eq!(repeat_summary.improved, summary.improved);
        assert_eq!(repeat_summary.cost_after, summary.cost_after);

        let single_options = RouterOptions {
            max_threads: 1,
            ..options.clone()
        };
        let mut sequential = initial;
        let (sequential_summary, sequential_stop, _) =
            optimizer_run(&board, &single_options, &mut sequential, &control);
        assert_eq!(sequential_stop, None);
        assert_eq!(
            sequential, parallel,
            "a retried batch candidate must match the sequential optimizer"
        );
        assert_eq!(sequential_summary.improved, summary.improved);
        assert_eq!(sequential_summary.vias_saved, summary.vias_saved);
        assert_eq!(sequential_summary.candidates, summary.candidates);
        assert_eq!(sequential_summary.cost_after, summary.cost_after);
    }

    #[test]
    fn parallel_optimizer_batches_large_candidate_lists_deterministically() {
        let (board, initial) = via_removal_many_fixture(6);
        let options = optimizer_test_options(8);
        let control = RouteControl::unlimited();
        let mut parallel = initial.clone();
        let (summary, stop, _) = optimizer_run(&board, &options, &mut parallel, &control);
        assert_eq!(stop, None);
        assert_eq!(summary.improved, 6);
        assert_eq!(summary.vias_saved, 12);
        assert_eq!(summary.candidates, 6);
        assert!(
            parallel.iter().flatten().all(|route| route.vias.is_empty()),
            "optimizer should remove every unnecessary via pair"
        );

        let mut repeat = initial.clone();
        let (repeat_summary, repeat_stop, _) =
            optimizer_run(&board, &options, &mut repeat, &control);
        assert_eq!(repeat_stop, None);
        assert_eq!(repeat, parallel);
        assert_eq!(repeat_summary.cost_after, summary.cost_after);

        let single_options = RouterOptions {
            max_threads: 1,
            ..options.clone()
        };
        let mut sequential = initial;
        let (sequential_summary, sequential_stop, _) =
            optimizer_run(&board, &single_options, &mut sequential, &control);
        assert_eq!(sequential_stop, None);
        assert_eq!(sequential, parallel);
        assert_eq!(sequential_summary.improved, summary.improved);
        assert_eq!(sequential_summary.vias_saved, summary.vias_saved);
        assert_eq!(sequential_summary.candidates, summary.candidates);
        assert_eq!(sequential_summary.cost_after, summary.cost_after);
    }

    #[test]
    fn parallel_optimizer_honors_stop_and_budget() {
        let (board, initial) = via_removal_fixture();
        let options = optimizer_test_options(2);

        let stop_flag = Arc::new(AtomicBool::new(true));
        let control = RouteControl::unlimited().with_stop(Some(stop_flag));
        let mut routes = initial.clone();
        let (summary, stop, _) = optimizer_run(&board, &options, &mut routes, &control);
        assert_eq!(stop, Some(RouteStatus::Stopped));
        assert_eq!(summary.improved, 0);
        assert_eq!(routes, initial);

        let control = RouteControl::new(Some(Duration::ZERO), None, None);
        let mut routes = initial.clone();
        let (summary, stop, _) = optimizer_run(&board, &options, &mut routes, &control);
        assert_eq!(stop, Some(RouteStatus::TimeBudgetExceeded));
        assert_eq!(summary.improved, 0);
        assert_eq!(routes, initial);

        // Stopping when the first pass reports keeps the accepted pass result.
        let stop_flag = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop_flag);
        let progress: Arc<dyn Fn(RouteProgress) + Send + Sync> = Arc::new(move |progress| {
            if progress.phase == RoutePhase::Optimizer {
                flag.store(true, Ordering::Relaxed);
            }
        });
        let control = RouteControl::new(None, None, Some(progress)).with_stop(Some(stop_flag));
        let mut routes = initial;
        let (summary, stop, _) = optimizer_run(&board, &options, &mut routes, &control);
        assert_eq!(stop, Some(RouteStatus::Stopped));
        assert_eq!(summary.improved, 2);
        assert!(summary.cost_after < summary.cost_before);
    }

    // ===== Opt-in GPU hybrid search =====

    #[cfg(feature = "gpu")]
    fn gpu_build_options() -> crate::grid::MapOptions {
        crate::grid::MapOptions {
            pitch: Some(100),
            gpu: false,
            ..crate::grid::MapOptions::default()
        }
    }

    fn gpu_runtime_options() -> crate::grid::MapOptions {
        crate::grid::MapOptions {
            pitch: Some(100),
            gpu: true,
            gpu_policy: crate::grid::GpuPolicy::Auto,
            gpu_adapter: None,
            ..crate::grid::MapOptions::default()
        }
    }

    /// Options for forced-attempt GPU tests: explicit `always` reproduces the
    /// pre-policy behavior. Default/auto-policy tests override the policy.
    fn gpu_route_options(map: crate::grid::MapOptions) -> RouterOptions {
        RouterOptions {
            map,
            optimizer: false,
            max_threads: 1,
            negotiation_rounds: 1,
            max_grid_refinements: 0,
            gpu_search_policy: GpuSearchPolicy::Always,
            ..RouterOptions::default()
        }
    }

    /// Expands the outline and layer count so `board` passes the `auto` gate
    /// (120 mm x 120 mm at 100 um pitch on two layers = 2.88M states).
    fn make_auto_eligible(board: &mut Board) {
        if board.layers.len() < 2 {
            board.layers.push(Layer {
                name: "B.Cu".to_string(),
                signal: true,
            });
        }
        board.outlines = vec![vec![
            Point::new(0, 0),
            Point::new(120_000, 0),
            Point::new(120_000, 120_000),
            Point::new(0, 120_000),
        ]];
    }

    /// A two-pin board whose grid passes the `auto` gate.
    fn auto_eligible_board() -> Board {
        let mut board = two_pin_board();
        make_auto_eligible(&mut board);
        board
    }

    #[cfg(feature = "gpu")]
    fn pin_state(grid: &crate::grid::Grid, layer: usize, x: i64, y: i64) -> usize {
        let cell = grid
            .cell_of(Point::new(x, y))
            .unwrap_or_else(|| panic!("no grid cell at {x},{y}"));
        layer * grid.cells() + cell
    }

    /// Mirrors the independent search options a GPU attempt must model exactly.
    #[cfg(feature = "gpu")]
    #[expect(
        clippy::struct_excessive_bools,
        reason = "the case struct mirrors independent search options one to one"
    )]
    struct GpuCase<'a> {
        board: &'a Board,
        map: &'a crate::grid::ObstacleMap,
        class: usize,
        sources: Vec<usize>,
        targets: Vec<usize>,
        target_planes: Vec<usize>,
        history: Vec<u32>,
        soft: bool,
        via_links: &'a [Vec<super::ViaLink>],
        layer_penalty: Vec<u32>,
        via_cost: u32,
        foreign_penalty: u32,
        angle: AngleRestriction,
        forbid_vias: bool,
        lane_guided: bool,
        via_guided: bool,
        coarse_guided: bool,
        present_congestion: bool,
        mode: crate::gpu_search::GpuSearchMode,
    }

    #[cfg(feature = "gpu")]
    impl<'a> GpuCase<'a> {
        fn new(
            board: &'a Board,
            maps: &'a crate::grid::MapSet,
            via_links: &'a [Vec<super::ViaLink>],
            sources: Vec<usize>,
            targets: Vec<usize>,
        ) -> Self {
            let class = 0;
            Self {
                board,
                map: maps.for_class(class),
                class,
                sources,
                targets,
                target_planes: Vec::new(),
                history: Vec::new(),
                soft: false,
                via_links,
                layer_penalty: vec![0; board.layers.len().max(1)],
                via_cost: 80,
                foreign_penalty: 200,
                angle: AngleRestriction::FortyFiveDegree,
                forbid_vias: false,
                lane_guided: false,
                via_guided: false,
                coarse_guided: false,
                present_congestion: false,
                mode: crate::gpu_search::GpuSearchMode::Path,
            }
        }

        fn map_ref(&self, maps: &crate::grid::MapSet) -> crate::gpu_search::GpuMapRef {
            crate::gpu_search::GpuMapRef {
                snapshot_id: maps.snapshot_id,
                snapshot_version: maps.snapshot_version,
                class: self.class.min(maps.maps.len().saturating_sub(1)),
            }
        }

        fn request(
            &self,
            map_ref: crate::gpu_search::GpuMapRef,
        ) -> crate::gpu_search::AttemptRequest<'_> {
            crate::gpu_search::AttemptRequest {
                map_ref,
                map: self.map,
                board: self.board,
                net: 0,
                sources: &self.sources,
                targets: &self.targets,
                target_planes: &self.target_planes,
                history: &self.history,
                soft: self.soft,
                via_links: self.via_links,
                layer_penalty: &self.layer_penalty,
                via_cost: self.via_cost,
                foreign_penalty: self.foreign_penalty,
                angle_restriction: self.angle,
                forbid_vias: self.forbid_vias,
                lane_guided: self.lane_guided,
                via_guided: self.via_guided,
                coarse_guided: self.coarse_guided,
                present_congestion: self.present_congestion,
                mode: self.mode,
                remaining_steps: 0,
                control: None,
            }
        }
    }

    #[cfg(feature = "gpu")]
    fn cpu_search_case(case: &GpuCase<'_>) -> Option<Vec<usize>> {
        let layers = case.board.layers.len().max(1);
        let mut searcher = Searcher::new(case.map.grid, layers);
        searcher.max_steps = 10_000_000;
        searcher.via_cost = case.via_cost;
        searcher.foreign_penalty = case.foreign_penalty;
        searcher.layer_penalty = case.layer_penalty.clone();
        searcher.angle_restriction = case.angle;
        searcher.forbid_vias = case.forbid_vias;
        searcher.find_path(
            case.map,
            case.board,
            0,
            &case.sources,
            &case.targets,
            &case.target_planes,
            &case.history,
            case.soft,
            case.via_links,
        )
    }

    /// Runs CPU and GPU searches for one case and asserts exact cost, validity
    /// and optimality parity. Returns `None` when no GPU adapter is available.
    #[cfg(feature = "gpu")]
    #[expect(
        clippy::too_many_lines,
        reason = "path and prune parity share setup and field consistency checks"
    )]
    fn run_gpu_parity(
        case: &GpuCase<'_>,
        maps: &crate::grid::MapSet,
    ) -> Option<crate::gpu_search::GpuSearchStats> {
        let map_ref = case.map_ref(maps);
        let cpu_path = cpu_search_case(case);
        let request = case.request(map_ref);
        let cpu_cost = cpu_path.as_ref().map(|path| {
            crate::gpu_search::path_cost(&request, path)
                .unwrap_or_else(|| panic!("CPU path failed forward cost validation"))
        });
        let runtime = crate::gpu_search::runtime_for(
            &gpu_runtime_options(),
            true,
            GpuSearchPolicy::Always,
            0,
            u64::MAX,
            0,
        )
        .unwrap_or_else(|| panic!("GPU search runtime missing under the gpu feature"));
        let outcome = crate::gpu_search::attempt(&runtime, &request);
        let stats = runtime.snapshot();
        if stats.fallbacks > 0
            && stats.reasons.keys().all(|reason| {
                matches!(reason.as_str(), "device_unavailable" | "engine_init_failed")
            })
        {
            eprintln!("GPU adapter unavailable; skipping search parity assertion");
            return None;
        }
        match outcome {
            crate::gpu_search::AttemptOutcome::Found(path) => {
                let gpu_cost = crate::gpu_search::path_cost(&request, &path)
                    .unwrap_or_else(|| panic!("GPU path failed forward cost validation"));
                assert!(
                    cpu_path.is_some(),
                    "GPU found a path while CPU reported none"
                );
                assert_eq!(
                    Some(gpu_cost),
                    cpu_cost,
                    "GPU path cost must equal the CPU optimal cost"
                );
                assert!(
                    case.sources.contains(&path[0]),
                    "GPU path must start at a source state"
                );
                assert!(
                    case.targets.contains(&path[path.len().saturating_sub(1)]),
                    "GPU path must end at a target state"
                );
                assert_eq!(stats.fields, 1);
                assert_eq!(stats.fallbacks, 0);
                assert_eq!(stats.routes, 1);
            }
            crate::gpu_search::AttemptOutcome::NotFound => {
                assert!(
                    cpu_path.is_none(),
                    "GPU reported unreachable while CPU found a path"
                );
                assert_eq!(stats.fields, 1);
                assert_eq!(stats.fallbacks, 0);
            }
            crate::gpu_search::AttemptOutcome::Fallback => {
                panic!("unexpected GPU search fallback: {:?}", stats.reasons);
            }
            crate::gpu_search::AttemptOutcome::Prune { .. } => {
                panic!("path-mode request must not return a prune field");
            }
        }
        // Prune mode must expose the same optimal bound and a cost-to-go field
        // consistent with the CPU path.
        let mut prune_request = case.request(map_ref);
        prune_request.mode = crate::gpu_search::GpuSearchMode::Prune;
        let prune_runtime = crate::gpu_search::runtime_for(
            &gpu_runtime_options(),
            true,
            GpuSearchPolicy::Always,
            0,
            u64::MAX,
            0,
        )
        .unwrap_or_else(|| panic!("GPU search runtime missing under the gpu feature"));
        let prune_outcome = crate::gpu_search::attempt(&prune_runtime, &prune_request);
        let prune_stats = prune_runtime.snapshot();
        match prune_outcome {
            crate::gpu_search::AttemptOutcome::Prune { dist, bound } => {
                assert_eq!(
                    Some(bound),
                    cpu_cost,
                    "prune bound must equal the CPU optimal cost"
                );
                assert_eq!(
                    dist.len(),
                    case.board.layers.len().max(1) * case.map.grid.cells(),
                    "prune field must cover every state"
                );
                let min_source = case
                    .sources
                    .iter()
                    .filter_map(|source| dist.get(*source).copied())
                    .min();
                assert_eq!(
                    min_source,
                    Some(bound),
                    "prune bound must be the minimum source cost-to-go"
                );
                for &target in &case.targets {
                    assert_eq!(
                        dist.get(target).copied(),
                        Some(0),
                        "target states must be seeded at zero"
                    );
                }
                let Some(cpu_path) = cpu_path.as_ref() else {
                    panic!("prune bound requires a CPU path");
                };
                for &state in cpu_path {
                    let remaining = dist.get(state).copied().unwrap_or(u32::MAX);
                    assert!(
                        remaining <= bound,
                        "CPU path state {state} has cost-to-go {remaining} above bound {bound}"
                    );
                }
                assert_eq!(prune_stats.fields, 1);
                assert_eq!(prune_stats.pruned, 1);
                assert_eq!(prune_stats.routes, 0);
                assert_eq!(prune_stats.fallbacks, 0);
            }
            crate::gpu_search::AttemptOutcome::Found(path) => {
                assert_eq!(
                    path.len(),
                    1,
                    "only a source/target overlap is a direct path"
                );
                assert_eq!(
                    crate::gpu_search::path_cost(&prune_request, &path),
                    cpu_cost,
                    "prune overlap path must match the CPU cost"
                );
            }
            crate::gpu_search::AttemptOutcome::NotFound => {
                assert!(
                    cpu_cost.is_none(),
                    "prune field reported unreachable while CPU found a path"
                );
                assert_eq!(prune_stats.fields, 1);
                assert_eq!(prune_stats.routes, 0);
            }
            crate::gpu_search::AttemptOutcome::Fallback => {
                panic!("unexpected prune-mode fallback: {:?}", prune_stats.reasons);
            }
        }
        Some(stats)
    }

    #[cfg(feature = "gpu")]
    fn expect_gpu_fallback(
        runtime: &crate::gpu_search::GpuSearchRuntime,
        case: &GpuCase<'_>,
        maps: &crate::grid::MapSet,
        expected: &str,
    ) {
        let request = case.request(case.map_ref(maps));
        let outcome = crate::gpu_search::attempt(runtime, &request);
        assert!(
            matches!(outcome, crate::gpu_search::AttemptOutcome::Fallback),
            "{expected} must fall back to CPU"
        );
        let stats = runtime.snapshot();
        assert!(
            stats.reasons.contains_key(expected),
            "missing fallback reason {expected}: {:?}",
            stats.reasons
        );
    }

    fn detour_board() -> Board {
        let mut board = two_pin_board();
        board.keepouts.push(Keepout {
            name: String::new(),
            layers: vec![0],
            shape: Shape::Polygon {
                points: vec![
                    Point::new(9_000, 3_000),
                    Point::new(11_000, 3_000),
                    Point::new(11_000, 7_000),
                    Point::new(9_000, 7_000),
                ],
            },
        });
        board
    }

    #[cfg(feature = "gpu")]
    fn via_board(target_layer: usize, with_keepout: bool) -> Board {
        let mut board = two_pin_board();
        board.layers.push(Layer {
            name: "B.Cu".to_string(),
            signal: true,
        });
        board.pads[1].layer = target_layer;
        board.vias = vec![ViaDef {
            name: "Via[0-1]".to_string(),
            shapes: vec![
                (
                    0,
                    Shape::Circle {
                        center: Point::new(0, 0),
                        radius: 300,
                    },
                ),
                (
                    1,
                    Shape::Circle {
                        center: Point::new(0, 0),
                        radius: 300,
                    },
                ),
            ],
            radius: 300,
            drill: None,
        }];
        if with_keepout {
            board.keepouts.push(Keepout {
                name: String::new(),
                layers: vec![0],
                shape: Shape::Polygon {
                    points: vec![
                        Point::new(9_000, 3_000),
                        Point::new(11_000, 3_000),
                        Point::new(11_000, 7_000),
                        Point::new(9_000, 7_000),
                    ],
                },
            });
        }
        board
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_search_matches_cpu_on_straight_board() {
        let board = two_pin_board();
        let maps = build_maps(&board, &gpu_build_options(), None, &DfmOptions::default());
        let links = build_via_links(&board);
        let links = super::via_links_for_class(&links, 0);
        let s = pin_state(&maps.grid, 0, 3_000, 5_000);
        let t = pin_state(&maps.grid, 0, 17_000, 5_000);
        let case = GpuCase::new(&board, &maps, links, vec![s], vec![t]);
        let _ = run_gpu_parity(&case, &maps);
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_search_matches_cpu_on_detour_and_ninety_degree() {
        let board = detour_board();
        let maps = build_maps(&board, &gpu_build_options(), None, &DfmOptions::default());
        let links = build_via_links(&board);
        let links = super::via_links_for_class(&links, 0);
        let s = pin_state(&maps.grid, 0, 3_000, 5_000);
        let t = pin_state(&maps.grid, 0, 17_000, 5_000);
        for angle in [
            AngleRestriction::FortyFiveDegree,
            AngleRestriction::NinetyDegree,
        ] {
            let mut case = GpuCase::new(&board, &maps, links, vec![s], vec![t]);
            case.angle = angle;
            let _ = run_gpu_parity(&case, &maps);
        }
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_search_matches_cpu_on_via_board_and_forbid_vias() {
        let board = via_board(1, false);
        let maps = build_maps(&board, &gpu_build_options(), None, &DfmOptions::default());
        let links = build_via_links(&board);
        let links = super::via_links_for_class(&links, 0);
        let cells = maps.grid.cells();
        let s = pin_state(&maps.grid, 0, 3_000, 5_000);
        let t = pin_state(&maps.grid, 1, 17_000, 5_000);
        let case = GpuCase::new(&board, &maps, links, vec![s], vec![t]);
        let _ = run_gpu_parity(&case, &maps);
        let cpu = cpu_search_case(&case).unwrap_or_else(|| panic!("CPU via path missing"));
        assert!(
            cpu.windows(2)
                .any(|pair| pair[0] / cells != pair[1] / cells),
            "a layer change needs a via"
        );
        let mut forbid = GpuCase::new(&board, &maps, links, vec![s], vec![t]);
        forbid.forbid_vias = true;
        let _ = run_gpu_parity(&forbid, &maps);
        assert!(cpu_search_case(&forbid).is_none());
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_search_matches_cpu_with_layer_penalty_and_history() {
        let board = via_board(0, true);
        let maps = build_maps(&board, &gpu_build_options(), None, &DfmOptions::default());
        let links = build_via_links(&board);
        let links = super::via_links_for_class(&links, 0);
        let cells = maps.grid.cells();
        let s = pin_state(&maps.grid, 0, 3_000, 5_000);
        let t = pin_state(&maps.grid, 0, 17_000, 5_000);
        let mut case = GpuCase::new(&board, &maps, links, vec![s], vec![t]);
        case.layer_penalty = vec![400, 0];
        let _ = run_gpu_parity(&case, &maps);
        let cpu = cpu_search_case(&case).unwrap_or_else(|| panic!("CPU layer-bias path missing"));
        assert!(
            cpu.iter().any(|state| state / cells == 1),
            "layer penalty should push the path onto the back layer"
        );
        let mut history = vec![0_u32; cells];
        for (cell, value) in history.iter_mut().enumerate() {
            let center = maps.grid.center(cell);
            if (4_000..=6_000).contains(&center.y) {
                *value = 200;
            }
        }
        case.layer_penalty = vec![0, 0];
        case.history = history;
        let _ = run_gpu_parity(&case, &maps);
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_search_matches_cpu_in_soft_mode() {
        let mut board = two_pin_board();
        board.nets.push(Net {
            name: "OTHER".to_string(),
            class: 0,
            pins: Vec::new(),
            fromto: Vec::new(),
        });
        board.classes[0].nets.push(1);
        board.traces.push(Trace {
            net: 1,
            layer: 0,
            width: 300,
            points: vec![Point::new(10_000, 2_000), Point::new(10_000, 8_000)],
            protected: false,
        });
        let maps = build_maps(&board, &gpu_build_options(), None, &DfmOptions::default());
        let links = build_via_links(&board);
        let links = super::via_links_for_class(&links, 0);
        let s = pin_state(&maps.grid, 0, 3_000, 5_000);
        let t = pin_state(&maps.grid, 0, 17_000, 5_000);
        let mut case = GpuCase::new(&board, &maps, links, vec![s], vec![t]);
        case.soft = true;
        let _ = run_gpu_parity(&case, &maps);
        let cpu = cpu_search_case(&case).unwrap_or_else(|| panic!("CPU soft path missing"));
        let request = case.request(case.map_ref(&maps));
        assert!(
            crate::gpu_search::path_cost(&request, &cpu).is_some(),
            "soft path must validate"
        );
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_search_early_stop_matches_cpu_with_many_targets() {
        let board = two_pin_board();
        let maps = build_maps(&board, &gpu_build_options(), None, &DfmOptions::default());
        let links = build_via_links(&board);
        let links = super::via_links_for_class(&links, 0);
        let grid = maps.grid;
        let s = pin_state(&grid, 0, 3_000, 5_000);
        let map = maps.for_class(0);
        let target_cell = grid
            .cell_of(Point::new(17_000, 5_000))
            .unwrap_or_else(|| panic!("target cell"));
        let (tx, ty) = grid.cell_xy(target_cell);
        let mut targets = Vec::new();
        for dy in -3_i64..=3 {
            for dx in -3_i64..=3 {
                let nx = i64::try_from(tx).unwrap_or(0) + dx;
                let ny = i64::try_from(ty).unwrap_or(0) + dy;
                let Ok(nx) = usize::try_from(nx) else {
                    continue;
                };
                let Ok(ny) = usize::try_from(ny) else {
                    continue;
                };
                if nx >= grid.width || ny >= grid.height {
                    continue;
                }
                let cell = ny * grid.width + nx;
                if map.trace_passable(0, cell, 0) {
                    targets.push(cell);
                }
            }
        }
        assert!(targets.len() > 4, "expected several passable target states");
        let case = GpuCase::new(&board, &maps, links, vec![s], targets);
        let _ = run_gpu_parity(&case, &maps);
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_search_path_is_deterministic_across_runs() {
        let board = detour_board();
        let maps = build_maps(&board, &gpu_build_options(), None, &DfmOptions::default());
        let links = build_via_links(&board);
        let links = super::via_links_for_class(&links, 0);
        let s = pin_state(&maps.grid, 0, 3_000, 5_000);
        let t = pin_state(&maps.grid, 0, 17_000, 5_000);
        let case = GpuCase::new(&board, &maps, links, vec![s], vec![t]);
        let runtime = crate::gpu_search::runtime_for(
            &gpu_runtime_options(),
            true,
            GpuSearchPolicy::Always,
            0,
            u64::MAX,
            0,
        )
        .unwrap_or_else(|| panic!("GPU search runtime missing"));
        let request = case.request(case.map_ref(&maps));
        let first = crate::gpu_search::attempt(&runtime, &request);
        let second = crate::gpu_search::attempt(&runtime, &request);
        match (first, second) {
            (
                crate::gpu_search::AttemptOutcome::Found(a),
                crate::gpu_search::AttemptOutcome::Found(b),
            ) => assert_eq!(a, b, "GPU field paths must be deterministic"),
            (
                crate::gpu_search::AttemptOutcome::Fallback,
                crate::gpu_search::AttemptOutcome::Fallback,
            ) => eprintln!("GPU adapter unavailable; skipping determinism assertion"),
            _ => panic!("repeated GPU attempts must agree"),
        }
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_search_soft_matches_cpu_with_blocked_source() {
        let board = two_pin_board();
        let mut maps = build_maps(&board, &gpu_build_options(), None, &DfmOptions::default());
        let links = build_via_links(&board);
        let links = super::via_links_for_class(&links, 0);
        let cells = maps.grid.cells();
        let s = pin_state(&maps.grid, 0, 3_000, 5_000);
        let t = pin_state(&maps.grid, 0, 17_000, 5_000);
        // Soft searches start from unfiltered pin cells; a HARD/EDGE-blocked
        // source cell must still be reachable in the reverse field.
        maps.maps[0].blocked[s % cells] = crate::grid::HARD_BLOCK;
        let mut case = GpuCase::new(&board, &maps, links, vec![s], vec![t]);
        case.soft = true;
        let cpu = cpu_search_case(&case);
        assert!(
            cpu.is_some(),
            "CPU soft search should start from a blocked source cell"
        );
        let _ = run_gpu_parity(&case, &maps);
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_search_handles_multi_source_multi_target_and_overlap() {
        let board = two_pin_board();
        let maps = build_maps(&board, &gpu_build_options(), None, &DfmOptions::default());
        let links = build_via_links(&board);
        let links = super::via_links_for_class(&links, 0);
        let s = pin_state(&maps.grid, 0, 3_000, 5_000);
        let t = pin_state(&maps.grid, 0, 17_000, 5_000);
        let alt_source = pin_state(&maps.grid, 0, 3_000, 12_000);
        let alt_target = pin_state(&maps.grid, 0, 12_000, 5_000);
        let case = GpuCase::new(
            &board,
            &maps,
            links,
            vec![s, alt_source],
            vec![t, alt_target],
        );
        let _ = run_gpu_parity(&case, &maps);
        // Overlap: a source that is also a target is the zero-cost path [state].
        let overlap = GpuCase::new(&board, &maps, links, vec![s], vec![s]);
        let runtime = crate::gpu_search::runtime_for(
            &gpu_runtime_options(),
            true,
            GpuSearchPolicy::Always,
            0,
            u64::MAX,
            0,
        )
        .unwrap_or_else(|| panic!("GPU search runtime missing"));
        let request = overlap.request(overlap.map_ref(&maps));
        match crate::gpu_search::attempt(&runtime, &request) {
            crate::gpu_search::AttemptOutcome::Found(path) => {
                assert_eq!(path, vec![s]);
                assert_eq!(crate::gpu_search::path_cost(&request, &path), Some(0));
            }
            crate::gpu_search::AttemptOutcome::Fallback => {
                eprintln!("GPU adapter unavailable; skipping overlap assertion");
            }
            crate::gpu_search::AttemptOutcome::NotFound => {
                panic!("source/target overlap must be found")
            }
            crate::gpu_search::AttemptOutcome::Prune { .. } => {
                panic!("overlap must use the direct path shortcut")
            }
        }
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_search_ignores_out_of_range_states() {
        let board = two_pin_board();
        let maps = build_maps(&board, &gpu_build_options(), None, &DfmOptions::default());
        let links = build_via_links(&board);
        let links = super::via_links_for_class(&links, 0);
        let s = pin_state(&maps.grid, 0, 3_000, 5_000);
        let t = pin_state(&maps.grid, 0, 17_000, 5_000);
        let runtime = crate::gpu_search::runtime_for(
            &gpu_runtime_options(),
            true,
            GpuSearchPolicy::Always,
            0,
            u64::MAX,
            0,
        )
        .unwrap_or_else(|| panic!("GPU search runtime missing"));
        let valid = GpuCase::new(&board, &maps, links, vec![s], vec![t]);
        let padded = GpuCase::new(
            &board,
            &maps,
            links,
            vec![s, usize::MAX - 1],
            vec![t, usize::MAX - 2],
        );
        let valid_request = valid.request(valid.map_ref(&maps));
        let padded_request = padded.request(padded.map_ref(&maps));
        let valid_outcome = crate::gpu_search::attempt(&runtime, &valid_request);
        let padded_outcome = crate::gpu_search::attempt(&runtime, &padded_request);
        match (valid_outcome, padded_outcome) {
            (
                crate::gpu_search::AttemptOutcome::Found(a),
                crate::gpu_search::AttemptOutcome::Found(b),
            ) => assert_eq!(a, b),
            (
                crate::gpu_search::AttemptOutcome::Fallback,
                crate::gpu_search::AttemptOutcome::Fallback,
            ) => eprintln!("GPU adapter unavailable; skipping out-of-range assertion"),
            _ => panic!("out-of-range states must be filtered consistently"),
        }
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_search_falls_back_for_unsupported_mode_flags() {
        let board = detour_board();
        let maps = build_maps(&board, &gpu_build_options(), None, &DfmOptions::default());
        let links = build_via_links(&board);
        let links = super::via_links_for_class(&links, 0);
        let s = pin_state(&maps.grid, 0, 3_000, 5_000);
        let t = pin_state(&maps.grid, 0, 17_000, 5_000);
        let runtime = crate::gpu_search::runtime_for(
            &gpu_runtime_options(),
            true,
            GpuSearchPolicy::Always,
            0,
            u64::MAX,
            0,
        )
        .unwrap_or_else(|| panic!("GPU search runtime missing"));
        let mut case = GpuCase::new(&board, &maps, links, vec![s], vec![t]);
        case.via_cost = 0;
        expect_gpu_fallback(&runtime, &case, &maps, "zero_cost_via");
        case.via_cost = 80;
        case.target_planes = vec![0];
        expect_gpu_fallback(&runtime, &case, &maps, "plane_targets");
        case.target_planes.clear();
        case.lane_guided = true;
        expect_gpu_fallback(&runtime, &case, &maps, "lane_guide");
        case.lane_guided = false;
        case.via_guided = true;
        expect_gpu_fallback(&runtime, &case, &maps, "via_guide");
        case.via_guided = false;
        case.coarse_guided = true;
        expect_gpu_fallback(&runtime, &case, &maps, "coarse_guidance");
        case.coarse_guided = false;
        case.present_congestion = true;
        expect_gpu_fallback(&runtime, &case, &maps, "present_congestion");
        let stats = runtime.snapshot();
        assert_eq!(stats.searches, 6);
        assert_eq!(stats.fallbacks, 6);
        assert_eq!(stats.fields, 0);
        assert_eq!(stats.routes, 0);
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_search_falls_back_when_adapter_is_missing() {
        let board = two_pin_board();
        let maps = build_maps(&board, &gpu_build_options(), None, &DfmOptions::default());
        let links = build_via_links(&board);
        let links = super::via_links_for_class(&links, 0);
        let s = pin_state(&maps.grid, 0, 3_000, 5_000);
        let t = pin_state(&maps.grid, 0, 17_000, 5_000);
        let case = GpuCase::new(&board, &maps, links, vec![s], vec![t]);
        let mut options = gpu_runtime_options();
        options.gpu_adapter = Some("rurouting-no-such-adapter-xyz".to_string());
        let runtime =
            crate::gpu_search::runtime_for(&options, true, GpuSearchPolicy::Always, 0, u64::MAX, 0)
                .unwrap_or_else(|| panic!("GPU search runtime missing"));
        let request = case.request(case.map_ref(&maps));
        let outcome = crate::gpu_search::attempt(&runtime, &request);
        assert!(matches!(
            outcome,
            crate::gpu_search::AttemptOutcome::Fallback
        ));
        let stats = runtime.snapshot();
        assert_eq!(stats.searches, 1);
        assert_eq!(stats.fallbacks, 1);
        assert_eq!(stats.fields, 0);
        assert!(
            stats.reasons.contains_key("device_unavailable"),
            "reasons: {:?}",
            stats.reasons
        );
        assert!(cpu_search_case(&case).is_some());
    }

    #[test]
    fn gpu_search_prune_field_is_in_memory_estimate() {
        let board = two_pin_board();
        let mut prune = gpu_route_options(gpu_runtime_options());
        prune.gpu_search_enabled = true;
        let mut path = prune.clone();
        path.gpu_search_mode = crate::gpu_search::GpuSearchMode::Path;
        let prune_estimate = crate::engine::estimate_routing_memory_breakdown(&board, &prune, 4);
        let path_estimate = crate::engine::estimate_routing_memory_breakdown(&board, &path, 4);
        let grid = crate::grid::build_grid(&board, &prune.map);
        let Ok(states) = u64::try_from(grid.cells() * board.layers.len().max(1)) else {
            panic!("state count must fit in u64");
        };
        assert_eq!(
            prune_estimate.gpu_search_bytes - path_estimate.gpu_search_bytes,
            4 * states * 4,
            "prune mode adds 4 bytes per state for each of four workers"
        );
        let mut off = prune.clone();
        off.gpu_search_enabled = false;
        assert_eq!(
            crate::engine::estimate_routing_memory_breakdown(&board, &off, 4).gpu_search_bytes,
            0
        );
        // The `auto` gate drops the GPU search estimate for small boards and
        // keeps it for boards that pass the size gate.
        let mut auto = prune.clone();
        auto.gpu_search_policy = GpuSearchPolicy::Auto;
        assert_eq!(
            crate::engine::estimate_routing_memory_breakdown(&board, &auto, 4).gpu_search_bytes,
            0,
            "small boards fail the auto gate"
        );
        let eligible = auto_eligible_board();
        let auto_eligible = crate::engine::estimate_routing_memory_breakdown(&eligible, &auto, 4);
        let always_eligible =
            crate::engine::estimate_routing_memory_breakdown(&eligible, &prune, 4);
        assert!(auto_eligible.gpu_search_bytes > 0);
        assert_eq!(
            auto_eligible.gpu_search_bytes, always_eligible.gpu_search_bytes,
            "an auto-eligible board reserves the same GPU search memory as always"
        );
    }

    #[test]
    fn gpu_search_default_auto_skips_small_boards_without_changing_cpu_output() {
        let board = two_pin_board();
        let baseline_options = gpu_route_options(crate::grid::MapOptions {
            pitch: Some(100),
            gpu: false,
            ..crate::grid::MapOptions::default()
        });
        let baseline = route_board(&board, &baseline_options);
        let options = RouterOptions {
            gpu_search_enabled: true,
            gpu_search_policy: GpuSearchPolicy::Auto,
            gpu_search_min_nodes: 0,
            ..gpu_route_options(gpu_runtime_options())
        };
        let result = route_board(&board, &options);
        assert_eq!(result.stats.routed, 1);
        assert_eq!(result.traces, baseline.traces);
        assert_eq!(result.vias, baseline.vias);
        assert_eq!(result.stats.nodes, baseline.stats.nodes);
        assert_eq!(result.stats.gpu_search.policy, "auto");
        assert!(!result.stats.gpu_search.enabled);
        assert_eq!(result.stats.gpu_search.searches, 0);
        assert_eq!(result.stats.gpu_search.fallbacks, 0);
        let expected = if cfg!(feature = "gpu") {
            "auto_skipped"
        } else {
            "gpu_feature_missing"
        };
        assert_eq!(
            result.stats.gpu_search.reasons.len(),
            1,
            "reasons: {:?}",
            result.stats.gpu_search.reasons
        );
        assert!(
            result.stats.gpu_search.reasons.contains_key(expected),
            "reasons: {:?}",
            result.stats.gpu_search.reasons
        );
    }

    #[test]
    fn gpu_search_explicit_off_is_quiet_and_matches_cpu() {
        let board = detour_board();
        let baseline_options = gpu_route_options(crate::grid::MapOptions {
            pitch: Some(100),
            gpu: false,
            ..crate::grid::MapOptions::default()
        });
        let baseline = route_board(&board, &baseline_options);
        let options = RouterOptions {
            gpu_search_enabled: false,
            gpu_search_policy: GpuSearchPolicy::Off,
            gpu_search_min_nodes: 0,
            ..gpu_route_options(gpu_runtime_options())
        };
        let result = route_board(&board, &options);
        assert_eq!(result.traces, baseline.traces);
        assert_eq!(result.vias, baseline.vias);
        assert_eq!(result.stats.nodes, baseline.stats.nodes);
        assert_eq!(
            result.stats.gpu_search,
            crate::gpu_search::GpuSearchStats::default()
        );
        assert_eq!(result.stats.gpu_search.policy, "off");
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_search_auto_eligible_board_attempts_and_matches_cpu() {
        let board = auto_eligible_board();
        let baseline_options = RouterOptions {
            gpu_search_enabled: false,
            gpu_search_policy: GpuSearchPolicy::Off,
            ..gpu_route_options(crate::grid::MapOptions {
                pitch: Some(100),
                gpu: true,
                ..crate::grid::MapOptions::default()
            })
        };
        let baseline = route_board(&board, &baseline_options);
        let options = RouterOptions {
            gpu_search_enabled: true,
            gpu_search_policy: GpuSearchPolicy::Auto,
            gpu_search_min_nodes: 0,
            ..baseline_options.clone()
        };
        let first = route_board(&board, &options);
        let second = route_board(&board, &options);
        assert_eq!(first.status, RouteStatus::Completed);
        assert_eq!(first.stats.routed, baseline.stats.routed);
        assert_eq!(
            first.traces, baseline.traces,
            "auto prune must keep CPU routes"
        );
        assert_eq!(first.vias, baseline.vias);
        assert_eq!(first.traces, second.traces);
        assert_eq!(first.vias, second.vias);
        let stats = &first.stats.gpu_search;
        assert!(
            stats.enabled,
            "eligible board must enable GPU search: {stats:?}"
        );
        assert_eq!(stats.policy, "auto");
        assert!(stats.searches > 0, "eligible board must ask the GPU path");
        let repeat = &second.stats.gpu_search;
        assert_eq!(
            (
                stats.searches,
                stats.fields,
                stats.pruned,
                stats.routes,
                stats.uploads,
                stats.fallbacks,
                &stats.reasons,
            ),
            (
                repeat.searches,
                repeat.fields,
                repeat.pruned,
                repeat.routes,
                repeat.uploads,
                repeat.fallbacks,
                &repeat.reasons,
            ),
            "auto runs must report deterministic counters"
        );
        if stats.fields > 0 {
            assert!(stats.pruned >= 1);
            assert_eq!(stats.routes, 0);
            assert_eq!(first.traces, baseline.traces);
            assert!(first.stats.nodes <= baseline.stats.nodes);
        } else {
            assert!(!stats.reasons.is_empty());
        }
    }

    #[test]
    fn gpu_search_requested_without_gpu_reports_disabled_reason() {
        let board = two_pin_board();
        let options = RouterOptions {
            gpu_search_enabled: true,
            gpu_search_min_nodes: 0,
            ..gpu_route_options(crate::grid::MapOptions {
                pitch: Some(100),
                gpu: false,
                ..crate::grid::MapOptions::default()
            })
        };
        let result = route_board(&board, &options);
        assert_eq!(result.stats.routed, 1);
        assert!(!result.stats.gpu_search.enabled);
        assert_eq!(result.stats.gpu_search.searches, 0);
        let expected = if cfg!(feature = "gpu") {
            "gpu_disabled"
        } else {
            "gpu_feature_missing"
        };
        assert!(
            result.stats.gpu_search.reasons.contains_key(expected),
            "reasons: {:?}",
            result.stats.gpu_search.reasons
        );
    }

    #[test]
    fn gpu_search_flag_on_matches_flag_off_routing_and_is_deterministic() {
        let board = detour_board();
        let baseline_options = gpu_route_options(crate::grid::MapOptions {
            pitch: Some(100),
            gpu: false,
            ..crate::grid::MapOptions::default()
        });
        let baseline = route_board(&board, &baseline_options);
        let options = RouterOptions {
            gpu_search_enabled: true,
            gpu_search_min_nodes: 0,
            ..gpu_route_options(gpu_runtime_options())
        };
        let first = route_board(&board, &options);
        let second = route_board(&board, &options);
        assert_eq!(first.status, RouteStatus::Completed);
        assert_eq!(first.stats.routed, baseline.stats.routed);
        assert_eq!(
            first.traces, second.traces,
            "GPU routes must be deterministic"
        );
        assert_eq!(first.vias, second.vias, "GPU vias must be deterministic");
        if first.stats.gpu_search.fields > 0 {
            assert!(
                first.stats.gpu_search.pruned >= 1,
                "prune mode must hand at least one bound to CPU A*"
            );
            assert_eq!(first.stats.gpu_search.routes, 0);
            assert!(
                first.stats.gpu_search.uploads >= 1,
                "a first GPU search must upload the map snapshot"
            );
            assert_eq!(
                first.traces, baseline.traces,
                "prune mode must keep the CPU route"
            );
            assert_eq!(first.vias, baseline.vias, "prune mode must keep CPU vias");
            assert!(
                first.stats.nodes <= baseline.stats.nodes,
                "prune mode must not expand more CPU nodes than CPU A*"
            );
            // `ms` is wall-clock and therefore diagnostic only; the deterministic
            // counters and reasons must match across runs.
            assert_eq!(
                (
                    first.stats.gpu_search.searches,
                    first.stats.gpu_search.fields,
                    first.stats.gpu_search.routes,
                    first.stats.gpu_search.uploads,
                    first.stats.gpu_search.fallbacks,
                    &first.stats.gpu_search.reasons,
                ),
                (
                    second.stats.gpu_search.searches,
                    second.stats.gpu_search.fields,
                    second.stats.gpu_search.routes,
                    second.stats.gpu_search.uploads,
                    second.stats.gpu_search.fallbacks,
                    &second.stats.gpu_search.reasons,
                ),
                "repeat runs must report the same deterministic counters"
            );
        } else {
            assert_eq!(
                first.stats.nodes, baseline.stats.nodes,
                "CPU fallback must reproduce the CPU search exactly"
            );
            assert_eq!(first.traces, baseline.traces);
            assert!(
                !first.stats.gpu_search.reasons.is_empty(),
                "fallback must record a reason"
            );
        }
        let report = crate::drc::check_board_with_options(
            &board,
            &first.traces,
            &first.vias,
            0,
            &DfmOptions::default(),
        );
        assert!(report.is_clean(), "violations: {:?}", report.violations);
    }

    #[test]
    fn gpu_search_via_cost_zero_falls_back_to_cpu() {
        let board = two_pin_board();
        let baseline_options = RouterOptions {
            via_cost: 0,
            ..gpu_route_options(crate::grid::MapOptions {
                pitch: Some(100),
                gpu: false,
                ..crate::grid::MapOptions::default()
            })
        };
        let baseline = route_board(&board, &baseline_options);
        let options = RouterOptions {
            gpu_search_enabled: true,
            gpu_search_min_nodes: 0,
            via_cost: 0,
            ..gpu_route_options(gpu_runtime_options())
        };
        let result = route_board(&board, &options);
        assert_eq!(result.stats.routed, baseline.stats.routed);
        assert_eq!(result.stats.nodes, baseline.stats.nodes);
        assert_eq!(result.traces, baseline.traces);
        if cfg!(feature = "gpu") {
            assert_eq!(result.stats.gpu_search.fields, 0);
            assert!(
                result
                    .stats
                    .gpu_search
                    .reasons
                    .contains_key("zero_cost_via"),
                "reasons: {:?}",
                result.stats.gpu_search.reasons
            );
        } else {
            assert!(
                result
                    .stats
                    .gpu_search
                    .reasons
                    .contains_key("gpu_feature_missing")
            );
        }
    }

    #[test]
    fn gpu_search_routes_multi_pin_attachments_like_cpu() {
        let mut board = two_pin_board();
        let third = PinKey {
            component: "U3".to_string(),
            pin: "1".to_string(),
        };
        board.pads.push(Pad {
            net: Some(0),
            pin: third.clone(),
            layer: 0,
            is_smd: true,
            shape: Shape::Circle {
                center: Point::new(17_000, 12_000),
                radius: 500,
            },
        });
        board.nets[0].pins.push(third);
        let baseline_options = gpu_route_options(crate::grid::MapOptions {
            pitch: Some(100),
            gpu: false,
            ..crate::grid::MapOptions::default()
        });
        let baseline = route_board(&board, &baseline_options);
        let options = RouterOptions {
            gpu_search_enabled: true,
            gpu_search_min_nodes: 0,
            ..gpu_route_options(gpu_runtime_options())
        };
        let result = route_board(&board, &options);
        assert_eq!(result.stats.routed, baseline.stats.routed);
        assert_eq!(result.stats.routed, 2, "a three-pad net needs two links");
        let report = crate::drc::check_board_with_options(
            &board,
            &result.traces,
            &result.vias,
            0,
            &DfmOptions::default(),
        );
        assert!(report.is_clean(), "violations: {:?}", report.violations);
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_search_prune_matches_cpu_routing() {
        let cases = [
            (two_pin_board(), AngleRestriction::FortyFiveDegree),
            (detour_board(), AngleRestriction::FortyFiveDegree),
            (detour_board(), AngleRestriction::NinetyDegree),
            (via_board(1, false), AngleRestriction::FortyFiveDegree),
        ];
        for (board, angle) in cases {
            let mut baseline_options = gpu_route_options(crate::grid::MapOptions {
                pitch: Some(100),
                gpu: false,
                ..crate::grid::MapOptions::default()
            });
            baseline_options.angle_restriction = angle;
            let baseline = route_board(&board, &baseline_options);
            let mut options = gpu_route_options(gpu_runtime_options());
            options.gpu_search_enabled = true;
            options.gpu_search_min_nodes = 0;
            options.angle_restriction = angle;
            let result = route_board(&board, &options);
            assert_eq!(result.status, RouteStatus::Completed);
            assert_eq!(result.stats.routed, baseline.stats.routed);
            assert_eq!(
                result.traces, baseline.traces,
                "prune mode must preserve the CPU route"
            );
            assert_eq!(
                result.vias, baseline.vias,
                "prune mode must preserve the CPU vias"
            );
            assert!(result.stats.nodes <= baseline.stats.nodes);
            let report = crate::drc::check_board_with_options(
                &board,
                &result.traces,
                &result.vias,
                0,
                &DfmOptions::default(),
            );
            assert!(report.is_clean(), "violations: {:?}", report.violations);
        }
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_search_prune_unreachable_matches_cpu() {
        let mut board = two_pin_board();
        board.keepouts.push(Keepout {
            name: String::new(),
            layers: vec![0],
            shape: Shape::Polygon {
                points: vec![
                    Point::new(9_000, -1_000),
                    Point::new(11_000, -1_000),
                    Point::new(11_000, 21_000),
                    Point::new(9_000, 21_000),
                ],
            },
        });
        let baseline_options = gpu_route_options(crate::grid::MapOptions {
            pitch: Some(100),
            gpu: false,
            ..crate::grid::MapOptions::default()
        });
        let baseline = route_board(&board, &baseline_options);
        let mut options = gpu_route_options(gpu_runtime_options());
        options.gpu_search_enabled = true;
        options.gpu_search_min_nodes = 0;
        let result = route_board(&board, &options);
        assert_eq!(result.stats.routed, baseline.stats.routed);
        assert_eq!(result.stats.routed, 0);
        assert_eq!(result.traces, baseline.traces);
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_search_path_mode_is_deterministic_and_clean() {
        let board = detour_board();
        let baseline_options = gpu_route_options(crate::grid::MapOptions {
            pitch: Some(100),
            gpu: false,
            ..crate::grid::MapOptions::default()
        });
        let baseline = route_board(&board, &baseline_options);
        let mut options = gpu_route_options(gpu_runtime_options());
        options.gpu_search_enabled = true;
        options.gpu_search_min_nodes = 0;
        options.gpu_search_mode = crate::gpu_search::GpuSearchMode::Path;
        let first = route_board(&board, &options);
        let second = route_board(&board, &options);
        assert_eq!(first.status, RouteStatus::Completed);
        assert_eq!(first.stats.routed, baseline.stats.routed);
        assert_eq!(
            first.traces, second.traces,
            "path mode must be deterministic"
        );
        assert_eq!(first.vias, second.vias, "path mode must be deterministic");
        if first.stats.gpu_search.fields > 0 {
            assert!(first.stats.gpu_search.routes >= 1);
            assert!(first.stats.gpu_search.uploads >= 1);
        } else {
            assert!(
                !first.stats.gpu_search.reasons.is_empty(),
                "fallback must record a reason"
            );
        }
        let report = crate::drc::check_board_with_options(
            &board,
            &first.traces,
            &first.vias,
            0,
            &DfmOptions::default(),
        );
        assert!(report.is_clean(), "violations: {:?}", report.violations);
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_search_keeps_present_congestion_routing() {
        let board = present_feedback_board();
        let base = RouterOptions {
            map: crate::grid::MapOptions {
                gpu: true,
                pitch: Some(100),
                present_congestion: true,
                ..crate::grid::MapOptions::default()
            },
            optimizer: false,
            max_threads: 1,
            negotiation_rounds: 2,
            max_passes: 2,
            history_band_pitches: 12,
            ..RouterOptions::default()
        };
        let baseline = route_board(&board, &base);
        let on = RouterOptions {
            gpu_search_enabled: true,
            gpu_search_policy: GpuSearchPolicy::Always,
            gpu_search_min_nodes: 0,
            ..base.clone()
        };
        let result = route_board(&board, &on);
        assert_eq!(
            result.traces, baseline.traces,
            "present-congestion routing must keep CPU traces"
        );
        assert_eq!(
            result.vias, baseline.vias,
            "present-congestion routing must keep CPU vias"
        );
        assert_eq!(result.stats.routed, baseline.stats.routed);
        assert_eq!(
            result.stats.present_congestion_history_cells,
            baseline.stats.present_congestion_history_cells,
            "present overuse feedback must match the CPU run"
        );
        assert!(result.stats.gpu_search.searches > 0);
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_search_falls_back_when_present_congestion_is_active() {
        let board = present_search_board();
        let maps = present_search_maps(&board);
        let map = maps.for_class(0);
        let width = maps.grid.width;
        let cell_at = |x: usize, y: usize| y * width + x;
        let class_via_links = build_via_links(&board);
        let via_links = via_links_for_class(&class_via_links, 0).to_vec();
        let sources = [cell_at(3, 10)];
        let targets = [cell_at(17, 10)];
        let mut cpu = Searcher::new(maps.grid, 1);
        cpu.reachability_budget = 100_000;
        cpu.present_weight = 20;
        let cpu_path = cpu
            .find_path(
                map,
                &board,
                0,
                &sources,
                &targets,
                &[],
                &[],
                true,
                &via_links,
            )
            .unwrap_or_else(|| panic!("CPU soft present path missing"));
        let runtime = crate::gpu_search::runtime_for(
            &gpu_runtime_options(),
            true,
            GpuSearchPolicy::Always,
            0,
            u64::MAX,
            0,
        )
        .unwrap_or_else(|| panic!("GPU search runtime missing"));
        let mut searcher = Searcher::new(maps.grid, 1);
        searcher.reachability_budget = 100_000;
        searcher.present_weight = 20;
        searcher.gpu = Some(runtime.clone());
        searcher.gpu_mode = GpuSearchMode::Prune;
        searcher.gpu_map = Some(crate::gpu_search::GpuMapRef {
            snapshot_id: maps.snapshot_id,
            snapshot_version: maps.snapshot_version,
            class: 0,
        });
        let gpu_path = searcher
            .find_path(
                map,
                &board,
                0,
                &sources,
                &targets,
                &[],
                &[],
                true,
                &via_links,
            )
            .unwrap_or_else(|| panic!("GPU-enabled soft present path missing"));
        assert_eq!(
            gpu_path, cpu_path,
            "present fallback must keep the CPU route"
        );
        let stats = runtime.snapshot();
        assert!(stats.searches > 0, "soft search must ask the GPU path");
        assert_eq!(
            stats.fields, 0,
            "no GPU field may be built while present cost is active"
        );
        assert!(stats.fallbacks > 0);
        assert!(
            stats
                .reasons
                .get("present_congestion")
                .copied()
                .unwrap_or(0)
                > 0,
            "present-congestion search must record its fallback: {:?}",
            stats.reasons
        );
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_search_falls_back_when_coarse_guidance_is_active() {
        let board = two_pin_board();
        let mut base = gcell_test_options(true);
        base.map.gpu = true;
        let baseline = route_board(&board, &base);
        let on = RouterOptions {
            gpu_search_enabled: true,
            gpu_search_policy: GpuSearchPolicy::Always,
            gpu_search_min_nodes: 0,
            ..base.clone()
        };
        let result = route_board(&board, &on);
        assert_eq!(
            result.traces, baseline.traces,
            "coarse-guidance fallback must keep CPU traces"
        );
        assert_eq!(
            result.vias, baseline.vias,
            "coarse-guidance fallback must keep CPU vias"
        );
        assert_eq!(result.stats.routed, baseline.stats.routed);
        assert_eq!(result.stats.nodes, baseline.stats.nodes);
        assert!(
            result.stats.gpu_search.searches > 0,
            "guided searches must ask the GPU path"
        );
        assert!(
            result.stats.gpu_search.fallbacks > 0,
            "coarse-guided searches must fall back"
        );
        assert!(
            result
                .stats
                .gpu_search
                .reasons
                .get("coarse_guidance")
                .copied()
                .unwrap_or(0)
                > 0,
            "coarse-guided searches must record the fallback: {:?}",
            result.stats.gpu_search.reasons
        );
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_search_auto_present_congestion_keeps_cpu_routing() {
        let mut board = present_feedback_board();
        make_auto_eligible(&mut board);
        let base = RouterOptions {
            map: crate::grid::MapOptions {
                gpu: true,
                pitch: Some(100),
                present_congestion: true,
                ..crate::grid::MapOptions::default()
            },
            optimizer: false,
            max_threads: 1,
            negotiation_rounds: 2,
            max_passes: 2,
            history_band_pitches: 12,
            gpu_search_enabled: false,
            ..RouterOptions::default()
        };
        let baseline = route_board(&board, &base);
        let on = RouterOptions {
            gpu_search_enabled: true,
            gpu_search_policy: GpuSearchPolicy::Auto,
            gpu_search_min_nodes: 0,
            ..base.clone()
        };
        let result = route_board(&board, &on);
        assert_eq!(
            result.traces, baseline.traces,
            "auto present-congestion routing must keep CPU traces"
        );
        assert_eq!(result.vias, baseline.vias);
        assert_eq!(result.stats.routed, baseline.stats.routed);
        assert!(
            result.stats.nodes <= baseline.stats.nodes,
            "hard searches may prune but the present board must not add nodes"
        );
        assert_eq!(
            result.stats.present_congestion_history_cells,
            baseline.stats.present_congestion_history_cells,
            "present overuse feedback must match the CPU run"
        );
        let stats = &result.stats.gpu_search;
        assert_eq!(stats.policy, "auto");
        assert!(
            stats.enabled,
            "eligible present-congestion board must be eligible"
        );
        assert!(
            stats.searches > 0,
            "eligible searches must ask the GPU path"
        );
        // This board's crossing searches are hard searches (pruned); the
        // soft present-cost fallback is covered by
        // gpu_search_auto_falls_back_when_present_congestion_is_active.
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_search_auto_falls_back_when_present_congestion_is_active() {
        let board = present_search_board();
        let maps = present_search_maps(&board);
        let map = maps.for_class(0);
        let width = maps.grid.width;
        let cell_at = |x: usize, y: usize| y * width + x;
        let class_via_links = build_via_links(&board);
        let via_links = via_links_for_class(&class_via_links, 0).to_vec();
        let sources = [cell_at(3, 10)];
        let targets = [cell_at(17, 10)];
        let mut cpu = Searcher::new(maps.grid, 1);
        cpu.reachability_budget = 100_000;
        cpu.present_weight = 20;
        let cpu_path = cpu
            .find_path(
                map,
                &board,
                0,
                &sources,
                &targets,
                &[],
                &[],
                true,
                &via_links,
            )
            .unwrap_or_else(|| panic!("CPU soft present path missing"));
        // Build the runtime through the auto policy with an eligible state
        // count so the fallback is exercised on an auto-created runtime.
        let runtime = crate::gpu_search::runtime_for(
            &gpu_runtime_options(),
            true,
            GpuSearchPolicy::Auto,
            0,
            u64::MAX,
            0,
        )
        .unwrap_or_else(|| panic!("auto GPU search runtime missing"));
        assert_eq!(runtime.snapshot().policy, "auto");
        let mut searcher = Searcher::new(maps.grid, 1);
        searcher.reachability_budget = 100_000;
        searcher.present_weight = 20;
        searcher.gpu = Some(runtime.clone());
        searcher.gpu_mode = GpuSearchMode::Prune;
        searcher.gpu_map = Some(crate::gpu_search::GpuMapRef {
            snapshot_id: maps.snapshot_id,
            snapshot_version: maps.snapshot_version,
            class: 0,
        });
        let gpu_path = searcher
            .find_path(
                map,
                &board,
                0,
                &sources,
                &targets,
                &[],
                &[],
                true,
                &via_links,
            )
            .unwrap_or_else(|| panic!("auto GPU-enabled soft present path missing"));
        assert_eq!(
            gpu_path, cpu_path,
            "auto present fallback must keep the CPU route"
        );
        let stats = runtime.snapshot();
        assert_eq!(stats.policy, "auto");
        assert!(stats.searches > 0, "soft search must ask the GPU path");
        assert_eq!(
            stats.fields, 0,
            "no GPU field may be built while present cost is active"
        );
        assert!(stats.fallbacks > 0);
        assert!(
            stats
                .reasons
                .get("present_congestion")
                .copied()
                .unwrap_or(0)
                > 0,
            "present-congestion search must record its fallback: {:?}",
            stats.reasons
        );
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_search_auto_coarse_guidance_falls_back_to_cpu() {
        let board = auto_eligible_board();
        let mut base = gcell_test_options(true);
        base.map.gpu = true;
        base.gpu_search_enabled = false;
        let baseline = route_board(&board, &base);
        let on = RouterOptions {
            gpu_search_enabled: true,
            gpu_search_policy: GpuSearchPolicy::Auto,
            gpu_search_min_nodes: 0,
            ..base.clone()
        };
        let result = route_board(&board, &on);
        assert_eq!(
            result.traces, baseline.traces,
            "auto coarse-guidance fallback must keep CPU traces"
        );
        assert_eq!(result.vias, baseline.vias);
        assert_eq!(result.stats.routed, baseline.stats.routed);
        assert_eq!(result.stats.nodes, baseline.stats.nodes);
        let stats = &result.stats.gpu_search;
        assert_eq!(stats.policy, "auto");
        assert!(stats.enabled, "eligible guided board must be eligible");
        assert!(
            stats.searches > 0,
            "eligible guided searches must ask the GPU path"
        );
        assert!(stats.fallbacks > 0);
        assert!(
            stats.reasons.get("coarse_guidance").copied().unwrap_or(0) > 0,
            "reasons: {:?}",
            stats.reasons
        );
    }

    fn gcell_test_options(enabled: bool) -> RouterOptions {
        RouterOptions {
            map: crate::grid::MapOptions {
                gpu: false,
                pitch: Some(100),
                ..crate::grid::MapOptions::default()
            },
            gcell: crate::gcell::GcellOptions {
                enabled,
                min_connections: 0,
                ..crate::gcell::GcellOptions::default()
            },
            portfolio: crate::portfolio::PortfolioOptions {
                enabled: false,
                auto: false,
                ..crate::portfolio::PortfolioOptions::default()
            },
            max_threads: 1,
            ..RouterOptions::default()
        }
    }

    #[test]
    fn gcell_structural_gate_skips_small_boards_identically() {
        let board = two_pin_board();
        let plain = route_board(&board, &gcell_test_options(false));
        let mut gated = gcell_test_options(true);
        gated.gcell.min_connections = crate::gcell::DEFAULT_GCELL_MIN_CONNECTIONS;
        let result = route_board(&board, &gated);
        assert_eq!(result.traces, plain.traces);
        assert_eq!(result.vias, plain.vias);
        assert_eq!(result.stats.nodes, plain.stats.nodes);
        let stats = result
            .stats
            .gcell
            .as_ref()
            .unwrap_or_else(|| panic!("gated gcell stats"));
        assert_eq!(
            stats.skipped_reason.as_deref(),
            Some("small board with few connections")
        );
        assert_eq!(stats.corridor_connections, 0);
    }

    #[test]
    fn gcell_guidance_is_opt_in_and_keeps_default_output_unchanged() {
        let board = two_pin_board();
        let plain = route_board(&board, &gcell_test_options(false));
        assert!(plain.stats.gcell.is_none());
        assert_eq!(plain.stats.routed, 1);
        // Default options (gcell defaults to disabled) produce identical
        // copper and search work as an explicitly disabled request.
        let mut default_options = gcell_test_options(false);
        default_options.gcell = crate::gcell::GcellOptions::default();
        let default_plain = route_board(&board, &default_options);
        assert!(default_plain.stats.gcell.is_none());
        assert_eq!(plain.traces, default_plain.traces);
        assert_eq!(plain.vias, default_plain.vias);
        assert_eq!(plain.stats.nodes, default_plain.stats.nodes);

        let guided = route_board(&board, &gcell_test_options(true));
        assert_eq!(guided.stats.routed, 1, "unrouted: {:?}", guided.unrouted);
        let Some(stats) = &guided.stats.gcell else {
            panic!("gcell stats");
        };
        assert_eq!(stats.skipped_reason, None);
        assert_eq!(stats.mapped_connections, 1);
        assert!(stats.corridor_connections >= 1);
        assert!(stats.off_penalty > 0);
        let guided_again = route_board(&board, &gcell_test_options(true));
        assert_eq!(guided.traces, guided_again.traces);
        assert_eq!(guided.vias, guided_again.vias);
        assert_eq!(guided.stats.nodes, guided_again.stats.nodes);
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "the test checks the soft penalty, corridor cost table and guidance precedence together"
    )]
    fn coarse_corridor_penalty_is_soft_and_lane_guides_take_precedence() {
        let board = two_pin_board();
        let options = gcell_test_options(true);
        let pin_pads = board.pin_pads();
        let connections = build_connections(&board, &pin_pads, &options);
        let grid = crate::grid::build_grid(&board, &options.map);
        let maps = build_maps(&board, &options.map, None, &options.dfm);
        let pin_states = build_pin_states(&board, &pin_pads, grid, &connections);
        let via_links = build_via_links(&board);
        let planes_by_net = plane_indices_by_net(&board);
        let views = super::coarse_connection_views(&connections);
        let order: Vec<usize> = (0..connections.len()).collect();
        let plan = crate::gcell::plan_gcell(
            &board,
            &maps,
            &views,
            &pin_states,
            &planes_by_net,
            &order,
            &options.gcell,
            &RouteControl::unlimited(),
        );
        let Some(guide) = plan.guides[0].clone() else {
            panic!("guide");
        };
        let map = maps.for_class(0);
        let Some(source_states) = pin_states.get(&connections[0].from) else {
            panic!("source states");
        };
        let sources = super::passable_pin_states(map, &grid, 0, source_states);
        let (targets, target_planes): (Vec<usize>, Vec<usize>) = match &connections[0].to {
            ConnectionTarget::Pin(pin) => (
                super::passable_pin_states(
                    map,
                    &grid,
                    0,
                    pin_states.get(pin).map_or(&[], Vec::as_slice),
                ),
                Vec::new(),
            ),
            ConnectionTarget::Plane => (
                Vec::new(),
                planes_by_net.get(&0).cloned().unwrap_or_default(),
            ),
        };
        let class_vias = super::via_links_for_class(&via_links, 0);
        let mut searcher = Searcher::new(grid, board.layers.len().max(1));
        searcher.control = Some(RouteControl::unlimited());
        searcher.via_cost = options.via_cost;
        searcher.foreign_penalty = options.foreign_net_penalty;
        searcher.reachability_budget = options.reachability_budget_cells;
        searcher.angle_restriction = options.angle_restriction;
        let baseline = searcher.find_path(
            map,
            &board,
            0,
            &sources,
            &targets,
            &target_planes,
            &[],
            false,
            class_vias,
        );
        assert!(baseline.is_some());
        // A corridor displaced to the board corner still lets the legal path
        // route: guidance is a finite cost, never a hard wall.
        searcher.install_coarse(Some(crate::gcell::displaced_guide(&guide, vec![(0, 1)])));
        let detoured = searcher.find_path(
            map,
            &board,
            0,
            &sources,
            &targets,
            &target_planes,
            &[],
            false,
            class_vias,
        );
        assert!(
            detoured.is_some(),
            "off-corridor penalty must never make a legal route impossible"
        );

        // Corridor entry costs: corridor cell free, near ring half, elsewhere
        // full, and an unknown layer bit adds nothing.
        let mut corridor = vec![0_u64; 4];
        let mut near = vec![0_u64; 4];
        corridor[1] = 1;
        near[2] = 1;
        assert_eq!(
            super::coarse_cell_penalty(&corridor, &near, 1, 0, 50, 25, false),
            0
        );
        assert_eq!(
            super::coarse_cell_penalty(&corridor, &near, 2, 0, 50, 25, false),
            25
        );
        assert_eq!(
            super::coarse_cell_penalty(&corridor, &near, 3, 0, 50, 25, false),
            50
        );
        assert_eq!(
            super::coarse_cell_penalty(&corridor, &near, 1, 1, 50, 25, false),
            50
        );
        assert_eq!(
            super::coarse_cell_penalty(&corridor, &near, 1, 64, 50, 25, false),
            0
        );
        // A layer-agnostic corridor treats the cell as covered on every layer.
        assert_eq!(
            super::coarse_cell_penalty(&corridor, &near, 1, 1, 50, 25, true),
            0
        );
        assert_eq!(
            super::coarse_cell_penalty(&corridor, &near, 2, 1, 50, 25, true),
            25
        );
        assert_eq!(
            super::coarse_cell_penalty(&corridor, &near, 3, 0, 50, 25, true),
            50
        );

        // A lane or via guide always wins over the coarse corridor, and a
        // disabled RouteEnv never installs one.
        let net_connections = connection_indices_by_net(&connections, board.nets.len());
        let env = RouteEnv {
            board: &board,
            maps: &maps,
            via_links: &via_links,
            pin_states: &pin_states,
            planes_by_net: &planes_by_net,
            connections: &connections,
            net_connections: &net_connections,
            history: &[],
            max_steps: options.max_steps,
            via_cost: options.via_cost,
            foreign_penalty: options.foreign_net_penalty,
            present_weight: options.soft_present_weight(),
            reachability_budget: options.reachability_budget_cells,
            angle_restriction: options.angle_restriction,
            coarse_guidance: true,
            copper_attach: options.copper_attach_active(),
        };
        let mut connection = connections[0].clone();
        connection.coarse_guide = Some(guide);
        let mut searcher = Searcher::new(grid, board.layers.len().max(1));
        super::apply_connection_guidance(&env, &connection, &mut searcher);
        assert!(searcher.coarse.is_some());
        connection.lane_guide = Some(LaneGuide {
            points: vec![Point::new(3_000, 5_000), Point::new(17_000, 5_000)],
            layer: 0,
            weight: 30,
            offset: 0,
        });
        super::apply_connection_guidance(&env, &connection, &mut searcher);
        assert!(searcher.coarse.is_none(), "lane guide takes precedence");
        connection.lane_guide = None;
        let disabled_env = RouteEnv {
            coarse_guidance: false,
            ..env
        };
        super::apply_connection_guidance(&disabled_env, &connection, &mut searcher);
        assert!(
            searcher.coarse.is_none(),
            "suppressed stages must not install coarse guidance"
        );
    }

    fn gcell_multi_net_board() -> Board {
        let mut board = two_pin_board();
        for net_index in 1..3 {
            let from = PinKey {
                component: format!("U{}", net_index * 2 + 1),
                pin: "1".to_string(),
            };
            let to = PinKey {
                component: format!("U{}", net_index * 2 + 2),
                pin: "1".to_string(),
            };
            let y = 5_000 + i64::try_from(net_index).unwrap_or(0) * 4_000;
            board.pads.push(Pad {
                net: Some(net_index),
                pin: from.clone(),
                layer: 0,
                is_smd: true,
                shape: Shape::Circle {
                    center: Point::new(3_000, y),
                    radius: 500,
                },
            });
            board.pads.push(Pad {
                net: Some(net_index),
                pin: to.clone(),
                layer: 0,
                is_smd: true,
                shape: Shape::Circle {
                    center: Point::new(17_000, y),
                    radius: 500,
                },
            });
            board.nets.push(Net {
                name: format!("SIG{net_index}"),
                class: 0,
                pins: vec![from, to],
                fromto: Vec::new(),
            });
        }
        board.classes[0].nets = vec![0, 1, 2];
        board
    }

    #[test]
    fn gcell_enabled_routing_is_deterministic_for_fixed_threads() {
        let board = gcell_multi_net_board();
        for threads in [1_usize, 4] {
            let options = RouterOptions {
                max_threads: threads,
                ..gcell_test_options(true)
            };
            let first = route_board(&board, &options);
            let second = route_board(&board, &options);
            assert_eq!(first.stats.routed, 3, "unrouted: {:?}", first.unrouted);
            let Some(stats) = &first.stats.gcell else {
                panic!("gcell stats");
            };
            assert!(stats.corridor_connections >= 1);
            assert_eq!(first.traces, second.traces, "threads={threads}");
            assert_eq!(first.vias, second.vias, "threads={threads}");
            assert_eq!(first.stats.nodes, second.stats.nodes, "threads={threads}");
        }
    }

    #[test]
    fn gcell_respects_ninety_degree_angle_restriction() {
        let board = two_pin_board();
        let options = RouterOptions {
            angle_restriction: AngleRestriction::NinetyDegree,
            ..gcell_test_options(true)
        };
        let result = route_board(&board, &options);
        assert_eq!(result.stats.routed, 1, "unrouted: {:?}", result.unrouted);
        assert!(result.stats.gcell.is_some());
        for trace in &result.traces {
            for pair in trace.points.windows(2) {
                let [start, end] = pair else {
                    continue;
                };
                assert!(
                    start.x == end.x || start.y == end.y,
                    "ninety-degree rule emitted a diagonal segment: {start:?} -> {end:?}"
                );
            }
        }
    }

    #[test]
    fn gcell_enabled_zero_budget_stops_before_planning() {
        let board = two_pin_board();
        let control = RouteControl::new(Some(Duration::ZERO), None, None);
        let result = route_board_with_control(&board, &gcell_test_options(true), &control);
        assert_eq!(result.status, RouteStatus::TimeBudgetExceeded);
        assert_eq!(result.stats.routed, 0);
        assert!(result.stats.gcell.is_none());
    }

    fn present_search_board() -> Board {
        let mut board = two_pin_board();
        board.pads.clear();
        board.nets.clear();
        board.classes[0].nets.clear();
        board.classes[0].width = 100;
        board.classes[0].clearance = 100;
        board.default_width = 100;
        board.default_clearance = 100;
        for name in ["A", "B"] {
            board.nets.push(Net {
                name: name.to_string(),
                class: 0,
                pins: Vec::new(),
                fromto: Vec::new(),
            });
        }
        board.classes[0].nets = vec![0, 1];
        board
    }

    fn present_search_maps(board: &Board) -> MapSet {
        let options = RouterOptions {
            map: crate::grid::MapOptions {
                gpu: false,
                pitch: Some(1_000),
                present_congestion: true,
                ..crate::grid::MapOptions::default()
            },
            ..RouterOptions::default()
        };
        let mut maps = build_maps(board, &options.map, None, &options.dfm);
        let mut traces = vec![Trace {
            net: 1,
            layer: 0,
            width: 100,
            points: vec![Point::new(10_000, 0), Point::new(10_000, 20_000)],
            protected: false,
        }];
        for x in [9_700, 9_750, 9_800, 9_850, 10_150, 10_200, 10_250, 10_300] {
            traces.push(Trace {
                net: 1,
                layer: 0,
                width: 100,
                points: vec![Point::new(x, 8_000), Point::new(x, 12_000)],
                protected: false,
            });
        }
        maps.add_copper(board, &traces, &[]);
        maps
    }

    fn soft_cost(map: &ObstacleMap, weight: u32, path: &[usize]) -> u64 {
        let mut cost = 0_u64;
        for pair in path.windows(2) {
            let [prev, next] = pair else { continue };
            let prev_cell = prev % map.grid.cells();
            let next_cell = next % map.grid.cells();
            let (px, py) = map.grid.cell_xy(prev_cell);
            let (nx, ny) = map.grid.cell_xy(next_cell);
            let step: u64 = if px != nx && py != ny { 14 } else { 10 };
            let value = map.value(0, next_cell);
            let foreign = value != 0 && value != net_value(0);
            let foreign_cost: u64 = if foreign { 200 } else { 0 };
            let present = if foreign {
                super::present_cost(weight, map.present_load(0, next_cell))
            } else {
                0
            };
            cost += step + foreign_cost + u64::from(present);
        }
        cost
    }

    #[test]
    fn present_cost_is_bounded_non_negative_and_monotone() {
        assert_eq!(super::present_cost(0, 64), 0);
        assert_eq!(super::present_cost(20, 0), 0);
        assert_eq!(super::present_cost(20, 3), 60);
        assert_eq!(
            super::present_cost(20, u32::from(u16::MAX)),
            20 * super::PRESENT_LOAD_CAP
        );
        assert_eq!(super::present_cost(u32::MAX, u32::from(u16::MAX)), u32::MAX);
        let mut previous = 0;
        for load in 0..=80_u32 {
            let cost = super::present_cost(20, load);
            assert!(cost >= previous, "present cost must be monotone");
            previous = cost;
        }
    }

    #[test]
    fn soft_present_cost_steers_search_while_hard_search_ignores_it() -> Result<(), String> {
        let board = present_search_board();
        let maps = present_search_maps(&board);
        let map = maps.for_class(0);
        let width = maps.grid.width;
        let state = |x: usize, y: usize| y * width + x;
        let class_via_links = build_via_links(&board);
        let via_links = via_links_for_class(&class_via_links, 0).to_vec();
        let mut searcher = Searcher::new(maps.grid, 1);
        searcher.reachability_budget = 100_000;
        let history = [];

        // Soft search across a full-height foreign barrier whose middle carries
        // a cluster of same-net copper (higher present load, same blocked band).
        let sources = [state(3, 10)];
        let targets = [state(17, 10)];
        searcher.present_weight = 0;
        let base = searcher
            .find_path(
                map,
                &board,
                0,
                &sources,
                &targets,
                &[],
                &history,
                true,
                &via_links,
            )
            .ok_or_else(|| "base soft path missing".to_string())?;
        searcher.present_weight = 20;
        let weighted = searcher
            .find_path(
                map,
                &board,
                0,
                &sources,
                &targets,
                &[],
                &history,
                true,
                &via_links,
            )
            .ok_or_else(|| "weighted soft path missing".to_string())?;
        assert_ne!(
            base, weighted,
            "present cost must change the soft path through the loaded cluster"
        );
        let base_under_weight = soft_cost(map, 20, &base);
        let weighted_cost = soft_cost(map, 20, &weighted);
        assert!(
            weighted_cost <= base_under_weight,
            "weighted path {weighted_cost} must not cost more than base path {base_under_weight}"
        );
        let base_load: u32 = base
            .iter()
            .skip(1)
            .map(|&state| map.present_load(0, state % map.grid.cells()))
            .sum();
        let weighted_load: u32 = weighted
            .iter()
            .skip(1)
            .map(|&state| map.present_load(0, state % map.grid.cells()))
            .sum();
        assert!(
            weighted_load < base_load,
            "weighted path load {weighted_load} must be below base load {base_load}"
        );

        // Hard search must ignore present cost entirely.
        let hard_sources = [state(6, 10)];
        let hard_targets = [state(8, 10)];
        searcher.present_weight = 0;
        let hard_zero = searcher.find_path(
            map,
            &board,
            0,
            &hard_sources,
            &hard_targets,
            &[],
            &history,
            false,
            &via_links,
        );
        searcher.present_weight = 20;
        let hard_weighted = searcher.find_path(
            map,
            &board,
            0,
            &hard_sources,
            &hard_targets,
            &[],
            &history,
            false,
            &via_links,
        );
        assert!(hard_zero.is_some(), "hard path must exist on the same side");
        assert_eq!(hard_zero, hard_weighted);
        Ok(())
    }

    #[test]
    fn present_congestion_is_opt_in_and_keeps_round_zero_routing_identical() {
        let board = two_pin_board();
        let base = RouterOptions {
            map: crate::grid::MapOptions {
                gpu: false,
                pitch: Some(100),
                ..crate::grid::MapOptions::default()
            },
            optimizer: false,
            max_threads: 1,
            negotiation_rounds: 1,
            ..RouterOptions::default()
        };
        let enabled = RouterOptions {
            map: crate::grid::MapOptions {
                present_congestion: true,
                ..base.map.clone()
            },
            ..base.clone()
        };
        let off = route_board(&board, &base);
        let on = route_board(&board, &enabled);
        assert!(!off.stats.present_congestion);
        assert!(on.stats.present_congestion);
        assert!(!off.stats.present_congestion_gated);
        assert!(!on.stats.present_congestion_gated);
        assert_eq!(off.stats.present_congestion_history_cells, 0);
        assert_eq!(on.stats.present_congestion_history_cells, 0);
        assert_eq!(off.traces, on.traces);
        assert_eq!(off.vias, on.vias);
        assert_eq!(off.stats.nodes, on.stats.nodes);
        assert_eq!(off.stats.routed, on.stats.routed);
    }

    fn present_feedback_board() -> Board {
        let mut board = blocked_round_board();
        board.pads.retain(|pad| pad.net != Some(1));
        let from = PinKey {
            component: "U3".to_string(),
            pin: "1".to_string(),
        };
        let to = PinKey {
            component: "U4".to_string(),
            pin: "1".to_string(),
        };
        board.pads.push(Pad {
            net: Some(1),
            pin: from,
            layer: 0,
            is_smd: true,
            shape: Shape::Circle {
                center: Point::new(15_500, 6_000),
                radius: 500,
            },
        });
        board.pads.push(Pad {
            net: Some(1),
            pin: to,
            layer: 0,
            is_smd: true,
            shape: Shape::Circle {
                center: Point::new(15_500, 15_000),
                radius: 500,
            },
        });
        board
    }

    #[test]
    fn present_overuse_feedback_is_deterministic_across_runs_and_threads() {
        let board = present_feedback_board();
        let base = RouterOptions {
            map: crate::grid::MapOptions {
                gpu: false,
                pitch: Some(100),
                present_congestion: true,
                ..crate::grid::MapOptions::default()
            },
            optimizer: false,
            max_threads: 1,
            negotiation_rounds: 2,
            max_passes: 2,
            history_band_pitches: 12,
            present_congestion_history_step: 10,
            ..RouterOptions::default()
        };
        let first = route_board(&board, &base);
        let second = route_board(&board, &base);
        assert_eq!(first.stats.routed, 1);
        assert_eq!(first.stats.unrouted, 1);
        assert!(first.stats.present_congestion);
        assert!(
            first.stats.present_congestion_history_cells > 0,
            "failed corridor must deposit overuse history on routed-copper load"
        );
        assert_eq!(first.traces, second.traces);
        assert_eq!(first.vias, second.vias);
        assert_eq!(
            first.stats.present_congestion_history_cells,
            second.stats.present_congestion_history_cells
        );
        assert_eq!(first.stats.nodes, second.stats.nodes);

        let threaded = RouterOptions {
            max_threads: 4,
            ..base.clone()
        };
        let parallel = route_board(&board, &threaded);
        let parallel_second = route_board(&board, &threaded);
        assert_eq!(first.stats.routed, parallel.stats.routed);
        assert_eq!(parallel.traces, parallel_second.traces);
        assert_eq!(parallel.vias, parallel_second.vias);
        assert_eq!(parallel.stats.nodes, parallel_second.stats.nodes);
        assert_eq!(
            parallel.stats.present_congestion_history_cells,
            parallel_second.stats.present_congestion_history_cells
        );

        // Turning the feature off keeps the same retained legal route on this
        // board where the only soft searches fail.
        let off = RouterOptions {
            map: crate::grid::MapOptions {
                present_congestion: false,
                ..base.map.clone()
            },
            ..base.clone()
        };
        let without = route_board(&board, &off);
        assert_eq!(without.traces, first.traces);
        assert_eq!(without.vias, first.vias);
        assert_eq!(without.stats.routed, first.stats.routed);
    }

    fn portfolio_test_options() -> RouterOptions {
        let mut options = RouterOptions::default();
        options.map.gpu = false;
        options.map.pitch = Some(100);
        options.map.copper_to_edge = 0;
        options.max_threads = 1;
        options
    }

    fn portfolio_variant_options(
        variants: &[crate::portfolio::PortfolioVariant],
        max_variants: usize,
    ) -> RouterOptions {
        let mut options = portfolio_test_options();
        options.portfolio = crate::portfolio::PortfolioOptions {
            enabled: true,
            auto: false,
            variants: variants.to_vec(),
            max_variants,
        };
        options
    }

    fn portfolio_variant_key(
        variant: &crate::portfolio::PortfolioVariantStats,
    ) -> (std::cmp::Reverse<usize>, usize, i64, usize) {
        (
            std::cmp::Reverse(variant.routed),
            variant.repair_recovered,
            variant.route_cost,
            variant.index,
        )
    }

    #[test]
    fn portfolio_flag_off_is_identical_to_default_route() {
        let board = two_pin_board();
        let default_options = portfolio_test_options();
        let mut configured_off = portfolio_test_options();
        configured_off.portfolio = crate::portfolio::PortfolioOptions {
            enabled: false,
            auto: false,
            variants: vec![crate::portfolio::PortfolioVariant::Gcell],
            max_variants: 1,
        };
        assert!(default_options.portfolio.enabled);
        assert!(default_options.portfolio.auto);
        let default = route_board(&board, &default_options);
        let configured = route_board(&board, &configured_off);
        let portfolio = default
            .stats
            .portfolio
            .as_ref()
            .unwrap_or_else(|| panic!("default portfolio stats"));
        assert!(portfolio.auto_mode);
        assert_eq!(portfolio.variants_run, 1);
        assert_eq!(portfolio.variants_skipped, 1);
        assert_eq!(portfolio.winner, "baseline");
        assert_eq!(
            portfolio.auto_skip_reason.as_deref(),
            Some("small board with few connections")
        );
        assert!(configured.stats.portfolio.is_none());
        assert_eq!(default.traces, configured.traces);
        assert_eq!(default.vias, configured.vias);
        assert_eq!(default.unrouted.len(), configured.unrouted.len());
        assert_eq!(default.status, configured.status);
        assert_eq!(default.stats.nodes, configured.stats.nodes);
        assert_eq!(default.stats.passes, configured.stats.passes);
    }

    #[test]
    fn portfolio_baseline_only_matches_flag_off_across_gpu_policies() {
        let board = two_pin_board();
        for policy in [
            crate::grid::GpuPolicy::Auto,
            crate::grid::GpuPolicy::Always,
            crate::grid::GpuPolicy::Off,
        ] {
            let mut base = RouterOptions::default();
            base.map.gpu = true;
            base.map.gpu_policy = policy;
            base.map.pitch = Some(100);
            base.map.copper_to_edge = 0;
            base.max_threads = 1;
            base.portfolio.enabled = false;
            base.portfolio.auto = false;
            let off = route_board(&board, &base);
            let mut on = base.clone();
            on.portfolio = crate::portfolio::PortfolioOptions {
                enabled: true,
                auto: false,
                variants: vec![crate::portfolio::PortfolioVariant::Baseline],
                max_variants: 1,
            };
            let race = route_board(&board, &on);
            assert_eq!(off.traces, race.traces, "policy {policy:?}");
            assert_eq!(off.vias, race.vias, "policy {policy:?}");
            assert_eq!(off.unrouted.len(), race.unrouted.len(), "policy {policy:?}");
            assert_eq!(off.status, race.status, "policy {policy:?}");
            assert_eq!(off.stats.nodes, race.stats.nodes, "policy {policy:?}");
            assert_eq!(off.stats.passes, race.stats.passes, "policy {policy:?}");
            assert_eq!(off.stats.gpu_maps, race.stats.gpu_maps, "policy {policy:?}");
            assert_eq!(
                off.stats.gpu_status, race.stats.gpu_status,
                "policy {policy:?}"
            );
            let portfolio = race
                .stats
                .portfolio
                .as_ref()
                .unwrap_or_else(|| panic!("portfolio stats for {policy:?}"));
            assert_eq!(portfolio.winner, "baseline");
            assert_eq!(portfolio.winner_index, 0);
            assert_eq!(portfolio.variants_run, 1);
            assert_eq!(portfolio.variants_configured, 1);
            assert!(!portfolio.variants_truncated);
            assert!(portfolio.champion_completed);
            assert_eq!(portfolio.stop_reason, None);
        }
    }

    #[test]
    fn portfolio_race_is_deterministic_and_applies_winner_rule() {
        let board = blocked_round_board();
        let options = portfolio_variant_options(
            &[
                crate::portfolio::PortfolioVariant::Baseline,
                crate::portfolio::PortfolioVariant::Gcell,
            ],
            2,
        );
        let first = route_board(&board, &options);
        let second = route_board(&board, &options);
        assert_eq!(first.traces, second.traces);
        assert_eq!(first.vias, second.vias);
        assert_eq!(first.status, second.status);
        assert_eq!(first.stats.routed, second.stats.routed);
        assert_eq!(first.stats.nodes, second.stats.nodes);
        let first_portfolio = first
            .stats
            .portfolio
            .as_ref()
            .unwrap_or_else(|| panic!("portfolio stats"));
        let second_portfolio = second
            .stats
            .portfolio
            .as_ref()
            .unwrap_or_else(|| panic!("portfolio stats"));
        assert_eq!(first_portfolio.winner, second_portfolio.winner);
        assert_eq!(first_portfolio.winner_index, second_portfolio.winner_index);
        assert_eq!(first_portfolio.variants_run, 2);
        assert_eq!(first_portfolio.stop_reason, None);
        assert!(first_portfolio.champion_completed);
        assert_eq!(first_portfolio.variants.len(), 2);
        assert_eq!(first_portfolio.variants[0].name, "baseline");
        assert!(!first_portfolio.variants[0].gcell);
        assert_eq!(first_portfolio.variants[1].name, "gcell");
        assert!(first_portfolio.variants[1].gcell);
        for (first_variant, second_variant) in first_portfolio
            .variants
            .iter()
            .zip(second_portfolio.variants.iter())
        {
            assert_eq!(first_variant.index, second_variant.index);
            assert_eq!(first_variant.routed, second_variant.routed);
            assert_eq!(
                first_variant.repair_recovered,
                second_variant.repair_recovered
            );
            assert_eq!(first_variant.route_cost, second_variant.route_cost);
            assert_eq!(first_variant.nodes, second_variant.nodes);
            assert_eq!(first_variant.gpu_maps, second_variant.gpu_maps);
            assert_eq!(first_variant.status, second_variant.status);
        }
        let baseline = &first_portfolio.variants[0];
        let selected = &first_portfolio.variants[first_portfolio.winner_index];
        assert!(portfolio_variant_key(selected) <= portfolio_variant_key(baseline));
        assert_eq!(first.stats.nodes, selected.nodes);
        assert_eq!(first.stats.routed, selected.routed);
        assert_eq!(first.stats.gcell.is_some(), selected.gcell);
        let gcell = &first_portfolio.variants[1];
        let expected_winner =
            usize::from(portfolio_variant_key(gcell) < portfolio_variant_key(baseline));
        assert_eq!(first_portfolio.winner_index, expected_winner);
    }

    #[test]
    fn portfolio_selection_and_max_variants_limit_are_recorded() {
        let board = two_pin_board();
        let limited = route_board(
            &board,
            &portfolio_variant_options(
                &[
                    crate::portfolio::PortfolioVariant::Baseline,
                    crate::portfolio::PortfolioVariant::Gcell,
                ],
                1,
            ),
        );
        let stats = limited
            .stats
            .portfolio
            .as_ref()
            .unwrap_or_else(|| panic!("portfolio stats"));
        assert_eq!(stats.variants_run, 1);
        assert_eq!(stats.variants_configured, 1);
        assert!(stats.variants_truncated);
        assert_eq!(stats.winner, "baseline");
        assert_eq!(stats.variants.len(), 1);
        assert!(limited.stats.gcell.is_none());
        let full = route_board(
            &board,
            &portfolio_variant_options(
                &[
                    crate::portfolio::PortfolioVariant::Baseline,
                    crate::portfolio::PortfolioVariant::Gcell,
                ],
                2,
            ),
        );
        let full_stats = full
            .stats
            .portfolio
            .as_ref()
            .unwrap_or_else(|| panic!("portfolio stats"));
        assert_eq!(full_stats.variants_run, 2);
        assert_eq!(full_stats.variants_configured, 2);
        assert!(!full_stats.variants_truncated);
        assert_eq!(full_stats.variants.len(), 2);
    }

    #[test]
    fn portfolio_deadline_stop_and_cancel_match_baseline_semantics() {
        let board = two_pin_board();
        let portfolio = portfolio_variant_options(
            &[
                crate::portfolio::PortfolioVariant::Baseline,
                crate::portfolio::PortfolioVariant::Gcell,
            ],
            2,
        );
        let mut flag_off = portfolio.clone();
        flag_off.portfolio.enabled = false;
        let deadline_off = RouteControl::new(Some(Duration::ZERO), None, None);
        let deadline_race = RouteControl::new(Some(Duration::ZERO), None, None);
        let off = route_board_with_control(&board, &flag_off, &deadline_off);
        let race = route_board_with_control(&board, &portfolio, &deadline_race);
        assert_eq!(race.status, RouteStatus::TimeBudgetExceeded);
        assert_eq!(race.status, off.status);
        assert_eq!(race.traces, off.traces);
        assert_eq!(race.vias, off.vias);
        assert_eq!(race.unrouted.len(), off.unrouted.len());
        let stats = race
            .stats
            .portfolio
            .as_ref()
            .unwrap_or_else(|| panic!("portfolio stats"));
        assert_eq!(stats.variants_run, 1);
        assert_eq!(stats.winner, "baseline");
        assert!(!stats.champion_completed);
        assert_eq!(stats.stop_reason.as_deref(), Some("time_budget"));
        assert_eq!(stats.variants[0].status, "time_budget");

        let stop = Arc::new(AtomicBool::new(true));
        let stop_control = RouteControl::unlimited().with_stop(Some(Arc::clone(&stop)));
        let stopped = route_board_with_control(&board, &portfolio, &stop_control);
        assert_eq!(stopped.status, RouteStatus::Stopped);
        let stopped_stats = stopped
            .stats
            .portfolio
            .as_ref()
            .unwrap_or_else(|| panic!("portfolio stats"));
        assert_eq!(stopped_stats.winner, "baseline");
        assert_eq!(stopped_stats.variants_run, 1);
        assert_eq!(stopped_stats.stop_reason.as_deref(), Some("stopped"));
        assert!(!stopped_stats.champion_completed);

        let cancel = Arc::new(AtomicBool::new(true));
        let cancel_control = RouteControl::new(None, Some(cancel), None);
        let cancelled = route_board_with_control(&board, &portfolio, &cancel_control);
        assert_eq!(cancelled.status, RouteStatus::Cancelled);
        let cancelled_stats = cancelled
            .stats
            .portfolio
            .as_ref()
            .unwrap_or_else(|| panic!("portfolio stats"));
        assert_eq!(cancelled_stats.winner, "baseline");
        assert_eq!(cancelled_stats.variants_run, 1);
        assert_eq!(cancelled_stats.stop_reason.as_deref(), Some("cancelled"));
        assert!(!cancelled_stats.champion_completed);
    }

    #[test]
    fn portfolio_reports_only_champion_rounds_and_checkpoint_snapshot() {
        let board = blocked_round_board();
        let options = portfolio_variant_options(
            &[
                crate::portfolio::PortfolioVariant::Baseline,
                crate::portfolio::PortfolioVariant::Gcell,
            ],
            2,
        );
        let snapshots = Arc::new(Mutex::new(Vec::new()));
        let captured_snapshots = Arc::clone(&snapshots);
        let sink: super::RouteSnapshotSink = Arc::new(move |snapshot: &RouteSnapshot| {
            if let Ok(mut entries) = captured_snapshots.lock() {
                entries.push((
                    snapshot.routed,
                    snapshot.connections,
                    snapshot.round,
                    snapshot.pass,
                    snapshot.traces.len(),
                    snapshot.vias.len(),
                ));
            }
        });
        let rounds = Arc::new(Mutex::new(Vec::new()));
        let captured_rounds = Arc::clone(&rounds);
        let round_sink: Arc<dyn Fn(RoundStats) + Send + Sync> =
            Arc::new(move |round: RoundStats| {
                if let Ok(mut entries) = captured_rounds.lock() {
                    entries.push((
                        round.round,
                        round.passes,
                        round.end_routed,
                        round.best_routed,
                    ));
                }
            });
        let control = RouteControl::unlimited()
            .with_snapshot_sink(Some(sink))
            .with_round_progress(round_sink);
        let result = route_board_with_control(&board, &options, &control);
        let snapshot_entries = snapshots
            .lock()
            .map_or_else(|_| Vec::new(), |guard| guard.clone());
        assert_eq!(
            snapshot_entries.len(),
            1,
            "only the champion offers a snapshot"
        );
        let expected_round =
            (result.stats.negotiation_rounds > 0).then_some(result.stats.negotiation_rounds);
        let expected_pass = (result.stats.passes > 0).then_some(result.stats.passes);
        assert_eq!(
            snapshot_entries.first().copied(),
            Some((
                result.stats.routed,
                result.stats.connections,
                expected_round,
                expected_pass,
                result.traces.len(),
                result.vias.len(),
            ))
        );
        let round_entries = rounds
            .lock()
            .map_or_else(|_| Vec::new(), |guard| guard.clone());
        let expected_rounds: Vec<(u32, u32, usize, usize)> = result
            .stats
            .rounds
            .iter()
            .map(|round| {
                (
                    round.round,
                    round.passes,
                    round.end_routed,
                    round.best_routed,
                )
            })
            .collect();
        assert_eq!(round_entries, expected_rounds);
    }

    #[test]
    fn portfolio_with_gcell_never_selects_a_worse_variant() {
        for board in [two_pin_board(), blocked_round_board()] {
            let options = portfolio_variant_options(
                &[
                    crate::portfolio::PortfolioVariant::Baseline,
                    crate::portfolio::PortfolioVariant::Gcell,
                ],
                2,
            );
            let result = route_board(&board, &options);
            let stats = result
                .stats
                .portfolio
                .as_ref()
                .unwrap_or_else(|| panic!("portfolio stats"));
            assert_eq!(stats.variants_run, 2);
            assert_eq!(stats.winner_index, 0);
            // On tiny boards the race is a tie or baseline is better, never G-Cell.
            let baseline = &stats.variants[0];
            let gcell = &stats.variants[1];
            assert!(portfolio_variant_key(baseline) <= portfolio_variant_key(gcell));
            assert_eq!(stats.winner, "baseline");
            assert!(result.stats.gcell.is_none());
        }
    }

    #[test]
    fn portfolio_completed_baseline_survives_stop_or_cancel_before_next_variant() {
        let board = two_pin_board();
        let options = portfolio_variant_options(
            &[
                crate::portfolio::PortfolioVariant::Baseline,
                crate::portfolio::PortfolioVariant::Gcell,
            ],
            2,
        );
        let stop = Arc::new(AtomicBool::new(false));
        crate::portfolio::test_hooks::trigger_after_variant(0, Arc::clone(&stop));
        let snapshots = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&snapshots);
        let sink: super::RouteSnapshotSink = Arc::new(move |snapshot: &RouteSnapshot| {
            if let Ok(mut entries) = captured.lock() {
                entries.push((snapshot.routed, snapshot.traces.len(), snapshot.vias.len()));
            }
        });
        let control = RouteControl::unlimited()
            .with_stop(Some(Arc::clone(&stop)))
            .with_snapshot_sink(Some(sink));
        let stopped = route_board_with_control(&board, &options, &control);
        crate::portfolio::test_hooks::clear();
        assert_eq!(stopped.status, RouteStatus::Stopped);
        assert_eq!(stopped.stats.routed, 1);
        let stopped_stats = stopped
            .stats
            .portfolio
            .as_ref()
            .unwrap_or_else(|| panic!("portfolio stats"));
        assert_eq!(stopped_stats.variants_run, 1);
        assert_eq!(stopped_stats.winner, "baseline");
        assert!(stopped_stats.champion_completed);
        assert_eq!(stopped_stats.stop_reason.as_deref(), Some("stopped"));
        assert_eq!(stopped_stats.variants[0].status, "completed");
        let snapshot_entries = snapshots
            .lock()
            .map_or_else(|_| Vec::new(), |guard| guard.clone());
        assert_eq!(
            snapshot_entries,
            vec![(
                stopped.stats.routed,
                stopped.traces.len(),
                stopped.vias.len()
            )]
        );

        let cancel = Arc::new(AtomicBool::new(false));
        crate::portfolio::test_hooks::trigger_after_variant(0, Arc::clone(&cancel));
        let control = RouteControl::new(None, Some(Arc::clone(&cancel)), None);
        let cancelled = route_board_with_control(&board, &options, &control);
        crate::portfolio::test_hooks::clear();
        assert_eq!(cancelled.status, RouteStatus::Cancelled);
        assert_eq!(cancelled.stats.routed, 1);
        let cancelled_stats = cancelled
            .stats
            .portfolio
            .as_ref()
            .unwrap_or_else(|| panic!("portfolio stats"));
        assert_eq!(cancelled_stats.variants_run, 1);
        assert_eq!(cancelled_stats.winner, "baseline");
        assert!(cancelled_stats.champion_completed);
        assert_eq!(cancelled_stats.stop_reason.as_deref(), Some("cancelled"));
        assert_eq!(cancelled_stats.variants[0].status, "completed");
        assert_eq!(cancelled_stats.variants.len(), 1);
    }

    #[test]
    fn dense_bus_gate_disables_present_congestion_and_matches_flag_off() {
        let board = dense_bus_repair_board();
        let off = RouterOptions {
            map: crate::grid::MapOptions {
                gpu: false,
                pitch: Some(2_000),
                present_congestion: false,
                ..crate::grid::MapOptions::default()
            },
            optimizer: false,
            max_threads: 1,
            ..RouterOptions::default()
        };
        let on = RouterOptions {
            map: crate::grid::MapOptions {
                present_congestion: true,
                ..off.map.clone()
            },
            ..off.clone()
        };
        let without = route_board(&board, &off);
        let with = route_board(&board, &on);
        assert!(
            with.stats.present_congestion_gated,
            "crossing dense-bus boards must report the present-congestion gate"
        );
        assert!(!with.stats.present_congestion);
        assert_eq!(with.stats.present_congestion_history_cells, 0);
        assert_eq!(with.traces, without.traces);
        assert_eq!(with.vias, without.vias);
        assert_eq!(with.stats.routed, without.stats.routed);
        assert_eq!(with.stats.nodes, without.stats.nodes);
        assert_eq!(
            with.stats.negotiation_rounds,
            without.stats.negotiation_rounds
        );
    }

    #[test]
    fn portfolio_auto_skips_gcell_on_easy_board() {
        let board = two_pin_board();
        let mut options = portfolio_variant_options(
            &[
                crate::portfolio::PortfolioVariant::Baseline,
                crate::portfolio::PortfolioVariant::Gcell,
            ],
            2,
        );
        options.portfolio.auto = true;
        let result = route_board(&board, &options);
        let stats = result
            .stats
            .portfolio
            .as_ref()
            .unwrap_or_else(|| panic!("portfolio stats"));
        assert!(stats.auto_mode);
        assert_eq!(stats.variants_configured, 2);
        assert_eq!(stats.variants_run, 1);
        assert_eq!(stats.variants_skipped, 1);
        assert_eq!(stats.winner, "baseline");
        assert_eq!(stats.winner_index, 0);
        assert_eq!(stats.variants.len(), 1);
        assert_eq!(
            stats.auto_skip_reason.as_deref(),
            Some("small board with few connections")
        );
        assert_eq!(stats.stop_reason, None);
        assert!(stats.champion_completed);
        assert!(result.stats.gcell.is_none());
    }

    #[test]
    fn portfolio_auto_races_explicitly_enabled_gcell() {
        let board = two_pin_board();
        let mut options = portfolio_variant_options(
            &[
                crate::portfolio::PortfolioVariant::Baseline,
                crate::portfolio::PortfolioVariant::Gcell,
            ],
            2,
        );
        options.portfolio.auto = true;
        options.gcell.enabled = true;
        let result = route_board(&board, &options);
        let stats = result
            .stats
            .portfolio
            .as_ref()
            .unwrap_or_else(|| panic!("portfolio stats"));
        assert!(stats.auto_mode);
        assert_eq!(stats.variants_run, 2);
        assert_eq!(stats.variants_skipped, 0);
        assert_eq!(stats.auto_skip_reason, None);
    }
}
