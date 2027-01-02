//! Opt-in GPU hybrid search.
//!
//! The CPU A* search stays the default. When GPU search is enabled and a
//! search exceeds `gpu_search_min_nodes`, the router asks this module for an
//! exact reverse cost-to-go field on the shared wgpu device (the one already
//! used for GPU obstacle-map rasterization) and extracts the optimal path from
//! that field. Every unsupported mode, device problem or incomplete field falls
//! back to the CPU A* loop, which keeps its state and continues normally.
//!
//! The field is the exact optimal cost-to-go of the router's search graph: the
//! same hard/soft passability, 10/14 step costs, 45/90-degree diagonal policy
//! with the corner-cut rule, via links with every forward condition, history
//! cost, layer penalty and foreign penalty. Lane and via guides stay on the CPU
//! path because their penalties are floating point (WGSL has no f64).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
#[cfg(feature = "gpu")]
use std::time::Instant;

use serde_json::{Value, json};

#[cfg(feature = "gpu")]
use crate::grid::{EDGE_BLOCK, HARD_BLOCK, net_value};
use crate::grid::{MapOptions, ObstacleMap};
use crate::model::Board;
use crate::router::{AngleRestriction, RouteControl, ViaLink};

/// Default CPU A* node threshold before a search may switch to the GPU field.
pub(crate) const DEFAULT_GPU_SEARCH_MIN_NODES: u64 = 400_000;

/// Strategy used when a search hands off to the exact GPU field.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GpuSearchMode {
    /// Compute the exact reverse cost-to-go field and prune the continuing CPU
    /// A*; the CPU heuristic, heap order and parent pointers are unchanged, so
    /// the resulting route matches the CPU search.
    #[default]
    Prune,
    /// Extract a complete path from the field. Its fixed direction/via tie
    /// order can differ from CPU A*, so this mode is experimental.
    Path,
}

impl GpuSearchMode {
    /// Parses a configured mode name (`prune` or `path`).
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "prune" => Ok(Self::Prune),
            "path" => Ok(Self::Path),
            _ => Err("gpu_search_mode must be prune or path".to_string()),
        }
    }

    /// Returns the stable lower-case option value.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Prune => "prune",
            Self::Path => "path",
        }
    }
}

/// Default search scheduling policy.
pub(crate) const DEFAULT_GPU_SEARCH_POLICY: &str = "auto";
/// Board gate for the `auto` policy: grid layer-cells at or above this count
/// amortize GPU engine initialization and field work.
pub(crate) const AUTO_GPU_SEARCH_MIN_STATES: u64 = 2_500_000;
/// Board gate for the `auto` policy: dense multi-connection boards are
/// eligible even when their grid has fewer layer-cells.
pub(crate) const AUTO_GPU_SEARCH_MIN_CONNECTIONS: usize = 40;

/// Scheduling policy for the GPU hybrid search.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GpuSearchPolicy {
    /// Use the GPU field only on boards large or dense enough to amortize
    /// engine initialization (`states >= 2.5M` or `connections >= 40`).
    #[default]
    Auto,
    /// Attempt the GPU field on every search above `gpu_search_min_nodes`.
    Always,
    /// Never use the GPU field.
    Off,
}

impl GpuSearchPolicy {
    /// Parses a configured policy name (`auto`, `always` or `off`).
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "auto" => Ok(Self::Auto),
            "always" => Ok(Self::Always),
            "off" => Ok(Self::Off),
            _ => Err("gpu_search_policy must be auto, always or off".to_string()),
        }
    }

    /// Returns the stable lower-case option value.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Always => "always",
            Self::Off => "off",
        }
    }

    /// Returns whether the policy permits any GPU search.
    #[must_use]
    pub fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// Resolves the user-facing search switch and policy into the effective
/// master switch and policy. Explicit `gpu_search_enabled` keeps its legacy
/// meaning (`true` = always, `false` = off); an explicit `gpu_search_policy`
/// selects the policy. Contradictory explicit combinations are rejected.
pub(crate) fn resolve_policy(
    enabled: Option<bool>,
    policy: Option<&str>,
) -> Result<(bool, GpuSearchPolicy), String> {
    match (enabled, policy) {
        (Some(false), Some(value)) if value != "off" => Err(format!(
            "gpu_search_enabled=false conflicts with gpu_search_policy={value}"
        )),
        (Some(true), Some("off")) => {
            Err("gpu_search_enabled=true conflicts with gpu_search_policy=off".to_string())
        }
        (_, Some(value)) => {
            let parsed = GpuSearchPolicy::parse(value)?;
            Ok((parsed.is_enabled(), parsed))
        }
        (Some(true), None) => Ok((true, GpuSearchPolicy::Always)),
        (Some(false), None) => Ok((false, GpuSearchPolicy::Off)),
        (None, None) => Ok((true, GpuSearchPolicy::Auto)),
    }
}

/// Returns whether a board passes the `auto` policy gate.
#[must_use]
pub(crate) fn auto_eligible(states: u64, connections: usize) -> bool {
    states >= AUTO_GPU_SEARCH_MIN_STATES || connections >= AUTO_GPU_SEARCH_MIN_CONNECTIONS
}
/// SPFA rounds encoded per submit; tuned for the RTX 2060 in the prototype.
#[cfg(feature = "gpu")]
pub(crate) const GPU_SEARCH_ROUNDS_PER_BATCH: u32 = 32;
/// Largest state space (layer-cells) the GPU search buffers support.
#[cfg(feature = "gpu")]
pub(crate) const GPU_SEARCH_MAX_STATES: usize = 16_000_000;
/// Largest layer count representable by the kernel's signal mask.
#[cfg(feature = "gpu")]
pub(crate) const GPU_SEARCH_MAX_LAYERS: usize = 31;
/// Upper bound on relaxation rounds before a field is declared unresolved.
#[cfg(feature = "gpu")]
const GPU_SEARCH_MAX_ROUNDS: u32 = 200_000;
/// Unreachable distance sentinel shared with the WGSL kernel (`u32::MAX`).
#[cfg(feature = "gpu")]
const INF_DISTANCE: u32 = u32::MAX;
/// Largest representable path cost; reaching it makes the GPU fall back so the
/// CPU can apply its own saturating arithmetic.
#[cfg(feature = "gpu")]
const COST_CAP: u32 = u32::MAX - 1;
/// GPU work (processed frontier states) may exceed the remaining CPU step
/// budget by this factor; the two units differ (CPU pops vs frontier entries).
#[cfg(feature = "gpu")]
const GPU_SEARCH_WORK_FACTOR: u64 = 4;

/// The router's step order, mirrored from `src/router.rs`.
#[cfg(feature = "gpu")]
const DIRECTIONS: [(i8, i8, u32); 8] = [
    (1, 0, 10),
    (-1, 0, 10),
    (0, 1, 10),
    (0, -1, 10),
    (1, 1, 14),
    (1, -1, 14),
    (-1, 1, 14),
    (-1, -1, 14),
];

#[cfg(feature = "gpu")]
fn to_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

#[cfg(feature = "gpu")]
fn to_usize(value: u32) -> usize {
    usize::try_from(value).unwrap_or(0)
}

#[cfg(feature = "gpu")]
fn to_u64(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

/// Structured GPU hybrid search counters reported with routing results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuSearchStats {
    /// GPU hybrid search is effectively enabled for this run.
    pub enabled: bool,
    /// Requested scheduling policy for this run (`auto`, `always` or `off`).
    pub policy: String,
    /// Searches that crossed the node threshold and asked the GPU path.
    pub searches: usize,
    /// Exact fields completed (found route or proven unreachable).
    pub fields: usize,
    /// Routes returned from a GPU-extracted path (path mode or an overlap shortcut).
    pub routes: usize,
    /// Prune-mode hand-offs whose exact bound was given to the continuing CPU A*
    /// (the search may still end without a route under a step/time budget).
    pub pruned: usize,
    /// Device buffer uploads performed (map snapshots and history).
    pub uploads: usize,
    /// GPU attempts that fell back to CPU A*.
    pub fallbacks: usize,
    /// Wall-clock milliseconds spent in GPU search attempts (diagnostic only;
    /// not part of the deterministic counter identity).
    pub ms: u64,
    /// Fallback or skip reason counts (stable lower-case keys).
    pub reasons: BTreeMap<String, u32>,
}

