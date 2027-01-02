//! Deterministic opt-in portfolio racing driver.
//!
//! When [`PortfolioOptions::enabled`] is set, the router runs a fixed ordered
//! list of [`PortfolioVariant`]s. Each variant is a deterministic
//! transformation of the configured [`RouterOptions`]: the `baseline` variant
//! disables the opt-in G-Cell corridor planner, and the `gcell` variant enables
//! it. Variants execute sequentially on the calling thread with a probe
//! control that shares the deadline, cancellation and stop flags while
//! suppressing progress, round and snapshot callbacks. Sequential execution
//! keeps the configured thread budget unmultiplied, holds only one obstacle-map
//! set and search buffer pool at a time, and lets every variant reset and
//! aggregate the thread-local GPU map policy exactly like a standalone route.
//!
//! The champion is selected by score, never by wall time: connections routed
//! descending, last-mile repair recoveries ascending, weighted route cost
//! ascending, then variant index ascending. Only completed variants are
//! eligible, so a stop or deadline can never promote a partial later variant
//! over a completed baseline; the baseline is always the first variant. The
//! champion's copper and statistics are returned. Only the champion replays
//! its round summaries through the real control and offers a single final
//! snapshot to the checkpoint sink.

use std::cmp::Reverse;
use std::time::Instant;

use crate::model::Board;
use crate::router::{
    RouteControl, RoutePhase, RouteSnapshot, RouteStatus, RouterOptions, RoutingResult,
};

/// Maximum number of variants a portfolio may select.
pub const MAX_PORTFOLIO_VARIANTS: usize = 8;
/// Default ordered variant names of an enabled portfolio.
pub const DEFAULT_PORTFOLIO_VARIANTS: [&str; 2] = ["baseline", "gcell"];
/// Default upper bound on variants run by one route.
pub const DEFAULT_PORTFOLIO_MAX_VARIANTS: usize = 4;
/// Default portfolio racing switch (`false` keeps the single-route path).
/// Racing is on by default: the baseline variant always runs first, so the
/// emitted copper and DRC stay baseline-equivalent unless the gated G-Cell
/// candidate strictly improves the deterministic winner score.
pub const DEFAULT_PORTFOLIO_ENABLED: bool = true;
/// Default auto-gating switch when portfolio racing is enabled.
///
/// Auto skips G-Cell on easy/small, wide-bus, high-pin-count and over-worked
/// boards; `false` races every selected variant (always mode).
pub const DEFAULT_PORTFOLIO_AUTO: bool = true;
/// Conservative preflight reserve for one extra retained candidate result.
///
/// A sequential portfolio keeps the champion's traces and vias alive while the
/// next candidate runs. Map and search buffers are not multiplied because only
/// one candidate is active at a time.
pub(crate) const RETAINED_RESULT_BYTES: u64 = 8 * 1024 * 1024;
/// Auto policy: maximum baseline connection count for running G-Cell.
///
/// Wide many-connection boards (`0599` 141, `0626` 210, `0546` 144, `0571`
/// 162) turned a G-Cell win into many extra passes/nodes or a larger-via
/// layout; auto keeps them on the baseline path.
pub(crate) const AUTO_MAX_BASELINE_CONNECTIONS: usize = 100;
/// Auto policy: baseline pad count at which the board is treated as a
/// high-pin-count dense board that G-Cell should leave alone.
///
/// `0520` (265 pads, 85 connections) kept a 1.55% weighted-cost win only by
/// adding 10 vias and 40 seconds; no board with 250 or more pads improved
/// in the full-base sweep.
pub(crate) const AUTO_MAX_BASELINE_PADS: usize = 250;
/// Auto policy: baseline pass count at which a medium-size board is treated
/// as already over-worked rather than hard-but-promising.
///
/// `0004` (17 passes, 38 connections) and `0008` (17 passes, 55 connections)
/// spent many baseline passes yet regressed under G-Cell (+9.03% and +0.07%
/// cost, +25s and +18s); auto leaves such over-worked medium boards on the
/// baseline path.
pub(crate) const AUTO_MAX_MODERATE_PASSES: u32 = 10;
/// Auto policy: fine-grid cell count that marks a many-pass board as large
/// rather than over-worked (`0083` has 11 passes on 3.93M cells and wins
/// 14.7% cost); mirrors the shared G-Cell small-board grid threshold.
pub(crate) const AUTO_MIN_HARD_GRID_CELLS: usize = 3_000_000;
/// Auto policy: connections below which a small board is skipped; mirrors
/// the shared G-Cell small-board gate (`DEFAULT_GCELL_MIN_CONNECTIONS`).
pub(crate) const AUTO_SMALL_BOARD_CONNECTIONS: usize = 24;
/// Auto policy: baseline pass count on a large grid above which a second full
/// route is too costly to attempt.
///
/// `0496` spent 38 passes on 3.96M cells (about 901M A* nodes); rerunning it
/// for G-Cell costs minutes, so auto keeps it on the baseline path even if its
/// dense-bus crossing count changes.
pub(crate) const AUTO_MAX_LARGE_BOARD_PASSES: u32 = 20;
/// Auto policy: baseline pass count that proves a small board is hard rather
/// than easy, so the small-board skip no longer applies.
///
/// `0048` (16 passes), `0050` (23), `0051` (21) and `0086` (16) run deep
/// baseline negotiation on a small refined grid and improved under G-Cell
/// (`0051` cost -16.2% and 21.0s -> 11.8s, `0048` -5.85%); 11-pass `0024`
/// spent 17 extra seconds with no gain, and single-pass small boards are
/// cheap and dominated by weighted-cost tie-breaks.
pub(crate) const AUTO_SMALL_BOARD_HARD_PASSES: u32 = 15;

