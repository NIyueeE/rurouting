//! Sparse coarse G-Cell global planning with soft corridor guidance.
//!
//! This module is an opt-in increment for the roadmap's global planning
//! modules. When enabled it builds a coarse grid from the board bounding box,
//! estimates conservative per-layer track capacity from the initial fine
//! obstacle maps, maps each two-pin connection onto coarse terminal states,
//! and routes the connections on the coarse graph with deterministic
//! `PathFinder`-style present/history negotiation. Each connection receives a
//! soft corridor: a sparse bitset of coarse cells plus a one-cell dilation
//! ring.
//!
//! The detailed `Searcher` charges a finite per-coarse-cell-entry penalty when
//! it leaves the corridor. Passability, vias, DFM and DRC stay untouched, so
//! guidance is never a hard wall and cannot make a legal route impossible.
//! Everything here is single-threaded, integer-cost and ordered by explicit
//! keys (connection order, resource index, insertion sequence), so a plan is
//! deterministic for a fixed input and option set.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap};
use std::sync::Arc;

use crate::geom::{BBox, Point};
use crate::grid::{Grid, MapSet, ObstacleMap, board_bbox};
use crate::model::{Board, PinKey};
use crate::router::{DIRECTIONS, RouteControl};

/// Direction slots per coarse search state: eight grid directions plus the
/// no-previous-direction state used by sources and after a via.
const STATE_DIRS: usize = 9;
/// Index of the no-previous-direction slot.
const NO_DIR: usize = 8;
/// Upper bound for accumulated coarse history so costs stay bounded.
const HISTORY_CAP: u32 = 1_000_000;
/// Deterministic cap on coarse search states (data plus parent arrays).
const TARGET_STATE_CAP: usize = 8_000_000;
/// Layer bitmasks are `u64`, so at most 64 board layers are supported.
const MAX_LAYERS: usize = 64;
/// Lower clamp for the off-corridor coarse-cell entry penalty.
const MIN_OFF_PENALTY: i64 = 20;
/// Unsigned lower clamp for the off-corridor entry penalty.
const MIN_OFF_PENALTY_U32: u32 = 20;
/// Upper clamp for the off-corridor coarse-cell entry penalty.
const MAX_OFF_PENALTY: i64 = 2_000;

/// Options for the opt-in coarse G-Cell corridor planner.
#[derive(Debug, Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent G-Cell switches map directly to CLI and MCP options"
)]
pub struct GcellOptions {
    /// Enable coarse corridor guidance; disabled by default so the default
    /// router output is unchanged.
    pub enabled: bool,
    /// Explicit coarse pitch in micrometres; `None` selects the adaptive
    /// 0.5 mm / 1.0 mm rule.
    pub pitch_um: Option<f64>,
    /// Cell budget under which the adaptive rule keeps the 0.5 mm pitch.
    pub target_cells: usize,
    /// Hard per-layer coarse-cell cap.
    pub max_cells: usize,
    /// Maximum negotiation iterations (each iteration reroutes every mapped
    /// connection once in a fixed order).
    pub max_iterations: u32,
    /// Present-congestion cost per overflowing coarse demand unit.
    pub present_weight: u32,
    /// History cost added per overflowing coarse demand unit after an
    /// iteration.
    pub history_weight: u32,
    /// Coarse via transition cost.
    pub via_cost: u32,
    /// Coarse bend cost per direction change.
    pub bend_cost: u32,
    /// Corridor dilation radius in coarse cells; 0 disables the near ring.
    pub corridor_dilation: u32,
    /// Multiplier applied to the off-corridor entry penalty derived from the
    /// coarse-to-fine pitch ratio (default 0.5).
    pub off_penalty_factor: f64,
    /// Capacity scale in permille; 1000 keeps the estimated conservative
    /// capacity unchanged.
    pub capacity_scale_permille: u32,
    /// Maximum total coarse A* expansions across the whole plan.
    pub max_expansions: u64,
    /// Maximum coarse A* expansions for one connection search.
    pub max_expansions_per_connection: u64,
    /// Allow coarse guidance in last-mile repairs; off by default so repair
    /// stages behave exactly like the unguided router.
    pub repair_guidance: bool,
    /// Skip corridor guides for connections whose coarse path spans fewer
    /// than this many coarse cells; 0 guides every mapped connection.
    pub min_corridor_cells: u32,
    /// Ignore the layer mask when testing corridor membership, so a corridor
    /// guides plan-view topology without biasing the detailed layer choice.
    pub layer_agnostic: bool,
    /// Emit corridor guides for dense-bus and layer-biased links.
    pub guide_bus_links: bool,
    /// Number of negotiation rounds that apply coarse corridors; 0 applies
    /// them in every round.
    pub max_guided_rounds: u32,
    /// Skip planning on boards with a wide crossing dense bus (>= 8 crossing
    /// links), where the existing lane planner owns routing.
    pub gate_wide_bus: bool,
    /// Connection count below which the small-board gate may skip planning;
    /// 0 disables the gate.
    pub min_connections: u64,
    /// Fine-grid cell count below which the small-board gate may skip
    /// planning; 0 disables the gate.
    pub min_grid_cells: u64,
    /// Maximum coarse negotiation iterations that still emit guides; 0
    /// disables the cost gate.
    pub max_plan_iterations: u32,
}

impl Default for GcellOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            pitch_um: None,
            target_cells: 20_000,
            max_cells: 65_536,
            max_iterations: 4,
            present_weight: 60,
            history_weight: 40,
            via_cost: 20,
            bend_cost: 2,
            corridor_dilation: 1,
            off_penalty_factor: 0.5,
            capacity_scale_permille: 1000,
            max_expansions: 20_000_000,
            max_expansions_per_connection: 200_000,
            repair_guidance: false,
            min_corridor_cells: 0,
            layer_agnostic: false,
            guide_bus_links: true,
            max_guided_rounds: 0,
            gate_wide_bus: true,
            min_connections: DEFAULT_GCELL_MIN_CONNECTIONS,
            min_grid_cells: DEFAULT_GCELL_MIN_GRID_CELLS,
            max_plan_iterations: DEFAULT_GCELL_MAX_PLAN_ITERATIONS,
        }
    }
}

/// Summary and diagnostics of one coarse planning pass.
#[derive(Debug, Clone, Default)]
pub struct GcellStats {
    /// Why planning was skipped, when it was not attempted.
    pub skipped_reason: Option<String>,
    /// Coarse grid pitch in micrometres.
    pub pitch_um: f64,
    /// Coarse grid width in cells.
    pub width: usize,
    /// Coarse grid height in cells.
    pub height: usize,
    /// Coarse cells per layer.
    pub cells: usize,
    /// Board layers modeled by the coarse graph.
    pub layers: usize,
    /// Signal layers that may carry horizontal coarse moves.
    pub signal_layers: usize,
    /// Two-pin connections considered.
    pub connections: usize,
    /// Connections with disjoint coarse source and target state sets.
    pub mapped_connections: usize,
    /// Number of coarse terminal states mapped across all endpoints.
    pub terminal_states: usize,
    /// Negotiation iterations completed.
    pub iterations: u32,
    /// True when the best assignment had zero overflow and no unrouted
    /// mapped connection.
    pub converged: bool,
    /// Total coarse capacity overflow in the best assignment.
    pub total_overflow: u64,
    /// Number of overflowing coarse resources in the best assignment.
    pub overflow_resources: usize,
    /// Mapped connections left unrouted in the best assignment.
    pub unrouted_connections: usize,
    /// Connections that received a corridor guide.
    pub corridor_connections: usize,
    /// Connections skipped because their coarse path was shorter than
    /// `min_corridor_cells`.
    pub skipped_short_connections: usize,
    /// Dense-bus connections skipped because `guide_bus_links` is false.
    pub skipped_bus_connections: usize,
    /// Total near-ring entries emitted across all guides.
    pub near_cells: usize,
    /// True when a deterministic expansion cap stopped planning early.
    pub budget_exhausted: bool,
    /// Sum of base coarse path costs in the best assignment.
    pub base_cost: u64,
    /// Off-corridor per-entry penalty emitted in guides.
    pub off_penalty: u32,
    /// Near-ring per-entry penalty emitted in guides.
    pub near_penalty: u32,
    /// Smallest positive coarse capacity.
    pub min_capacity: u32,
    /// Largest coarse capacity.
    pub max_capacity: u32,
    /// Coarse resources with positive capacity.
    pub active_resources: usize,
}

/// Target of one two-pin connection on the coarse graph.
#[derive(Debug, Clone)]
pub(crate) enum GcellTarget {
    /// Connection ends at a pin whose coarse targets come from `pin_states`.
    Pin(PinKey),
    /// Connection ends on any plane of its net.
    Plane,
}

/// Lightweight connection view handed to the coarse planner by the router.
#[derive(Debug, Clone)]
pub(crate) struct GcellConnectionView {
    /// Net index.
    pub net: usize,
    /// Source pin.
    pub from: PinKey,
    /// Target pin or plane.
    pub to: GcellTarget,
    /// True for dense-bus and layer-biased links whose layer choice is owned
    /// by the existing dense-bus planner.
    pub bus: bool,
    /// True for links that cross a dense component bus.
    pub bus_crossing: bool,
}

/// Fine-grid to coarse-grid mapping shared by all guides of one plan.
#[derive(Debug)]
struct GcellMapping {
    width: usize,
    gcells: usize,
    /// Fine cell column to coarse column.
    gx_by_col: Vec<usize>,
    /// Fine cell row to coarse row.
    gy_by_row: Vec<usize>,
}

impl GcellMapping {
    fn cell_at(&self, column: usize, row: usize) -> usize {
        let gx = self.gx_by_col.get(column).copied().unwrap_or(0);
        let gy = self.gy_by_row.get(row).copied().unwrap_or(0);
        gy.saturating_mul(self.width).saturating_add(gx)
    }
}

/// Soft corridor guide for one connection, installed into the fine
/// `Searcher`.
#[derive(Debug)]
pub(crate) struct GcellGuide {
    mapping: Arc<GcellMapping>,
    /// Corridor cells sorted by cell index with a per-layer bitmask.
    corridor: Vec<(u32, u64)>,
    /// One-cell dilation ring sorted by cell index with per-layer bitmask.
    near: Vec<(u32, u64)>,
    off_penalty: u32,
    near_penalty: u32,
    layer_agnostic: bool,
}

impl GcellGuide {
    /// Number of coarse cells per layer.
    pub(crate) fn gcells(&self) -> usize {
        self.mapping.gcells
    }

    /// Coarse cell index of a fine cell column and row.
    pub(crate) fn coarse_cell(&self, column: usize, row: usize) -> usize {
        self.mapping.cell_at(column, row)
    }

    /// Sorted corridor cells and their layer masks.
    pub(crate) fn corridor(&self) -> &[(u32, u64)] {
        &self.corridor
    }

    /// Sorted near-ring cells and their layer masks.
    pub(crate) fn near(&self) -> &[(u32, u64)] {
        &self.near
    }