impl Default for GpuSearchStats {
    fn default() -> Self {
        Self {
            enabled: false,
            policy: GpuSearchPolicy::Off.as_str().to_string(),
            searches: 0,
            fields: 0,
            routes: 0,
            pruned: 0,
            uploads: 0,
            fallbacks: 0,
            ms: 0,
            reasons: BTreeMap::new(),
        }
    }
}

impl GpuSearchStats {
    /// Serializes the counters for structured results and diagnostics.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "enabled": self.enabled,
            "policy": self.policy,
            "searches": self.searches,
            "fields": self.fields,
            "pruned": self.pruned,
            "routes": self.routes,
            "uploads": self.uploads,
            "fallbacks": self.fallbacks,
            "ms": self.ms,
            "reasons": self.reasons,
        })
    }

    /// Sums another attempt's counters into this one.
    pub(crate) fn merge(&mut self, other: &Self) {
        self.enabled |= other.enabled;
        if self.policy.is_empty() || self.policy == GpuSearchPolicy::Off.as_str() {
            self.policy.clone_from(&other.policy);
        }
        self.searches = self.searches.saturating_add(other.searches);
        self.fields = self.fields.saturating_add(other.fields);
        self.pruned = self.pruned.saturating_add(other.pruned);
        self.routes = self.routes.saturating_add(other.routes);
        self.uploads = self.uploads.saturating_add(other.uploads);
        self.fallbacks = self.fallbacks.saturating_add(other.fallbacks);
        self.ms = self.ms.saturating_add(other.ms);
        for (reason, count) in &other.reasons {
            *self.reasons.entry(reason.clone()).or_insert(0) += *count;
        }
    }

    #[cfg(feature = "gpu")]
    fn record(&mut self, kind: OutcomeKind, uploads: usize) {
        match kind {
            OutcomeKind::Found | OutcomeKind::Pruned | OutcomeKind::NotFound => {
                self.fields = self.fields.saturating_add(1);
            }
            OutcomeKind::Fallback(reason) => {
                self.fallbacks = self.fallbacks.saturating_add(1);
                *self.reasons.entry(reason.to_string()).or_insert(0) += 1;
            }
        }
        if matches!(kind, OutcomeKind::Found) {
            self.routes = self.routes.saturating_add(1);
        }
        if matches!(kind, OutcomeKind::Pruned) {
            self.pruned = self.pruned.saturating_add(1);
        }
        self.uploads = self.uploads.saturating_add(uploads);
    }
}

/// Identity of one obstacle-map snapshot for device buffer reuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GpuMapRef {
    /// Process-unique map-set identity.
    pub snapshot_id: u64,
    /// Monotonic mutation counter of the map set.
    pub snapshot_version: u64,
    /// Effective net-class index into the map set.
    pub class: usize,
}

/// Everything the GPU field needs from one `Searcher::find_path` call.
#[cfg_attr(
    not(feature = "gpu"),
    allow(
        dead_code,
        reason = "fields are only read by the gpu-feature attempt implementation"
    )
)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the request mirrors independent search options one to one"
)]
pub(crate) struct AttemptRequest<'a> {
    /// Map snapshot identity for device buffer reuse.
    pub map_ref: GpuMapRef,
    /// Obstacle map of the queried net's class.
    pub map: &'a ObstacleMap,
    /// Board metadata (layers, via definitions).
    pub board: &'a Board,
    /// Queried net index.
    pub net: usize,
    /// Starting states (pins and, in main rounds, attached same-net pads).
    pub sources: &'a [usize],
    /// Target states.
    pub targets: &'a [usize],
    /// Target plane indices (GPU path falls back when non-empty).
    pub target_planes: &'a [usize],
    /// Per-cell history cost, or an empty slice in the first round.
    pub history: &'a [u32],
    /// Soft search mode (foreign copper is passable at a penalty).
    pub soft: bool,
    /// Class-scoped via links.
    pub via_links: &'a [Vec<ViaLink>],
    /// Per-layer step penalty.
    pub layer_penalty: &'a [u32],
    /// Via cost.
    pub via_cost: u32,
    /// Foreign-net crossing penalty in soft mode.
    pub foreign_penalty: u32,
    /// Board-level angle restriction.
    pub angle_restriction: AngleRestriction,
    /// Vias forbidden for this search.
    pub forbid_vias: bool,
    /// True when a lane guide is active (CPU fallback, floating-point penalty).
    pub lane_guided: bool,
    /// True when a via guide is active (CPU fallback, floating-point penalty).
    pub via_guided: bool,
    /// True when coarse G-Cell corridor guidance contributes search cost
    /// (CPU fallback; the GPU field does not model that cost).
    pub coarse_guided: bool,
    /// True when `PathFinder` present-congestion cost is active on the search
    /// (CPU fallback; the GPU field does not model that cost).
    pub present_congestion: bool,
    /// Hand-off strategy for this search.
    pub mode: GpuSearchMode,
    /// Remaining CPU step budget; 0 means unlimited.
    pub remaining_steps: u64,
    /// Cooperative stop control.
    pub control: Option<&'a RouteControl>,
}

#[cfg(feature = "gpu")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutcomeKind {
    Found,
    Pruned,
    NotFound,
    Fallback(&'static str),
}

/// Result of one GPU hybrid attempt.
#[cfg_attr(
    not(feature = "gpu"),
    allow(
        dead_code,
        reason = "the CPU-only attempt stub never constructs GPU outcomes"
    )
)]
pub(crate) enum AttemptOutcome {
    /// Optimal path states from a source to a target (path mode or an
    /// overlapping source/target pair).
    Found(Vec<usize>),
    /// Exact reverse cost-to-go per state and the optimal cost bound `C` for
    /// prune-mode CPU A* (states not reached are `u32::MAX`).
    Prune {
        /// Cost-to-go for each state index.
        dist: Vec<u32>,
        /// Optimal source-to-target cost `C`.
        bound: u32,
    },
    /// The target component is exact and contains no source.
    NotFound,
    /// The CPU A* search must continue.
    Fallback,
}

/// Shared per-run GPU search state: configuration, lazy engine and counters.
pub(crate) struct GpuSearchRuntime {
    min_nodes: u64,
    stats: Mutex<GpuSearchStats>,
    micros: Mutex<u64>,
    #[cfg(feature = "gpu")]
    map_options: MapOptions,
}

impl GpuSearchRuntime {
    /// CPU A* node threshold before a search may switch to the GPU field.
    #[must_use]
    pub(crate) fn min_nodes(&self) -> u64 {
        self.min_nodes
    }

    /// Snapshot of the counters for the routing result.
    #[must_use]
    pub(crate) fn snapshot(&self) -> GpuSearchStats {
        // Lock order matches `record`: stats first, then micros.
        let mut stats = self
            .stats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let micros = *self
            .micros
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        stats.ms = micros / 1000;
        stats
    }

    #[cfg(feature = "gpu")]
    fn record(&self, kind: OutcomeKind, uploads: usize, elapsed_micros: u64) {
        let mut stats = self
            .stats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        stats.record(kind, uploads);
        let mut micros = self
            .micros
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *micros = micros.saturating_add(elapsed_micros);
    }
}