/// One deterministic routing strategy in the portfolio registry.
///
/// The registry is intentionally extensible: a later increment adds a
/// `PathFinder` variant by adding an enum arm, its name in
/// [`PortfolioVariant::ALL`], and its option transformation in
/// [`PortfolioVariant::options`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PortfolioVariant {
    /// Configured router options with the G-Cell corridor planner disabled.
    Baseline,
    /// Configured router options with the G-Cell corridor planner enabled.
    Gcell,
}

impl PortfolioVariant {
    /// Every registered variant in default racing order.
    pub const ALL: [Self; 2] = [Self::Baseline, Self::Gcell];

    /// Stable lower-case variant name used by options, stats and diagnostics.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::Gcell => "gcell",
        }
    }

    /// Parses a variant name from a configured option value.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error for an unknown variant name.
    pub fn parse(value: &str) -> Result<Self, String> {
        let normalized = value.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "baseline" => Ok(Self::Baseline),
            "gcell" => Ok(Self::Gcell),
            _ => {
                let known = Self::ALL
                    .iter()
                    .map(|variant| variant.name())
                    .collect::<Vec<_>>()
                    .join(", ");
                Err(format!(
                    "unknown portfolio variant '{value}' (expected one of: {known})"
                ))
            }
        }
    }

    /// Returns the options for this variant derived from the configured base.
    ///
    /// Portfolio racing is disabled in the variant options so nested races
    /// cannot start from the candidate driver.
    #[must_use]
    pub fn options(self, base: &RouterOptions) -> RouterOptions {
        let mut variant = base.clone();
        variant.portfolio.enabled = false;
        match self {
            Self::Baseline => variant.gcell.enabled = false,
            Self::Gcell => variant.gcell.enabled = true,
        }
        variant
    }
}

/// Parses configured variant names in order, rejecting unknown names.
///
/// # Errors
///
/// Returns a human-readable error for an unknown variant name.
pub fn parse_variant_names(names: &[String]) -> Result<Vec<PortfolioVariant>, String> {
    names
        .iter()
        .map(|name| PortfolioVariant::parse(name))
        .collect()
}

/// Returns the ordered, deduplicated variant names a route would run.
#[must_use]
pub fn selected_variant_names(names: &[String], max_variants: usize) -> Vec<String> {
    let variants = parse_variant_names(names).unwrap_or_else(|_| vec![PortfolioVariant::Baseline]);
    PortfolioOptions {
        enabled: true,
        auto: false,
        variants,
        max_variants,
    }
    .selected_variants()
    .iter()
    .map(|variant| variant.name().to_string())
    .collect()
}

/// Options for the opt-in portfolio racing driver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortfolioOptions {
    /// Enable portfolio racing; disabled by default so flag-off output is
    /// unchanged.
    pub enabled: bool,
    /// Auto-gating: run the baseline variant first and launch the G-Cell
    /// variant only when deterministic baseline evidence says the board is
    /// hard and structurally safe for coarse guidance (skips wide crossing
    /// dense-bus, easy/small and wide many-connection boards).
    pub auto: bool,
    /// Ordered registered variants considered for the race.
    pub variants: Vec<PortfolioVariant>,
    /// Maximum number of variants actually run; later entries are dropped.
    pub max_variants: usize,
}

impl Default for PortfolioOptions {
    fn default() -> Self {
        Self {
            enabled: DEFAULT_PORTFOLIO_ENABLED,
            auto: DEFAULT_PORTFOLIO_AUTO,
            variants: PortfolioVariant::ALL.to_vec(),
            max_variants: DEFAULT_PORTFOLIO_MAX_VARIANTS,
        }
    }
}

impl PortfolioOptions {
    /// Returns the deterministic variant sequence for one route.
    ///
    /// The baseline variant is always first and included, because the race
    /// treats it as the fallback the other variants must beat. Duplicates are
    /// dropped while preserving first occurrence order, and the sequence is
    /// truncated to `max_variants` clamped to `1..=MAX_PORTFOLIO_VARIANTS`.
    #[must_use]
    pub fn selected_variants(&self) -> Vec<PortfolioVariant> {
        let limit = self.max_variants.clamp(1, MAX_PORTFOLIO_VARIANTS);
        let mut selected = vec![PortfolioVariant::Baseline];
        for variant in &self.variants {
            if selected.len() >= limit {
                break;
            }
            if !selected.contains(variant) {
                selected.push(*variant);
            }
        }
        selected
    }
}

/// Stable policy label for `(enabled, auto)` option state.
#[must_use]
pub const fn policy_name(enabled: bool, auto: bool) -> &'static str {
    if !enabled {
        "off"
    } else if auto {
        "auto"
    } else {
        "always"
    }
}

impl PortfolioOptions {
    /// Number of unique variants requested by the configured list, including
    /// the baseline fallback that always participates.
    #[must_use]
    pub fn requested_variant_count(&self) -> usize {
        let mut unique = vec![PortfolioVariant::Baseline];
        for variant in &self.variants {
            if !unique.contains(variant) {
                unique.push(*variant);
            }
        }
        unique.len()
    }
}