    /// Penalty for entering a coarse cell outside the near ring.
    pub(crate) fn off_penalty(&self) -> u32 {
        self.off_penalty
    }

    /// Penalty for entering a coarse cell in the near ring.
    pub(crate) fn near_penalty(&self) -> u32 {
        self.near_penalty
    }

    /// True when corridor membership ignores the coarse layer mask.
    pub(crate) fn layer_agnostic(&self) -> bool {
        self.layer_agnostic
    }
}

/// One coarse planning result: per-connection guides plus diagnostics.
pub(crate) struct GcellPlan {
    pub guides: Vec<Option<Arc<GcellGuide>>>,
    pub stats: GcellStats,
}

/// One planned coarse connection.
#[derive(Debug, Clone)]
struct MappedConnection {
    class: usize,
    demand: u32,
    sources: Vec<u32>,
    targets: Vec<u32>,
    target_box: CoarseBox,
}

/// Bounding box of a connection's coarse target cells.
#[derive(Debug, Clone, Copy)]
struct CoarseBox {
    min_x: usize,
    max_x: usize,
    min_y: usize,
    max_y: usize,
}

/// Result of mapping all connections onto the coarse graph.
struct MappedBoard {
    mapped: Vec<Option<MappedConnection>>,
    terminal_demand: Vec<u32>,
    terminal_states: usize,
    plannable: usize,
}

/// Demand units per class and the reference class used for capacity.
struct ClassPlan {
    reference: usize,
    reference_length: i64,
    demand_by_class: BTreeMap<usize, u32>,
}

/// Context shared by capacity estimation and terminal mapping.
struct MappingContext<'a> {
    board: &'a Board,
    maps: &'a MapSet,
    coarse: Grid,
    fine: Grid,
    mapping: &'a GcellMapping,
    layers: usize,
    gcells: usize,
    pin_states: &'a HashMap<PinKey, Vec<usize>>,
    planes_by_net: &'a HashMap<usize, Vec<usize>>,
    capacity_scale_permille: u32,
    reference: usize,
    reference_length: i64,
    demands: &'a BTreeMap<usize, u32>,
}

/// Context shared by negotiation and each coarse A* search.
struct SearchContext<'a> {
    coarse: Grid,
    layers: usize,
    gcells: usize,
    signal: &'a [bool],
    capacity: &'a [u32],
    options: &'a GcellOptions,
    via_adjacency: &'a BTreeMap<usize, Vec<Vec<usize>>>,
}

/// Reusable per-plan coarse A* state arrays.
struct CoarseSearch {
    gcells: usize,
    state_count: usize,
    data: Vec<u64>,
    parent: Vec<u32>,
    generation: u32,
}

/// One coarse path: ordered resources, unique resources and base cost.
#[derive(Debug, Clone)]
struct CoarsePath {
    /// `layer * gcells + cell` in path order (including via cells on both
    /// layers).
    resources: Vec<u32>,
    /// Sorted unique resources used for occupancy accounting.
    unique: Vec<u32>,
    /// Step, bend and via cost without congestion penalties.
    base_cost: u64,
}

/// Deterministic expansion budget shared across all searches of a plan.
struct ExpansionBudget {
    remaining: u64,
    exhausted: bool,
}

/// Best assignment snapshot kept across negotiation iterations.
struct Assignment {
    paths: Vec<Option<CoarsePath>>,
    total_overflow: u64,
    overflow_resources: usize,
    unrouted: usize,
    base_cost: u64,
    iteration: u32,
}

/// Output of the negotiation loop before corridor construction.
struct NegotiationOutcome {
    paths: Vec<Option<CoarsePath>>,
    total_overflow: u64,
    overflow_resources: usize,
    unrouted: usize,
    base_cost: u64,
    iterations: u32,
    converged: bool,
    budget_exhausted: bool,
}

type CoarseHeap = BinaryHeap<Reverse<(u64, u64, u64, u32)>>;

/// Default small-board gate: connections below this count and a fine grid
/// below [`DEFAULT_GCELL_MIN_GRID_CELLS`] skip coarse guidance. Easy boards
/// are routed faster and more predictably without corridors; large boards
/// with few connections (for example a sparse but hard board) still plan.
pub(crate) const DEFAULT_GCELL_MIN_CONNECTIONS: u64 = 24;
/// Default small-board gate fine-grid cell threshold.
pub(crate) const DEFAULT_GCELL_MIN_GRID_CELLS: u64 = 3_000_000;
/// Default cost gate: guides are dropped when coarse negotiation needs more
/// iterations than this or does not converge.
pub(crate) const DEFAULT_GCELL_MAX_PLAN_ITERATIONS: u32 = 2;

/// Returns why the structural G-Cell gates skip a board, if any.
///
/// `fine_cells` is the fine obstacle-map grid area, `connections` the routed
/// connection count and `bus_crossing_links` the number of links crossing a
/// dense component bus. The portfolio auto policy calls this same predicate
/// so structural safety decisions have one source of truth.
#[must_use]
pub(crate) fn gate_reason(
    fine_cells: u64,
    connections: usize,
    bus_crossing_links: usize,
    options: &GcellOptions,
) -> Option<&'static str> {
    if options.gate_wide_bus && bus_crossing_links >= crate::router::WIDE_CROSSING_BUS_LINKS {
        return Some("wide crossing dense bus");
    }
    let connections = u64::try_from(connections).unwrap_or(u64::MAX);
    if connections < options.min_connections && fine_cells < options.min_grid_cells {
        return Some("small board with few connections");
    }
    None
}

/// Returns why the post-negotiation cost gate drops a plan, if any.
///
/// Slow or unconverged coarse negotiation is a signal that corridors are
/// fighting existing congestion and would push extra passes into the detailed
/// router; dropping the guides keeps that route baseline-identical.
#[must_use]
pub(crate) fn cost_gate_reason(
    iterations: u32,
    converged: bool,
    budget_exhausted: bool,
    options: &GcellOptions,
) -> Option<&'static str> {
    if options.max_plan_iterations == 0 {
        return None;
    }
    if budget_exhausted {
        return Some("coarse expansion budget exhausted");
    }
    if !converged {
        return Some("coarse plan did not converge");
    }
    if iterations > options.max_plan_iterations {
        return Some("coarse plan needed more iterations than the gate allows");
    }
    None
}

/// Plans soft coarse corridors for all connections of one routing attempt.
///
/// The planner never fails the routing attempt: when the coarse grid cannot be
/// built, or a connection cannot be mapped or routed on the coarse graph, its
/// guide is simply `None` and the detailed router searches unguided.
#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "the planner needs the board, initial maps, connections, pin states, order, options and control"
)]
pub(crate) fn plan_gcell(
    board: &Board,
    maps: &MapSet,
    connections: &[GcellConnectionView],
    pin_states: &HashMap<PinKey, Vec<usize>>,
    planes_by_net: &HashMap<usize, Vec<usize>>,
    order: &[usize],
    options: &GcellOptions,
    control: &RouteControl,
) -> GcellPlan {
    let mut stats = GcellStats {
        connections: connections.len(),
        ..GcellStats::default()
    };
    let guides = vec![None; connections.len()];
    if !options.enabled {
        stats.skipped_reason = Some("disabled".to_string());
        return GcellPlan { guides, stats };
    }
    if control.check_stop().is_some() {
        stats.skipped_reason = Some("route stopped before coarse planning".to_string());
        return GcellPlan { guides, stats };
    }
    let fine = maps.grid;
    let fine_cells = u64::try_from(fine.cells()).unwrap_or(u64::MAX);
    let bus_crossing_links = connections
        .iter()
        .filter(|connection| connection.bus_crossing)
        .count();
    if let Some(reason) = gate_reason(fine_cells, connections.len(), bus_crossing_links, options) {
        stats.skipped_reason = Some(reason.to_string());
        return GcellPlan { guides, stats };
    }
    let Some(class_plan) = class_plan(board, connections, fine.pitch.max(1)) else {
        stats.skipped_reason = Some("no connections".to_string());
        return GcellPlan { guides, stats };
    };
    let Some(pitch) = coarse_pitch(board, options, class_plan.reference_length) else {
        stats.skipped_reason = Some("coarse pitch unavailable".to_string());
        return GcellPlan { guides, stats };
    };
    let coarse = coarse_grid(board_bbox(board), pitch);
    let cells = coarse.cells();
    stats.width = coarse.width;
    stats.height = coarse.height;
    stats.cells = cells;
    let units_per_micrometre = board.resolution.units_per_micrometer();
    stats.pitch_um = if units_per_micrometre > 0.0 && units_per_micrometre.is_finite() {
        f64_from_i64(pitch) / units_per_micrometre
    } else {
        0.0
    };
    if cells == 0 || cells > options.max_cells.max(1) {
        stats.skipped_reason = Some("coarse grid exceeds cell cap".to_string());
        return GcellPlan { guides, stats };
    }
    let layers = board.layers.len();
    let signal: Vec<bool> = board.layers.iter().map(|layer| layer.signal).collect();
    let signal_layers = signal.iter().filter(|value| **value).count();
    stats.layers = layers;
    stats.signal_layers = signal_layers;
    if layers == 0 || layers > MAX_LAYERS {
        stats.skipped_reason = Some("unsupported layer count".to_string());
        return GcellPlan { guides, stats };
    }
    if signal_layers == 0 {
        stats.skipped_reason = Some("no signal layers".to_string());
        return GcellPlan { guides, stats };
    }
    if layers.saturating_mul(STATE_DIRS).saturating_mul(cells) > TARGET_STATE_CAP {
        stats.skipped_reason = Some("coarse state space too large".to_string());
        return GcellPlan { guides, stats };
    }
    let mapping = Arc::new(build_mapping(coarse, fine));
    let context = MappingContext {
        board,
        maps,
        coarse,
        fine,
        mapping: &mapping,
        layers,
        gcells: cells,
        pin_states,
        planes_by_net,
        capacity_scale_permille: options.capacity_scale_permille.max(1),
        reference: class_plan.reference,
        reference_length: class_plan.reference_length,
        demands: &class_plan.demand_by_class,
    };
    let mut capacity = estimate_capacity(&context);
    let mapped_board = map_board(&context, connections);
    for (slot, &demand) in capacity.iter_mut().zip(mapped_board.terminal_demand.iter()) {
        if demand > *slot {
            *slot = demand;
        }
    }
    let (min_capacity, max_capacity, active_resources) = capacity_summary(&capacity);
    stats.min_capacity = min_capacity;
    stats.max_capacity = max_capacity;
    stats.active_resources = active_resources;
    stats.mapped_connections = mapped_board.plannable;
    stats.terminal_states = mapped_board.terminal_states;
    if mapped_board.plannable == 0 {
        stats.skipped_reason = Some("no plannable connections".to_string());
        return GcellPlan { guides, stats };
    }
    let via_adjacency = build_via_adjacency(board, layers, &class_plan.demand_by_class);
    let search_context = SearchContext {
        coarse,
        layers,
        gcells: cells,
        signal: &signal,
        capacity: &capacity,
        options,
        via_adjacency: &via_adjacency,
    };
    let outcome = negotiate(&search_context, &mapped_board.mapped, order, control);
    if let Some(reason) = cost_gate_reason(
        outcome.iterations,
        outcome.converged,
        outcome.budget_exhausted,
        options,
    ) {
        stats.iterations = outcome.iterations;
        stats.converged = outcome.converged;
        stats.total_overflow = outcome.total_overflow;
        stats.overflow_resources = outcome.overflow_resources;
        stats.unrouted_connections = outcome.unrouted;
        stats.budget_exhausted = outcome.budget_exhausted;
        stats.base_cost = outcome.base_cost;
        stats.skipped_reason = Some(reason.to_string());
        return GcellPlan { guides, stats };
    }
    let (off_penalty, near_penalty) =
        entry_penalties(pitch, fine.pitch.max(1), options.off_penalty_factor);
    let guide_build = build_guides(
        coarse,
        &mapping,
        &outcome.paths,
        connections,
        options,
        off_penalty,
        near_penalty,
    );
    stats.iterations = outcome.iterations;
    stats.converged = outcome.converged;
    stats.total_overflow = outcome.total_overflow;
    stats.overflow_resources = outcome.overflow_resources;
    stats.unrouted_connections = outcome.unrouted;
    stats.corridor_connections = guide_build.corridor_connections;
    stats.near_cells = guide_build.near_cells;
    stats.skipped_short_connections = guide_build.skipped_short;
    stats.skipped_bus_connections = guide_build.skipped_bus;
    stats.budget_exhausted = outcome.budget_exhausted;
    stats.base_cost = outcome.base_cost;
    stats.off_penalty = off_penalty;
    stats.near_penalty = near_penalty;
    GcellPlan {
        guides: guide_build.guides,
        stats,
    }
}