/// Creates the per-attempt GPU search runtime when search is effectively
/// enabled, or returns `None` when the CPU A* path is the only path.
pub(crate) fn runtime_for(
    map_options: &MapOptions,
    enabled: bool,
    policy: GpuSearchPolicy,
    min_nodes: u64,
    states: u64,
    connections: usize,
) -> Option<Arc<GpuSearchRuntime>> {
    if !enabled || !policy.is_enabled() || !map_options.gpu {
        return None;
    }
    if map_options.effective_gpu_policy() == crate::grid::GpuPolicy::Off {
        return None;
    }
    if policy == GpuSearchPolicy::Auto && !auto_eligible(states, connections) {
        return None;
    }
    #[cfg(not(feature = "gpu"))]
    {
        let _ = (map_options, min_nodes, states, connections);
        return None;
    }
    #[cfg(feature = "gpu")]
    {
        let _ = (states, connections);
        Some(Arc::new(GpuSearchRuntime {
            min_nodes,
            stats: Mutex::new(GpuSearchStats {
                enabled: true,
                policy: policy.as_str().to_string(),
                ..GpuSearchStats::default()
            }),
            micros: Mutex::new(0),
            map_options: map_options.clone(),
        }))
    }
}

/// Counters for a run where GPU search is effectively disabled, so structured
/// results still explain why nothing was attempted. `enabled` is the master
/// switch and `auto_eligible` the board gate result for the `auto` policy.
#[must_use]
pub(crate) fn disabled_stats(
    map_options: &MapOptions,
    enabled: bool,
    policy: GpuSearchPolicy,
    auto_eligible: bool,
) -> GpuSearchStats {
    let effective = if enabled {
        policy
    } else {
        GpuSearchPolicy::Off
    };
    let mut stats = GpuSearchStats {
        policy: effective.as_str().to_string(),
        ..GpuSearchStats::default()
    };
    if effective == GpuSearchPolicy::Off {
        return stats;
    }
    let reason = if !cfg!(feature = "gpu") {
        "gpu_feature_missing"
    } else if !map_options.gpu {
        "gpu_disabled"
    } else if map_options.effective_gpu_policy() == crate::grid::GpuPolicy::Off {
        "gpu_policy_off"
    } else if effective == GpuSearchPolicy::Auto && !auto_eligible {
        "auto_skipped"
    } else {
        "gpu_search_disabled"
    };
    *stats.reasons.entry(reason.to_string()).or_insert(0) = 1;
    stats
}

/// Attempts the GPU field for one search; the caller continues CPU A* on
/// `Fallback`.
#[cfg(not(feature = "gpu"))]
pub(crate) fn attempt(runtime: &GpuSearchRuntime, request: &AttemptRequest<'_>) -> AttemptOutcome {
    let _ = (runtime, request);
    AttemptOutcome::Fallback
}

/// Attempts the GPU field for one search; the caller continues CPU A* on
/// `Fallback`.
#[cfg(feature = "gpu")]
pub(crate) fn attempt(runtime: &GpuSearchRuntime, request: &AttemptRequest<'_>) -> AttemptOutcome {
    let started = Instant::now();
    {
        let mut stats = runtime
            .stats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        stats.searches = stats.searches.saturating_add(1);
    }
    let finish = |kind: OutcomeKind, uploads: usize| {
        let micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        runtime.record(kind, uploads, micros);
    };
    // Modes the CPU path owns exactly.
    if !request.target_planes.is_empty() {
        finish(OutcomeKind::Fallback("plane_targets"), 0);
        return AttemptOutcome::Fallback;
    }
    if request.lane_guided {
        finish(OutcomeKind::Fallback("lane_guide"), 0);
        return AttemptOutcome::Fallback;
    }
    if request.via_guided {
        finish(OutcomeKind::Fallback("via_guide"), 0);
        return AttemptOutcome::Fallback;
    }
    if request.coarse_guided {
        finish(OutcomeKind::Fallback("coarse_guidance"), 0);
        return AttemptOutcome::Fallback;
    }
    if request.present_congestion {
        finish(OutcomeKind::Fallback("present_congestion"), 0);
        return AttemptOutcome::Fallback;
    }
    if request.via_cost == 0 {
        // Zero-cost vias break strict distance descent in path extraction.
        finish(OutcomeKind::Fallback("zero_cost_via"), 0);
        return AttemptOutcome::Fallback;
    }
    let cells = request.map.grid.cells();
    let layers = request.board.layers.len().max(1);
    let states = cells.saturating_mul(layers);
    if states == 0 || cells == 0 {
        finish(OutcomeKind::Fallback("empty_grid"), 0);
        return AttemptOutcome::Fallback;
    }
    if states > GPU_SEARCH_MAX_STATES {
        finish(OutcomeKind::Fallback("too_large"), 0);
        return AttemptOutcome::Fallback;
    }
    if layers > GPU_SEARCH_MAX_LAYERS {
        finish(OutcomeKind::Fallback("too_many_layers"), 0);
        return AttemptOutcome::Fallback;
    }
    if request.map.blocked.len() != states || request.map.via_blocked.len() != states {
        finish(OutcomeKind::Fallback("map_shape"), 0);
        return AttemptOutcome::Fallback;
    }
    if !request.history.is_empty() && request.history.len() != cells {
        finish(OutcomeKind::Fallback("history_shape"), 0);
        return AttemptOutcome::Fallback;
    }
    let engine = match engine_for(&runtime.map_options) {
        Ok(engine) => engine,
        Err(reason) => {
            finish(OutcomeKind::Fallback(reason), 0);
            return AttemptOutcome::Fallback;
        }
    };
    let outcome = {
        let mut guard = engine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.search(request)
    };
    match outcome {
        EngineOutcome::Found { path, uploads } => {
            finish(OutcomeKind::Found, uploads);
            AttemptOutcome::Found(path)
        }
        EngineOutcome::Prune {
            dist,
            bound,
            uploads,
        } => {
            finish(OutcomeKind::Pruned, uploads);
            AttemptOutcome::Prune { dist, bound }
        }
        EngineOutcome::NotFound { uploads } => {
            finish(OutcomeKind::NotFound, uploads);
            AttemptOutcome::NotFound
        }
        EngineOutcome::Fallback { reason, uploads } => {
            finish(OutcomeKind::Fallback(reason), uploads);
            AttemptOutcome::Fallback
        }
    }
}

#[cfg(feature = "gpu")]
fn passable(value: u32, own: u32, soft: bool) -> bool {
    value == 0 || value == own || (soft && value != HARD_BLOCK && value != EDGE_BLOCK)
}

#[cfg(feature = "gpu")]
fn via_passable_at(map: &ObstacleMap, cells: usize, layer: usize, cell: usize, own: u32) -> bool {
    let Some(&value) = map.via_blocked.get(layer * cells + cell) else {
        return false;
    };
    value == 0 || value == own
}

#[cfg(feature = "gpu")]
fn trace_step(from_cell: usize, to_cell: usize, width: usize) -> Option<(i8, i8, u32)> {
    let (fx, fy) = (from_cell % width, from_cell / width);
    let (tx, ty) = (to_cell % width, to_cell / width);
    let dx = i64::try_from(tx).ok()? - i64::try_from(fx).ok()?;
    let dy = i64::try_from(ty).ok()? - i64::try_from(fy).ok()?;
    if dx.abs() > 1 || dy.abs() > 1 || (dx == 0 && dy == 0) {
        return None;
    }
    let step_cost = if dx != 0 && dy != 0 { 14 } else { 10 };
    Some((i8::try_from(dx).ok()?, i8::try_from(dy).ok()?, step_cost))
}