/// Per-variant outcome recorded by one portfolio race.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortfolioVariantStats {
    /// Zero-based racing index; the baseline is index 0.
    pub index: usize,
    /// Stable variant name.
    pub name: String,
    /// Connections routed by the variant.
    pub routed: usize,
    /// Two-pin connections considered by the variant.
    pub connections: usize,
    /// Connections recovered only by last-mile repairs.
    pub repair_recovered: usize,
    /// Weighted route cost used by the winner rule.
    pub route_cost: i64,
    /// Stable status label of the variant result.
    pub status: String,
    /// A* nodes expanded by the variant.
    pub nodes: u64,
    /// Routing passes performed by the variant.
    pub passes: u32,
    /// Obstacle maps rasterized on the GPU by the variant.
    pub gpu_maps: usize,
    /// Wall-clock duration of the variant in milliseconds. Diagnostic only;
    /// never used for selection.
    pub elapsed_ms: u64,
    /// Whether the variant enabled the G-Cell corridor planner.
    pub gcell: bool,
    /// Whether GPU hybrid search was enabled for this variant.
    pub gpu_search_enabled: bool,
    /// GPU hybrid-search searches attempted by this variant.
    pub gpu_search_searches: usize,
    /// Exact GPU fields completed by this variant.
    pub gpu_search_fields: usize,
    /// Routes returned from a GPU-extracted path.
    pub gpu_search_routes: usize,
    /// Prune-mode hand-offs to the continuing CPU A*.
    pub gpu_search_pruned: usize,
    /// GPU search attempts that fell back to CPU A*.
    pub gpu_search_fallbacks: usize,
    /// GPU search wall-clock milliseconds. Diagnostic only; never used for
    /// selection.
    pub gpu_search_ms: u64,
}

impl PortfolioVariantStats {
    /// Serialises this variant outcome to JSON.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "index": self.index,
            "name": self.name,
            "routed": self.routed,
            "connections": self.connections,
            "repair_recovered": self.repair_recovered,
            "route_cost": self.route_cost,
            "status": self.status,
            "nodes": self.nodes,
            "passes": self.passes,
            "gpu_maps": self.gpu_maps,
            "elapsed_ms": self.elapsed_ms,
            "gcell": self.gcell,
            "gpu_search_enabled": self.gpu_search_enabled,
            "gpu_search_searches": self.gpu_search_searches,
            "gpu_search_fields": self.gpu_search_fields,
            "gpu_search_routes": self.gpu_search_routes,
            "gpu_search_pruned": self.gpu_search_pruned,
            "gpu_search_fallbacks": self.gpu_search_fallbacks,
            "gpu_search_ms": self.gpu_search_ms,
        })
    }
}

/// Structured statistics of one portfolio race, attached to the champion
/// result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PortfolioStats {
    /// Number of selected variants planned for the race.
    pub variants_configured: usize,
    /// True when the configured variant list had more unique variants than the
    /// `max_variants` limit and the tail was dropped deterministically.
    pub variants_truncated: bool,
    /// Variants attempted before the race ended.
    pub variants_run: usize,
    /// Variants skipped by the auto policy before they were attempted.
    pub variants_skipped: usize,
    /// True when the auto policy was active for this race.
    pub auto_mode: bool,
    /// Why the auto policy skipped a variant, when it did.
    pub auto_skip_reason: Option<String>,
    /// Stable name of the selected champion variant.
    pub winner: String,
    /// Zero-based racing index of the selected champion variant.
    pub winner_index: usize,
    /// Whether the champion variant itself finished with status completed.
    pub champion_completed: bool,
    /// Why the race stopped before running every selected variant, when it
    /// did; `None` when every selected variant ran to completion.
    pub stop_reason: Option<String>,
    /// Sum of the per-variant wall-clock durations in milliseconds. Diagnostic
    /// only; never used for selection.
    pub total_elapsed_ms: u64,
    /// Sum of A* nodes expanded across attempted variants.
    pub total_nodes: u64,
    /// Sum of GPU-rasterized obstacle maps across attempted variants.
    pub total_gpu_maps: usize,
    /// Sum of GPU hybrid-search searches across attempted variants.
    pub total_gpu_search_searches: usize,
    /// Sum of exact GPU fields across attempted variants.
    pub total_gpu_search_fields: usize,
    /// Sum of GPU-extracted routes across attempted variants.
    pub total_gpu_search_routes: usize,
    /// Sum of prune-mode hand-offs across attempted variants.
    pub total_gpu_search_pruned: usize,
    /// Sum of GPU search fallbacks across attempted variants.
    pub total_gpu_search_fallbacks: usize,
    /// Sum of GPU search wall-clock milliseconds. Diagnostic only; never used
    /// for selection.
    pub total_gpu_search_ms: u64,
    /// Per-variant outcomes in deterministic racing order.
    pub variants: Vec<PortfolioVariantStats>,
}