/// Selects the coarse pitch in board units.
fn coarse_pitch(board: &Board, options: &GcellOptions, reference_length: i64) -> Option<i64> {
    let units_per_micrometre = board.resolution.units_per_micrometer();
    if !units_per_micrometre.is_finite() || units_per_micrometre <= 0.0 {
        return None;
    }
    if let Some(pitch_um) = options.pitch_um {
        if !pitch_um.is_finite() || pitch_um <= 0.0 {
            return None;
        }
        return Some(round_to_i64(pitch_um * units_per_micrometre).max(1));
    }
    let bbox = board_bbox(board);
    let target = options.target_cells.max(1);
    let max_cells = options.max_cells.max(1);
    let reference_length = reference_length.max(1);
    let mut pitch = round_to_i64(500.0 * units_per_micrometre).max(1);
    let mut grid = coarse_grid(bbox, pitch);
    // Keep the adaptive coarse pitch at or above the reference track pitch so
    // a fully free coarse cell carries at least one reference lane under the
    // area-based capacity floor (`G / L >= 1`); otherwise wide-class boards
    // would have zero coarse capacity in every interior cell.
    if grid.cells() > target || pitch < reference_length {
        pitch = round_to_i64(1_000.0 * units_per_micrometre).max(1);
        grid = coarse_grid(bbox, pitch);
    }
    let mut guard = 0_u32;
    while (grid.cells() > max_cells || pitch < reference_length) && guard < 32 {
        guard += 1;
        pitch = round_to_i64(f64_from_i64(pitch) * 1.5).max(pitch.saturating_add(1));
        grid = coarse_grid(bbox, pitch);
    }
    (grid.cells() <= max_cells).then_some(pitch)
}

/// Builds a coarse grid covering the board bounding box with no extra margin.
fn coarse_grid(bbox: BBox, pitch: i64) -> Grid {
    let pitch = pitch.max(1);
    let origin = Point::new(
        bbox.min.x.div_euclid(pitch).saturating_mul(pitch),
        bbox.min.y.div_euclid(pitch).saturating_mul(pitch),
    );
    let width = usize::try_from((bbox.max.x - origin.x).div_euclid(pitch).saturating_add(1))
        .unwrap_or(1)
        .max(1);
    let height = usize::try_from((bbox.max.y - origin.y).div_euclid(pitch).saturating_add(1))
        .unwrap_or(1)
        .max(1);
    Grid {
        origin,
        pitch,
        width,
        height,
    }
}

/// Precomputes fine-column and fine-row to coarse-cell mappings.
fn build_mapping(coarse: Grid, fine: Grid) -> GcellMapping {
    let gcells = coarse.cells();
    let max_col = i64::try_from(coarse.width.saturating_sub(1)).unwrap_or(0);
    let max_row = i64::try_from(coarse.height.saturating_sub(1)).unwrap_or(0);
    let gx_by_col: Vec<usize> = (0..fine.width)
        .map(|column| {
            let offset = fine.origin.x
                + i64::try_from(column)
                    .unwrap_or(0)
                    .saturating_mul(fine.pitch)
                + fine.pitch / 2
                - coarse.origin.x;
            let gx = offset.div_euclid(coarse.pitch).clamp(0, max_col);
            usize::try_from(gx).unwrap_or(0)
        })
        .collect();
    let gy_by_row: Vec<usize> = (0..fine.height)
        .map(|row| {
            let offset = fine.origin.y
                + i64::try_from(row).unwrap_or(0).saturating_mul(fine.pitch)
                + fine.pitch / 2
                - coarse.origin.y;
            let gy = offset.div_euclid(coarse.pitch).clamp(0, max_row);
            usize::try_from(gy).unwrap_or(0)
        })
        .collect();
    GcellMapping {
        width: coarse.width,
        gcells,
        gx_by_col,
        gy_by_row,
    }
}

/// Picks the reference class and per-class demand units.
fn class_plan(
    board: &Board,
    connections: &[GcellConnectionView],
    fine_pitch: i64,
) -> Option<ClassPlan> {
    let mut lengths: BTreeMap<usize, i64> = BTreeMap::new();
    for connection in connections {
        let class = board.nets.get(connection.net).map_or(0, |net| net.class);
        lengths.entry(class).or_insert_with(|| {
            let width = board.class_width(class).max(1);
            let clearance = board.clearance(class, class).max(0);
            width
                .saturating_add(clearance)
                .saturating_add(fine_pitch.max(1))
        });
    }
    let max_length = lengths.values().copied().max()?;
    // Increment 1 uses the widest active class as the conservative reference
    // and charges every connection one demand unit. Mixed-width demand
    // weighting (`ceil(L_k / L_ref)`) needs per-class capacity validation and
    // is deferred to a later increment.
    let reference_length = max_length;
    let reference = lengths
        .iter()
        .find(|(_, length)| **length == reference_length)
        .map(|(class, _)| *class)?;
    let reference_length = reference_length.max(1);
    let demand_by_class = lengths
        .iter()
        .map(|(class, length)| {
            let units =
                length.saturating_add(reference_length).saturating_sub(1) / reference_length;
            (*class, u32::try_from(units.max(1)).unwrap_or(u32::MAX))
        })
        .collect();
    Some(ClassPlan {
        reference,
        reference_length,
        demand_by_class,
    })
}

/// Estimates conservative coarse capacity from the reference class map.
fn estimate_capacity(context: &MappingContext<'_>) -> Vec<u32> {
    let gcells = context.gcells;
    let layers = context.layers;
    let fine = context.fine;
    let fine_cells = fine.cells();
    let mut capacity = vec![0_u32; layers.saturating_mul(gcells)];
    let reference_map = context.maps.for_class(context.reference);
    let scale = i128::from(context.capacity_scale_permille.max(1));
    let denominator = i128::from(context.coarse.pitch.max(1))
        .saturating_mul(i128::from(context.reference_length.max(1)))
        .saturating_mul(1000);
    let mut free_cells = vec![0_u32; gcells];
    for (layer, signal) in context.board.layers.iter().enumerate() {
        if !signal.signal {
            continue;
        }
        free_cells.fill(0);
        let base = layer.saturating_mul(fine_cells);
        for row in 0..fine.height {
            let gy = context.mapping.gy_by_row.get(row).copied().unwrap_or(0);
            let row_base = base.saturating_add(row.saturating_mul(fine.width));
            for column in 0..fine.width {
                let blocked = reference_map
                    .blocked
                    .get(row_base.saturating_add(column))
                    .copied()
                    .unwrap_or(1);
                if blocked != 0 {
                    continue;
                }
                let gx = context.mapping.gx_by_col.get(column).copied().unwrap_or(0);
                let gcell = gy.saturating_mul(context.mapping.width).saturating_add(gx);
                if let Some(slot) = free_cells.get_mut(gcell) {
                    *slot = slot.saturating_add(1);
                }
            }
        }
        let layer_base = layer.saturating_mul(gcells);
        for (gcell, &free) in free_cells.iter().enumerate() {
            if free == 0 {
                continue;
            }
            let numerator = i128::from(free)
                .saturating_mul(i128::from(fine.pitch.max(1)))
                .saturating_mul(i128::from(fine.pitch.max(1)))
                .saturating_mul(scale);
            // Any coarse cell with a free fine cell carries at least one
            // reference lane: the area floor alone zeroes out every cell when
            // a partially blocked cell (or a track pitch wider than the coarse
            // pitch) leaves a passable sliver, which would disconnect the
            // coarse graph. Higher capacities still follow the conservative
            // area floor.
            let value = (numerator / denominator.max(1)).max(1);
            let capped = value.clamp(0, i128::from(u32::MAX));
            if let Some(slot) = capacity.get_mut(layer_base.saturating_add(gcell)) {
                *slot = u32::try_from(capped).unwrap_or(u32::MAX);
            }
        }
    }
    capacity
}

/// Maps all connection endpoints onto coarse terminal state sets.
fn map_board(context: &MappingContext<'_>, connections: &[GcellConnectionView]) -> MappedBoard {
    let gcells = context.gcells;
    let node_count = context.layers.saturating_mul(gcells);
    let mut mapped: Vec<Option<MappedConnection>> = vec![None; connections.len()];
    let mut terminal_demand = vec![0_u32; node_count];
    let mut terminal_states = 0_usize;
    let mut plannable = 0_usize;
    for (index, view) in connections.iter().enumerate() {
        let class = context.board.nets.get(view.net).map_or(0, |net| net.class);
        let demand = context.demands.get(&class).copied().unwrap_or(1);
        let map = context.maps.for_class(class);
        let empty: &[usize] = &[];
        let source_fine = context
            .pin_states
            .get(&view.from)
            .map_or(empty, Vec::as_slice);
        let sources = coarse_pin_states(context, map, view.net, source_fine);
        let targets = match &view.to {
            GcellTarget::Pin(pin) => {
                let target_fine = context.pin_states.get(pin).map_or(empty, Vec::as_slice);
                coarse_pin_states(context, map, view.net, target_fine)
            }
            GcellTarget::Plane => coarse_plane_states(context, view.net),
        };
        for &state in sources.iter().chain(targets.iter()) {
            if let Some(slot) = terminal_demand.get_mut(usize::try_from(state).unwrap_or(0)) {
                *slot = slot.saturating_add(demand);
            }
            terminal_states = terminal_states.saturating_add(1);
        }
        if sources.is_empty() || targets.is_empty() {
            continue;
        }
        let overlaps = sources
            .iter()
            .any(|state| targets.binary_search(state).is_ok());
        if overlaps {
            continue;
        }
        let Some(target_box) = CoarseBox::from_resources(&targets, gcells, context.coarse.width)
        else {
            continue;
        };
        mapped[index] = Some(MappedConnection {
            class,
            demand,
            sources,
            targets,
            target_box,
        });
        plannable = plannable.saturating_add(1);
    }
    MappedBoard {
        mapped,
        terminal_demand,
        terminal_states,
        plannable,
    }
}