#[cfg(feature = "gpu")]
fn trace_transition_cost(
    request: &AttemptRequest<'_>,
    own: u32,
    history_active: bool,
    layer: usize,
    from_cell: usize,
    to_cell: usize,
) -> Option<u32> {
    let grid = request.map.grid;
    let cells = grid.cells();
    if layer >= request.board.layers.len().max(1) {
        return None;
    }
    if !request
        .board
        .layers
        .get(layer)
        .is_none_or(|entry| entry.signal)
    {
        return None;
    }
    let (dx, dy, step_cost) = trace_step(from_cell, to_cell, grid.width)?;
    if dx != 0 && dy != 0 && !request.angle_restriction.allows_diagonal() {
        return None;
    }
    let base = layer * cells;
    let value = request.map.blocked[base + to_cell];
    if !passable(value, own, request.soft) {
        return None;
    }
    if dx != 0 && dy != 0 {
        let (fx, fy) = (from_cell % grid.width, from_cell / grid.width);
        let (tx, ty) = (to_cell % grid.width, to_cell / grid.width);
        let side_a = base + fy * grid.width + tx;
        let side_b = base + ty * grid.width + fx;
        if !passable(request.map.blocked[side_a], own, request.soft)
            || !passable(request.map.blocked[side_b], own, request.soft)
        {
            return None;
        }
    }
    let foreign = value != 0 && value != own;
    let mut cost = step_cost;
    cost = cost.checked_add(request.layer_penalty.get(layer).copied().unwrap_or(0))?;
    cost = cost.checked_add(if history_active {
        request.history.get(to_cell).copied().unwrap_or(0)
    } else {
        0
    })?;
    if foreign {
        cost = cost.checked_add(request.foreign_penalty)?;
    }
    Some(cost)
}

#[cfg(feature = "gpu")]
fn via_transition_cost(
    request: &AttemptRequest<'_>,
    cells: usize,
    own: u32,
    history_active: bool,
    from_layer: usize,
    cell: usize,
    to_layer: usize,
) -> Option<u32> {
    if request.forbid_vias || to_layer >= request.board.layers.len().max(1) {
        return None;
    }
    let links = request.via_links.get(from_layer)?;
    let mut link_ok = false;
    for link in links {
        if !link.other_layers.contains(&to_layer) {
            continue;
        }
        let Some(definition) = request.board.vias.get(link.definition) else {
            continue;
        };
        if definition
            .shapes
            .iter()
            .all(|(layer, _)| via_passable_at(request.map, cells, *layer, cell, own))
        {
            link_ok = true;
            break;
        }
    }
    if !link_ok {
        return None;
    }
    let value = request.map.blocked[to_layer * cells + cell];
    if value != 0 && value != own {
        return None;
    }
    let mut cost = request.via_cost;
    if history_active {
        cost = cost.checked_add(request.history.get(cell).copied().unwrap_or(0))?;
    }
    Some(cost)
}

/// Computes the exact forward cost of a grid path under the same rules as the
/// CPU search, validating every transition. Returns `None` for an invalid path.
#[cfg(feature = "gpu")]
pub(crate) fn path_cost(request: &AttemptRequest<'_>, path: &[usize]) -> Option<u32> {
    let cells = request.map.grid.cells();
    let states = cells.checked_mul(request.board.layers.len().max(1))?;
    let own = net_value(request.net);
    let history_active = !request.history.is_empty();
    let first = *path.first()?;
    let last = *path.last()?;
    if path.iter().any(|&state| state >= states) {
        return None;
    }
    if !request.sources.contains(&first) || !request.targets.contains(&last) {
        return None;
    }
    let mut total = 0_u32;
    for window in path.windows(2) {
        let from = window[0];
        let to = window[1];
        let from_layer = from / cells;
        let from_cell = from % cells;
        let to_layer = to / cells;
        let to_cell = to % cells;
        if from_layer == to_layer {
            let cost = trace_transition_cost(
                request,
                own,
                history_active,
                from_layer,
                from_cell,
                to_cell,
            )?;
            total = total.checked_add(cost)?;
        } else if from_cell == to_cell {
            let cost = via_transition_cost(
                request,
                cells,
                own,
                history_active,
                from_layer,
                from_cell,
                to_layer,
            )?;
            total = total.checked_add(cost)?;
        } else {
            return None;
        }
    }
    Some(total)
}

/// Extracts an optimal path from the exact reverse distance field. Ties are
/// resolved in fixed `DIRECTIONS` + via-link order, so the path is deterministic
/// for a given field (CPU A* may break equal-cost ties differently).
#[expect(
    clippy::too_many_lines,
    reason = "path extraction mirrors the forward search rules step by step"
)]
#[cfg(feature = "gpu")]
fn extract_path(request: &AttemptRequest<'_>, dist: &[u32]) -> Option<(u32, Vec<usize>)> {
    let grid = request.map.grid;
    let cells = grid.cells();
    let states = cells.checked_mul(request.board.layers.len().max(1))?;
    if dist.len() < states {
        return None;
    }
    let own = net_value(request.net);
    let history_active = !request.history.is_empty();
    let mut sources: Vec<usize> = request
        .sources
        .iter()
        .copied()
        .filter(|&state| state < states)
        .collect();
    sources.sort_unstable();
    sources.dedup();
    let mut targets: Vec<usize> = request
        .targets
        .iter()
        .copied()
        .filter(|&state| state < states)
        .collect();
    targets.sort_unstable();
    targets.dedup();
    if sources.is_empty() || targets.is_empty() {
        return None;
    }
    let mut start: Option<usize> = None;
    let mut best = u32::MAX;
    for &source in &sources {
        let value = dist[source];
        if value < best {
            best = value;
            start = Some(source);
        }
    }
    let mut current = start?;
    if best == INF_DISTANCE {
        return None;
    }
    let mut path = vec![current];
    let mut guard = 0_usize;
    while targets.binary_search(&current).is_err() {
        guard += 1;
        if guard > states.max(4_000_000) {
            return None;
        }
        let d = dist[current];
        let layer = current / cells;
        let cell = current % cells;
        let (cx, cy) = (cell % grid.width, cell / grid.width);
        let layer_base = layer * cells;
        let mut next: Option<usize> = None;
        for &(step_x, step_y, _) in &DIRECTIONS {
            if step_x != 0 && step_y != 0 && !request.angle_restriction.allows_diagonal() {
                continue;
            }
            let tx = match step_x {
                -1 => {
                    if cx == 0 {
                        continue;
                    }
                    cx - 1
                }
                1 => {
                    if cx + 1 >= grid.width {
                        continue;
                    }
                    cx + 1
                }
                _ => cx,
            };
            let ty = match step_y {
                -1 => {
                    if cy == 0 {
                        continue;
                    }
                    cy - 1
                }
                1 => {
                    if cy + 1 >= grid.height {
                        continue;
                    }
                    cy + 1
                }
                _ => cy,
            };
            let to_cell = ty * grid.width + tx;
            let Some(cost) =
                trace_transition_cost(request, own, history_active, layer, cell, to_cell)
            else {
                continue;
            };
            let next_state = layer_base + to_cell;
            if dist[next_state] != INF_DISTANCE && cost.saturating_add(dist[next_state]) == d {
                next = Some(next_state);
                break;
            }
        }
        if next.is_none() {
            let links = request.via_links.get(layer).map_or(&[][..], Vec::as_slice);
            'via: for link in links {
                for &other_layer in &link.other_layers {
                    let next_state = other_layer * cells + cell;
                    if next_state >= states {
                        continue;
                    }
                    let Some(cost) = via_transition_cost(
                        request,
                        cells,
                        own,
                        history_active,
                        layer,
                        cell,
                        other_layer,
                    ) else {
                        continue;
                    };
                    if dist[next_state] != INF_DISTANCE
                        && cost.saturating_add(dist[next_state]) == d
                    {
                        next = Some(next_state);
                        break 'via;
                    }
                }
            }
        }
        let next = next?;
        if dist[next] >= d {
            return None;
        }
        current = next;
        path.push(current);
    }
    Some((best, path))
}

#[cfg(feature = "gpu")]
mod engine_impl {
    use super::{
        Arc, AttemptRequest, COST_CAP, GPU_SEARCH_MAX_LAYERS, GPU_SEARCH_MAX_ROUNDS,
        GPU_SEARCH_ROUNDS_PER_BATCH, GPU_SEARCH_WORK_FACTOR, GpuSearchMode, INF_DISTANCE, Instant,
        MapOptions, Mutex, extract_path, net_value, path_cost, to_u32, to_u64, to_usize,
    };
    use std::collections::HashMap;
    use std::time::Duration;