impl PortfolioStats {
    /// Serialises the portfolio statistics to JSON.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "variants_configured": self.variants_configured,
            "variants_truncated": self.variants_truncated,
            "variants_run": self.variants_run,
            "variants_skipped": self.variants_skipped,
            "auto_mode": self.auto_mode,
            "auto_skip_reason": self.auto_skip_reason,
            "winner": self.winner,
            "winner_index": self.winner_index,
            "champion_completed": self.champion_completed,
            "stop_reason": self.stop_reason,
            "total_elapsed_ms": self.total_elapsed_ms,
            "total_nodes": self.total_nodes,
            "total_gpu_maps": self.total_gpu_maps,
            "total_gpu_search_searches": self.total_gpu_search_searches,
            "total_gpu_search_fields": self.total_gpu_search_fields,
            "total_gpu_search_routes": self.total_gpu_search_routes,
            "total_gpu_search_pruned": self.total_gpu_search_pruned,
            "total_gpu_search_fallbacks": self.total_gpu_search_fallbacks,
            "total_gpu_search_ms": self.total_gpu_search_ms,
            "variants": self
                .variants
                .iter()
                .map(PortfolioVariantStats::to_json)
                .collect::<Vec<_>>(),
        })
    }
}

/// Deterministic winner score of one completed candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VariantScore {
    routed: usize,
    repair_recovered: usize,
    route_cost: i64,
    variant_index: usize,
}

impl VariantScore {
    fn key(self) -> (Reverse<usize>, usize, i64, usize) {
        (
            Reverse(self.routed),
            self.repair_recovered,
            self.route_cost,
            self.variant_index,
        )
    }
}

/// True when `candidate` beats `current` by the deterministic winner rule.
fn score_is_better(candidate: VariantScore, current: VariantScore) -> bool {
    candidate.key() < current.key()
}

struct Candidate {
    result: RoutingResult,
    score: VariantScore,
    stats: PortfolioVariantStats,
}

/// Baseline evidence the auto policy uses to decide whether to run G-Cell.
#[derive(Debug, Clone, Copy)]
struct AutoBaseline {
    connections: usize,
    pads: usize,
    dense_bus_crossing_links: usize,
    grid_cells: usize,
    passes: u32,
}

impl AutoBaseline {
    fn from_result(board: &Board, result: &RoutingResult) -> Self {
        Self {
            connections: result.stats.connections,
            pads: board.pads.len(),
            dense_bus_crossing_links: result.stats.dense_bus_crossing_links,
            grid_cells: result
                .stats
                .grid_width
                .saturating_mul(result.stats.grid_height),
            passes: result.stats.passes,
        }
    }
}

/// Auto policy decision for the G-Cell variant after the baseline ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AutoDecision {
    /// Skip the G-Cell variant and record the reason.
    Skip(&'static str),
    /// Run the G-Cell variant; `lift_small_gate` clears the G-Cell
    /// small-board thresholds for this candidate while keeping the wide-bus
    /// and coarse-plan cost gates.
    Run { lift_small_gate: bool },
}

/// Deterministic auto policy: decides whether the G-Cell variant runs from
/// baseline evidence.
///
/// The gate is structural on purpose: reported A* node counts change when GPU
/// hybrid search prunes searches, while connections, pads, grid area, passes
/// and dense-bus crossings identify the same boards on CPU and GPU.
///
/// The structural part calls the shared [`crate::router::gcell_auto_gate`]
/// with the candidate's G-Cell options, so auto never launches a variant that
/// G-Cell itself would skip. A small board that needed at least
/// [`AUTO_SMALL_BOARD_HARD_PASSES`] baseline passes is not easy: auto lifts
/// only the shared small-board thresholds (`min_connections = 0`,
/// `min_grid_cells = 0`) for that candidate while keeping the wide-bus and
/// coarse-plan cost gates. The remaining checks keep the costly full-base
/// regressions on the baseline path.
fn auto_gcell_decision(baseline: &AutoBaseline, options: &RouterOptions) -> AutoDecision {
    let connections = u64::try_from(baseline.connections).unwrap_or(u64::MAX);
    let grid_cells = u64::try_from(baseline.grid_cells).unwrap_or(u64::MAX);
    let small_board =
        connections < options.gcell.min_connections && grid_cells < options.gcell.min_grid_cells;
    let hard_small_board = small_board && baseline.passes >= AUTO_SMALL_BOARD_HARD_PASSES;
    let mut gate_options = options.clone();
    if hard_small_board {
        gate_options.gcell.min_connections = 0;
        gate_options.gcell.min_grid_cells = 0;
    }
    if let Some(reason) = crate::router::gcell_auto_gate(
        baseline.grid_cells,
        baseline.connections,
        baseline.dense_bus_crossing_links,
        &gate_options,
    ) {
        return AutoDecision::Skip(reason);
    }
    if baseline.connections > AUTO_MAX_BASELINE_CONNECTIONS {
        return AutoDecision::Skip("connections above auto gcell limit");
    }
    if baseline.pads >= AUTO_MAX_BASELINE_PADS {
        return AutoDecision::Skip("pad count above auto gcell limit");
    }
    if baseline.connections >= AUTO_SMALL_BOARD_CONNECTIONS
        && baseline.passes >= AUTO_MAX_MODERATE_PASSES
        && baseline.grid_cells < AUTO_MIN_HARD_GRID_CELLS
    {
        return AutoDecision::Skip("over-worked medium board below the large-board grid range");
    }
    if baseline.passes >= AUTO_MAX_LARGE_BOARD_PASSES
        && baseline.grid_cells >= AUTO_MIN_HARD_GRID_CELLS
    {
        return AutoDecision::Skip("large board with excessive baseline passes");
    }
    AutoDecision::Run {
        lift_small_gate: hard_small_board,
    }
}