/// Maps passable fine pin states to sorted coarse terminal resources.
fn coarse_pin_states(
    context: &MappingContext<'_>,
    map: &ObstacleMap,
    net: usize,
    states: &[usize],
) -> Vec<u32> {
    let fine_cells = context.fine.cells();
    let gcells = context.gcells;
    let mut result = Vec::new();
    for &state in states {
        let layer = state / fine_cells;
        let cell = state % fine_cells;
        if layer >= context.layers || !map.trace_passable(layer, cell, net) {
            continue;
        }
        let (column, row) = context.fine.cell_xy(cell);
        let gcell = context.mapping.cell_at(column, row);
        result.push(resource_index(layer, gcell, gcells));
    }
    result.sort_unstable();
    result.dedup();
    result
}

/// Maps a plane target to sorted coarse terminal resources on its layer.
fn coarse_plane_states(context: &MappingContext<'_>, net: usize) -> Vec<u32> {
    let gcells = context.gcells;
    let coarse = context.coarse;
    let mut result = Vec::new();
    let planes = context
        .planes_by_net
        .get(&net)
        .map_or(&[][..], Vec::as_slice);
    for &plane_index in planes {
        let Some(plane) = context.board.planes.get(plane_index) else {
            continue;
        };
        if plane.layer >= context.layers {
            continue;
        }
        let Some((x0, x1, y0, y1)) = coarse.bbox_cells(plane.shape.bbox()) else {
            continue;
        };
        let mut inside = Vec::new();
        for y in y0..=y1 {
            for x in x0..=x1 {
                let cell = y.saturating_mul(coarse.width).saturating_add(x);
                if plane.shape.contains_point(coarse.center(cell)) {
                    inside.push(resource_index(plane.layer, cell, gcells));
                }
            }
        }
        if inside.is_empty() {
            for y in y0..=y1 {
                for x in x0..=x1 {
                    let cell = y.saturating_mul(coarse.width).saturating_add(x);
                    inside.push(resource_index(plane.layer, cell, gcells));
                }
            }
        }
        result.extend(inside);
    }
    result.sort_unstable();
    result.dedup();
    result
}

/// Builds per-layer via adjacency matching `selected_via` for each class.
fn build_via_adjacency(
    board: &Board,
    layers: usize,
    demands: &BTreeMap<usize, u32>,
) -> BTreeMap<usize, Vec<Vec<usize>>> {
    let mut result = BTreeMap::new();
    for &class in demands.keys() {
        let mut adjacency = vec![Vec::new(); layers];
        for first in 0..layers {
            for second in 0..layers {
                if first == second || !class_via_spans(board, class, first, second) {
                    continue;
                }
                if let Some(list) = adjacency.get_mut(first) {
                    list.push(second);
                }
            }
        }
        result.insert(class, adjacency);
    }
    result
}

/// Mirrors `selected_via`: a class with a chosen via only uses that padstack.
fn class_via_spans(board: &Board, class: usize, first: usize, second: usize) -> bool {
    if let Some(definition) = board.classes.get(class).and_then(|entry| entry.use_via) {
        return board
            .vias
            .get(definition)
            .is_some_and(|via| via.spans(first, second));
    }
    !board.vias_between(first, second).is_empty()
}

/// Runs deterministic PathFinder-style negotiation over the coarse graph.
#[expect(
    clippy::too_many_lines,
    reason = "the negotiation loop keeps occupancy, history and best-snapshot handling in one place"
)]
fn negotiate(
    context: &SearchContext<'_>,
    mapped: &[Option<MappedConnection>],
    order: &[usize],
    control: &RouteControl,
) -> NegotiationOutcome {
    let node_count = context.layers.saturating_mul(context.gcells);
    let mut occupancy = vec![0_u32; node_count];
    let mut history = vec![0_u32; node_count];
    let mut paths: Vec<Option<CoarsePath>> = vec![None; mapped.len()];
    let mut best: Option<Assignment> = None;
    let mut budget = ExpansionBudget {
        remaining: context.options.max_expansions,
        exhausted: false,
    };
    let mut iterations = 0_u32;
    let mut converged = false;
    let mut search = CoarseSearch::new(context.layers, context.gcells);
    let route_order = route_order(mapped, order);
    let max_iterations = context.options.max_iterations.max(1);
    for iteration in 0..max_iterations {
        if control.check_stop().is_some() {
            break;
        }
        let mut aborted = false;
        for &index in &route_order {
            let Some(connection) = mapped.get(index).and_then(Option::as_ref) else {
                continue;
            };
            let demand = connection.demand;
            if let Some(previous) = paths.get_mut(index).and_then(Option::take) {
                remove_demand(&mut occupancy, &previous, demand);
            }
            let adjacency = context
                .via_adjacency
                .get(&connection.class)
                .map_or(&[][..], Vec::as_slice);
            let path = coarse_astar(
                &mut search,
                context,
                connection,
                adjacency,
                &occupancy,
                &history,
                &mut budget,
            );
            if budget.exhausted {
                aborted = true;
                break;
            }
            if let Some(path) = path {
                add_demand(&mut occupancy, &path, demand);
                if let Some(slot) = paths.get_mut(index) {
                    *slot = Some(path);
                }
            }
        }
        if aborted {
            break;
        }
        iterations = iteration.saturating_add(1);
        let mut total_overflow = 0_u64;
        let mut overflow_resources = 0_usize;
        for (&used, &capacity) in occupancy.iter().zip(context.capacity.iter()) {
            let overflow = used.saturating_sub(capacity);
            if overflow > 0 {
                overflow_resources = overflow_resources.saturating_add(1);
                total_overflow = total_overflow.saturating_add(u64::from(overflow));
            }
        }
        let unrouted = route_order
            .iter()
            .filter(|&&index| paths.get(index).is_none_or(Option::is_none))
            .count();
        let base_cost = paths
            .iter()
            .flatten()
            .map(|path| path.base_cost)
            .fold(0_u64, u64::saturating_add);
        let candidate = Assignment {
            paths: paths.clone(),
            total_overflow,
            overflow_resources,
            unrouted,
            base_cost,
            iteration,
        };
        let better = best.as_ref().is_none_or(|current| {
            (
                candidate.total_overflow,
                candidate.unrouted,
                candidate.base_cost,
                candidate.iteration,
            ) < (
                current.total_overflow,
                current.unrouted,
                current.base_cost,
                current.iteration,
            )
        });
        if better {
            best = Some(candidate);
        }
        if total_overflow == 0 && unrouted == 0 {
            converged = true;
            break;
        }
        update_history(
            &mut history,
            &occupancy,
            context.capacity,
            context.options.history_weight,
        );
    }
    let best = best.unwrap_or_else(|| Assignment {
        paths: vec![None; mapped.len()],
        total_overflow: 0,
        overflow_resources: 0,
        unrouted: route_order.len(),
        base_cost: 0,
        iteration: 0,
    });
    NegotiationOutcome {
        paths: best.paths,
        total_overflow: best.total_overflow,
        overflow_resources: best.overflow_resources,
        unrouted: best.unrouted,
        base_cost: best.base_cost,
        iterations,
        converged,
        budget_exhausted: budget.exhausted,
    }
}

/// Builds the deterministic connection order for coarse negotiation.
fn route_order(mapped: &[Option<MappedConnection>], order: &[usize]) -> Vec<usize> {
    let mut included = vec![false; mapped.len()];
    let mut result = Vec::new();
    for &index in order {
        if let Some(slot) = included.get_mut(index)
            && !*slot
            && mapped.get(index).is_some_and(Option::is_some)
        {
            *slot = true;
            result.push(index);
        }
    }
    for (index, connection) in mapped.iter().enumerate() {
        if connection.is_some() && !included.get(index).copied().unwrap_or(true) {
            result.push(index);
        }
    }
    result
}

/// Adds one connection's demand to its coarse resources.
fn add_demand(occupancy: &mut [u32], path: &CoarsePath, demand: u32) {
    for &resource in &path.unique {
        if let Some(slot) = occupancy.get_mut(usize::try_from(resource).unwrap_or(0)) {
            *slot = slot.saturating_add(demand);
        }
    }
}

/// Removes one connection's demand from its previous coarse resources.
fn remove_demand(occupancy: &mut [u32], path: &CoarsePath, demand: u32) {
    for &resource in &path.unique {
        if let Some(slot) = occupancy.get_mut(usize::try_from(resource).unwrap_or(0)) {
            *slot = slot.saturating_sub(demand);
        }
    }
}

/// Accumulates history on overflowing coarse resources.
fn update_history(history: &mut [u32], occupancy: &[u32], capacity: &[u32], weight: u32) {
    for ((&used, &cap), slot) in occupancy
        .iter()
        .zip(capacity.iter())
        .zip(history.iter_mut())
    {
        let overflow = used.saturating_sub(cap);
        if overflow == 0 {
            continue;
        }
        let add = u64::from(weight).saturating_mul(u64::from(overflow));
        let next = u64::from(*slot)
            .saturating_add(add)
            .min(u64::from(HISTORY_CAP));
        *slot = u32::try_from(next).unwrap_or(HISTORY_CAP);
    }
}

/// Returns min positive capacity, max capacity and active resource count.
fn capacity_summary(capacity: &[u32]) -> (u32, u32, usize) {
    let mut minimum = u32::MAX;
    let mut maximum = 0_u32;
    let mut active = 0_usize;
    for &value in capacity {
        if value == 0 {
            continue;
        }
        minimum = minimum.min(value);
        maximum = maximum.max(value);
        active = active.saturating_add(1);
    }
    if active == 0 {
        minimum = 0;
    }
    (minimum, maximum, active)
}

/// Derives the off-corridor and near-ring per-entry penalties.
fn entry_penalties(coarse_pitch: i64, fine_pitch: i64, factor: f64) -> (u32, u32) {
    let factor = if factor.is_finite() && factor >= 0.0 {
        factor
    } else {
        1.0
    };
    let raw = 10.0 * factor * f64_from_i64(coarse_pitch.max(1)) / f64_from_i64(fine_pitch.max(1));
    let clamped = round_to_i64(raw).clamp(MIN_OFF_PENALTY, MAX_OFF_PENALTY);
    let off_penalty = u32::try_from(clamped).unwrap_or(MIN_OFF_PENALTY_U32);
    (off_penalty, off_penalty / 2)
}