    use crate::gpu::GpuContext;

    /// Result of one exact field attempt inside the engine.
    pub(super) enum EngineOutcome {
        Found {
            path: Vec<usize>,
            uploads: usize,
        },
        Prune {
            dist: Vec<u32>,
            bound: u32,
            uploads: usize,
        },
        NotFound {
            uploads: usize,
        },
        Fallback {
            reason: &'static str,
            uploads: usize,
        },
    }

    struct Pipelines {
        init: wgpu::ComputePipeline,
        seed: wgpu::ComputePipeline,
        expand: wgpu::ComputePipeline,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    struct MapBufferKey {
        snapshot_id: u64,
        snapshot_version: u64,
        class: usize,
        states: usize,
    }

    struct ClassCacheEntry {
        key: MapBufferKey,
        buffer: wgpu::Buffer,
        capacity: u64,
        buffer_id: u64,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    struct BindToken {
        work_generation: u64,
        aux_id: u64,
        history_id: u64,
        state_id: u64,
    }

    struct BindCache {
        token: BindToken,
        groups: Vec<wgpu::BindGroup>,
    }

    type EngineHandle = Arc<Mutex<SearchEngine>>;
    type EngineCache = HashMap<String, Result<EngineHandle, &'static str>>;

    static ENGINES: std::sync::OnceLock<Mutex<EngineCache>> = std::sync::OnceLock::new();

    /// Returns the process-wide search engine for one GPU selection, compiling
    /// the shader and creating pipelines lazily on the first attempt only. The
    /// engine and its class-map cache are shared by every route attempt and
    /// refinement that uses the same device selection.
    pub(super) fn engine_for(options: &MapOptions) -> Result<EngineHandle, &'static str> {
        let key = crate::gpu::search_context_key(options);
        let cache = ENGINES.get_or_init(|| Mutex::new(HashMap::new()));
        let mut cache = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = cache.get(&key) {
            return existing.clone();
        }
        let created = crate::gpu::search_context(options)
            .map_err(|_| "device_unavailable")
            .and_then(|context| {
                SearchEngine::new(context).map(|engine| Arc::new(Mutex::new(engine)))
            });
        cache.insert(key, created.clone());
        created
    }

    /// Device buffers, pipelines and per-snapshot caches for GPU search.
    pub(super) struct SearchEngine {
        context: Arc<GpuContext>,
        bind_layout: wgpu::BindGroupLayout,
        pipelines: Pipelines,
        rounds_per_batch: u32,
        counters_len: usize,
        round_buffers: Vec<wgpu::Buffer>,
        aux: wgpu::Buffer,
        aux_capacity: u64,
        aux_id: u64,
        history: wgpu::Buffer,
        history_capacity: u64,
        history_id: u64,
        history_values: Vec<u32>,
        dist: wgpu::Buffer,
        frontier_a: wgpu::Buffer,
        frontier_b: wgpu::Buffer,
        counters: wgpu::Buffer,
        class_cache: HashMap<usize, ClassCacheEntry>,
        work_states: usize,
        work_cells: usize,
        work_generation: u64,
        next_buffer_id: u64,
        bind_cache: Option<BindCache>,
    }