/// Test wrapper: skip reason for default options, or `None` to run.
#[cfg(test)]
fn auto_gcell_skip_reason(baseline: &AutoBaseline) -> Option<&'static str> {
    match auto_gcell_decision(baseline, &RouterOptions::default()) {
        AutoDecision::Skip(reason) => Some(reason),
        AutoDecision::Run { .. } => None,
    }
}

/// Runs one deterministic portfolio race and returns the champion result.
///
/// The caller must have reset the thread-local GPU map policy before the call;
/// the driver resets and aggregates it for every variant so each candidate
/// behaves like a standalone route.
#[expect(
    clippy::too_many_lines,
    reason = "the race loop keeps candidate scoring, stop handling and champion replay together"
)]
pub(crate) fn route_board_portfolio(
    board: &Board,
    options: &RouterOptions,
    control: &RouteControl,
    allow_neckdown: bool,
) -> RoutingResult {
    let variants = options.portfolio.selected_variants();
    let variants_truncated = options.portfolio.requested_variant_count() > variants.len();
    let base_pitch = crate::grid::build_grid(board, &options.map).pitch;
    let via_penalty = base_pitch.saturating_mul(i64::from(options.optimizer_via_penalty_pitches));
    let probe_control = control.for_probe();
    let mut summaries: Vec<PortfolioVariantStats> = Vec::new();
    let mut completed_best: Option<Candidate> = None;
    let mut baseline_partial: Option<Candidate> = None;
    let mut stop_status: Option<RouteStatus> = None;
    let mut total_elapsed_ms = 0_u64;
    let mut total_nodes = 0_u64;
    let mut total_gpu_maps = 0_usize;
    let mut total_gpu_search_searches = 0_usize;
    let mut total_gpu_search_fields = 0_usize;
    let mut total_gpu_search_routes = 0_usize;
    let mut total_gpu_search_pruned = 0_usize;
    let mut total_gpu_search_fallbacks = 0_usize;
    let mut total_gpu_search_ms = 0_u64;
    let mut variants_run = 0_usize;
    let mut variants_skipped = 0_usize;
    let mut auto_skip_reason: Option<String> = None;
    let mut baseline_auto: Option<AutoBaseline> = None;
    control.report(RoutePhase::Grid, None, None, None, None, None, None);
    for (index, &variant) in variants.iter().enumerate() {
        // The baseline (index 0) always starts, so an already-expired deadline
        // or stop request still produces the same pre-map stopped result as a
        // single route. Later variants start only while the control permits.
        if index > 0
            && let Some(status) = control.check_stop()
        {
            stop_status = Some(status);
            break;
        }
        let mut lift_small_gate = false;
        if index > 0
            && options.portfolio.auto
            && matches!(variant, PortfolioVariant::Gcell)
            && !options.gcell.enabled
            && let Some(baseline) = baseline_auto
        {
            match auto_gcell_decision(&baseline, options) {
                AutoDecision::Skip(reason) => {
                    variants_skipped = variants_skipped.saturating_add(1);
                    if auto_skip_reason.is_none() {
                        auto_skip_reason = Some(reason.to_string());
                    }
                    continue;
                }
                AutoDecision::Run {
                    lift_small_gate: lift,
                } => lift_small_gate = lift,
            }
        }
        let mut variant_options = variant.options(options);
        if lift_small_gate && matches!(variant, PortfolioVariant::Gcell) {
            variant_options.gcell.min_connections = 0;
            variant_options.gcell.min_grid_cells = 0;
        }
        crate::grid::reset_gpu_route_state(variant_options.map.effective_gpu_policy());
        let started = Instant::now();
        let mut result = crate::router::route_board_with_control_single(
            board,
            &variant_options,
            &probe_control,
            allow_neckdown,
        );
        result.stats.gpu_status = crate::grid::route_gpu_status(&result.stats.gpu_status);
        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let score = VariantScore {
            routed: result.stats.routed,
            repair_recovered: result.stats.repair_recovered(),
            route_cost: crate::router::result_route_cost(&result.traces, &result.vias, via_penalty),
            variant_index: index,
        };
        let stats = PortfolioVariantStats {
            index,
            name: variant.name().to_string(),
            routed: score.routed,
            connections: result.stats.connections,
            repair_recovered: score.repair_recovered,
            route_cost: score.route_cost,
            status: result.status.as_str().to_string(),
            nodes: result.stats.nodes,
            passes: result.stats.passes,
            gpu_maps: result.stats.gpu_maps,
            elapsed_ms,
            gcell: matches!(variant, PortfolioVariant::Gcell),
            gpu_search_enabled: result.stats.gpu_search.enabled,
            gpu_search_searches: result.stats.gpu_search.searches,
            gpu_search_fields: result.stats.gpu_search.fields,
            gpu_search_routes: result.stats.gpu_search.routes,
            gpu_search_pruned: result.stats.gpu_search.pruned,
            gpu_search_fallbacks: result.stats.gpu_search.fallbacks,
            gpu_search_ms: result.stats.gpu_search.ms,
        };
        total_elapsed_ms = total_elapsed_ms.saturating_add(elapsed_ms);
        total_nodes = total_nodes.saturating_add(result.stats.nodes);
        total_gpu_maps = total_gpu_maps.saturating_add(result.stats.gpu_maps);
        total_gpu_search_searches =
            total_gpu_search_searches.saturating_add(result.stats.gpu_search.searches);
        total_gpu_search_fields =
            total_gpu_search_fields.saturating_add(result.stats.gpu_search.fields);
        total_gpu_search_routes =
            total_gpu_search_routes.saturating_add(result.stats.gpu_search.routes);
        total_gpu_search_pruned =
            total_gpu_search_pruned.saturating_add(result.stats.gpu_search.pruned);
        total_gpu_search_fallbacks =
            total_gpu_search_fallbacks.saturating_add(result.stats.gpu_search.fallbacks);
        total_gpu_search_ms = total_gpu_search_ms.saturating_add(result.stats.gpu_search.ms);
        variants_run = variants_run.saturating_add(1);
        let outcome = result.status;
        summaries.push(stats.clone());
        if index == 0 {
            baseline_auto = Some(AutoBaseline::from_result(board, &result));
        }
        let candidate = Candidate {
            result,
            score,
            stats,
        };
        if outcome == RouteStatus::Completed {
            let better = completed_best
                .as_ref()
                .is_none_or(|best| score_is_better(candidate.score, best.score));
            if better {
                completed_best = Some(candidate);
            }
        } else {
            stop_status = Some(outcome);
            if index == 0 && completed_best.is_none() {
                baseline_partial = Some(candidate);
            }
            break;
        }
        #[cfg(test)]
        test_hooks::after_variant(index);
    }
    let mut champion = if let Some(best) = completed_best {
        best
    } else if let Some(baseline) = baseline_partial {
        baseline
    } else {
        // Defensive fallback; `selected_variants` always yields the baseline.
        return crate::router::route_board_with_control_single(
            board,
            options,
            control,
            allow_neckdown,
        );
    };
    let stop_reason = stop_status.map(|status| status.as_str().to_string());
    let winner_index = champion.stats.index;
    let winner_name = champion.stats.name.clone();
    let champion_completed = champion.result.status == RouteStatus::Completed;
    champion.result.stats.portfolio = Some(PortfolioStats {
        variants_configured: variants.len(),
        variants_truncated,
        variants_run,
        variants_skipped,
        auto_mode: options.portfolio.auto,
        auto_skip_reason,
        winner: winner_name,
        winner_index,
        champion_completed,
        stop_reason,
        total_elapsed_ms,
        total_nodes,
        total_gpu_maps,
        total_gpu_search_searches,
        total_gpu_search_fields,
        total_gpu_search_routes,
        total_gpu_search_pruned,
        total_gpu_search_fallbacks,
        total_gpu_search_ms,
        variants: summaries,
    });
    champion.result.status = resolved_status(champion.result.status, stop_status);
    let stats = &champion.result.stats;
    // Replay only the champion's round summaries through the real control;
    // probe controls suppressed every candidate's live callbacks.
    for round in &stats.rounds {
        control.report_round(round.clone());
    }
    let round = (stats.negotiation_rounds > 0).then_some(stats.negotiation_rounds);
    let pass = (stats.passes > 0).then_some(stats.passes);
    control.report(
        RoutePhase::Routing,
        round,
        pass,
        None,
        Some(stats.routed),
        Some(stats.routed),
        Some(stats.connections),
    );
    if control.has_snapshot_sink() {
        let snapshot = RouteSnapshot {
            traces: champion.result.traces.clone(),
            vias: champion.result.vias.clone(),
            connections: stats.connections,
            routed: stats.routed,
            round,
            pass,
            elapsed_ms: control.elapsed_ms(),
        };
        control.report_snapshot(&snapshot);
    }
    champion.result
}