impl CoarseBox {
    fn from_resources(resources: &[u32], gcells: usize, width: usize) -> Option<Self> {
        let first = *resources.first()?;
        let (x, y) = resource_cell(first, gcells, width);
        let mut target = Self {
            min_x: x,
            max_x: x,
            min_y: y,
            max_y: y,
        };
        for &resource in resources.iter().skip(1) {
            let (x, y) = resource_cell(resource, gcells, width);
            target.min_x = target.min_x.min(x);
            target.max_x = target.max_x.max(x);
            target.min_y = target.min_y.min(y);
            target.max_y = target.max_y.max(y);
        }
        Some(target)
    }
}

/// Converts a layer and coarse cell index to a coarse resource index.
fn resource_index(layer: usize, gcell: usize, gcells: usize) -> u32 {
    u32::try_from(layer.saturating_mul(gcells).saturating_add(gcell)).unwrap_or(u32::MAX)
}

/// Returns the coarse cell coordinates of a resource index.
fn resource_cell(resource: u32, gcells: usize, width: usize) -> (usize, usize) {
    let index = usize::try_from(resource).unwrap_or(0);
    let cell = if gcells == 0 { 0 } else { index % gcells };
    let safe_width = width.max(1);
    (cell % safe_width, cell / safe_width)
}

/// Result of turning coarse paths into per-connection guides.
struct GuideBuild {
    guides: Vec<Option<Arc<GcellGuide>>>,
    corridor_connections: usize,
    near_cells: usize,
    skipped_short: usize,
    skipped_bus: usize,
}

/// Builds one corridor guide per connected coarse path.
fn build_guides(
    coarse: Grid,
    mapping: &Arc<GcellMapping>,
    paths: &[Option<CoarsePath>],
    connections: &[GcellConnectionView],
    options: &GcellOptions,
    off_penalty: u32,
    near_penalty: u32,
) -> GuideBuild {
    let gcells = coarse.cells();
    let gcells_u32 = u32::try_from(gcells).unwrap_or(1).max(1);
    let width = coarse.width.max(1);
    let height = coarse.height.max(1);
    let radius = usize::try_from(options.corridor_dilation)
        .unwrap_or(usize::MAX)
        .min(16);
    let min_cells = usize::try_from(options.min_corridor_cells).unwrap_or(0);
    let mut guides: Vec<Option<Arc<GcellGuide>>> = vec![None; paths.len()];
    let mut corridor_connections = 0_usize;
    let mut near_total = 0_usize;
    let mut skipped_short = 0_usize;
    let mut skipped_bus = 0_usize;
    for (index, path) in paths.iter().enumerate() {
        let Some(path) = path else {
            continue;
        };
        if !options.guide_bus_links
            && connections
                .get(index)
                .is_some_and(|connection| connection.bus)
        {
            skipped_bus = skipped_bus.saturating_add(1);
            continue;
        }
        let mut corridor_map: BTreeMap<u32, u64> = BTreeMap::new();
        for &resource in &path.resources {
            let cell = resource % gcells_u32;
            let layer = resource / gcells_u32;
            let Some(bit) = 1_u64.checked_shl(layer) else {
                continue;
            };
            let entry = corridor_map.entry(cell).or_insert(0);
            *entry |= bit;
        }
        if corridor_map.is_empty() {
            continue;
        }
        if corridor_map.len() < min_cells {
            skipped_short = skipped_short.saturating_add(1);
            continue;
        }
        let mut near_map: BTreeMap<u32, u64> = BTreeMap::new();
        if radius > 0 {
            for (&cell, &mask) in &corridor_map {
                let (x, y) = resource_cell(cell, gcells, width);
                let x0 = x.saturating_sub(radius);
                let x1 = x.saturating_add(radius).min(width.saturating_sub(1));
                let y0 = y.saturating_sub(radius);
                let y1 = y.saturating_add(radius).min(height.saturating_sub(1));
                for ny in y0..=y1 {
                    for nx in x0..=x1 {
                        if nx == x && ny == y {
                            continue;
                        }
                        let neighbor =
                            u32::try_from(ny.saturating_mul(width).saturating_add(nx)).unwrap_or(0);
                        let entry = near_map.entry(neighbor).or_insert(0);
                        *entry |= mask;
                    }
                }
            }
        }
        let corridor: Vec<(u32, u64)> = corridor_map.into_iter().collect();
        let near: Vec<(u32, u64)> = near_map.into_iter().collect();
        near_total = near_total.saturating_add(near.len());
        corridor_connections = corridor_connections.saturating_add(1);
        if let Some(slot) = guides.get_mut(index) {
            *slot = Some(Arc::new(GcellGuide {
                mapping: Arc::clone(mapping),
                corridor,
                near,
                off_penalty,
                near_penalty,
                layer_agnostic: options.layer_agnostic,
            }));
        }
    }
    GuideBuild {
        guides,
        corridor_connections,
        near_cells: near_total,
        skipped_short,
        skipped_bus,
    }
}

impl CoarseSearch {
    fn new(layers: usize, gcells: usize) -> Self {
        let state_count = layers.saturating_mul(STATE_DIRS).saturating_mul(gcells);
        Self {
            gcells,
            state_count,
            data: vec![0_u64; state_count],
            parent: vec![0_u32; state_count],
            generation: 0,
        }
    }

    fn begin(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.data.fill(0);
            self.generation = 1;
        }
    }

    fn relax(
        &mut self,
        heap: &mut CoarseHeap,
        sequence: &mut u64,
        state: u32,
        g: u64,
        heuristic: u64,
        parent: u32,
    ) {
        let index = usize::try_from(state).unwrap_or(usize::MAX);
        let Some(&stored) = self.data.get(index) else {
            return;
        };
        let current = if (stored >> 32) == u64::from(self.generation) {
            Some(u64::from(low_u32(stored)))
        } else {
            None
        };
        if current.is_some_and(|value| value <= g) {
            return;
        }
        let stored_g = u32::try_from(g).unwrap_or(u32::MAX);
        if let Some(slot) = self.data.get_mut(index) {
            *slot = (u64::from(self.generation) << 32) | u64::from(stored_g);
        }
        if let Some(slot) = self.parent.get_mut(index) {
            *slot = parent;
        }
        heap.push(Reverse((g.saturating_add(heuristic), g, *sequence, state)));
        *sequence = sequence.wrapping_add(1);
    }

    fn reconstruct(&self, target_state: u32, via_cost: u32, bend_cost: u32) -> Option<CoarsePath> {
        let gcells = self.gcells;
        let mut states = Vec::new();
        let mut state = target_state;
        let mut guard = 0_usize;
        while state != u32::MAX {
            states.push(state);
            let index = usize::try_from(state).unwrap_or(usize::MAX);
            let parent = *self.parent.get(index)?;
            state = parent;
            guard = guard.saturating_add(1);
            if guard > self.state_count {
                return None;
            }
        }
        states.reverse();
        let mut resources = Vec::with_capacity(states.len());
        let mut base_cost = 0_u64;
        let mut previous: Option<(usize, usize)> = None;
        for &state in &states {
            let index = usize::try_from(state).unwrap_or(0);
            let cell = index % gcells;
            let remainder = index / gcells;
            let dir = remainder % STATE_DIRS;
            let layer = remainder / STATE_DIRS;
            if let Some((previous_layer, previous_dir)) = previous {
                if previous_layer == layer {
                    let step = DIRECTIONS.get(dir).map_or(10, |entry| entry.2);
                    base_cost = base_cost.saturating_add(u64::from(step));
                    if previous_dir != NO_DIR && previous_dir != dir {
                        base_cost = base_cost.saturating_add(u64::from(bend_cost));
                    }
                } else {
                    base_cost = base_cost.saturating_add(u64::from(via_cost));
                }
            }
            resources.push(resource_index(layer, cell, gcells));
            previous = Some((layer, dir));
        }
        let mut unique = resources.clone();
        unique.sort_unstable();
        unique.dedup();
        Some(CoarsePath {
            resources,
            unique,
            base_cost,
        })
    }
}