    impl SearchEngine {
        #[expect(
            clippy::too_many_lines,
            reason = "pipeline, layout and round-buffer creation is one initialization sequence"
        )]
        pub(super) fn new(context: Arc<GpuContext>) -> Result<Self, &'static str> {
            let device = context.search_device();
            let limits = context.search_limits();
            if limits.max_storage_buffers_per_shader_stage < 8
                || limits.max_compute_invocations_per_workgroup < 128
                || limits.max_compute_workgroup_size_x < 128
                || limits.max_compute_workgroups_per_dimension == 0
            {
                return Err("engine_init_failed");
            }
            let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("rurouting GPU search"),
                source: wgpu::ShaderSource::Wgsl(include_str!("gpu_search.wgsl").into()),
            });
            let entries: Vec<wgpu::BindGroupLayoutEntry> = (0..8)
                .map(|binding| wgpu::BindGroupLayoutEntry {
                    binding,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage {
                            read_only: matches!(binding, 0 | 1 | 2 | 7),
                        },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                })
                .collect();
            let bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("rurouting GPU search layout"),
                entries: &entries,
            });
            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("rurouting GPU search pipeline layout"),
                bind_group_layouts: &[Some(&bind_layout)],
                immediate_size: 0,
            });
            let make_pipeline = |label: &'static str, entry_point: &'static str| {
                device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: Some(label),
                    layout: Some(&pipeline_layout),
                    module: &shader,
                    entry_point: Some(entry_point),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    cache: None,
                })
            };
            let pipelines = Pipelines {
                init: make_pipeline("rurouting GPU search init", "init_dist"),
                seed: make_pipeline("rurouting GPU search seed", "seed_targets"),
                expand: make_pipeline("rurouting GPU search expand", "expand_round"),
            };
            if pollster::block_on(scope.pop()).is_some() {
                return Err("engine_init_failed");
            }
            let rounds_per_batch = GPU_SEARCH_ROUNDS_PER_BATCH;
            let counters_len = to_usize(2 * rounds_per_batch + 4);
            let mut round_buffers = Vec::with_capacity(to_usize(rounds_per_batch));
            let queue = context.search_queue();
            for round in 0..rounds_per_batch {
                let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("rurouting GPU search round id"),
                    size: 4,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                queue.write_buffer(&buffer, 0, &round.to_le_bytes());
                round_buffers.push(buffer);
            }
            let storage_usage = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST;
            let make_dummy = |label: &'static str, usage: wgpu::BufferUsages| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some(label),
                    size: 4,
                    usage,
                    mapped_at_creation: false,
                })
            };
            let aux = make_dummy("rurouting GPU search aux", storage_usage);
            let history = make_dummy("rurouting GPU search history", storage_usage);
            let dist = make_dummy("rurouting GPU search dist", storage_usage);
            let frontier_a = make_dummy("rurouting GPU search frontier a", storage_usage);
            let frontier_b = make_dummy("rurouting GPU search frontier b", storage_usage);
            let counters = make_dummy(
                "rurouting GPU search counters",
                storage_usage | wgpu::BufferUsages::COPY_SRC,
            );
            Ok(Self {
                context,
                bind_layout,
                pipelines,
                rounds_per_batch,
                counters_len,
                round_buffers,
                aux,
                aux_capacity: 4,
                aux_id: 0,
                history,
                history_capacity: 4,
                history_id: 0,
                history_values: Vec::new(),
                dist,
                frontier_a,
                frontier_b,
                counters,
                class_cache: HashMap::new(),
                work_states: usize::MAX,
                work_cells: usize::MAX,
                work_generation: 0,
                next_buffer_id: 1,
                bind_cache: None,
            })
        }

        fn next_id(&mut self) -> u64 {
            let id = self.next_buffer_id;
            self.next_buffer_id += 1;
            id
        }

        fn create_storage(&self, label: &'static str, bytes: u64, copy_src: bool) -> wgpu::Buffer {
            let mut usage = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST;
            if copy_src {
                usage |= wgpu::BufferUsages::COPY_SRC;
            }
            self.context
                .search_device()
                .create_buffer(&wgpu::BufferDescriptor {
                    label: Some(label),
                    size: bytes.max(4),
                    usage,
                    mapped_at_creation: false,
                })
        }

        fn prepare_work(&mut self, states: usize, cells: usize) -> Result<(), &'static str> {
            let limits = self.context.search_limits();
            let frontier_capacity = states.saturating_mul(2).max(1);
            let dist_bytes = to_u64(states.max(1)) * 4;
            let frontier_bytes = to_u64(frontier_capacity) * 4;
            let counters_bytes = to_u64(self.counters_len) * 4;
            let max_bytes = limits
                .max_buffer_size
                .min(limits.max_storage_buffer_binding_size);
            if dist_bytes > max_bytes || frontier_bytes > max_bytes || counters_bytes > max_bytes {
                return Err("too_large");
            }
            if states == self.work_states && cells == self.work_cells {
                return Ok(());
            }
            self.dist = self.create_storage("rurouting GPU search dist", dist_bytes, true);
            self.frontier_a =
                self.create_storage("rurouting GPU search frontier a", frontier_bytes, false);
            self.frontier_b =
                self.create_storage("rurouting GPU search frontier b", frontier_bytes, false);
            self.counters =
                self.create_storage("rurouting GPU search counters", counters_bytes, true);
            self.work_generation += 1;
            self.bind_cache = None;
            self.work_states = states;
            self.work_cells = cells;
            Ok(())
        }

        fn ensure_aux(&mut self, words: usize) -> Result<(), &'static str> {
            let bytes = to_u64(words.max(1)) * 4;
            let limits = self.context.search_limits();
            if bytes > limits.max_buffer_size || bytes > limits.max_storage_buffer_binding_size {
                return Err("too_large");
            }
            if bytes > self.aux_capacity {
                self.aux = self.create_storage("rurouting GPU search aux", bytes, false);
                self.aux_capacity = bytes;
                self.aux_id = self.next_id();
                self.bind_cache = None;
            }
            Ok(())
        }

        fn ensure_history(&mut self, cells: usize) -> Result<(), &'static str> {
            let bytes = to_u64(cells.max(1)) * 4;
            let limits = self.context.search_limits();
            if bytes > limits.max_buffer_size || bytes > limits.max_storage_buffer_binding_size {
                return Err("too_large");
            }
            if bytes > self.history_capacity {
                self.history = self.create_storage("rurouting GPU search history", bytes, false);
                self.history_capacity = bytes;
                self.history_id = self.next_id();
                self.history_values.clear();
                self.bind_cache = None;
            }
            Ok(())
        }

        /// Returns the map-snapshot buffer (reused while the snapshot identity is
        /// unchanged), its buffer id and whether an upload happened.
        fn map_buffer(
            &mut self,
            request: &AttemptRequest<'_>,
            states: usize,
        ) -> Result<(wgpu::Buffer, u64, bool), &'static str> {
            let key = MapBufferKey {
                snapshot_id: request.map_ref.snapshot_id,
                snapshot_version: request.map_ref.snapshot_version,
                class: request.map_ref.class,
                states,
            };
            let bytes = to_u64(states) * 8;
            let limits = self.context.search_limits();
            if bytes > limits.max_buffer_size || bytes > limits.max_storage_buffer_binding_size {
                return Err("too_large");
            }
            if let Some(entry) = self.class_cache.get(&request.map_ref.class)
                && entry.key == key
                && entry.capacity >= bytes
            {
                return Ok((entry.buffer.clone(), entry.buffer_id, false));
            }
            let mut values = Vec::with_capacity(states.saturating_mul(2));
            values.extend_from_slice(&request.map.blocked);
            values.extend_from_slice(&request.map.via_blocked);
            let bytes_vec = u32s_to_bytes(&values);
            let replace = self
                .class_cache
                .get(&request.map_ref.class)
                .is_some_and(|entry| entry.capacity >= bytes);
            let (buffer, buffer_id) = if replace {
                if let Some(entry) = self.class_cache.get_mut(&request.map_ref.class) {
                    entry.key = key;
                    (entry.buffer.clone(), entry.buffer_id)
                } else {
                    return Err("map_shape");
                }
            } else {
                let buffer = self.create_storage("rurouting GPU search map", bytes, false);
                let buffer_id = self.next_id();
                self.class_cache.insert(
                    request.map_ref.class,
                    ClassCacheEntry {
                        key,
                        buffer: buffer.clone(),
                        capacity: bytes,
                        buffer_id,
                    },
                );
                // Bound device map memory across long-lived MCP processes.
                if self.class_cache.len() > 3
                    && let Some(evict) = self
                        .class_cache
                        .keys()
                        .find(|class| **class != request.map_ref.class)
                        .copied()
                {
                    self.class_cache.remove(&evict);
                }
                (buffer, buffer_id)
            };
            self.context
                .search_queue()
                .write_buffer(&buffer, 0, &bytes_vec);
            Ok((buffer, buffer_id, true))
        }

        fn bind_groups(&mut self, state_buffer: &wgpu::Buffer, state_id: u64) {
            let token = BindToken {
                work_generation: self.work_generation,
                aux_id: self.aux_id,
                history_id: self.history_id,
                state_id,
            };
            if self
                .bind_cache
                .as_ref()
                .is_some_and(|cache| cache.token == token)
            {
                return;
            }
            let mut groups = Vec::with_capacity(to_usize(self.rounds_per_batch));
            for round in 0..to_usize(self.rounds_per_batch) {
                let entries = [
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.aux.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: state_buffer.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: self.history.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: self.dist.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: self.frontier_a.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: self.frontier_b.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: self.counters.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 7,
                        resource: self.round_buffers[round].as_entire_binding(),
                    },
                ];
                let group =
                    self.context
                        .search_device()
                        .create_bind_group(&wgpu::BindGroupDescriptor {
                            label: Some("rurouting GPU search bind group"),
                            layout: &self.bind_layout,
                            entries: &entries,
                        });
                groups.push(group);
            }
            self.bind_cache = Some(BindCache { token, groups });
        }

        pub(super) fn search(&mut self, request: &AttemptRequest<'_>) -> EngineOutcome {
            let mut uploads = 0_usize;
            match self.search_inner(request, &mut uploads) {
                Ok(outcome) => outcome,
                Err(reason) => EngineOutcome::Fallback { reason, uploads },
            }
        }

        #[expect(
            clippy::too_many_lines,
            reason = "field setup, batched rounds, early stop and path validation form one sequence"
        )]
        fn search_inner(
            &mut self,
            request: &AttemptRequest<'_>,
            uploads: &mut usize,
        ) -> Result<EngineOutcome, &'static str> {
            let grid = request.map.grid;
            let cells = grid.cells();
            let layers = request.board.layers.len().max(1);
            let states = cells * layers;
            let own = net_value(request.net);
            let mut targets: Vec<u32> = request
                .targets
                .iter()
                .copied()
                .filter(|&state| state < states)
                .map(to_u32)
                .collect();
            targets.sort_unstable();
            targets.dedup();
            if targets.is_empty() {
                return Err("empty_query");
            }
            let mut sources: Vec<u32> = request
                .sources
                .iter()
                .copied()
                .filter(|&state| state < states)
                .map(to_u32)
                .collect();
            sources.sort_unstable();
            sources.dedup();
            if sources.is_empty() {
                return Err("empty_query");
            }
            // A source that is also a target is already an optimal zero-cost
            // path; CPU A* returns it on its first pop.
            if let Some(&state) = sources
                .iter()
                .find(|source| targets.binary_search(source).is_ok())
            {
                return Ok(EngineOutcome::Found {
                    path: vec![to_usize(state)],
                    uploads: *uploads,
                });
            }
            // Via table entries: (from_layer, to_layer, definition layer mask).
            let mut entries: Vec<(u32, u32, u32)> = Vec::new();
            for (from_layer, links) in request.via_links.iter().enumerate() {
                if from_layer >= layers {
                    break;
                }
                for link in links {
                    let Some(definition) = request.board.vias.get(link.definition) else {
                        continue;
                    };
                    let mut def_mask = 0_u32;
                    for (shape_layer, _) in &definition.shapes {
                        if *shape_layer >= layers || *shape_layer >= GPU_SEARCH_MAX_LAYERS {
                            return Err("too_many_layers");
                        }
                        def_mask |= 1_u32 << *shape_layer;
                    }
                    for &to_layer in &link.other_layers {
                        if to_layer >= layers || to_layer == from_layer {
                            continue;
                        }
                        let entry = (to_u32(from_layer), to_u32(to_layer), def_mask);
                        if !entries.contains(&entry) {
                            entries.push(entry);
                        }
                    }
                }
            }
            let mut signal_mask = 0_u32;
            for layer in 0..layers.min(GPU_SEARCH_MAX_LAYERS) {
                if request
                    .board
                    .layers
                    .get(layer)
                    .is_none_or(|entry| entry.signal)
                {
                    signal_mask |= 1_u32 << layer;
                }
            }
            let is_source_words = states.div_ceil(32);
            let mut is_source = vec![0_u32; is_source_words];
            for &source in &sources {
                is_source[to_usize(source) >> 5] |= 1_u32 << (source & 31);
            }
            let rounds = self.rounds_per_batch;
            self.prepare_work(states, cells)?;
            let aux_words = 24 + layers + entries.len() * 3 + targets.len() + is_source_words;
            self.ensure_aux(aux_words)?;
            let history_present = !request.history.is_empty();
            if history_present {
                self.ensure_history(cells)?;
                if self.history_values.as_slice() != request.history {
                    self.context.search_queue().write_buffer(
                        &self.history,
                        0,
                        &u32s_to_bytes(request.history),
                    );
                    self.history_values.clear();
                    self.history_values.extend_from_slice(request.history);
                    *uploads += 1;
                }
            }
            let (state_buffer, state_id, upload_flag) = self.map_buffer(request, states)?;
            if upload_flag {
                *uploads += 1;
            }
            // Aux: params, layer penalties, via table, targets, source bitset.
            let mut aux = vec![0_u32; aux_words];
            let layer_off = 24;
            let table_off = layer_off + layers;
            let targets_off = table_off + entries.len() * 3;
            let is_source_off = targets_off + targets.len();
            aux[0] = to_u32(grid.width);
            aux[1] = to_u32(grid.height);
            aux[2] = to_u32(cells);
            aux[3] = to_u32(layers);
            aux[4] = own;
            aux[5] = u32::from(request.soft);
            aux[6] = u32::from(request.angle_restriction.allows_diagonal());
            aux[7] = u32::from(request.forbid_vias);
            aux[8] = request.via_cost;
            aux[9] = request.foreign_penalty;
            aux[10] = u32::from(history_present);
            aux[11] = to_u32(entries.len());
            aux[12] = to_u32(table_off);
            aux[13] = to_u32(targets_off);
            aux[14] = to_u32(targets.len());
            aux[15] = to_u32(is_source_off);
            aux[16] = to_u32(states.saturating_mul(2));
            aux[17] = rounds;
            aux[18] = to_u32(states);
            aux[19] = signal_mask;
            for (index, value) in request.layer_penalty.iter().enumerate() {
                if index < layers {
                    aux[layer_off + index] = *value;
                }
            }
            for (index, (from, to, def_mask)) in entries.iter().enumerate() {
                aux[table_off + index * 3] = *from;
                aux[table_off + index * 3 + 1] = *to;
                aux[table_off + index * 3 + 2] = *def_mask;
            }
            aux[targets_off..targets_off + targets.len()].copy_from_slice(&targets);
            aux[is_source_off..is_source_off + is_source_words].copy_from_slice(&is_source);
            self.context
                .search_queue()
                .write_buffer(&self.aux, 0, &u32s_to_bytes(&aux));
            self.bind_groups(&state_buffer, state_id);
            let device = self.context.search_device();
            let queue = self.context.search_queue();
            let init_blocks = to_u32(states.div_ceil(256)).clamp(1, 1024);
            let seed_blocks = to_u32(targets.len().div_ceil(64)).clamp(1, 1024);
            let bind_groups = self
                .bind_cache
                .as_ref()
                .ok_or("engine_init_failed")?
                .groups
                .clone();
            {
                let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("rurouting GPU search init"),
                });
                {
                    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                        label: Some("rurouting GPU search init dist"),
                        timestamp_writes: None,
                    });
                    pass.set_pipeline(&self.pipelines.init);
                    pass.set_bind_group(0, &bind_groups[0], &[]);
                    pass.dispatch_workgroups(init_blocks, 1, 1);
                }
                {
                    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                        label: Some("rurouting GPU search seed"),
                        timestamp_writes: None,
                    });
                    pass.set_pipeline(&self.pipelines.seed);
                    pass.set_bind_group(0, &bind_groups[0], &[]);
                    pass.dispatch_workgroups(seed_blocks, 1, 1);
                }
                queue.submit(Some(encoder.finish()));
                let _ = device.poll(wgpu::PollType::wait_indefinitely());
            }
            let grid_workgroups = to_u32(states.div_ceil(8192)).clamp(16, 512);
            let mut cur_count = to_u32(targets.len());
            let mut best = INF_DISTANCE;
            let mut rounds_done = 0_u32;
            let mut processed_total = 0_u64;
            let mut converged = false;
            while cur_count > 0 && rounds_done < GPU_SEARCH_MAX_ROUNDS {
                if let Some(control) = request.control
                    && control.check_stop().is_some()
                {
                    return Err("cancelled");
                }
                let r_count = rounds.min(GPU_SEARCH_MAX_ROUNDS - rounds_done);
                let mut counters = vec![0_u32; self.counters_len];
                counters[0] = cur_count;
                counters[to_usize(rounds + 1)] = best;
                for slot in 0..=rounds {
                    counters[to_usize(rounds + 3 + slot)] = INF_DISTANCE;
                }
                queue.write_buffer(&self.counters, 0, &u32s_to_bytes(&counters));
                let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("rurouting GPU search rounds"),
                });
                for round in 0..r_count {
                    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                        label: Some("rurouting GPU search expand"),
                        timestamp_writes: None,
                    });
                    pass.set_pipeline(&self.pipelines.expand);
                    pass.set_bind_group(0, &bind_groups[to_usize(round)], &[]);
                    pass.dispatch_workgroups(grid_workgroups, 1, 1);
                }
                queue.submit(Some(encoder.finish()));
                let observed = read_u32s(&self.context, &self.counters, self.counters_len)
                    .ok_or("device_error")?;
                let mut batch_processed = 0_u64;
                for count in &observed[..to_usize(r_count)] {
                    batch_processed = batch_processed.saturating_add(u64::from(*count));
                }
                processed_total = processed_total.saturating_add(batch_processed);
                // `max_steps` caps CPU A* pops. A GPU field processes frontier
                // entries (states per round, including re-relaxations), so its
                // deterministic work budget allows four times the remaining
                // CPU step budget; on exhaustion the CPU search continues with
                // its original `max_steps` budget and partial state untouched.
                if request.remaining_steps > 0
                    && processed_total
                        > request
                            .remaining_steps
                            .saturating_mul(GPU_SEARCH_WORK_FACTOR)
                {
                    return Err("budget");
                }
                rounds_done += r_count;
                cur_count = observed[to_usize(rounds)];
                best = best.min(observed[to_usize(rounds + 1)]);
                if observed[to_usize(rounds + 2)] != 0 {
                    return Err("overflow");
                }
                let min_next = observed[to_usize(rounds + 3 + r_count)];
                if best < INF_DISTANCE && min_next >= best {
                    converged = true;
                    break;
                }
            }
            if cur_count > 0 && !converged {
                return Err("unresolved");
            }
            if best == INF_DISTANCE {
                if cur_count == 0 {
                    return Ok(EngineOutcome::NotFound { uploads: *uploads });
                }
                return Err("unresolved");
            }
            if best > COST_CAP {
                // Saturated path cost: let the CPU path own the exact result.
                return Err("cost_overflow");
            }
            let dist = read_u32s(&self.context, &self.dist, states).ok_or("device_error")?;
            if request.mode == GpuSearchMode::Prune {
                // Host-check the optimal bound against the read-back field so
                // the CPU A* prune decision cannot use a stale counter value.
                let mut bound = INF_DISTANCE;
                for &source in &sources {
                    bound = bound.min(dist.get(to_usize(source)).copied().unwrap_or(INF_DISTANCE));
                }
                if bound == INF_DISTANCE || bound != best {
                    return Err("path_invalid");
                }
                return Ok(EngineOutcome::Prune {
                    dist,
                    bound,
                    uploads: *uploads,
                });
            }
            let Some((cost, path)) = extract_path(request, &dist) else {
                return Err("path_invalid");
            };
            if cost != best {
                return Err("path_invalid");
            }
            let Some(validated) = path_cost(request, &path) else {
                return Err("path_invalid");
            };
            if validated != cost {
                return Err("path_invalid");
            }
            Ok(EngineOutcome::Found {
                path,
                uploads: *uploads,
            })
        }
    }

    fn u32s_to_bytes(values: &[u32]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(values.len() * 4);
        for value in values {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes
    }

    fn read_u32s(context: &GpuContext, buffer: &wgpu::Buffer, count: usize) -> Option<Vec<u32>> {
        let device = context.search_device();
        let queue = context.search_queue();
        let bytes = to_u64(count) * 4;
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rurouting GPU search readback"),
            size: bytes.max(4),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("rurouting GPU search readback copy"),
        });
        encoder.copy_buffer_to_buffer(buffer, 0, &staging, 0, bytes);
        queue.submit(Some(encoder.finish()));
        let slice = staging.slice(..);
        let (sender, receiver) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = sender.send(result);
        });
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            match device.poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(Duration::from_millis(100)),
            }) {
                Ok(wgpu::PollStatus::WaitSucceeded | wgpu::PollStatus::QueueEmpty) => break,
                Ok(wgpu::PollStatus::Poll) => {
                    if Instant::now() >= deadline {
                        return None;
                    }
                }
                Err(_) => return None,
            }
        }
        let map_result = receiver.recv_timeout(Duration::from_secs(10)).ok()?;
        map_result.ok()?;
        let view = slice.get_mapped_range().ok()?;
        let mut out = Vec::with_capacity(count);
        {
            let raw: &[u8] = &view;
            for chunk in raw.as_chunks::<4>().0 {
                out.push(u32::from_le_bytes(*chunk));
            }
        }
        drop(view);
        staging.unmap();
        if out.len() != count {
            return None;
        }
        Some(out)
    }
}