/// Resolves the race status: an interrupted race returns the stop status even
/// when the champion itself is a completed earlier variant, matching the
/// single-route refinement path that keeps the best completed state.
fn resolved_status(champion_status: RouteStatus, stop_status: Option<RouteStatus>) -> RouteStatus {
    stop_status.unwrap_or(champion_status)
}

#[cfg(test)]
pub(crate) mod test_hooks {
    use std::cell::RefCell;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    thread_local! {
        static AFTER_VARIANT: RefCell<Option<(usize, Arc<AtomicBool>)>> = const { RefCell::new(None) };
    }

    /// Requests that `flag` be set after variant `index` finishes.
    pub(crate) fn trigger_after_variant(index: usize, flag: Arc<AtomicBool>) {
        AFTER_VARIANT.with(|slot| *slot.borrow_mut() = Some((index, flag)));
    }

    /// Clears any pending after-variant action for the current thread.
    pub(crate) fn clear() {
        AFTER_VARIANT.with(|slot| *slot.borrow_mut() = None);
    }

    pub(super) fn after_variant(index: usize) {
        let flag = AFTER_VARIANT.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.as_ref().is_some_and(|(target, _)| *target == index) {
                slot.take().map(|(_, flag)| flag)
            } else {
                None
            }
        });
        if let Some(flag) = flag {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AUTO_MAX_BASELINE_CONNECTIONS, AUTO_MAX_BASELINE_PADS, AUTO_MAX_LARGE_BOARD_PASSES,
        AUTO_MAX_MODERATE_PASSES, AUTO_MIN_HARD_GRID_CELLS, AUTO_SMALL_BOARD_CONNECTIONS,
        AUTO_SMALL_BOARD_HARD_PASSES, AutoBaseline, AutoDecision, DEFAULT_PORTFOLIO_MAX_VARIANTS,
        PortfolioOptions, PortfolioVariant, VariantScore, auto_gcell_decision,
        auto_gcell_skip_reason, policy_name, resolved_status, score_is_better,
    };
    use crate::router::{RouteStatus, RouterOptions};

    fn score(
        routed: usize,
        repair_recovered: usize,
        route_cost: i64,
        index: usize,
    ) -> VariantScore {
        VariantScore {
            routed,
            repair_recovered,
            route_cost,
            variant_index: index,
        }
    }

    #[test]
    fn default_portfolio_is_auto_on_with_baseline_first_and_gcell_second() {
        let options = PortfolioOptions::default();
        assert!(options.enabled);
        assert!(options.auto);
        assert_eq!(policy_name(options.enabled, options.auto), "auto");
        assert_eq!(
            options.selected_variants(),
            vec![PortfolioVariant::Baseline, PortfolioVariant::Gcell]
        );
        assert_eq!(options.max_variants, DEFAULT_PORTFOLIO_MAX_VARIANTS);
    }

    #[test]
    fn variant_names_parse_and_report_unknown_names() {
        assert_eq!(
            PortfolioVariant::parse("baseline"),
            Ok(PortfolioVariant::Baseline)
        );
        assert_eq!(
            PortfolioVariant::parse(" GCell "),
            Ok(PortfolioVariant::Gcell)
        );
        let error = PortfolioVariant::parse("pathfinder")
            .err()
            .unwrap_or_default();
        assert!(error.contains("unknown portfolio variant"), "{error}");
        assert!(error.contains("baseline"), "{error}");
        assert!(error.contains("gcell"), "{error}");
    }

    #[test]
    fn selected_variants_dedupe_and_limit_in_order() {
        let options = PortfolioOptions {
            enabled: true,
            auto: false,
            variants: vec![
                PortfolioVariant::Baseline,
                PortfolioVariant::Gcell,
                PortfolioVariant::Baseline,
            ],
            max_variants: 2,
        };
        assert_eq!(
            options.selected_variants(),
            vec![PortfolioVariant::Baseline, PortfolioVariant::Gcell]
        );
        let limited = PortfolioOptions {
            max_variants: 1,
            ..options
        };
        assert_eq!(
            limited.selected_variants(),
            vec![PortfolioVariant::Baseline]
        );
        let empty = PortfolioOptions {
            enabled: true,
            auto: false,
            variants: Vec::new(),
            max_variants: 0,
        };
        assert_eq!(empty.selected_variants(), vec![PortfolioVariant::Baseline]);
    }

    #[test]
    fn variant_options_toggle_gcell_and_disable_nested_portfolio() {
        let mut base = RouterOptions::default();
        base.gcell.enabled = true;
        base.portfolio.enabled = true;
        let baseline = PortfolioVariant::Baseline.options(&base);
        assert!(!baseline.gcell.enabled);
        assert!(!baseline.portfolio.enabled);
        let gcell = PortfolioVariant::Gcell.options(&base);
        assert!(gcell.gcell.enabled);
        assert!(!gcell.portfolio.enabled);
        assert!(base.gcell.enabled);
    }

    #[test]
    fn selected_variants_always_prepends_baseline_and_clamps_max() {
        let options = PortfolioOptions {
            enabled: true,
            auto: false,
            variants: vec![PortfolioVariant::Gcell],
            max_variants: 99,
        };
        assert_eq!(
            options.selected_variants(),
            vec![PortfolioVariant::Baseline, PortfolioVariant::Gcell]
        );
        let baseline_only = PortfolioOptions {
            enabled: true,
            auto: false,
            variants: vec![PortfolioVariant::Baseline],
            max_variants: 8,
        };
        assert_eq!(
            baseline_only.selected_variants(),
            vec![PortfolioVariant::Baseline]
        );
    }

    #[test]
    fn winner_rule_orders_routed_repair_cost_and_index() {
        let baseline = score(10, 1, 500, 0);
        // More routed connections always win.
        assert!(score_is_better(score(11, 9, 9_999, 5), baseline));
        assert!(!score_is_better(score(9, 0, 1, 5), baseline));
        // On equal routed counts fewer repair recoveries win.
        assert!(score_is_better(score(10, 0, 9_000, 3), baseline));
        assert!(!score_is_better(score(10, 2, 1, 3), baseline));
        // On equal routed and repair counts lower route cost wins.
        assert!(score_is_better(score(10, 1, 499, 3), baseline));
        assert!(!score_is_better(score(10, 1, 501, 3), baseline));
        // On a full tie the lower variant index wins, so baseline stays.
        assert!(!score_is_better(score(10, 1, 500, 1), baseline));
        assert!(score_is_better(score(10, 1, 500, 0), score(10, 1, 500, 1)));
    }

    #[test]
    fn interrupted_race_status_preserves_stop_status() {
        assert_eq!(
            resolved_status(
                RouteStatus::Completed,
                Some(RouteStatus::TimeBudgetExceeded)
            ),
            RouteStatus::TimeBudgetExceeded
        );
        assert_eq!(
            resolved_status(RouteStatus::Completed, Some(RouteStatus::Stopped)),
            RouteStatus::Stopped
        );
        assert_eq!(
            resolved_status(RouteStatus::Completed, Some(RouteStatus::Cancelled)),
            RouteStatus::Cancelled
        );
        assert_eq!(
            resolved_status(RouteStatus::Completed, None),
            RouteStatus::Completed
        );
        assert_eq!(
            resolved_status(
                RouteStatus::TimeBudgetExceeded,
                Some(RouteStatus::TimeBudgetExceeded)
            ),
            RouteStatus::TimeBudgetExceeded
        );
    }

    #[test]
    fn auto_gate_mirrors_structural_gates_and_skips_costly_regressions() {
        let baseline =
            |connections: usize, pads: usize, bus: usize, cells: usize, passes: u32| AutoBaseline {
                connections,
                pads,
                dense_bus_crossing_links: bus,
                grid_cells: cells,
                passes,
            };
        // Shared structural gates: wide crossing dense bus and small boards.
        assert_eq!(
            auto_gcell_skip_reason(&baseline(80, 160, 8, 3_000_000, 1)),
            Some("wide crossing dense bus")
        );
        assert_eq!(
            auto_gcell_skip_reason(&baseline(16, 29, 0, 2_000_000, 1)),
            Some("small board with few connections")
        );
        // Sparse large boards (0083-like) and small many-connection boards
        // (0003-like) pass the shared gate.
        assert_eq!(
            auto_gcell_skip_reason(&baseline(17, 135, 0, 3_930_000, 11)),
            None
        );
        assert_eq!(
            auto_gcell_skip_reason(&baseline(32, 60, 0, 320_000, 1)),
            None
        );
        // Costly full-base regressions stay on the baseline path.
        assert_eq!(
            auto_gcell_skip_reason(&baseline(141, 362, 0, 3_030_000, 2)),
            Some("connections above auto gcell limit")
        );
        assert_eq!(
            auto_gcell_skip_reason(&baseline(85, 265, 0, 1_410_000, 1)),
            Some("pad count above auto gcell limit")
        );
        assert_eq!(
            auto_gcell_skip_reason(&baseline(38, 75, 0, 2_560_000, 17)),
            Some("over-worked medium board below the large-board grid range")
        );
        assert_eq!(
            auto_gcell_skip_reason(&baseline(55, 121, 0, 2_360_000, 17)),
            Some("over-worked medium board below the large-board grid range")
        );
        // A many-pass board on a large grid is hard, not over-worked (0083).
        assert_eq!(
            auto_gcell_skip_reason(&baseline(17, 135, 0, 3_930_000, 11)),
            None
        );
        // A small board with deep baseline negotiation is hard enough to race
        // (0048/0049/0050/0051/0086-like); easy or shallower small boards
        // stay on baseline (0052, 0054, 0024, 0098-like).
        let hard_small = baseline(13, 45, 0, 610_000, 16);
        assert_eq!(auto_gcell_skip_reason(&hard_small), None);
        assert_eq!(
            auto_gcell_decision(&hard_small, &RouterOptions::default()),
            AutoDecision::Run {
                lift_small_gate: true
            }
        );
        assert_eq!(
            auto_gcell_decision(&baseline(32, 60, 0, 320_000, 1), &RouterOptions::default()),
            AutoDecision::Run {
                lift_small_gate: false
            }
        );
        assert_eq!(
            auto_gcell_decision(
                &baseline(16, 29, 0, 2_000_000, 1),
                &RouterOptions::default()
            ),
            AutoDecision::Skip("small board with few connections")
        );
        assert_eq!(
            auto_gcell_skip_reason(&baseline(10, 25, 0, 440_000, 7)),
            Some("small board with few connections")
        );
        assert_eq!(
            auto_gcell_skip_reason(&baseline(15, 22, 0, 90_000, 10)),
            Some("small board with few connections")
        );
        assert_eq!(
            auto_gcell_skip_reason(&baseline(10, 25, 0, 1_680_000, 11)),
            Some("small board with few connections")
        );
        assert_eq!(
            auto_gcell_skip_reason(&baseline(20, 146, 0, 3_580_000, 1)),
            None
        );
        assert_eq!(
            auto_gcell_skip_reason(&baseline(24, 31, 0, 1_340_000, 6)),
            None
        );
        // 0496-like wide bus (83 connections, 38 passes) is skipped by the
        // shared wide-bus gate; even without a wide bus, the large-board pass
        // cost gate keeps it on baseline.
        assert_eq!(
            auto_gcell_skip_reason(&baseline(83, 163, 8, 3_960_000, 38)),
            Some("wide crossing dense bus")
        );
        assert_eq!(
            auto_gcell_skip_reason(&baseline(83, 163, 0, 3_960_000, 38)),
            Some("large board with excessive baseline passes")
        );
        assert_eq!(AUTO_MAX_BASELINE_CONNECTIONS, 100);
        assert_eq!(AUTO_MAX_BASELINE_PADS, 250);
        assert_eq!(AUTO_MAX_MODERATE_PASSES, 10);
        assert_eq!(AUTO_MIN_HARD_GRID_CELLS, 3_000_000);
        assert_eq!(AUTO_SMALL_BOARD_CONNECTIONS, 24);
        assert_eq!(AUTO_SMALL_BOARD_HARD_PASSES, 15);
        assert_eq!(AUTO_MAX_LARGE_BOARD_PASSES, 20);
    }
    #[test]
    fn policy_names_describe_off_auto_and_always() {
        assert_eq!(policy_name(false, false), "off");
        assert_eq!(policy_name(false, true), "off");
        assert_eq!(policy_name(true, true), "auto");
        assert_eq!(policy_name(true, false), "always");
    }
}