/// Runs one deterministic multi-source/multi-target coarse A* search.
#[expect(
    clippy::too_many_lines,
    reason = "the coarse A* neighbor pairs stay next to the detailed cost block they mirror"
)]
fn coarse_astar(
    search: &mut CoarseSearch,
    context: &SearchContext<'_>,
    connection: &MappedConnection,
    adjacency: &[Vec<usize>],
    occupancy: &[u32],
    history: &[u32],
    budget: &mut ExpansionBudget,
) -> Option<CoarsePath> {
    if budget.remaining == 0 {
        budget.exhausted = true;
        return None;
    }
    let gcells = search.gcells;
    let width = context.coarse.width.max(1);
    let height = context.coarse.height.max(1);
    let options = context.options;
    let mut heap: CoarseHeap = BinaryHeap::new();
    let mut sequence = 0_u64;
    search.begin();
    let generation = u64::from(search.generation);
    for &source in &connection.sources {
        let index = usize::try_from(source).unwrap_or(0);
        let cell = index % gcells;
        let layer = index / gcells;
        let (x, y) = (cell % width, cell / width);
        let state = state_index(layer, NO_DIR, cell, gcells);
        let heuristic = octile_to_box(x, y, connection.target_box);
        search.relax(&mut heap, &mut sequence, state, 0, heuristic, u32::MAX);
    }
    let mut expansions = 0_u64;
    let max_expansions = options.max_expansions_per_connection;
    while let Some(Reverse((_, g, _, state))) = heap.pop() {
        let index = usize::try_from(state).unwrap_or(0);
        let Some(&stored) = search.data.get(index) else {
            continue;
        };
        if (stored >> 32) != generation || u64::from(low_u32(stored)) < g {
            continue;
        }
        if budget.remaining == 0 {
            budget.exhausted = true;
            return None;
        }
        budget.remaining = budget.remaining.saturating_sub(1);
        expansions = expansions.saturating_add(1);
        if max_expansions > 0 && expansions > max_expansions {
            return None;
        }
        let cell = index % gcells;
        let remainder = index / gcells;
        let dir = remainder % STATE_DIRS;
        let layer = remainder / STATE_DIRS;
        let resource = resource_index(layer, cell, gcells);
        if connection.targets.binary_search(&resource).is_ok() {
            return search.reconstruct(state, options.via_cost, options.bend_cost);
        }
        let cell_x = cell % width;
        let cell_y = cell / width;
        let layer_base = layer.saturating_mul(gcells);
        let demand = connection.demand;
        let target_box = connection.target_box;
        if context.signal.get(layer).copied().unwrap_or(false) {
            for (dir_index, &(step_x, step_y, step_cost)) in DIRECTIONS.iter().enumerate() {
                let Some(next_x) = offset_coord(cell_x, step_x, width) else {
                    continue;
                };
                let Some(next_y) = offset_coord(cell_y, step_y, height) else {
                    continue;
                };
                let next_cell = next_y.saturating_mul(width).saturating_add(next_x);
                let next_resource = layer_base.saturating_add(next_cell);
                let next_capacity = context.capacity.get(next_resource).copied().unwrap_or(0);
                if next_capacity == 0 {
                    continue;
                }
                if step_x != 0 && step_y != 0 {
                    let side_x = cell_y.saturating_mul(width).saturating_add(next_x);
                    let side_y = next_y.saturating_mul(width).saturating_add(cell_x);
                    if context
                        .capacity
                        .get(layer_base.saturating_add(side_x))
                        .copied()
                        .unwrap_or(0)
                        == 0
                        || context
                            .capacity
                            .get(layer_base.saturating_add(side_y))
                            .copied()
                            .unwrap_or(0)
                            == 0
                    {
                        continue;
                    }
                }
                let bend = if dir == NO_DIR || dir == dir_index {
                    0
                } else {
                    options.bend_cost
                };
                let overflow = occupancy
                    .get(next_resource)
                    .copied()
                    .unwrap_or(0)
                    .saturating_add(demand)
                    .saturating_sub(next_capacity);
                let present = u64::from(options.present_weight).saturating_mul(u64::from(overflow));
                let history_cost = u64::from(history.get(next_resource).copied().unwrap_or(0));
                let next_g = g
                    .saturating_add(u64::from(step_cost))
                    .saturating_add(u64::from(bend))
                    .saturating_add(present)
                    .saturating_add(history_cost);
                let next_state = state_index(layer, dir_index, next_cell, gcells);
                let heuristic = octile_to_box(next_x, next_y, target_box);
                search.relax(
                    &mut heap,
                    &mut sequence,
                    next_state,
                    next_g,
                    heuristic,
                    state,
                );
            }
        }
        for &other_layer in adjacency.get(layer).map_or(&[][..], Vec::as_slice) {
            let next_resource = other_layer.saturating_mul(gcells).saturating_add(cell);
            let next_capacity = context.capacity.get(next_resource).copied().unwrap_or(0);
            if next_capacity == 0 {
                continue;
            }
            let overflow = occupancy
                .get(next_resource)
                .copied()
                .unwrap_or(0)
                .saturating_add(demand)
                .saturating_sub(next_capacity);
            let present = u64::from(options.present_weight).saturating_mul(u64::from(overflow));
            let history_cost = u64::from(history.get(next_resource).copied().unwrap_or(0));
            let next_g = g
                .saturating_add(u64::from(options.via_cost))
                .saturating_add(present)
                .saturating_add(history_cost);
            let next_state = state_index(other_layer, NO_DIR, cell, gcells);
            let heuristic = octile_to_box(cell_x, cell_y, target_box);
            search.relax(
                &mut heap,
                &mut sequence,
                next_state,
                next_g,
                heuristic,
                state,
            );
        }
    }
    None
}

fn state_index(layer: usize, dir: usize, cell: usize, gcells: usize) -> u32 {
    u32::try_from(
        layer
            .saturating_mul(STATE_DIRS)
            .saturating_add(dir)
            .saturating_mul(gcells)
            .saturating_add(cell),
    )
    .unwrap_or(u32::MAX)
}

fn octile_to_box(x: usize, y: usize, target: CoarseBox) -> u64 {
    let dx = if x < target.min_x {
        target.min_x - x
    } else {
        x.saturating_sub(target.max_x)
    };
    let dy = if y < target.min_y {
        target.min_y - y
    } else {
        y.saturating_sub(target.max_y)
    };
    let (short, long) = if dx < dy { (dx, dy) } else { (dy, dx) };
    let short = u64::try_from(short).unwrap_or(0);
    let long = u64::try_from(long).unwrap_or(0);
    short
        .saturating_mul(14)
        .saturating_add(long.saturating_sub(short).saturating_mul(10))
}

fn offset_coord(value: usize, step: i8, limit: usize) -> Option<usize> {
    match step {
        -1 => value.checked_sub(1),
        1 => {
            let next = value.checked_add(1)?;
            (next < limit).then_some(next)
        }
        _ => Some(value),
    }
}

fn low_u32(value: u64) -> u32 {
    u32::try_from(value & 0xffff_ffff).unwrap_or(0)
}

#[expect(
    clippy::cast_precision_loss,
    reason = "coarse pitches and board coordinates are bounded well below 2^53"
)]
fn f64_from_i64(value: i64) -> f64 {
    value as f64
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "coarse pitches are positive board-unit lengths that fit in i64"
)]
fn round_to_i64(value: f64) -> i64 {
    value.round() as i64
}

/// Builds a guide with a custom corridor for router integration tests.
#[cfg(test)]
pub(crate) fn displaced_guide(base: &GcellGuide, cells: Vec<(u32, u64)>) -> Arc<GcellGuide> {
    Arc::new(GcellGuide {
        mapping: Arc::clone(&base.mapping),
        corridor: cells,
        near: Vec::new(),
        off_penalty: base.off_penalty,
        near_penalty: base.near_penalty,
        layer_agnostic: base.layer_agnostic,
    })
}

#[cfg(test)]
mod tests {
    use super::{
        CoarseBox, GcellConnectionView, GcellOptions, GcellTarget, MappingContext, build_mapping,
        class_plan, coarse_grid, coarse_pin_states, coarse_pitch, coarse_plane_states,
        cost_gate_reason, entry_penalties, estimate_capacity, gate_reason, map_board, plan_gcell,
        resource_index,
    };
    use crate::geom::{Point, Shape};
    use crate::grid::{Grid, MapOptions, board_bbox, build_grid, build_mapset};
    use crate::model::{
        Board, ClearanceMatrix, Layer, Net, NetClass, Pad, PinKey, Plane, Resolution, Unit,
    };
    use crate::router::RouteControl;
    use std::collections::HashMap;

    fn test_map_options() -> MapOptions {
        MapOptions {
            pitch: Some(1_000),
            gpu: false,
            ..MapOptions::default()
        }
    }

    fn pin(component: &str, number: &str) -> PinKey {
        PinKey {
            component: component.to_string(),
            pin: number.to_string(),
        }
    }

    fn pad(net: usize, pin_key: PinKey, layer: usize, shape: Shape) -> Pad {
        Pad {
            net: Some(net),
            pin: pin_key,
            layer,
            is_smd: true,
            shape,
        }
    }

    fn circle(x: i64, y: i64, radius: i64) -> Shape {
        Shape::Circle {
            center: Point::new(x, y),
            radius,
        }
    }

    fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Shape {
        Shape::Polygon {
            points: vec![
                Point::new(x0, y0),
                Point::new(x1, y0),
                Point::new(x1, y1),
                Point::new(x0, y1),
            ],
        }
    }

    fn base_board(layers: usize) -> Board {
        let layer_defs = (0..layers)
            .map(|index| Layer {
                name: format!("L{index}"),
                signal: index == 0 || index + 1 == layers,
            })
            .collect();
        Board {
            name: "gcell-test".to_string(),
            resolution: Resolution {
                unit: Unit::Um,
                value: 10,
            },
            layers: layer_defs,
            outlines: vec![vec![
                Point::new(0, 0),
                Point::new(200_000, 0),
                Point::new(200_000, 100_000),
                Point::new(0, 100_000),
            ]],
            pads: Vec::new(),
            nets: Vec::new(),
            classes: vec![NetClass {
                name: "default".to_string(),
                width: 250,
                clearance: 200,
                nets: Vec::new(),
                explicit_clearance: false,
                use_via: None,
                via_drill: None,
            }],
            clearance_matrix: ClearanceMatrix::default(),
            vias: Vec::new(),
            keepouts: Vec::new(),
            planes: Vec::new(),
            traces: Vec::new(),
            placed_vias: Vec::new(),
            components: Vec::new(),
            default_width: 250,
            default_clearance: 200,
            pad_local_clearances: HashMap::new(),
        }
    }

    fn two_pin_board() -> Board {
        let mut board = base_board(2);
        let first = pin("U1", "1");
        let second = pin("U2", "1");
        board
            .pads
            .push(pad(0, first.clone(), 0, circle(40_000, 50_000, 1_200)));
        board
            .pads
            .push(pad(0, second.clone(), 0, circle(160_000, 50_000, 1_200)));
        board.nets.push(Net {
            name: "SIG".to_string(),
            class: 0,
            pins: vec![first, second],
            fromto: Vec::new(),
        });
        board.classes[0].nets.push(0);
        board
    }

    fn two_pin_views() -> Vec<GcellConnectionView> {
        vec![GcellConnectionView {
            net: 0,
            from: pin("U1", "1"),
            to: GcellTarget::Pin(pin("U2", "1")),
            bus: false,
            bus_crossing: false,
        }]
    }

    fn pin_states_for(board: &Board, fine: Grid) -> HashMap<PinKey, Vec<usize>> {
        let cells = fine.cells();
        let mut result: HashMap<PinKey, Vec<usize>> = HashMap::new();
        for pad in &board.pads {
            if pad.net.is_none() {
                continue;
            }
            let entry = result.entry(pad.pin.clone()).or_default();
            if let Some((x0, x1, y0, y1)) = fine.bbox_cells(pad.shape.bbox()) {
                for y in y0..=y1 {
                    for x in x0..=x1 {
                        let cell = y.saturating_mul(fine.width).saturating_add(x);
                        if pad.shape.contains_point(fine.center(cell)) {
                            entry.push(pad.layer.saturating_mul(cells).saturating_add(cell));
                        }
                    }
                }
            }
        }
        for states in result.values_mut() {
            states.sort_unstable();
            states.dedup();
        }
        result
    }

    #[test]
    fn structural_gates_skip_wide_bus_and_small_boards() {
        let options = GcellOptions::default();
        assert_eq!(
            gate_reason(4_000_000, 100, 8, &options),
            Some("wide crossing dense bus")
        );
        assert_eq!(gate_reason(4_000_000, 100, 7, &options), None);
        assert_eq!(
            gate_reason(340_000, 14, 0, &options),
            Some("small board with few connections")
        );
        // A sparse connection list on a large board (0083-like) still plans.
        assert_eq!(gate_reason(3_930_000, 17, 0, &options), None);
        // A small board above the connection threshold (0003-like) still plans.
        assert_eq!(gate_reason(320_000, 32, 0, &options), None);
        let disabled = GcellOptions {
            gate_wide_bus: false,
            min_connections: 0,
            ..options
        };
        assert_eq!(gate_reason(340_000, 14, 9, &disabled), None);
    }