#[cfg(feature = "gpu")]
use engine_impl::{EngineOutcome, engine_for};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_stats_explain_why_gpu_search_is_inactive() {
        let off = MapOptions {
            gpu: false,
            ..MapOptions::default()
        };
        let stats = disabled_stats(&off, true, GpuSearchPolicy::Always, false);
        assert!(!stats.enabled);
        assert_eq!(stats.policy, "always");
        let expected = if cfg!(feature = "gpu") {
            "gpu_disabled"
        } else {
            "gpu_feature_missing"
        };
        assert!(stats.reasons.contains_key(expected));
        let quiet = disabled_stats(&off, false, GpuSearchPolicy::Auto, false);
        assert!(quiet.reasons.is_empty());
        assert!(!quiet.enabled);
        assert_eq!(quiet.policy, "off");
        let policy_off = MapOptions {
            gpu: cfg!(feature = "gpu"),
            gpu_policy: crate::grid::GpuPolicy::Off,
            ..MapOptions::default()
        };
        let stats = disabled_stats(&policy_off, true, GpuSearchPolicy::Always, false);
        if cfg!(feature = "gpu") {
            assert!(stats.reasons.contains_key("gpu_policy_off"));
        } else {
            assert!(stats.reasons.contains_key("gpu_feature_missing"));
        }
        // Auto skips a board that fails the size/density gate with its own
        // reason; fallbacks stay zero and the effective policy stays "auto".
        let enabled = MapOptions {
            gpu: cfg!(feature = "gpu"),
            ..MapOptions::default()
        };
        let stats = disabled_stats(&enabled, true, GpuSearchPolicy::Auto, false);
        assert!(!stats.enabled);
        assert_eq!(stats.policy, "auto");
        assert_eq!(stats.fallbacks, 0);
        let expected = if cfg!(feature = "gpu") {
            "auto_skipped"
        } else {
            "gpu_feature_missing"
        };
        assert!(stats.reasons.contains_key(expected));
    }

    #[test]
    fn auto_policy_gate_and_resolution() {
        assert!(auto_eligible(2_500_000, 0));
        assert!(auto_eligible(0, 40));
        assert!(!auto_eligible(2_499_999, 39));
        assert_eq!(GpuSearchPolicy::default(), GpuSearchPolicy::Auto);
        assert_eq!(
            resolve_policy(None, None),
            Ok((true, GpuSearchPolicy::Auto))
        );
        assert_eq!(
            resolve_policy(None, Some("always")),
            Ok((true, GpuSearchPolicy::Always))
        );
        assert_eq!(
            resolve_policy(None, Some("off")),
            Ok((false, GpuSearchPolicy::Off))
        );
        // Explicit legacy switches keep their meaning.
        assert_eq!(
            resolve_policy(Some(true), None),
            Ok((true, GpuSearchPolicy::Always))
        );
        assert_eq!(
            resolve_policy(Some(false), None),
            Ok((false, GpuSearchPolicy::Off))
        );
        assert_eq!(
            resolve_policy(Some(true), Some("auto")),
            Ok((true, GpuSearchPolicy::Auto))
        );
        assert_eq!(
            resolve_policy(Some(false), Some("off")),
            Ok((false, GpuSearchPolicy::Off))
        );
        assert!(resolve_policy(Some(false), Some("always")).is_err());
        assert!(resolve_policy(Some(false), Some("auto")).is_err());
        assert!(resolve_policy(Some(true), Some("off")).is_err());
        assert!(resolve_policy(None, Some("sometimes")).is_err());
    }

    #[test]
    fn runtime_for_honors_policy_and_auto_gate() {
        let options = MapOptions::default();
        assert!(runtime_for(&options, false, GpuSearchPolicy::Always, 0, u64::MAX, 100).is_none());
        assert!(runtime_for(&options, true, GpuSearchPolicy::Off, 0, u64::MAX, 100).is_none());
        assert!(
            runtime_for(
                &options,
                true,
                GpuSearchPolicy::Auto,
                0,
                AUTO_GPU_SEARCH_MIN_STATES - 1,
                39
            )
            .is_none()
        );
        if cfg!(feature = "gpu") {
            let always = runtime_for(&options, true, GpuSearchPolicy::Always, 0, 0, 0)
                .unwrap_or_else(|| panic!("always runtime missing"));
            assert_eq!(always.snapshot().policy, "always");
            let auto = runtime_for(&options, true, GpuSearchPolicy::Auto, 0, u64::MAX, 0)
                .unwrap_or_else(|| panic!("auto runtime missing"));
            assert_eq!(auto.snapshot().policy, "auto");
        } else {
            assert!(runtime_for(&options, true, GpuSearchPolicy::Always, 0, u64::MAX, 0).is_none());
        }
    }

    #[test]
    #[cfg(feature = "gpu")]
    fn snapshot_and_record_do_not_deadlock() {
        let options = MapOptions::default();
        let Some(runtime) = runtime_for(&options, true, GpuSearchPolicy::Always, 0, 0, 0) else {
            return;
        };
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let runtime = Arc::clone(&runtime);
                scope.spawn(move || {
                    for _ in 0..2_000 {
                        runtime.record(OutcomeKind::Fallback("test"), 0, 5);
                    }
                });
            }
            for _ in 0..2_000 {
                let stats = runtime.snapshot();
                assert!(stats.ms <= 40, "ms must stay within the recorded total");
                let _ = runtime.min_nodes();
            }
        });
        let stats = runtime.snapshot();
        assert_eq!(stats.searches, 0);
        assert_eq!(stats.fallbacks, 8_000);
        assert_eq!(stats.ms, 40);
    }
}