    #[test]
    fn cost_gate_drops_guides_when_plan_is_slow_or_unconverged() {
        let options = GcellOptions::default();
        assert_eq!(cost_gate_reason(2, true, false, &options), None);
        assert_eq!(
            cost_gate_reason(3, true, false, &options),
            Some("coarse plan needed more iterations than the gate allows")
        );
        assert_eq!(
            cost_gate_reason(1, false, false, &options),
            Some("coarse plan did not converge")
        );
        assert_eq!(
            cost_gate_reason(1, true, true, &options),
            Some("coarse expansion budget exhausted")
        );
        // A plan within the gate but unconverged is still dropped.
        assert_eq!(
            cost_gate_reason(1, false, true, &options),
            Some("coarse expansion budget exhausted")
        );
        let disabled = GcellOptions {
            max_plan_iterations: 0,
            ..options
        };
        assert_eq!(cost_gate_reason(9, false, true, &disabled), None);
    }

    #[test]
    fn adaptive_pitch_uses_half_millimetre_and_coarsens_when_tight() {
        let board = two_pin_board();
        let options = GcellOptions::default();
        let Some(plan) = class_plan(&board, &two_pin_views(), 1_000) else {
            panic!("class plan");
        };
        let Some(pitch) = coarse_pitch(&board, &options, plan.reference_length) else {
            panic!("adaptive pitch");
        };
        assert_eq!(pitch, 5_000);
        let grid = coarse_grid(board_bbox(&board), pitch);
        assert_eq!((grid.width, grid.height), (41, 21));
        assert_eq!(grid.cells(), 861);

        let tight = GcellOptions {
            target_cells: 100,
            ..GcellOptions::default()
        };
        let Some(tight_pitch) = coarse_pitch(&board, &tight, plan.reference_length) else {
            panic!("tight pitch");
        };
        let tight_grid = coarse_grid(board_bbox(&board), tight_pitch);
        assert_eq!(tight_pitch, 10_000);
        assert_eq!(tight_grid.cells(), 231);

        let capped = GcellOptions {
            max_cells: 100,
            ..GcellOptions::default()
        };
        let Some(capped_pitch) = coarse_pitch(&board, &capped, plan.reference_length) else {
            panic!("capped pitch");
        };
        let capped_grid = coarse_grid(board_bbox(&board), capped_pitch);
        assert!(capped_grid.cells() <= 100, "cells {}", capped_grid.cells());
        assert!(capped_pitch > pitch);

        let explicit = GcellOptions {
            pitch_um: Some(250.0),
            ..GcellOptions::default()
        };
        assert_eq!(
            coarse_pitch(&board, &explicit, plan.reference_length),
            Some(2_500)
        );
    }

    #[test]
    fn mapping_maps_fine_cells_to_their_coarse_cell() {
        let board = two_pin_board();
        let fine = build_grid(&board, &test_map_options());
        let coarse = coarse_grid(board_bbox(&board), 5_000);
        let mapping = build_mapping(coarse, fine);
        let Some(cell) = fine.cell_of(Point::new(40_000, 50_000)) else {
            panic!("fine cell");
        };
        let (x, y) = fine.cell_xy(cell);
        assert_eq!(mapping.cell_at(x, y), 10 * 41 + 8);
        assert_eq!(mapping.cell_at(0, 0), 0);
    }

    #[test]
    fn capacity_is_conservative_and_terminals_are_exempt() {
        let board = two_pin_board();
        let maps = build_mapset(&board, &test_map_options());
        let fine = maps.grid;
        let coarse = coarse_grid(board_bbox(&board), 5_000);
        let mapping = build_mapping(coarse, fine);
        let views = two_pin_views();
        let Some(plan) = class_plan(&board, &views, fine.pitch) else {
            panic!("class plan");
        };
        let pin_states = pin_states_for(&board, fine);
        let planes = HashMap::new();
        let context = MappingContext {
            board: &board,
            maps: &maps,
            coarse,
            fine,
            mapping: &mapping,
            layers: 2,
            gcells: coarse.cells(),
            pin_states: &pin_states,
            planes_by_net: &planes,
            capacity_scale_permille: 1000,
            reference: plan.reference,
            reference_length: plan.reference_length,
            demands: &plan.demand_by_class,
        };
        let estimate = estimate_capacity(&context);
        let target_gcell = 10 * coarse.width + 20;
        let reference_map = maps.for_class(plan.reference);
        let mut free = 0_u64;
        for row in 0..fine.height {
            for column in 0..fine.width {
                if mapping.cell_at(column, row) != target_gcell {
                    continue;
                }
                let cell = row.saturating_mul(fine.width).saturating_add(column);
                if reference_map.blocked[cell] == 0 {
                    free = free.saturating_add(1);
                }
            }
        }
        assert!(free > 0, "interior coarse cell must have free fine cells");
        let expected = u32::try_from(
            ((i128::from(free) * i128::from(fine.pitch) * i128::from(fine.pitch))
                / (i128::from(coarse.pitch) * i128::from(plan.reference_length)))
            .max(1),
        )
        .unwrap_or(0);
        assert_eq!(estimate[target_gcell], expected);
        assert!(expected > 0);

        let mapped = map_board(&context, &views);
        let source_states = coarse_pin_states(
            &context,
            maps.for_class(0),
            0,
            pin_states.get(&pin("U1", "1")).map_or(&[], Vec::as_slice),
        );
        assert_ne!(source_states.len(), 0);
        for state in &source_states {
            let node = usize::try_from(*state).unwrap_or(0);
            assert!(mapped.terminal_demand[node] >= 1);
            assert!(mapped.terminal_demand[node].max(estimate[node]) >= 1);
        }
    }

    #[test]
    fn terminal_mapping_covers_large_pad_and_plane_cells() {
        let mut board = base_board(2);
        let first = pin("P1", "1");
        let second = pin("P2", "1");
        let large = rect(35_000, 45_000, 65_000, 75_000);
        board.pads.push(Pad {
            net: Some(0),
            pin: first.clone(),
            layer: 0,
            is_smd: false,
            shape: large.clone(),
        });
        board.pads.push(Pad {
            net: Some(0),
            pin: first.clone(),
            layer: 1,
            is_smd: false,
            shape: large,
        });
        board
            .pads
            .push(pad(0, second.clone(), 1, circle(160_000, 50_000, 1_000)));
        board.nets.push(Net {
            name: "SIG".to_string(),
            class: 0,
            pins: vec![first.clone(), second],
            fromto: Vec::new(),
        });
        board.classes[0].nets.push(0);
        board.planes.push(Plane {
            net: 0,
            layer: 1,
            shape: rect(80_000, 30_000, 120_000, 70_000),
        });
        let maps = build_mapset(&board, &test_map_options());
        let fine = maps.grid;
        let coarse = coarse_grid(board_bbox(&board), 5_000);
        let mapping = build_mapping(coarse, fine);
        let views = vec![GcellConnectionView {
            net: 0,
            from: first.clone(),
            to: GcellTarget::Plane,
            bus: false,
            bus_crossing: false,
        }];
        let Some(plan) = class_plan(&board, &views, fine.pitch) else {
            panic!("class plan");
        };
        let pin_states = pin_states_for(&board, fine);
        let mut planes = HashMap::new();
        planes.insert(0, vec![0]);
        let context = MappingContext {
            board: &board,
            maps: &maps,
            coarse,
            fine,
            mapping: &mapping,
            layers: 2,
            gcells: coarse.cells(),
            pin_states: &pin_states,
            planes_by_net: &planes,
            capacity_scale_permille: 1000,
            reference: plan.reference,
            reference_length: plan.reference_length,
            demands: &plan.demand_by_class,
        };
        let states = coarse_pin_states(
            &context,
            maps.for_class(0),
            0,
            pin_states.get(&first).map_or(&[], Vec::as_slice),
        );
        assert!(
            states.len() >= 2,
            "large multi-layer pad maps to several coarse states: {states:?}"
        );
        let layers_used: std::collections::BTreeSet<usize> = states
            .iter()
            .map(|state| usize::try_from(*state).unwrap_or(0) / coarse.cells())
            .collect();
        assert_eq!(layers_used.len(), 2);
        let plane_states = coarse_plane_states(&context, 0);
        assert_ne!(plane_states.len(), 0);
        assert!(
            plane_states
                .iter()
                .all(|state| { usize::try_from(*state).unwrap_or(0) / coarse.cells() == 1 })
        );
        let center = resource_index(1, 10 * coarse.width + 20, coarse.cells());
        assert!(plane_states.binary_search(&center).is_ok());
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "the planner test checks corridor bounds, layers, near ring and determinism together"
    )]
    fn planner_emits_deterministic_corridors_with_near_ring() {
        let board = two_pin_board();
        let maps = build_mapset(&board, &test_map_options());
        let fine = maps.grid;
        let pin_states = pin_states_for(&board, fine);
        let views = two_pin_views();
        let planes = HashMap::new();
        let order = vec![0];
        let options = GcellOptions {
            enabled: true,
            min_connections: 0,
            ..GcellOptions::default()
        };
        let control = RouteControl::unlimited();
        let first = plan_gcell(
            &board,
            &maps,
            &views,
            &pin_states,
            &planes,
            &order,
            &options,
            &control,
        );
        let second = plan_gcell(
            &board,
            &maps,
            &views,
            &pin_states,
            &planes,
            &order,
            &options,
            &control,
        );
        assert_eq!(first.stats.skipped_reason, None);
        assert_eq!((first.stats.width, first.stats.height), (41, 21));
        assert_eq!(first.stats.pitch_um, 500.0);
        assert_eq!(first.stats.mapped_connections, 1);
        assert_eq!(first.stats.corridor_connections, 1);
        assert!(
            first.stats.converged,
            "overflow {}",
            first.stats.total_overflow
        );
        assert_eq!(first.stats.unrouted_connections, 0);
        assert_eq!(first.stats.off_penalty, 25);
        assert_eq!(first.stats.near_penalty, 12);
        assert!(first.stats.near_cells > 0);
        let Some(guide) = first.guides[0].as_ref() else {
            panic!("guide");
        };
        let Some(other) = second.guides[0].as_ref() else {
            panic!("second guide");
        };
        assert_eq!(guide.corridor(), other.corridor());
        assert_eq!(guide.near(), other.near());
        assert_eq!(first.stats.base_cost, second.stats.base_cost);

        let width = first.stats.width;
        let corridor = guide.corridor();
        assert_ne!(corridor.len(), 0);
        let cells: Vec<usize> = corridor
            .iter()
            .map(|&(cell, _)| usize::try_from(cell).unwrap_or(0))
            .collect();
        let mut min_x = usize::MAX;
        let mut max_x = 0_usize;
        let mut min_y = usize::MAX;
        let mut max_y = 0_usize;
        for &cell in &cells {
            let (x, y) = (cell % width, cell / width);
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
        }
        assert!(min_x >= 7, "min_x {min_x}");
        assert!(max_x <= 33, "max_x {max_x}");
        assert!(min_y >= 8 && max_y <= 11, "rows {min_y}..={max_y}");
        let source_box = [9 * width + 7, 9 * width + 8, 10 * width + 7, 10 * width + 8];
        assert!(source_box.iter().any(|cell| cells.contains(cell)));
        let target_box = [
            9 * width + 31,
            9 * width + 32,
            10 * width + 31,
            10 * width + 32,
        ];
        assert!(target_box.iter().any(|cell| cells.contains(cell)));
        for &(cell, mask) in guide.near() {
            let cell = usize::try_from(cell).unwrap_or(0);
            let (x, y) = (cell % width, cell / width);
            let adjacent = corridor.iter().any(|&(other, _)| {
                let other = usize::try_from(other).unwrap_or(0);
                let (ox, oy) = (other % width, other / width);
                (x != ox || y != oy) && x.abs_diff(ox) <= 1 && y.abs_diff(oy) <= 1
            });
            assert!(adjacent, "near cell {cell} is not adjacent to the corridor");
            assert_ne!(mask, 0);
        }
        assert!(
            corridor
                .iter()
                .all(|&(_, mask)| mask & 1 != 0 || mask & 2 != 0)
        );
    }

    #[test]
    fn blocked_target_gets_no_guide_while_other_connections_do() {
        let mut board = two_pin_board();
        let third = pin("U3", "1");
        let fourth = pin("U4", "1");
        board
            .pads
            .push(pad(1, third.clone(), 0, circle(60_000, 20_000, 1_000)));
        board
            .pads
            .push(pad(1, fourth.clone(), 0, circle(60_000, 80_000, 1_000)));
        board.nets.push(Net {
            name: "BLOCKED".to_string(),
            class: 0,
            pins: vec![third.clone(), fourth.clone()],
            fromto: Vec::new(),
        });
        board.classes[0].nets = vec![0, 1];
        board.keepouts.push(crate::model::Keepout {
            name: String::new(),
            layers: vec![0],
            shape: rect(50_000, 70_000, 70_000, 90_000),
        });
        let maps = build_mapset(&board, &test_map_options());
        let fine = maps.grid;
        let pin_states = pin_states_for(&board, fine);
        let views = vec![
            GcellConnectionView {
                net: 0,
                from: pin("U1", "1"),
                to: GcellTarget::Pin(pin("U2", "1")),
                bus: false,
                bus_crossing: false,
            },
            GcellConnectionView {
                net: 1,
                from: third,
                to: GcellTarget::Pin(fourth),
                bus: false,
                bus_crossing: false,
            },
        ];
        let planes = HashMap::new();
        let order = vec![0, 1];
        let options = GcellOptions {
            enabled: true,
            min_connections: 0,
            ..GcellOptions::default()
        };
        let result = plan_gcell(
            &board,
            &maps,
            &views,
            &pin_states,
            &planes,
            &order,
            &options,
            &RouteControl::unlimited(),
        );
        assert_eq!(result.stats.mapped_connections, 1);
        assert!(result.guides[0].is_some());
        assert!(result.guides[1].is_none());
        assert_eq!(result.stats.corridor_connections, 1);
        assert_eq!(result.stats.unrouted_connections, 0);
    }

    #[test]
    fn large_terminal_pad_is_exempt_from_capacity_starvation() {
        let mut board = base_board(2);
        let first = pin("P1", "1");
        let second = pin("P2", "1");
        board.pads.push(pad(
            0,
            first.clone(),
            0,
            rect(36_000, 46_000, 48_000, 58_000),
        ));
        board
            .pads
            .push(pad(0, second.clone(), 0, circle(160_000, 50_000, 1_000)));
        board.nets.push(Net {
            name: "SIG".to_string(),
            class: 0,
            pins: vec![first.clone(), second.clone()],
            fromto: Vec::new(),
        });
        board.classes[0].nets.push(0);
        let maps = build_mapset(&board, &test_map_options());
        let fine = maps.grid;
        let coarse = coarse_grid(board_bbox(&board), 5_000);
        let mapping = build_mapping(coarse, fine);
        let views = vec![GcellConnectionView {
            net: 0,
            from: first,
            to: GcellTarget::Pin(second),
            bus: false,
            bus_crossing: false,
        }];
        let Some(plan) = class_plan(&board, &views, fine.pitch) else {
            panic!("class plan");
        };
        let pin_states = pin_states_for(&board, fine);
        let planes = HashMap::new();
        let context = MappingContext {
            board: &board,
            maps: &maps,
            coarse,
            fine,
            mapping: &mapping,
            layers: 2,
            gcells: coarse.cells(),
            pin_states: &pin_states,
            planes_by_net: &planes,
            capacity_scale_permille: 1000,
            reference: plan.reference,
            reference_length: plan.reference_length,
            demands: &plan.demand_by_class,
        };
        let estimate = estimate_capacity(&context);
        assert_eq!(
            estimate[10 * coarse.width + 8],
            0,
            "large pad must starve the raw estimate"
        );
        let result = plan_gcell(
            &board,
            &maps,
            &views,
            &pin_states,
            &planes,
            &[0],
            &GcellOptions {
                enabled: true,
                min_connections: 0,
                ..GcellOptions::default()
            },
            &RouteControl::unlimited(),
        );
        assert_eq!(result.stats.mapped_connections, 1);
        assert!(
            result.guides[0].is_some(),
            "terminal exemption must keep the endpoint routable"
        );
        assert!(result.stats.converged);
    }

    #[test]
    fn adaptive_pitch_grows_to_reference_track_pitch() {
        let mut board = two_pin_board();
        board.classes[0].width = 3_000;
        board.classes[0].clearance = 3_000;
        board.default_width = 3_000;
        board.default_clearance = 3_000;
        let Some(plan) = class_plan(&board, &two_pin_views(), 750) else {
            panic!("class plan");
        };
        assert_eq!(plan.reference_length, 6_750);
        assert_eq!(plan.demand_by_class.get(&0), Some(&1));
        let options = GcellOptions::default();
        let Some(pitch) = coarse_pitch(&board, &options, plan.reference_length) else {
            panic!("pitch");
        };
        assert_eq!(pitch, 10_000);
        let grid = coarse_grid(board_bbox(&board), pitch);
        assert!(grid.cells() <= options.target_cells);
    }

    #[test]
    fn penalty_scaling_matches_pitch_ratio_and_clamps() {
        assert_eq!(entry_penalties(5_000, 1_000, 1.0), (50, 25));
        assert_eq!(entry_penalties(5_000, 2_000, 1.0), (25, 12));
        assert_eq!(entry_penalties(5_000, 500, 1.0), (100, 50));
        assert_eq!(entry_penalties(10_000, 1_000, 0.5), (50, 25));
        assert_eq!(entry_penalties(5_000, 10_000, 1.0), (20, 10));
        assert_eq!(entry_penalties(5_000, 1_000, 100.0), (2_000, 1_000));
    }

    #[test]
    fn more_than_64_layers_skips_planning() {
        let mut board = base_board(65);
        let first = pin("U1", "1");
        let second = pin("U2", "1");
        board
            .pads
            .push(pad(0, first.clone(), 0, circle(40_000, 50_000, 1_200)));
        board
            .pads
            .push(pad(0, second.clone(), 0, circle(160_000, 50_000, 1_200)));
        board.nets.push(Net {
            name: "SIG".to_string(),
            class: 0,
            pins: vec![first, second],
            fromto: Vec::new(),
        });
        board.classes[0].nets.push(0);
        let maps = build_mapset(
            &board,
            &MapOptions {
                pitch: Some(10_000),
                gpu: false,
                ..MapOptions::default()
            },
        );
        let pin_states = pin_states_for(&board, maps.grid);
        let views = two_pin_views();
        let planes = HashMap::new();
        let result = plan_gcell(
            &board,
            &maps,
            &views,
            &pin_states,
            &planes,
            &[0],
            &GcellOptions {
                enabled: true,
                min_connections: 0,
                ..GcellOptions::default()
            },
            &RouteControl::unlimited(),
        );
        assert_eq!(
            result.stats.skipped_reason.as_deref(),
            Some("unsupported layer count")
        );
        assert!(result.guides[0].is_none());
    }

    #[test]
    fn expansion_budget_exhaustion_is_reported_without_guides() {
        let board = two_pin_board();
        let maps = build_mapset(&board, &test_map_options());
        let fine = maps.grid;
        let pin_states = pin_states_for(&board, fine);
        let views = two_pin_views();
        let planes = HashMap::new();
        let result = plan_gcell(
            &board,
            &maps,
            &views,
            &pin_states,
            &planes,
            &[0],
            &GcellOptions {
                enabled: true,
                min_connections: 0,
                max_expansions: 1,
                ..GcellOptions::default()
            },
            &RouteControl::unlimited(),
        );
        assert!(result.stats.budget_exhausted);
        assert_eq!(result.stats.iterations, 0);
        assert_eq!(result.stats.unrouted_connections, 1);
        assert!(result.guides[0].is_none());
    }

    #[test]
    fn corridor_gating_skips_short_and_bus_links() {
        let board = two_pin_board();
        let maps = build_mapset(&board, &test_map_options());
        let fine = maps.grid;
        let pin_states = pin_states_for(&board, fine);
        let views = two_pin_views();
        let planes = HashMap::new();
        let mut bus_views = views.clone();
        bus_views[0].bus = true;
        let disabled = GcellOptions {
            enabled: true,
            min_connections: 0,
            ..GcellOptions::default()
        };
        let short = plan_gcell(
            &board,
            &maps,
            &views,
            &pin_states,
            &planes,
            &[0],
            &GcellOptions {
                min_corridor_cells: 1_000,
                ..disabled.clone()
            },
            &RouteControl::unlimited(),
        );
        assert!(short.guides[0].is_none());
        assert_eq!(short.stats.skipped_short_connections, 1);
        assert_eq!(short.stats.corridor_connections, 0);
        let no_bus = plan_gcell(
            &board,
            &maps,
            &bus_views,
            &pin_states,
            &planes,
            &[0],
            &GcellOptions {
                guide_bus_links: false,
                ..disabled
            },
            &RouteControl::unlimited(),
        );
        assert!(no_bus.guides[0].is_none());
        assert_eq!(no_bus.stats.skipped_bus_connections, 1);
        let agnostic = plan_gcell(
            &board,
            &maps,
            &views,
            &pin_states,
            &planes,
            &[0],
            &GcellOptions {
                enabled: true,
                min_connections: 0,
                layer_agnostic: true,
                ..GcellOptions::default()
            },
            &RouteControl::unlimited(),
        );
        let Some(guide) = agnostic.guides[0].as_ref() else {
            panic!("layer-agnostic guide");
        };
        assert!(guide.layer_agnostic());
    }

    #[test]
    fn coarse_box_tracks_all_target_cells() {
        let boxed = CoarseBox::from_resources(&[0, 42, 100, 82], 123, 41);
        let Some(target) = boxed else {
            panic!("box");
        };
        assert_eq!((target.min_x, target.max_x), (0, 18));
        assert_eq!((target.min_y, target.max_y), (0, 2));
    }
}
