//! Router-guided placement micro-adjustment search.
//!
//! The search refines an existing placement instead of creating one from
//! scratch. It enumerates small translations (and optional rotations) of
//! movable components within a fixed radius, rejects moves that would violate
//! placement legality, and judges surviving candidates by actually routing
//! them. Fixed metadata (`lock_type position` in DSN, `(locked yes)` in a
//! supplemental `KiCad` board) and user-supplied reference lists define the
//! immovable set. Every accepted move is transactional: the original routing
//! is kept unless the adjusted placement produces a better complete routing.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::checkpoint::write_bytes_atomic;
use crate::drc;
use crate::geom::{Point, Shape, point_in_polygon, polygon_edges, rotate_point};
use crate::model::{Board, ClearanceItem, Diagnostic, Pad, Place};
use crate::router::{
    RouteControl, RouteStatus, RouterOptions, RoutingResult, route_board_with_control,
};

/// Default search radius around each component's original position, in
/// micrometres.
pub const DEFAULT_PLACEMENT_RADIUS_UM: f64 = 200.0;
/// Default translation step between candidate positions, in micrometres.
pub const DEFAULT_PLACEMENT_STEP_UM: f64 = 100.0;
/// Default number of route-evaluated candidate moves per search round.
pub const DEFAULT_PLACEMENT_MAX_CANDIDATES: usize = 8;
/// Default number of greedy search rounds.
pub const DEFAULT_PLACEMENT_MAX_ROUNDS: u32 = 2;
/// Default pin-count guard for automatic moves. Components with more pins are
/// left in place unless they are named in the movable allowlist.
pub const DEFAULT_PLACEMENT_MAX_MOVABLE_PINS: usize = 40;
/// Via cost used by the placement objective, expressed as equivalent trace
/// length in micrometres. The objective compares Euclidean routed length plus
/// this cost per via, so micro-adjustment does not trade a small wirelength
/// gain for extra vias while a large improvement can still pay for one.
pub const PLACEMENT_VIA_PENALTY_UM: f64 = 2_000.0;
/// Maximum number of legality checks per component per round.
const MAX_LEGAL_ATTEMPTS_PER_COMPONENT: usize = 8;
/// Maximum number of legal candidates retained per component per round.
const MAX_CANDIDATES_PER_COMPONENT: usize = 2;

/// How candidate placements are routed during the search.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PlacementEvaluation {
    /// Use a bounded probe route for candidates, then re-route the selected
    /// placement with the full routing options.
    #[default]
    Quick,
    /// Use the full routing options for every candidate. Selected candidate
    /// routing results are reused as the final result.
    Full,
}

impl PlacementEvaluation {
    /// Parses an evaluation mode.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error for an unsupported value.
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.to_ascii_lowercase().as_str() {
            "quick" | "fast" => Ok(Self::Quick),
            "full" | "exact" => Ok(Self::Full),
            other => Err(format!(
                "placement evaluation must be quick or full (got '{other}')"
            )),
        }
    }

    /// Stable lower-case name used in reports and option echoes.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Quick => "quick",
            Self::Full => "full",
        }
    }
}

/// User-facing placement micro-adjustment configuration.
#[derive(Debug, Clone)]
pub struct PlacementConfig {
    /// Enable the search. Disabled by default so routing defaults are unchanged.
    pub enabled: bool,
    /// Additional immovable component references. Locked components are always
    /// fixed and need not be repeated here.
    pub fixed_components: Vec<String>,
    /// Optional allowlist of movable component references. When empty, every
    /// non-fixed component with routed pads and at most `max_movable_pins`
    /// pins is eligible.
    pub movable_components: Vec<String>,
    /// Components with more pins than this stay in place in automatic mode
    /// unless they are named in [`Self::movable_components`]; 0 disables the
    /// guard. This keeps micro-adjustment from disturbing large macro parts.
    pub max_movable_pins: usize,
    /// Maximum distance of a moved component from its original position.
    pub radius_um: f64,
    /// Translation step used to generate candidate positions.
    pub step_um: f64,
    /// Rotation offsets in degrees, relative to each component's original
    /// rotation. Empty means translations only.
    pub rotations_deg: Vec<f64>,
    /// Maximum route-evaluated candidates per search round.
    pub max_candidates: usize,
    /// Maximum greedy search rounds.
    pub max_rounds: u32,
    /// Candidate routing evaluation mode (`quick` or `full`).
    pub evaluation: PlacementEvaluation,
    /// Optional wall-clock budget for the candidate search stage; 0 disables
    /// the search-specific budget while the enclosing job budget still applies.
    pub time_budget_ms: u64,
}

impl Default for PlacementConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            fixed_components: Vec::new(),
            movable_components: Vec::new(),
            max_movable_pins: DEFAULT_PLACEMENT_MAX_MOVABLE_PINS,
            radius_um: DEFAULT_PLACEMENT_RADIUS_UM,
            step_um: DEFAULT_PLACEMENT_STEP_UM,
            rotations_deg: Vec::new(),
            max_candidates: DEFAULT_PLACEMENT_MAX_CANDIDATES,
            max_rounds: DEFAULT_PLACEMENT_MAX_ROUNDS,
            evaluation: PlacementEvaluation::Quick,
            time_budget_ms: 0,
        }
    }
}

impl PlacementConfig {
    /// Validates placement search option ranges.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error for an invalid radius, step, rotation,
    /// candidate count or empty component reference.
    pub fn validate(&self) -> Result<(), String> {
        if !self.radius_um.is_finite() || self.radius_um <= 0.0 {
            return Err("placement radius_um must be a finite positive number".to_string());
        }
        if !self.step_um.is_finite() || self.step_um <= 0.0 {
            return Err("placement step_um must be a finite positive number".to_string());
        }
        if self.step_um > self.radius_um {
            return Err("placement step_um must not exceed radius_um".to_string());
        }
        if self.max_candidates == 0 {
            return Err("placement max_candidates must be at least 1".to_string());
        }
        if self.max_rounds == 0 {
            return Err("placement max_rounds must be at least 1".to_string());
        }
        for value in &self.rotations_deg {
            if !value.is_finite() {
                return Err("placement rotations_deg must contain finite numbers".to_string());
            }
        }
        for (name, references) in [
            ("fixed_components", &self.fixed_components),
            ("movable_components", &self.movable_components),
        ] {
            if references
                .iter()
                .any(|reference| reference.trim().is_empty())
            {
                return Err(format!(
                    "placement {name} must not contain empty references"
                ));
            }
        }
        Ok(())
    }

    /// Converts the configuration to board-unit placement options.
    #[must_use]
    pub fn to_options(&self, board: &Board) -> PlacementOptions {
        let units_per_um = board.resolution.units_per_micrometer();
        let radius = round_positive_units(self.radius_um * units_per_um);
        let step = round_positive_units(self.step_um * units_per_um).min(radius);
        PlacementOptions {
            enabled: self.enabled,
            fixed_components: clean_references(&self.fixed_components),
            movable_components: clean_references(&self.movable_components),
            max_movable_pins: self.max_movable_pins,
            radius,
            step,
            rotations_deg: normalize_rotations(&self.rotations_deg),
            max_candidates: self.max_candidates,
            max_rounds: self.max_rounds,
            evaluation: self.evaluation,
            time_budget_ms: self.time_budget_ms,
        }
    }
}

/// Board-unit placement search options derived from [`PlacementConfig`].
#[derive(Debug, Clone)]
pub struct PlacementOptions {
    /// Whether placement search is active.
    pub enabled: bool,
    /// Additional immovable component references.
    pub fixed_components: Vec<String>,
    /// Optional allowlist of movable component references.
    pub movable_components: Vec<String>,
    /// Pin-count guard for automatic moves; 0 disables it.
    pub max_movable_pins: usize,
    /// Maximum displacement from the original position, in board units.
    pub radius: i64,
    /// Translation step between candidates, in board units.
    pub step: i64,
    /// Normalized rotation offsets in degrees, without the zero offset.
    pub rotations_deg: Vec<f64>,
    /// Maximum route-evaluated candidates per round.
    pub max_candidates: usize,
    /// Maximum greedy search rounds.
    pub max_rounds: u32,
    /// Candidate routing evaluation mode.
    pub evaluation: PlacementEvaluation,
    /// Search-specific wall-clock budget; 0 means no extra limit.
    pub time_budget_ms: u64,
}

/// Outcome of a routing run with optional placement search.
#[derive(Debug, Clone)]
pub struct PlacementOutcome {
    /// Board matching the returned routing. This is the adjusted board when a
    /// move was accepted, otherwise the original board.
    pub board: Board,
    /// Routing result for [`Self::board`].
    pub routing: RoutingResult,
    /// Search report when placement search was enabled.
    pub report: Option<PlacementReport>,
    /// Non-fatal notes and warnings produced by the search.
    pub diagnostics: Vec<Diagnostic>,
}

/// Placement search report suitable for JSON output and MCP results.
#[derive(Debug, Clone)]
pub struct PlacementReport {
    value: Value,
}

impl PlacementReport {
    /// Returns the structured report value.
    #[must_use]
    pub const fn value(&self) -> &Value {
        &self.value
    }

    /// Serializes the report as pretty JSON with a trailing newline.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut text = match serde_json::to_string_pretty(&self.value) {
            Ok(text) => text,
            Err(error) => format!("{{\"serialization_error\": \"{error}\"}}"),
        };
        text.push('\n');
        text
    }

    /// Returns a one-line human-readable summary for CLI output.
    #[must_use]
    pub fn summary(&self) -> String {
        let moved = array_len(&self.value, "moved_components");
        let trials = array_len(&self.value, "trials");
        let accepted = self
            .value
            .get("accepted_trials")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let rounds = self
            .value
            .get("rounds")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let fallback = self
            .value
            .get("fallback_to_baseline")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let max_displacement = self
            .value
            .get("max_displacement_um")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let baseline = self.value.get("baseline");
        let final_metrics = self.value.get("final");
        format!(
            "placement: moved {moved} component(s), {trials} trial(s), {accepted} accepted, {rounds} round(s); routed {}/{} -> {}/{}, DRC {} -> {}, wirelength {} -> {} mm, vias {} -> {}; max displacement {:.1} um{}",
            metric_u64(baseline, "routed"),
            metric_u64(baseline, "connections"),
            metric_u64(final_metrics, "routed"),
            metric_u64(final_metrics, "connections"),
            metric_u64_opt(baseline, "drc_violations"),
            metric_u64_opt(final_metrics, "drc_violations"),
            metric_f64(baseline, "wirelength_mm"),
            metric_f64(final_metrics, "wirelength_mm"),
            metric_u64(baseline, "via_count"),
            metric_u64(final_metrics, "via_count"),
            max_displacement,
            if fallback {
                " (kept original placement)"
            } else {
                ""
            }
        )
    }
}

fn array_len(value: &Value, key: &str) -> usize {
    value.get(key).and_then(Value::as_array).map_or(0, Vec::len)
}

fn metric_u64(value: Option<&Value>, key: &str) -> u64 {
    value
        .and_then(|entry| entry.get(key))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

fn metric_u64_opt(value: Option<&Value>, key: &str) -> String {
    value
        .and_then(|entry| entry.get(key))
        .and_then(Value::as_u64)
        .map_or_else(|| "-".to_string(), |number| number.to_string())
}

fn metric_f64(value: Option<&Value>, key: &str) -> f64 {
    value
        .and_then(|entry| entry.get(key))
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
}

#[derive(Debug, Clone, Copy)]
struct Pose {
    x: i64,
    y: i64,
    rotation: f64,
}

impl Pose {
    fn from_place(place: &Place) -> Self {
        Self {
            x: place.x,
            y: place.y,
            rotation: place.rotation,
        }
    }

    fn equivalent(self, other: Self) -> bool {
        self.x == other.x && self.y == other.y && rotation_equivalent(self.rotation, other.rotation)
    }
}

#[derive(Debug, Clone)]
struct RouteMetrics {
    routed: usize,
    connections: usize,
    unrouted: usize,
    wirelength_units: i64,
    cost_units: i64,
    via_count: usize,
    drc_violations: Option<usize>,
}

#[derive(Debug, Clone, Copy, Default)]
struct ScreeningStats {
    generated_moves: usize,
    legality_checks: usize,
    illegal_moves: usize,
    route_evaluations: usize,
    failed_probes: usize,
}

#[derive(Debug, Clone)]
struct SkippedReference {
    reference: String,
    reason: &'static str,
}

struct ResolvedComponents {
    locked_components: Vec<String>,
    configured_fixed_components: Vec<String>,
    configured_movable_components: Vec<String>,
    fixed_components: Vec<String>,
    movable_components: Vec<String>,
    skipped: Vec<SkippedReference>,
    unrouted_nets: BTreeSet<String>,
}

#[derive(Debug, Clone)]
struct CandidateMove {
    reference: String,
    target: Pose,
    hpwl_delta: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct SearchScore {
    unrouted: usize,
    drc: usize,
    cost: i64,
    displacement_um: i64,
}

struct EvaluatedCandidate {
    board: Board,
    routing: RoutingResult,
    metrics: RouteMetrics,
    drc_violations: Option<usize>,
    score: SearchScore,
    trial_index: usize,
}

struct SearchResult {
    board: Board,
    routing: RoutingResult,
    drc_violations: Option<usize>,
    metrics: RouteMetrics,
    moved: Vec<Value>,
    trials: Vec<Value>,
    accepted_trials: usize,
    rounds: u32,
    fallback: bool,
    selected: &'static str,
    max_displacement_um: f64,
    total_displacement_um: f64,
    screening: ScreeningStats,
    search_time_ms: u64,
    budget_exhausted: bool,
}

/// Routes a board, optionally running the router-guided placement search
/// first. The search is disabled unless [`PlacementOptions::enabled`] is set.
#[must_use]
#[expect(
    clippy::too_many_lines,
    reason = "route, search, fallback and report assembly share one outcome"
)]
pub fn search_and_route(
    board: &Board,
    options: &RouterOptions,
    placement: &PlacementOptions,
    control: &RouteControl,
) -> PlacementOutcome {
    if !placement.enabled {
        let routing = route_board_with_control(board, options, control);
        return PlacementOutcome {
            board: board.clone(),
            routing,
            report: None,
            diagnostics: Vec::new(),
        };
    }

    let total_started = Instant::now();
    let mut diagnostics = Vec::new();
    let units_per_um = units_per_micrometer(board);
    let baseline_routing = route_board_with_control(board, options, control);
    let baseline_ok = baseline_routing.status == RouteStatus::Completed;
    let baseline_drc = if baseline_ok {
        Some(drc_violation_count(board, options, &baseline_routing))
    } else {
        None
    };
    let baseline_metrics = route_metrics(board, &baseline_routing, baseline_drc);
    let baseline_profile = crate::profile::build_board_profile_with_options(board, options, None);
    let resolved = resolve_components(board, placement, &baseline_routing, &mut diagnostics);

    if !baseline_ok {
        diagnostics.push(Diagnostic::warning(
            "placement_skipped_incomplete_route",
            format!(
                "placement search was skipped because the baseline route ended with status {}",
                baseline_routing.status.as_str()
            ),
        ));
    }

    let search_possible = baseline_ok && !resolved.movable_components.is_empty();
    if baseline_ok && resolved.movable_components.is_empty() {
        diagnostics.push(Diagnostic::warning(
            "placement_no_movable_components",
            "placement search found no movable components; the original placement was used",
        ));
    }

    let search_result = if search_possible {
        Some(run_search(
            board,
            options,
            placement,
            control,
            &baseline_routing,
            &baseline_metrics,
            &baseline_profile,
            &resolved,
            &mut diagnostics,
        ))
    } else {
        None
    };

    let (
        selected_board,
        selected_routing,
        _selected_drc,
        final_metrics,
        moved,
        trials,
        accepted_trials,
        rounds,
        fallback,
        selected,
        max_displacement_um,
        total_displacement_um,
        screening,
        search_time_ms,
        budget_exhausted,
    ) = match search_result {
        Some(result) => (
            result.board,
            result.routing,
            result.drc_violations,
            result.metrics,
            result.moved,
            result.trials,
            result.accepted_trials,
            result.rounds,
            result.fallback,
            result.selected,
            result.max_displacement_um,
            result.total_displacement_um,
            result.screening,
            result.search_time_ms,
            result.budget_exhausted,
        ),
        None => (
            board.clone(),
            baseline_routing.clone(),
            baseline_drc,
            baseline_metrics.clone(),
            Vec::new(),
            Vec::new(),
            0,
            0,
            false,
            "original",
            0.0,
            0.0,
            ScreeningStats::default(),
            0,
            false,
        ),
    };

    if selected == "adjusted" && !fallback {
        diagnostics.push(Diagnostic {
            code: "placement_summary".to_string(),
            severity: "info".to_string(),
            message: format!(
                "placement search moved {} component(s) after {} trial(s) over {} round(s); routed {}/{} -> {}/{}, DRC {} -> {}, wirelength {:.2} -> {:.2} mm, vias {} -> {}",
                moved.len(),
                trials.len(),
                rounds,
                baseline_metrics.routed,
                baseline_metrics.connections,
                final_metrics.routed,
                final_metrics.connections,
                baseline_metrics
                    .drc_violations
                    .map_or_else(|| "-".to_string(), |value| value.to_string()),
                final_metrics
                    .drc_violations
                    .map_or_else(|| "-".to_string(), |value| value.to_string()),
                wirelength_mm(baseline_metrics.wirelength_units, units_per_um),
                wirelength_mm(final_metrics.wirelength_units, units_per_um),
                baseline_metrics.via_count,
                final_metrics.via_count
            ),
        });
    } else if baseline_ok && !resolved.movable_components.is_empty() {
        diagnostics.push(Diagnostic {
            code: "placement_summary".to_string(),
            severity: "info".to_string(),
            message: format!(
                "placement search evaluated {} candidate move(s) over {} round(s) and kept the original placement",
                trials.len(),
                rounds
            ),
        });
    }

    let report_value = json!({
        "enabled": true,
        "evaluation": placement.evaluation.as_str(),
        "baseline_profile": baseline_profile,
        "fixed_components": resolved.fixed_components,
        "locked_components": resolved.locked_components,
        "configured_fixed_components": resolved.configured_fixed_components,
        "configured_movable_components": resolved.configured_movable_components,
        "movable_components": resolved.movable_components,
        "skipped_components": resolved
            .skipped
            .iter()
            .map(|entry| json!({"reference": entry.reference, "reason": entry.reason}))
            .collect::<Vec<Value>>(),
        "options": placement_options_json(placement, units_per_um),
        "baseline": metrics_json(&baseline_metrics, units_per_um),
        "final": metrics_json(&final_metrics, units_per_um),
        "selected_placement": selected,
        "fallback_to_baseline": fallback,
        "moved_components": moved,
        "max_displacement_um": round_metric(max_displacement_um),
        "total_displacement_um": round_metric(total_displacement_um),
        "rounds": rounds,
        "accepted_trials": accepted_trials,
        "trials": trials,
        "search_time_ms": search_time_ms,
        "total_time_ms": u64::try_from(total_started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "search_budget_exhausted": budget_exhausted,
        "screening": {
            "generated_moves": screening.generated_moves,
            "legality_checks": screening.legality_checks,
            "illegal_moves": screening.illegal_moves,
            "route_evaluations": screening.route_evaluations,
            "failed_probes": screening.failed_probes,
        },
        "diagnostics": diagnostics
            .iter()
            .map(|diagnostic| json!({
                "code": diagnostic.code,
                "severity": diagnostic.severity,
                "message": diagnostic.message,
            }))
            .collect::<Vec<Value>>(),
    });

    PlacementOutcome {
        board: selected_board,
        routing: selected_routing,
        report: Some(PlacementReport {
            value: report_value,
        }),
        diagnostics,
    }
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::if_not_else,
    reason = "the search stage owns participant state, trials and fallback policy in one place"
)]
fn run_search(
    board: &Board,
    options: &RouterOptions,
    placement: &PlacementOptions,
    control: &RouteControl,
    baseline_routing: &RoutingResult,
    baseline_metrics: &RouteMetrics,
    baseline_profile: &Value,
    resolved: &ResolvedComponents,
    diagnostics: &mut Vec<Diagnostic>,
) -> SearchResult {
    let units_per_um = units_per_micrometer(board);
    let search_started = Instant::now();
    let probe_options = probe_options(options, placement.evaluation);
    let probe_control = control.for_probe();
    let mut screening = ScreeningStats::default();
    let mut trials: Vec<Value> = Vec::new();
    let mut accepted_trials = 0_usize;
    let mut rounds = 0_u32;
    let mut budget_exhausted = false;
    let mut stopped: Option<RouteStatus> = None;
    let original_places = places_by_ref(board);
    let mut current_board = board.clone();

    let mut current_probe = if placement.evaluation == PlacementEvaluation::Full {
        baseline_metrics.clone()
    } else {
        let probe = route_board_with_control(board, &probe_options, &probe_control);
        if probe.status != RouteStatus::Completed {
            diagnostics.push(Diagnostic::warning(
                "placement_probe_incomplete",
                format!(
                    "placement search was skipped because the baseline probe route ended with status {}",
                    probe.status.as_str()
                ),
            ));
            return baseline_search_result(board, baseline_routing, baseline_metrics);
        }
        route_metrics(board, &probe, None)
    };

    let baseline_score = score_with_drc(baseline_metrics, 0.0, true);
    let mut current_full: Option<(RoutingResult, usize)> = None;

    for round in 1..=placement.max_rounds {
        if control.check_stop().is_some() {
            stopped = control.check_stop();
            break;
        }
        if search_budget_exhausted(placement, search_started) {
            budget_exhausted = true;
            break;
        }
        let current_places = places_by_ref(&current_board);
        let shortlist = shortlist_candidates(
            &current_board,
            &original_places,
            &resolved.movable_components,
            &resolved.unrouted_nets,
            placement,
            options.map.copper_to_edge,
            &mut screening,
        );
        if shortlist.is_empty() {
            break;
        }
        let current_displacement =
            total_displacement_um(&current_board, &original_places, units_per_um);
        let current_score = score_with_drc(
            &current_probe,
            current_displacement,
            placement.evaluation == PlacementEvaluation::Full,
        );
        let mut best: Option<EvaluatedCandidate> = None;

        for candidate in shortlist {
            screening.route_evaluations += 1;
            if let Some(status) = control.check_stop() {
                stopped = Some(status);
                break;
            }
            if search_budget_exhausted(placement, search_started) {
                budget_exhausted = true;
                break;
            }
            let Some(current_place) = current_places.get(&candidate.reference) else {
                screening.failed_probes += 1;
                continue;
            };
            let side = if current_place.front { "front" } else { "back" };
            let mut candidate_board = current_board.clone();
            if apply_component_pose(&mut candidate_board, &candidate.reference, candidate.target)
                .is_err()
            {
                screening.failed_probes += 1;
                continue;
            }
            let probe = route_board_with_control(&candidate_board, &probe_options, &probe_control);
            if probe.status != RouteStatus::Completed {
                screening.failed_probes += 1;
                if let Some(status) = probe_control.check_stop() {
                    stopped = Some(status);
                }
                if stopped.is_some() {
                    break;
                }
                continue;
            }
            let drc_violations = if placement.evaluation == PlacementEvaluation::Full {
                Some(drc_violation_count(&candidate_board, options, &probe))
            } else {
                None
            };
            let metrics = route_metrics(&candidate_board, &probe, drc_violations);
            let displacement =
                total_displacement_um(&candidate_board, &original_places, units_per_um);
            let score = score_with_drc(
                &metrics,
                displacement,
                placement.evaluation == PlacementEvaluation::Full,
            );
            let accepted_by_score = score < current_score;
            let candidate_profile =
                crate::profile::build_board_profile_with_options(&candidate_board, options, None);
            let static_delta = static_profile_delta(baseline_profile, &candidate_profile);
            let trial_index = trials.len();
            trials.push(json!({
                "round": round,
                "reference": candidate.reference,
                "side": side,
                "from": pose_json(Pose::from_place(current_place), current_place.front, units_per_um),
                "to": pose_json(candidate.target, current_place.front, units_per_um),
                "proxy_delta_mm": round_metric(wirelength_mm(
                    candidate.hpwl_delta,
                    units_per_um,
                )),
                "static_delta": static_delta,
                "probe": metrics_json(&metrics, units_per_um),
                "accepted": false,
            }));
            if accepted_by_score && best.as_ref().is_none_or(|current| score < current.score) {
                best = Some(EvaluatedCandidate {
                    board: candidate_board,
                    routing: probe,
                    metrics,
                    drc_violations,
                    score,
                    trial_index,
                });
            }
        }

        let Some(chosen) = best else {
            break;
        };
        if let Some(trial) = trials
            .get_mut(chosen.trial_index)
            .and_then(Value::as_object_mut)
        {
            trial.insert("accepted".to_string(), Value::Bool(true));
        }
        accepted_trials += 1;
        rounds = round;
        if placement.evaluation == PlacementEvaluation::Full {
            current_full = chosen
                .drc_violations
                .map(|drc| (chosen.routing.clone(), drc));
        }
        current_probe = chosen.metrics;
        current_board = chosen.board;
        if stopped.is_some() {
            break;
        }
    }

    let search_time_ms = u64::try_from(search_started.elapsed().as_millis()).unwrap_or(u64::MAX);
    if let Some(status) = stopped {
        diagnostics.push(Diagnostic::warning(
            "placement_search_stopped",
            format!(
                "placement search stopped early with routing status {}; the best complete candidate was considered",
                status.as_str()
            ),
        ));
    }
    if budget_exhausted {
        diagnostics.push(Diagnostic::warning(
            "placement_search_time_budget",
            format!(
                "placement time_budget_ms={} expired after {} trial(s); the best placement found so far was considered",
                placement.time_budget_ms,
                trials.len()
            ),
        ));
    }
    if screening.failed_probes > 0 {
        diagnostics.push(Diagnostic {
            code: "placement_probe_failed".to_string(),
            severity: "info".to_string(),
            message: format!(
                "{} candidate probe route(s) did not complete and were ignored",
                screening.failed_probes
            ),
        });
    }

    if accepted_trials == 0 {
        return SearchResult {
            board: board.clone(),
            routing: baseline_routing.clone(),
            drc_violations: baseline_metrics.drc_violations,
            metrics: baseline_metrics.clone(),
            moved: Vec::new(),
            trials,
            accepted_trials,
            rounds,
            fallback: false,
            selected: "original",
            max_displacement_um: 0.0,
            total_displacement_um: 0.0,
            screening,
            search_time_ms,
            budget_exhausted,
        };
    }

    let (moved, max_displacement_um, total_displacement_um) =
        moved_component_records(&current_board, &original_places, units_per_um);
    if moved.is_empty() {
        return SearchResult {
            board: board.clone(),
            routing: baseline_routing.clone(),
            drc_violations: baseline_metrics.drc_violations,
            metrics: baseline_metrics.clone(),
            moved: Vec::new(),
            trials,
            accepted_trials,
            rounds,
            fallback: false,
            selected: "original",
            max_displacement_um: 0.0,
            total_displacement_um: 0.0,
            screening,
            search_time_ms,
            budget_exhausted,
        };
    }

    let (selected_board, selected_routing, selected_drc, final_metrics, fallback) = if placement
        .evaluation
        == PlacementEvaluation::Full
    {
        if let Some((routing, drc)) = current_full {
            let metrics = route_metrics(&current_board, &routing, Some(drc));
            let final_score = score_with_drc(&metrics, total_displacement_um, true);
            if final_score < baseline_score {
                (current_board, routing, Some(drc), metrics, false)
            } else {
                diagnostics.push(Diagnostic::warning(
                        "placement_fallback_to_baseline",
                        "the selected placement did not beat the original full-route result; kept the original placement",
                    ));
                (
                    board.clone(),
                    baseline_routing.clone(),
                    baseline_metrics.drc_violations,
                    baseline_metrics.clone(),
                    true,
                )
            }
        } else {
            diagnostics.push(Diagnostic::warning(
                    "placement_fallback_to_baseline",
                    "placement search did not produce a complete full evaluation; kept the original placement",
                ));
            (
                board.clone(),
                baseline_routing.clone(),
                baseline_metrics.drc_violations,
                baseline_metrics.clone(),
                true,
            )
        }
    } else {
        let final_routing = route_board_with_control(&current_board, options, control);
        if final_routing.status != RouteStatus::Completed {
            diagnostics.push(Diagnostic::warning(
                    "placement_fallback_to_baseline",
                    format!(
                        "the final full route for the selected placement ended with status {}; kept the original placement",
                        final_routing.status.as_str()
                    ),
                ));
            (
                board.clone(),
                baseline_routing.clone(),
                baseline_metrics.drc_violations,
                baseline_metrics.clone(),
                true,
            )
        } else {
            let drc = drc_violation_count(&current_board, options, &final_routing);
            let metrics = route_metrics(&current_board, &final_routing, Some(drc));
            let final_score = score_with_drc(&metrics, total_displacement_um, true);
            if final_score < baseline_score {
                (current_board, final_routing, Some(drc), metrics, false)
            } else {
                diagnostics.push(Diagnostic::warning(
                        "placement_fallback_to_baseline",
                        "the selected placement did not beat the original full-route result; kept the original placement",
                    ));
                (
                    board.clone(),
                    baseline_routing.clone(),
                    baseline_metrics.drc_violations,
                    baseline_metrics.clone(),
                    true,
                )
            }
        }
    };

    let (moved, max_displacement_um, total_displacement_um) = if fallback {
        (Vec::new(), 0.0, 0.0)
    } else {
        (moved, max_displacement_um, total_displacement_um)
    };
    SearchResult {
        board: selected_board,
        routing: selected_routing,
        drc_violations: selected_drc,
        metrics: final_metrics,
        moved,
        trials,
        accepted_trials,
        rounds,
        fallback,
        selected: if fallback { "original" } else { "adjusted" },
        max_displacement_um,
        total_displacement_um,
        screening,
        search_time_ms,
        budget_exhausted,
    }
}

fn baseline_search_result(
    board: &Board,
    baseline_routing: &RoutingResult,
    baseline_metrics: &RouteMetrics,
) -> SearchResult {
    SearchResult {
        board: board.clone(),
        routing: baseline_routing.clone(),
        drc_violations: baseline_metrics.drc_violations,
        metrics: baseline_metrics.clone(),
        moved: Vec::new(),
        trials: Vec::new(),
        accepted_trials: 0,
        rounds: 0,
        fallback: false,
        selected: "original",
        max_displacement_um: 0.0,
        total_displacement_um: 0.0,
        screening: ScreeningStats::default(),
        search_time_ms: 0,
        budget_exhausted: false,
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "participant resolution reports all fixed, movable and skipped reasons together"
)]
fn resolve_components(
    board: &Board,
    placement: &PlacementOptions,
    baseline_routing: &RoutingResult,
    diagnostics: &mut Vec<Diagnostic>,
) -> ResolvedComponents {
    let places = places_by_ref(board);
    let all_refs: BTreeSet<String> = places.keys().cloned().collect();
    let locked_components: Vec<String> = places
        .values()
        .filter(|place| place.fixed)
        .map(|place| place.reference.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let configured_fixed_components = clean_references(&placement.fixed_components);
    let configured_movable_components = clean_references(&placement.movable_components);

    let unknown_fixed: Vec<String> = configured_fixed_components
        .iter()
        .filter(|reference| !all_refs.contains(*reference))
        .cloned()
        .collect();
    if !unknown_fixed.is_empty() {
        diagnostics.push(Diagnostic::warning(
            "placement_fixed_component_unknown",
            format!(
                "placement fixed_components contains reference(s) not present in the design: {}",
                unknown_fixed.join(", ")
            ),
        ));
    }
    let unknown_movable: Vec<String> = configured_movable_components
        .iter()
        .filter(|reference| !all_refs.contains(*reference))
        .cloned()
        .collect();
    if !unknown_movable.is_empty() {
        diagnostics.push(Diagnostic::warning(
            "placement_movable_component_unknown",
            format!(
                "placement movable_components contains reference(s) not present in the design: {}",
                unknown_movable.join(", ")
            ),
        ));
    }

    let mut fixed_set: BTreeSet<String> = locked_components.iter().cloned().collect();
    for reference in &configured_fixed_components {
        if all_refs.contains(reference) {
            fixed_set.insert(reference.clone());
        }
    }
    let overlap: Vec<String> = configured_movable_components
        .iter()
        .filter(|reference| fixed_set.contains(*reference))
        .cloned()
        .collect();
    if !overlap.is_empty() {
        diagnostics.push(Diagnostic::warning(
            "placement_movable_component_fixed",
            format!(
                "fixed_components/locked placement takes precedence over movable_components for: {}",
                overlap.join(", ")
            ),
        ));
    }

    let mut pads_by_component: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, pad) in board.pads.iter().enumerate() {
        pads_by_component
            .entry(pad.pin.component.clone())
            .or_default()
            .push(index);
    }
    let mut nets_with_copper: HashSet<usize> = HashSet::new();
    for trace in &board.traces {
        nets_with_copper.insert(trace.net);
    }
    for via in &board.placed_vias {
        nets_with_copper.insert(via.net);
    }

    let automatic_mode = configured_movable_components.is_empty();
    let candidate_refs: Vec<String> = if automatic_mode {
        all_refs.iter().cloned().collect()
    } else {
        configured_movable_components
            .iter()
            .filter(|reference| all_refs.contains(*reference))
            .cloned()
            .collect()
    };

    let mut movable_components = Vec::new();
    let mut skipped = Vec::new();
    for reference in candidate_refs {
        if fixed_set.contains(&reference) {
            continue;
        }
        let Some(pads) = pads_by_component.get(&reference) else {
            skipped.push(SkippedReference {
                reference,
                reason: "no_pads",
            });
            continue;
        };
        if automatic_mode && placement.max_movable_pins > 0 {
            let pin_count = pads
                .iter()
                .filter_map(|index| board.pads.get(*index))
                .map(|pad| pad.pin.pin.as_str())
                .collect::<BTreeSet<_>>()
                .len();
            if pin_count > placement.max_movable_pins {
                skipped.push(SkippedReference {
                    reference,
                    reason: "large_part",
                });
                continue;
            }
        }
        if pads.iter().any(|index| {
            board
                .pads
                .get(*index)
                .and_then(|pad| pad.net)
                .is_some_and(|net| nets_with_copper.contains(&net))
        }) {
            skipped.push(SkippedReference {
                reference,
                reason: "existing_copper",
            });
            continue;
        }
        if pads
            .iter()
            .all(|index| board.pads.get(*index).and_then(|pad| pad.net).is_none())
        {
            skipped.push(SkippedReference {
                reference,
                reason: "no_net",
            });
            continue;
        }
        movable_components.push(reference);
    }
    movable_components.sort();
    movable_components.dedup();

    let mut fixed_components: Vec<String> = fixed_set.into_iter().collect();
    fixed_components.sort();

    let large_skipped: Vec<&SkippedReference> = skipped
        .iter()
        .filter(|entry| entry.reason == "large_part")
        .collect();
    if !large_skipped.is_empty() {
        diagnostics.push(Diagnostic {
            code: "placement_large_components_fixed".to_string(),
            severity: "info".to_string(),
            message: format!(
                "{} component(s) with more than {} pins stay in place unless named in placement movable_components: {}",
                large_skipped.len(),
                placement.max_movable_pins,
                large_skipped
                    .iter()
                    .map(|entry| entry.reference.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        });
    }
    let other_skipped: Vec<&SkippedReference> = skipped
        .iter()
        .filter(|entry| entry.reason != "large_part")
        .collect();
    if !other_skipped.is_empty() {
        diagnostics.push(Diagnostic::warning(
            "placement_skipped_components",
            format!(
                "movable component(s) skipped: {}",
                other_skipped
                    .iter()
                    .map(|entry| format!("{} ({})", entry.reference, entry.reason))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }

    let unrouted_nets: BTreeSet<String> = baseline_routing
        .unrouted
        .iter()
        .map(|entry| entry.net.clone())
        .collect();

    ResolvedComponents {
        locked_components,
        configured_fixed_components,
        configured_movable_components,
        fixed_components,
        movable_components,
        skipped,
        unrouted_nets,
    }
}

#[expect(
    clippy::too_many_lines,
    clippy::similar_names,
    reason = "candidate ranking needs current geometry, routed nets and legality policy together"
)]
fn shortlist_candidates(
    board: &Board,
    original_places: &BTreeMap<String, Place>,
    movable_components: &[String],
    unrouted_nets: &BTreeSet<String>,
    placement: &PlacementOptions,
    copper_to_edge: i64,
    screening: &mut ScreeningStats,
) -> Vec<CandidateMove> {
    let current_places = places_by_ref(board);
    let mut pads_by_component: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, pad) in board.pads.iter().enumerate() {
        pads_by_component
            .entry(pad.pin.component.as_str())
            .or_default()
            .push(index);
    }
    let mut net_pads: Vec<Vec<usize>> = vec![Vec::new(); board.nets.len()];
    for (index, pad) in board.pads.iter().enumerate() {
        if let Some(net) = pad.net
            && let Some(indices) = net_pads.get_mut(net)
        {
            indices.push(index);
        }
    }
    let base_net_hpwl: Vec<i64> = net_pads
        .iter()
        .map(|indices| net_hpwl(board, indices))
        .collect();
    let mut components = Vec::new();
    for reference in movable_components {
        let (Some(current), Some(original)) = (
            current_places.get(reference),
            original_places.get(reference),
        ) else {
            continue;
        };
        let Some(pad_indices) = pads_by_component.get(reference.as_str()) else {
            continue;
        };
        let mut touched: BTreeSet<usize> = BTreeSet::new();
        for index in pad_indices {
            if let Some(net) = board.pads.get(*index).and_then(|pad| pad.net) {
                touched.insert(net);
            }
        }
        if touched.is_empty() {
            continue;
        }
        let on_failed_net = touched.iter().any(|net| {
            board
                .nets
                .get(*net)
                .is_some_and(|entry| unrouted_nets.contains(&entry.name))
        });

        let targets = candidate_targets(
            Pose::from_place(original),
            Pose::from_place(current),
            placement,
        );
        if targets.is_empty() {
            continue;
        }
        let touched_base: i64 = touched.iter().map(|net| base_net_hpwl[*net]).sum();
        let current_pose = Pose::from_place(current);
        let mut raw_candidates: Vec<(Pose, i64, i128, f64)> = Vec::new();
        for target in targets {
            let delta_rotation = target.rotation - current_pose.rotation;
            let dx = target.x - current_pose.x;
            let dy = target.y - current_pose.y;
            let after: i64 = touched
                .iter()
                .map(|net| {
                    net_hpwl_after(
                        board,
                        &net_pads[*net],
                        reference,
                        current_pose,
                        delta_rotation,
                        dx,
                        dy,
                    )
                })
                .sum();
            let hpwl_delta = after.saturating_sub(touched_base);
            let origin_dx = i128::from(target.x - original.x);
            let origin_dy = i128::from(target.y - original.y);
            let translation_sq = origin_dx * origin_dx + origin_dy * origin_dy;
            let rotation_delta = (target.rotation - original.rotation).rem_euclid(360.0);
            let rotation_magnitude = rotation_delta.min(360.0 - rotation_delta).abs();
            raw_candidates.push((target, hpwl_delta, translation_sq, rotation_magnitude));
        }
        raw_candidates.sort_by(|first, second| {
            first
                .1
                .cmp(&second.1)
                .then_with(|| first.2.cmp(&second.2))
                .then_with(|| first.3.total_cmp(&second.3))
                .then_with(|| first.0.x.cmp(&second.0.x))
                .then_with(|| first.0.y.cmp(&second.0.y))
                .then_with(|| first.0.rotation.total_cmp(&second.0.rotation))
        });
        screening.generated_moves = screening
            .generated_moves
            .saturating_add(raw_candidates.len());

        let mut legal = Vec::new();
        for (attempt, (target, hpwl_delta, _, _)) in raw_candidates.into_iter().enumerate() {
            if attempt >= MAX_LEGAL_ATTEMPTS_PER_COMPONENT
                || legal.len() >= MAX_CANDIDATES_PER_COMPONENT
            {
                break;
            }
            screening.legality_checks += 1;
            if is_legal_move(
                board,
                reference,
                current_pose,
                target,
                pad_indices,
                copper_to_edge,
            ) {
                legal.push(CandidateMove {
                    reference: reference.clone(),
                    target,
                    hpwl_delta,
                });
            } else {
                screening.illegal_moves += 1;
            }
        }
        if legal.is_empty() {
            continue;
        }
        let best_proxy = legal.first().map_or(i64::MAX, |entry| entry.hpwl_delta);
        components.push((on_failed_net, best_proxy, reference.clone(), legal));
    }

    components.sort_by(|first, second| {
        first
            .0
            .cmp(&second.0)
            .then_with(|| first.1.cmp(&second.1))
            .then_with(|| first.2.cmp(&second.2))
    });

    let mut shortlist = Vec::new();
    let mut slot = 0_usize;
    while shortlist.len() < placement.max_candidates {
        let mut added = false;
        for (_, _, _, candidates) in &components {
            if let Some(candidate) = candidates.get(slot) {
                shortlist.push(candidate.clone());
                added = true;
                if shortlist.len() >= placement.max_candidates {
                    break;
                }
            }
        }
        if !added {
            break;
        }
        slot += 1;
    }
    shortlist
}

#[expect(
    clippy::similar_names,
    reason = "squared x and y candidate offsets are clearer under their axis names"
)]
fn candidate_targets(original: Pose, current: Pose, placement: &PlacementOptions) -> Vec<Pose> {
    let step = placement.step.max(1);
    let radius = placement.radius.max(0);
    let mut max_ring = radius / step;
    if max_ring < 0 {
        max_ring = 0;
    }
    let max_ring = usize::try_from(max_ring).unwrap_or(0);
    let mut rotations = vec![0.0_f64];
    rotations.extend(placement.rotations_deg.iter().copied());
    let mut targets = Vec::new();
    let radius_sq = i128::from(radius) * i128::from(radius);
    for (rotation_index, rotation_offset) in rotations.iter().enumerate() {
        let target_rotation = original.rotation + rotation_offset;
        for dx_index in 0..=max_ring {
            for dy_index in 0..=max_ring {
                let x_options: Vec<i64> = if dx_index == 0 {
                    vec![0]
                } else {
                    vec![
                        i64::try_from(dx_index).unwrap_or(i64::MAX) * step,
                        -i64::try_from(dx_index).unwrap_or(i64::MAX) * step,
                    ]
                };
                let y_options: Vec<i64> = if dy_index == 0 {
                    vec![0]
                } else {
                    vec![
                        i64::try_from(dy_index).unwrap_or(i64::MAX) * step,
                        -i64::try_from(dy_index).unwrap_or(i64::MAX) * step,
                    ]
                };
                for dx in &x_options {
                    for dy in &y_options {
                        if *dx == 0 && *dy == 0 && rotation_index == 0 {
                            continue;
                        }
                        let dx_sq = i128::from(*dx) * i128::from(*dx);
                        let dy_sq = i128::from(*dy) * i128::from(*dy);
                        if dx_sq + dy_sq > radius_sq {
                            continue;
                        }
                        let target = Pose {
                            x: original.x.saturating_add(*dx),
                            y: original.y.saturating_add(*dy),
                            rotation: target_rotation,
                        };
                        if target.equivalent(current)
                            || targets.iter().any(|entry: &Pose| entry.equivalent(target))
                        {
                            continue;
                        }
                        targets.push(target);
                    }
                }
            }
        }
    }
    targets
}

fn net_hpwl(board: &Board, indices: &[usize]) -> i64 {
    let mut min_x = i64::MAX;
    let mut max_x = i64::MIN;
    let mut min_y = i64::MAX;
    let mut max_y = i64::MIN;
    let mut count = 0_usize;
    for index in indices {
        let Some(pad) = board.pads.get(*index) else {
            continue;
        };
        let center = pad.shape.report_center();
        min_x = min_x.min(center.x);
        max_x = max_x.max(center.x);
        min_y = min_y.min(center.y);
        max_y = max_y.max(center.y);
        count += 1;
    }
    if count < 2 {
        return 0;
    }
    max_x
        .saturating_sub(min_x)
        .saturating_add(max_y.saturating_sub(min_y))
}

fn net_hpwl_after(
    board: &Board,
    indices: &[usize],
    reference: &str,
    current: Pose,
    delta_rotation: f64,
    dx: i64,
    dy: i64,
) -> i64 {
    let origin = Point::new(current.x, current.y);
    let mut min_x = i64::MAX;
    let mut max_x = i64::MIN;
    let mut min_y = i64::MAX;
    let mut max_y = i64::MIN;
    let mut count = 0_usize;
    for index in indices {
        let Some(pad) = board.pads.get(*index) else {
            continue;
        };
        let center = if pad.pin.component == reference {
            transform_point(pad.shape.report_center(), origin, delta_rotation, dx, dy)
        } else {
            pad.shape.report_center()
        };
        min_x = min_x.min(center.x);
        max_x = max_x.max(center.x);
        min_y = min_y.min(center.y);
        max_y = max_y.max(center.y);
        count += 1;
    }
    if count < 2 {
        return 0;
    }
    max_x
        .saturating_sub(min_x)
        .saturating_add(max_y.saturating_sub(min_y))
}

#[expect(
    clippy::too_many_lines,
    reason = "legality checks mirror the DRC clearance, keepout, trace and edge rules in one gate"
)]
fn is_legal_move(
    board: &Board,
    reference: &str,
    current: Pose,
    target: Pose,
    pad_indices: &[usize],
    copper_to_edge: i64,
) -> bool {
    let origin = Point::new(current.x, current.y);
    let delta_rotation = target.rotation - current.rotation;
    let dx = target.x - current.x;
    let dy = target.y - current.y;
    let outer = outer_outline_index(board);
    for pad_index in pad_indices {
        let Some(pad) = board.pads.get(*pad_index) else {
            continue;
        };
        let shape = transform_shape(&pad.shape, origin, delta_rotation, dx, dy);
        if !shape_inside_board(board, outer, &shape) {
            return false;
        }
        if copper_to_edge > 0 {
            let required = copper_to_edge.max(
                board.clearance_between(board.pad_clearance_item(pad), ClearanceItem::Boundary),
            );
            for outline in &board.outlines {
                for (start, end) in polygon_edges(outline) {
                    let edge = Shape::Path {
                        points: vec![start, end],
                        radius: 0,
                    };
                    if shape.violates(&edge, required) {
                        return false;
                    }
                }
            }
        }
        for (other_index, other) in board.pads.iter().enumerate() {
            if other_index == *pad_index || other.pin.component == reference {
                continue;
            }
            if other.layer != pad.layer {
                continue;
            }
            if pad.net.is_some() && pad.net == other.net {
                // Different components on the same net can still overlap
                // physically; placement legality must reject that even though
                // electrical DRC skips same-net pairs.
                if shape.violates(&other.shape, 0) {
                    return false;
                }
                continue;
            }
            let required = pad_pair_clearance(board, pad, other);
            if shape.violates(&other.shape, required) {
                return false;
            }
        }
        for keepout in &board.keepouts {
            if !keepout.layers.contains(&pad.layer) {
                continue;
            }
            if shape.violates(&keepout.shape, 0) {
                return false;
            }
        }
        for trace in &board.traces {
            if trace.layer != pad.layer {
                continue;
            }
            if pad.net == Some(trace.net) {
                continue;
            }
            let class = board.nets.get(trace.net).map_or(0, |net| net.class);
            let required = board
                .clearance_between(board.pad_clearance_item(pad), ClearanceItem::Trace(class))
                .max(board.pad_local_clearance(pad));
            let trace_shape = Shape::Path {
                points: trace.points.clone(),
                radius: trace.width / 2,
            };
            if shape.violates(&trace_shape, required) {
                return false;
            }
        }
        for via in &board.placed_vias {
            if pad.net == Some(via.net) {
                continue;
            }
            let Some(definition) = board.vias.get(via.def) else {
                continue;
            };
            if !definition
                .shapes
                .iter()
                .any(|(layer, _)| *layer == pad.layer)
            {
                continue;
            }
            let required = board
                .clearance_between(
                    board.pad_clearance_item(pad),
                    board.via_clearance_item(via.net),
                )
                .max(board.pad_local_clearance(pad));
            let via_shape = Shape::Circle {
                center: via.center,
                radius: definition.radius,
            };
            if shape.violates(&via_shape, required) {
                return false;
            }
        }
    }
    true
}

/// Returns the clearance required between two pads of different components.
///
/// DSN's `smd_smd` exception can be smaller than the net-class clearance that
/// stock `KiCad` DRC applies to the same pair (for example a `0.05 mm` SMD-SMD
/// rule beside a `0.2 mm` default clearance). Placement moves use the larger
/// of the modeled clearance and the class/net floor so a legal micro-move does
/// not introduce a KiCad-visible clearance error.
fn pad_pair_clearance(board: &Board, pad: &Pad, other: &Pad) -> i64 {
    let mut required = board
        .pad_pair_clearance(pad, other)
        .max(board.pad_local_clearance(pad))
        .max(board.pad_local_clearance(other));
    let first_class = pad
        .net
        .and_then(|net| board.nets.get(net))
        .map(|net| net.class);
    let second_class = other
        .net
        .and_then(|net| board.nets.get(net))
        .map(|net| net.class);
    let class_floor = match (first_class, second_class) {
        (Some(first), Some(second)) => board.clearance(first, second),
        (Some(class), None) | (None, Some(class)) => board
            .classes
            .get(class)
            .map_or(board.default_clearance, |entry| entry.clearance),
        (None, None) => board.default_clearance,
    };
    required = required.max(class_floor);
    required
}

fn outer_outline_index(board: &Board) -> Option<usize> {
    if board.outlines.len() <= 1 {
        return board.outlines.first().map(|_| 0);
    }
    board
        .outlines
        .iter()
        .enumerate()
        .max_by_key(|(_, outline)| polygon_area_abs(outline))
        .map(|(index, _)| index)
}

fn polygon_area_abs(points: &[Point]) -> u128 {
    let mut area = 0_i128;
    let count = points.len();
    for index in 0..count {
        let Some(first) = points.get(index) else {
            continue;
        };
        let Some(second) = points.get((index + 1) % count) else {
            continue;
        };
        area +=
            i128::from(first.x) * i128::from(second.y) - i128::from(second.x) * i128::from(first.y);
    }
    area.unsigned_abs()
}

fn shape_inside_board(board: &Board, outer: Option<usize>, shape: &Shape) -> bool {
    let Some(outer_index) = outer else {
        return true;
    };
    let Some(outer) = board.outlines.get(outer_index) else {
        return true;
    };
    let bbox = shape.bbox();
    let corners = [
        bbox.min,
        Point::new(bbox.max.x, bbox.min.y),
        bbox.max,
        Point::new(bbox.min.x, bbox.max.y),
        shape.report_center(),
    ];
    if !corners.iter().all(|point| point_in_polygon(*point, outer)) {
        return false;
    }
    for (index, outline) in board.outlines.iter().enumerate() {
        if index == outer_index {
            continue;
        }
        if corners
            .iter()
            .any(|point| point_in_polygon(*point, outline))
        {
            return false;
        }
    }
    true
}

fn transform_shape(shape: &Shape, origin: Point, degrees: f64, dx: i64, dy: i64) -> Shape {
    match shape {
        Shape::Circle { center, radius } => Shape::Circle {
            center: transform_point(*center, origin, degrees, dx, dy),
            radius: *radius,
        },
        Shape::Polygon { points } => Shape::Polygon {
            points: points
                .iter()
                .map(|point| transform_point(*point, origin, degrees, dx, dy))
                .collect(),
        },
        Shape::Path { points, radius } => Shape::Path {
            points: points
                .iter()
                .map(|point| transform_point(*point, origin, degrees, dx, dy))
                .collect(),
            radius: *radius,
        },
    }
}

fn transform_point(point: Point, origin: Point, degrees: f64, dx: i64, dy: i64) -> Point {
    let relative = Point::new(point.x - origin.x, point.y - origin.y);
    let rotated = rotate_point(relative, degrees);
    Point::new(origin.x + rotated.x + dx, origin.y + rotated.y + dy)
}

fn apply_component_pose(board: &mut Board, reference: &str, target: Pose) -> Result<(), String> {
    let current = board
        .components
        .iter()
        .flat_map(|component| component.places.iter())
        .find(|place| place.reference == reference)
        .map(Pose::from_place)
        .ok_or_else(|| format!("component '{reference}' is not placed on the board"))?;
    let delta_rotation = target.rotation - current.rotation;
    let dx = target.x - current.x;
    let dy = target.y - current.y;
    let origin = Point::new(current.x, current.y);
    for pad in &mut board.pads {
        if pad.pin.component == reference {
            pad.shape = transform_shape(&pad.shape, origin, delta_rotation, dx, dy);
        }
    }
    let Some(place) = board
        .components
        .iter_mut()
        .flat_map(|component| component.places.iter_mut())
        .find(|place| place.reference == reference)
    else {
        return Err(format!("component '{reference}' disappeared while moving"));
    };
    place.x = target.x;
    place.y = target.y;
    place.rotation = target.rotation;
    Ok(())
}

/// Applies one SES placement pose to a loaded board, transforming the
/// component's pads exactly like a placement-search move.
///
/// The caller is responsible for checking that the side (front/back) matches;
/// this transform only supports the translations and rotations that placement
/// search produces. The lock state is updated from the session placement.
pub(crate) fn apply_component_placement(
    board: &mut Board,
    reference: &str,
    x: i64,
    y: i64,
    rotation: f64,
    fixed: bool,
) -> Result<(), String> {
    apply_component_pose(board, reference, Pose { x, y, rotation })?;
    if let Some(place) = board
        .components
        .iter_mut()
        .flat_map(|component| component.places.iter_mut())
        .find(|place| place.reference == reference)
    {
        place.fixed = fixed;
    }
    Ok(())
}

fn places_by_ref(board: &Board) -> BTreeMap<String, Place> {
    let mut result = BTreeMap::new();
    for component in &board.components {
        for place in &component.places {
            result
                .entry(place.reference.clone())
                .or_insert_with(|| place.clone());
        }
    }
    result
}

fn probe_options(options: &RouterOptions, evaluation: PlacementEvaluation) -> RouterOptions {
    if evaluation == PlacementEvaluation::Full {
        return options.clone();
    }
    let mut probe = options.clone();
    probe.negotiation_rounds = 1;
    probe.max_grid_refinements = 0;
    probe.sequential_retry_enabled = false;
    probe.optimizer = false;
    probe.optimizer_passes = 0;
    probe.octilinear_style = false;
    // Probes skip the expensive optional stages; copper-cell attach is one of
    // them, so a base run that enables it keeps probe placement cheap and the
    // full evaluation still uses the configured value.
    probe.copper_attach = false;
    probe.gcell.enabled = false;
    probe.portfolio.enabled = false;
    probe.max_passes = probe.max_passes.min(4);
    probe
}

fn search_budget_exhausted(placement: &PlacementOptions, started: Instant) -> bool {
    placement.time_budget_ms > 0
        && started.elapsed() >= Duration::from_millis(placement.time_budget_ms)
}

fn drc_violation_count(board: &Board, options: &RouterOptions, routing: &RoutingResult) -> usize {
    drc::check_board_with_options(
        board,
        &routing.traces,
        &routing.vias,
        options.map.copper_to_edge,
        &options.dfm,
    )
    .violations
    .len()
}

fn route_metrics(
    board: &Board,
    routing: &RoutingResult,
    drc_violations: Option<usize>,
) -> RouteMetrics {
    let wirelength_units = routing
        .traces
        .iter()
        .map(|trace| polyline_length(&trace.points))
        .fold(0_i64, i64::saturating_add);
    let via_count = routing.vias.len();
    let via_units = i64::try_from(via_count).unwrap_or(i64::MAX);
    let cost_units =
        wirelength_units.saturating_add(via_penalty_units(board).saturating_mul(via_units));
    RouteMetrics {
        routed: routing.stats.routed,
        connections: routing.stats.connections,
        unrouted: routing.stats.unrouted,
        wirelength_units,
        cost_units,
        via_count,
        drc_violations,
    }
}

fn polyline_length(points: &[Point]) -> i64 {
    points
        .windows(2)
        .filter_map(|pair| {
            let [first, second] = pair else {
                return None;
            };
            let dx = f64_from_i64(second.x.saturating_sub(first.x));
            let dy = f64_from_i64(second.y.saturating_sub(first.y));
            Some(round_i64((dx * dx + dy * dy).sqrt()))
        })
        .fold(0_i64, i64::saturating_add)
}

fn via_penalty_units(board: &Board) -> i64 {
    round_positive_units(PLACEMENT_VIA_PENALTY_UM * units_per_micrometer(board))
}

fn total_displacement_um(
    board: &Board,
    original_places: &BTreeMap<String, Place>,
    units_per_um: f64,
) -> f64 {
    let mut total = 0.0_f64;
    for component in &board.components {
        for place in &component.places {
            let Some(original) = original_places.get(&place.reference) else {
                continue;
            };
            if Pose::from_place(place).equivalent(Pose::from_place(original)) {
                continue;
            }
            total += distance_um(place.x - original.x, place.y - original.y, units_per_um);
        }
    }
    total
}

fn moved_component_records(
    board: &Board,
    original_places: &BTreeMap<String, Place>,
    units_per_um: f64,
) -> (Vec<Value>, f64, f64) {
    let mut records = Vec::new();
    let mut max_displacement = 0.0_f64;
    let mut total_displacement = 0.0_f64;
    for component in &board.components {
        for place in &component.places {
            let Some(original) = original_places.get(&place.reference) else {
                continue;
            };
            let original_pose = Pose::from_place(original);
            let pose = Pose::from_place(place);
            if pose.equivalent(original_pose) {
                continue;
            }
            let displacement =
                distance_um(place.x - original.x, place.y - original.y, units_per_um);
            max_displacement = max_displacement.max(displacement);
            total_displacement += displacement;
            records.push(json!({
                "reference": place.reference,
                "side": if place.front { "front" } else { "back" },
                "from": pose_json(original_pose, original.front, units_per_um),
                "to": pose_json(pose, place.front, units_per_um),
                "translation_um": round_metric(displacement),
                "displacement_um": round_metric(displacement),
            }));
        }
    }
    (records, max_displacement, total_displacement)
}

fn score_with_drc(metrics: &RouteMetrics, displacement_um: f64, include_drc: bool) -> SearchScore {
    SearchScore {
        unrouted: metrics.unrouted,
        drc: if include_drc {
            metrics.drc_violations.unwrap_or(usize::MAX)
        } else {
            0
        },
        cost: metrics.cost_units,
        displacement_um: round_i64(displacement_um),
    }
}

fn metrics_json(metrics: &RouteMetrics, units_per_um: f64) -> Value {
    json!({
        "routed": metrics.routed,
        "connections": metrics.connections,
        "unrouted": metrics.unrouted,
        "drc_violations": metrics.drc_violations,
        "wirelength_mm": round_metric(wirelength_mm(metrics.wirelength_units, units_per_um)),
        "via_count": metrics.via_count,
    })
}

fn placement_options_json(placement: &PlacementOptions, units_per_um: f64) -> Value {
    json!({
        "radius_um": round_metric(f64_from_i64(placement.radius) / units_per_um),
        "step_um": round_metric(f64_from_i64(placement.step) / units_per_um),
        "rotations_deg": placement.rotations_deg,
        "max_candidates": placement.max_candidates,
        "max_rounds": placement.max_rounds,
        "max_movable_pins": placement.max_movable_pins,
        "via_penalty_um": PLACEMENT_VIA_PENALTY_UM,
        "evaluation": placement.evaluation.as_str(),
        "time_budget_ms": placement.time_budget_ms,
    })
}

fn pose_json(pose: Pose, front: bool, units_per_um: f64) -> Value {
    let units = positive_units(units_per_um);
    let kicad_rotation = if front {
        pose.rotation
    } else {
        180.0 - pose.rotation
    };
    json!({
        "x_mm": round_coordinate(f64_from_i64(pose.x) / units / 1000.0),
        "y_mm": round_coordinate(-f64_from_i64(pose.y) / units / 1000.0),
        "rotation_deg": round_coordinate(normalize_rotation(kicad_rotation)),
    })
}

fn units_per_micrometer(board: &Board) -> f64 {
    positive_units(board.resolution.units_per_micrometer())
}

fn positive_units(value: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        1.0
    }
}

fn wirelength_mm(units: i64, units_per_um: f64) -> f64 {
    f64_from_i64(units) / positive_units(units_per_um) / 1000.0
}

fn distance_um(dx: i64, dy: i64, units_per_um: f64) -> f64 {
    let dx = f64_from_i64(dx);
    let dy = f64_from_i64(dy);
    (dx * dx + dy * dy).sqrt() / positive_units(units_per_um)
}

#[expect(
    clippy::cast_precision_loss,
    reason = "board coordinates and path lengths are small enough for human-readable reports"
)]
fn f64_from_i64(value: i64) -> f64 {
    value as f64
}

fn normalize_rotation(value: f64) -> f64 {
    value.rem_euclid(360.0)
}

fn rotation_equivalent(first: f64, second: f64) -> bool {
    let difference = (first - second).rem_euclid(360.0);
    difference < 1.0e-7 || (360.0 - difference) < 1.0e-7
}

fn normalize_rotations(values: &[f64]) -> Vec<f64> {
    let mut result = Vec::new();
    for value in values {
        let normalized = normalize_rotation(*value);
        if normalized < 1.0e-7 || (360.0 - normalized) < 1.0e-7 {
            continue;
        }
        if !result
            .iter()
            .any(|existing: &f64| rotation_equivalent(*existing, normalized))
        {
            result.push(normalized);
        }
    }
    result.sort_by(f64::total_cmp);
    result
}

fn clean_references(values: &[String]) -> Vec<String> {
    let mut result = Vec::new();
    for value in values {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !result.iter().any(|entry: &String| entry == trimmed) {
            result.push(trimmed.to_string());
        }
    }
    result
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "board-unit coordinates are small positive values rounded to integers"
)]
fn round_positive_units(value: f64) -> i64 {
    if !value.is_finite() || value <= 0.0 {
        1
    } else {
        (value.round() as i64).max(1)
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "placement distances in board units or micrometres fit in signed integers"
)]
fn round_i64(value: f64) -> i64 {
    if value.is_finite() {
        value.round() as i64
    } else {
        i64::MAX
    }
}

fn round_metric(value: f64) -> f64 {
    (value * 10_000.0).round() / 10_000.0
}

fn profile_number_delta(baseline: &Value, candidate: &Value, pointer: &str) -> f64 {
    let baseline_value = baseline
        .pointer(pointer)
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let candidate_value = candidate
        .pointer(pointer)
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    round_metric(candidate_value - baseline_value)
}

fn profile_transition(baseline: &Value, candidate: &Value, pointer: &str) -> Value {
    json!({
        "from": baseline.pointer(pointer).and_then(Value::as_str),
        "to": candidate.pointer(pointer).and_then(Value::as_str),
    })
}

/// Per-trial `BoardProfile` deltas (candidate minus baseline) for the placement
/// report. Numeric fields are signed deltas; tier/escape risk are from/to
/// transitions. The full baseline profile is the report's `baseline_profile`.
fn static_profile_delta(baseline: &Value, candidate: &Value) -> Value {
    json!({
        "connections": profile_number_delta(baseline, candidate, "/connectivity/connections"),
        "airwire_hpwl_mm": profile_number_delta(baseline, candidate, "/airwire/hpwl_total_mm"),
        "airwire_mst_mm": profile_number_delta(baseline, candidate, "/airwire/mst_total_mm"),
        "estimated_foreign_crossings": profile_number_delta(
            baseline,
            candidate,
            "/crossings/estimated_foreign_crossings",
        ),
        "peak_pins_in_10mm_window": profile_number_delta(
            baseline,
            candidate,
            "/density/peak_pins_in_10mm_window",
        ),
        "layout_score_percent": profile_number_delta(
            baseline,
            candidate,
            "/layout_score/percent",
        ),
        "risk_tier": profile_transition(baseline, candidate, "/risk/tier"),
        "escape_risk": profile_transition(baseline, candidate, "/escape/risk"),
    })
}

fn round_coordinate(value: f64) -> f64 {
    (value * 1_000_000.0).round() / 1_000_000.0
}

/// Writes a copy of the source DSN with moved placements applied.
///
/// # Errors
///
/// Returns a human-readable error when the source cannot be read or parsed or
/// when a moved component cannot be located in the placement block.
pub fn write_adjusted_dsn(
    original: &Board,
    adjusted: &Board,
    source: &Path,
    destination: &Path,
) -> Result<(), String> {
    let text = fs::read_to_string(source)
        .map_err(|error| format!("cannot read {}: {error}", source.display()))?;
    let moved = moved_poses(original, adjusted);
    if moved.is_empty() {
        return write_bytes_atomic(destination, text.as_bytes());
    }
    let patched = patch_dsn_placements(&text, original, &moved)?;
    write_bytes_atomic(destination, patched.as_bytes())
}

/// Writes a copy of the source `.kicad_pcb` with moved footprint positions
/// and rotations applied.
///
/// # Errors
///
/// Returns a human-readable error when the source cannot be read or parsed or
/// when a moved component cannot be located in the footprint list.
pub fn write_adjusted_pcb(
    original: &Board,
    adjusted: &Board,
    source: &Path,
    destination: &Path,
) -> Result<(), String> {
    let text = fs::read_to_string(source)
        .map_err(|error| format!("cannot read {}: {error}", source.display()))?;
    let moved = moved_poses(original, adjusted);
    if moved.is_empty() {
        return write_bytes_atomic(destination, text.as_bytes());
    }
    let patched = patch_kicad_footprints(&text, original, &moved)?;
    write_bytes_atomic(destination, patched.as_bytes())
}

fn moved_poses(original: &Board, adjusted: &Board) -> BTreeMap<String, (Place, Pose)> {
    let original_places = places_by_ref(original);
    let adjusted_places = places_by_ref(adjusted);
    let mut moved = BTreeMap::new();
    for (reference, current) in adjusted_places {
        let Some(before) = original_places.get(&reference) else {
            continue;
        };
        if !Pose::from_place(&current).equivalent(Pose::from_place(before)) {
            moved.insert(reference, (before.clone(), Pose::from_place(&current)));
        }
    }
    moved
}

#[derive(Debug, Clone)]
struct PatchAtom {
    start: usize,
    end: usize,
    text_start: usize,
    text_end: usize,
}

#[derive(Debug, Clone)]
enum PatchNode {
    Atom(PatchAtom),
    List { children: Vec<PatchNode> },
}

impl PatchNode {
    fn head<'a>(&'a self, text: &'a str) -> Option<&'a str> {
        match self {
            Self::List { children, .. } => {
                children.first().and_then(|child| atom_text(text, child))
            }
            Self::Atom(_) => None,
        }
    }

    fn atoms(&self) -> Vec<&PatchAtom> {
        match self {
            Self::List { children, .. } => children
                .iter()
                .filter_map(|child| match child {
                    Self::Atom(atom) => Some(atom),
                    Self::List { .. } => None,
                })
                .collect(),
            Self::Atom(_) => Vec::new(),
        }
    }

    fn lists(&self) -> Vec<&Self> {
        match self {
            Self::List { children, .. } => children
                .iter()
                .filter(|child| matches!(child, Self::List { .. }))
                .collect(),
            Self::Atom(_) => Vec::new(),
        }
    }
}

fn atom_text<'a>(text: &'a str, node: &PatchNode) -> Option<&'a str> {
    match node {
        PatchNode::Atom(atom) => text.get(atom.text_start..atom.text_end),
        PatchNode::List { .. } => None,
    }
}

fn dsn_quote_character(text: &str) -> u8 {
    if let Some(index) = text.find("string_quote") {
        let rest = text.get(index + "string_quote".len()..).unwrap_or_default();
        let trimmed = rest.trim_start();
        if let Some(byte) = trimmed.as_bytes().first()
            && (*byte == b'"' || *byte == b'\'')
        {
            return *byte;
        }
    }
    b'"'
}

fn sanitize_dsn_quote_setting(text: &str) -> String {
    let Some(index) = text.find("string_quote") else {
        return text.to_string();
    };
    let rest = text.get(index + "string_quote".len()..).unwrap_or_default();
    let offset = rest.len() - rest.trim_start().len();
    let value_start = index + "string_quote".len() + offset;
    let mut result = text.to_string();
    if let Some(character) = result.get(value_start..=value_start)
        && (character == "\"" || character == "'")
    {
        result.replace_range(value_start..=value_start, "_");
    }
    result
}

fn scan_sexpr(text: &str, quote: u8) -> Result<Vec<PatchNode>, String> {
    let bytes = text.as_bytes();
    let mut position = 0_usize;
    let mut nodes = Vec::new();
    while position < bytes.len() {
        skip_sexpr_whitespace(bytes, &mut position);
        if position >= bytes.len() {
            break;
        }
        nodes.push(read_sexpr_node(bytes, &mut position, quote, 0)?);
    }
    Ok(nodes)
}

fn skip_sexpr_whitespace(bytes: &[u8], position: &mut usize) {
    while let Some(byte) = bytes.get(*position) {
        if byte.is_ascii_whitespace() {
            *position += 1;
        } else {
            break;
        }
    }
}

fn read_sexpr_node(
    bytes: &[u8],
    position: &mut usize,
    quote: u8,
    depth: usize,
) -> Result<PatchNode, String> {
    if depth > 512 {
        return Err("S-expression nesting is too deep".to_string());
    }
    skip_sexpr_whitespace(bytes, position);
    let Some(byte) = bytes.get(*position).copied() else {
        return Err("unexpected end of S-expression".to_string());
    };
    if byte == b'(' {
        *position += 1;
        let mut children = Vec::new();
        loop {
            skip_sexpr_whitespace(bytes, position);
            let Some(next) = bytes.get(*position).copied() else {
                return Err("unclosed S-expression list".to_string());
            };
            if next == b')' {
                *position += 1;
                return Ok(PatchNode::List { children });
            }
            children.push(read_sexpr_node(bytes, position, quote, depth + 1)?);
        }
    }
    if byte == b')' {
        return Err("unexpected ')' in S-expression".to_string());
    }
    let start = *position;
    if byte == quote {
        let mut cursor = *position + 1;
        let mut closed = false;
        while cursor < bytes.len() {
            let current = bytes[cursor];
            if current == b'\\' && cursor + 1 < bytes.len() {
                cursor += 2;
                continue;
            }
            if current == quote {
                cursor += 1;
                closed = true;
                break;
            }
            cursor += 1;
        }
        if !closed {
            return Err("unclosed quoted string in S-expression".to_string());
        }
        *position = cursor;
        return Ok(PatchNode::Atom(PatchAtom {
            start,
            end: cursor,
            text_start: start + 1,
            text_end: cursor - 1,
        }));
    }
    let mut cursor = *position;
    while cursor < bytes.len() {
        let current = bytes[cursor];
        if current.is_ascii_whitespace() || current == b'(' || current == b')' || current == quote {
            break;
        }
        cursor += 1;
    }
    if cursor == *position {
        return Err(format!("unexpected byte at offset {start}"));
    }
    *position = cursor;
    Ok(PatchNode::Atom(PatchAtom {
        start,
        end: cursor,
        text_start: start,
        text_end: cursor,
    }))
}

fn root_list(text: &str, quote: u8) -> Result<PatchNode, String> {
    let mut nodes = scan_sexpr(text, quote)?;
    if nodes.len() != 1 {
        return Err("expected one top-level S-expression".to_string());
    }
    let node = nodes
        .pop()
        .ok_or_else(|| "empty S-expression document".to_string())?;
    if !matches!(node, PatchNode::List { .. }) {
        return Err("top-level S-expression is not a list".to_string());
    }
    Ok(node)
}

fn format_dsn_number(value: f64) -> String {
    format!("{value:.6}")
}

fn format_kicad_number(value: f64) -> String {
    format!("{value:.6}")
}

fn patch_dsn_placements(
    text: &str,
    board: &Board,
    moved: &BTreeMap<String, (Place, Pose)>,
) -> Result<String, String> {
    let quote = dsn_quote_character(text);
    let sanitized = sanitize_dsn_quote_setting(text);
    let root = root_list(&sanitized, quote)?;
    let scale = f64::from(board.resolution.value.max(1));
    let mut replacements: Vec<(usize, usize, String)> = Vec::new();
    let mut found: HashSet<String> = HashSet::new();
    let mut placement_seen = false;
    for child in root.lists() {
        if child.head(&sanitized) != Some("placement") {
            continue;
        }
        placement_seen = true;
        for component in child.lists() {
            if component.head(&sanitized) != Some("component") {
                continue;
            }
            for place in component.lists() {
                if place.head(&sanitized) != Some("place") {
                    continue;
                }
                let atoms = place.atoms();
                if atoms.len() < 4 {
                    continue;
                }
                let Some(reference) = atom_text(&sanitized, &PatchNode::Atom(atoms[1].clone()))
                else {
                    continue;
                };
                let Some((original, target)) = moved.get(reference) else {
                    continue;
                };
                if !Pose::from_place(original).equivalent(*target) {
                    found.insert(reference.to_string());
                    replacements.push((
                        atoms[2].start,
                        atoms[2].end,
                        format_dsn_number(f64_from_i64(target.x) / scale),
                    ));
                    replacements.push((
                        atoms[3].start,
                        atoms[3].end,
                        format_dsn_number(f64_from_i64(target.y) / scale),
                    ));
                    if !rotation_equivalent(target.rotation, original.rotation) {
                        if let Some(rotation_atom) = atoms.get(5) {
                            replacements.push((
                                rotation_atom.start,
                                rotation_atom.end,
                                format_dsn_number(target.rotation),
                            ));
                        } else if let Some(side_atom) = atoms.get(4) {
                            replacements.push((
                                side_atom.end,
                                side_atom.end,
                                format!(" {}", format_dsn_number(target.rotation)),
                            ));
                        } else {
                            return Err(format!(
                                "cannot update rotation of component '{reference}': DSN place entry has no side atom"
                            ));
                        }
                    }
                }
            }
        }
    }
    if !placement_seen {
        return Err("DSN has no placement block".to_string());
    }
    if let Some(missing) = moved.keys().find(|reference| !found.contains(*reference)) {
        return Err(format!(
            "component '{missing}' was not found in the DSN placement block"
        ));
    }
    apply_replacements(text, replacements)
}

fn patch_kicad_footprints(
    text: &str,
    board: &Board,
    moved: &BTreeMap<String, (Place, Pose)>,
) -> Result<String, String> {
    let units = units_per_micrometer(board);
    let sanitized = sanitize_dsn_quote_setting(text);
    let root = root_list(&sanitized, b'"')?;
    let mut replacements: Vec<(usize, usize, String)> = Vec::new();
    let mut found: HashSet<String> = HashSet::new();
    for child in root.lists() {
        let Some(head) = child.head(&sanitized) else {
            continue;
        };
        if head != "footprint" && head != "module" {
            continue;
        }
        let mut reference: Option<String> = None;
        let mut at_node: Option<&PatchNode> = None;
        for field in child.lists() {
            match field.head(&sanitized) {
                Some("property") => {
                    let atoms = field.atoms();
                    if atoms.len() >= 3
                        && atom_text(&sanitized, &PatchNode::Atom(atoms[1].clone()))
                            == Some("Reference")
                        && let Some(value) =
                            atom_text(&sanitized, &PatchNode::Atom(atoms[2].clone()))
                    {
                        reference = Some(value.to_string());
                    }
                }
                Some("fp_text") => {
                    let atoms = field.atoms();
                    if reference.is_none()
                        && atoms.len() >= 3
                        && atom_text(&sanitized, &PatchNode::Atom(atoms[1].clone()))
                            == Some("reference")
                        && let Some(value) =
                            atom_text(&sanitized, &PatchNode::Atom(atoms[2].clone()))
                    {
                        reference = Some(value.to_string());
                    }
                }
                Some("at") => at_node = Some(field),
                _ => {}
            }
        }
        let Some(reference) = reference else {
            continue;
        };
        let Some((original, target)) = moved.get(&reference) else {
            continue;
        };
        let Some(at) = at_node else {
            return Err(format!(
                "component '{reference}' has no placement position in the KiCad PCB"
            ));
        };
        let atoms = at.atoms();
        if atoms.len() < 3 {
            return Err(format!(
                "component '{reference}' has an incomplete KiCad placement position"
            ));
        }
        found.insert(reference.clone());
        replacements.push((
            atoms[1].start,
            atoms[1].end,
            format_kicad_number(f64_from_i64(target.x) / units / 1000.0),
        ));
        replacements.push((
            atoms[2].start,
            atoms[2].end,
            format_kicad_number(-f64_from_i64(target.y) / units / 1000.0),
        ));
        if !rotation_equivalent(target.rotation, original.rotation) {
            let kicad_rotation = if original.front {
                target.rotation
            } else {
                180.0 - target.rotation
            };
            let rotation = normalize_rotation(kicad_rotation);
            if let Some(rotation_atom) = atoms.get(3) {
                replacements.push((
                    rotation_atom.start,
                    rotation_atom.end,
                    format_kicad_number(rotation),
                ));
            } else {
                replacements.push((
                    atoms[2].end,
                    atoms[2].end,
                    format!(" {}", format_kicad_number(rotation)),
                ));
            }
        }
    }
    if let Some(missing) = moved.keys().find(|reference| !found.contains(*reference)) {
        return Err(format!(
            "component '{missing}' was not found in the KiCad PCB footprints"
        ));
    }
    apply_replacements(text, replacements)
}

fn apply_replacements(
    text: &str,
    mut replacements: Vec<(usize, usize, String)>,
) -> Result<String, String> {
    replacements.sort_by_key(|(start, end, _)| (*start, *end));
    let mut previous_end = 0_usize;
    for (start, end, _) in &replacements {
        if *start < previous_end {
            return Err("overlapping placement patches".to_string());
        }
        if *end < *start || *end > text.len() {
            return Err("placement patch offset is out of range".to_string());
        }
        if !text.is_char_boundary(*start) || !text.is_char_boundary(*end) {
            return Err("placement patch offset is not a character boundary".to_string());
        }
        previous_end = *end;
    }
    let mut result = text.to_string();
    for (start, end, value) in replacements.into_iter().rev() {
        result.replace_range(start..end, &value);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::RouteConfig;
    use crate::geom::{Point, Shape};
    use crate::model::{
        ClearanceMatrix, ComponentPlacement, Layer, Net, NetClass, Pad, PinKey, Resolution, Unit,
    };

    fn simple_board() -> Board {
        let mut board = Board {
            name: "placement-test".to_string(),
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
                Point::new(200_000, 0),
                Point::new(200_000, 100_000),
                Point::new(0, 100_000),
            ]],
            pads: Vec::new(),
            nets: vec![Net {
                name: "N1".to_string(),
                class: 0,
                pins: vec![
                    PinKey {
                        component: "P1".to_string(),
                        pin: "1".to_string(),
                    },
                    PinKey {
                        component: "P2".to_string(),
                        pin: "1".to_string(),
                    },
                ],
                fromto: Vec::new(),
            }],
            classes: vec![NetClass {
                name: "Default".to_string(),
                width: 2_000,
                clearance: 2_000,
                nets: vec![0],
                explicit_clearance: true,
                use_via: None,
                via_drill: None,
            }],
            clearance_matrix: crate::model::ClearanceMatrix::default(),
            vias: Vec::new(),
            keepouts: Vec::new(),
            planes: Vec::new(),
            traces: Vec::new(),
            placed_vias: Vec::new(),
            pad_local_clearances: HashMap::new(),
            components: Vec::new(),
            default_width: 2_000,
            default_clearance: 2_000,
        };
        let pad = |reference: &str, x: i64| Pad {
            net: Some(0),
            pin: PinKey {
                component: reference.to_string(),
                pin: "1".to_string(),
            },
            layer: 0,
            is_smd: true,
            shape: Shape::Circle {
                center: Point::new(x, 50_000),
                radius: 5_000,
            },
        };
        board.pads.push(pad("P1", 20_000));
        board.pads.push(pad("P2", 140_000));
        board.components = vec![
            ComponentPlacement {
                image: "Pad".to_string(),
                places: vec![Place {
                    reference: "P1".to_string(),
                    x: 20_000,
                    y: 50_000,
                    front: true,
                    rotation: 0.0,
                    fixed: false,
                }],
            },
            ComponentPlacement {
                image: "Pad".to_string(),
                places: vec![Place {
                    reference: "P2".to_string(),
                    x: 140_000,
                    y: 50_000,
                    front: true,
                    rotation: 0.0,
                    fixed: false,
                }],
            },
        ];
        board
    }

    fn placement_options(radius_um: f64, step_um: f64) -> PlacementOptions {
        PlacementConfig {
            enabled: true,
            radius_um,
            step_um,
            max_candidates: 8,
            max_rounds: 2,
            ..PlacementConfig::default()
        }
        .to_options(&simple_board())
    }

    #[test]
    fn default_config_is_disabled() {
        let config = PlacementConfig::default();
        assert!(!config.enabled);
        assert_eq!(config.radius_um, DEFAULT_PLACEMENT_RADIUS_UM);
        assert_eq!(config.step_um, DEFAULT_PLACEMENT_STEP_UM);
        assert_eq!(config.evaluation, PlacementEvaluation::Quick);
    }

    #[test]
    fn config_rejects_invalid_values() {
        let invalid_radius = PlacementConfig {
            radius_um: 0.0,
            ..PlacementConfig::default()
        };
        assert!(invalid_radius.validate().is_err());
        let invalid_step = PlacementConfig {
            radius_um: 100.0,
            step_um: 200.0,
            ..PlacementConfig::default()
        };
        assert!(invalid_step.validate().is_err());
        let invalid_candidates = PlacementConfig {
            max_candidates: 0,
            ..PlacementConfig::default()
        };
        assert!(invalid_candidates.validate().is_err());
        let invalid_rounds = PlacementConfig {
            max_rounds: 0,
            ..PlacementConfig::default()
        };
        assert!(invalid_rounds.validate().is_err());
    }

    #[test]
    fn rotations_are_normalized_and_deduplicated() {
        let rotations = normalize_rotations(&[0.0, 90.0, -90.0, 360.0, 180.0, 450.0]);
        assert_eq!(rotations, vec![90.0, 180.0, 270.0]);
    }

    #[test]
    fn candidate_targets_stay_within_radius() {
        let options = placement_options(200.0, 100.0);
        let original = Pose {
            x: 10_000,
            y: 10_000,
            rotation: 0.0,
        };
        let targets = candidate_targets(original, original, &options);
        assert!(!targets.is_empty());
        for target in targets {
            let dx = target.x - original.x;
            let dy = target.y - original.y;
            assert!(dx * dx + dy * dy <= 2_000 * 2_000);
        }
    }

    #[test]
    fn applying_a_pose_moves_component_pads() -> Result<(), String> {
        let mut board = simple_board();
        apply_component_pose(
            &mut board,
            "P1",
            Pose {
                x: 30_000,
                y: 40_000,
                rotation: 0.0,
            },
        )?;
        let pad = board
            .pads
            .iter()
            .find(|pad| pad.pin.component == "P1")
            .ok_or_else(|| "missing P1 pad".to_string())?;
        assert_eq!(pad.shape.report_center(), Point::new(30_000, 40_000));
        let place = places_by_ref(&board)
            .get("P1")
            .cloned()
            .ok_or_else(|| "missing P1 place".to_string())?;
        assert_eq!(place.x, 30_000);
        assert_eq!(place.y, 40_000);
        assert_eq!(place.rotation, 0.0);
        Ok(())
    }

    #[test]
    fn illegal_overlap_is_rejected() {
        let board = simple_board();
        let options = placement_options(200.0, 100.0);
        let original = places_by_ref(&board);
        let current = original.get("P1").map_or(
            Pose {
                x: 0,
                y: 0,
                rotation: 0.0,
            },
            Pose::from_place,
        );
        let pad_indices = vec![0_usize];
        let target = Pose {
            x: 130_000,
            y: 50_000,
            rotation: 0.0,
        };
        assert!(!is_legal_move(
            &board,
            "P1",
            current,
            target,
            &pad_indices,
            options.radius
        ));
    }

    #[test]
    fn search_moves_a_movable_component_towards_shorter_wire() -> Result<(), String> {
        let board = simple_board();
        let config = RouteConfig {
            placement: PlacementConfig {
                enabled: true,
                radius_um: 200.0,
                step_um: 100.0,
                max_candidates: 8,
                max_rounds: 1,
                ..PlacementConfig::default()
            },
            ..RouteConfig::default()
        };
        let options = config.to_router_options(&board);
        let placement = config.placement.to_options(&board);
        let outcome = search_and_route(&board, &options, &placement, &RouteControl::unlimited());
        let report = outcome
            .report
            .as_ref()
            .ok_or_else(|| "missing placement report".to_string())?;
        assert_eq!(
            report
                .value()
                .get("selected_placement")
                .and_then(Value::as_str),
            Some("adjusted")
        );
        let moved = report
            .value()
            .get("moved_components")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        assert_eq!(moved, 1);
        let placement = places_by_ref(&outcome.board);
        let p1 = placement
            .get("P1")
            .ok_or_else(|| "missing P1".to_string())?;
        let p2 = placement
            .get("P2")
            .ok_or_else(|| "missing P2".to_string())?;
        assert!(p1.x > 20_000 || p2.x < 140_000);
        Ok(())
    }

    #[test]
    fn fixed_component_is_not_moved() -> Result<(), String> {
        let board = simple_board();
        let config = RouteConfig {
            placement: PlacementConfig {
                enabled: true,
                fixed_components: vec!["P2".to_string()],
                radius_um: 200.0,
                step_um: 100.0,
                max_candidates: 8,
                max_rounds: 1,
                ..PlacementConfig::default()
            },
            ..RouteConfig::default()
        };
        let options = config.to_router_options(&board);
        let placement = config.placement.to_options(&board);
        let outcome = search_and_route(&board, &options, &placement, &RouteControl::unlimited());
        let report = outcome
            .report
            .as_ref()
            .ok_or_else(|| "missing placement report".to_string())?;
        let p2 = places_by_ref(&outcome.board)
            .get("P2")
            .cloned()
            .ok_or_else(|| "missing P2".to_string())?;
        assert_eq!(p2.x, 140_000);
        assert!(report.value().get("fixed_components").is_some());
        Ok(())
    }

    #[test]
    fn dsn_patch_updates_only_moved_placement() -> Result<(), String> {
        let text = r#"(pcb "test"
  (parser (string_quote "))
  (resolution um 10)
  (placement
    (component Pad
      (place P1 2000.000000 5000.000000 front 0.000000 (PN "A"))
      (place P2 14000.000000 5000.000000 front 0.000000 (PN "B") (lock_type position))
    )
  )
)"#;
        let mut adjusted = simple_board();
        apply_component_pose(
            &mut adjusted,
            "P1",
            Pose {
                x: 30_000,
                y: 40_000,
                rotation: 0.0,
            },
        )?;
        let moved = moved_poses(&simple_board(), &adjusted);
        let patched = patch_dsn_placements(text, &simple_board(), &moved)?;
        assert!(patched.contains("(place P1 3000.000000 4000.000000 front 0.000000 (PN \"A\"))"));
        assert!(patched.contains(
            "(place P2 14000.000000 5000.000000 front 0.000000 (PN \"B\") (lock_type position))"
        ));
        assert!(patched.contains(r#"(string_quote ")"#));
        Ok(())
    }

    #[test]
    fn kicad_patch_updates_footprint_and_back_side_rotation() -> Result<(), String> {
        let text = r#"(kicad_pcb (version 20240108)
  (footprint "Pad"
    (layer "F.Cu")
    (at 2 -5)
    (property "Reference" "P1" (at 0 0 0) (layer "F.SilkS"))
  )
  (footprint "Pad"
    (layer "B.Cu")
    (at 14 -5)
    (property "Reference" "P2" (at 0 0 0) (layer "B.SilkS"))
  )
)"#;
        let mut original = simple_board();
        apply_component_pose(
            &mut original,
            "P2",
            Pose {
                x: 140_000,
                y: 50_000,
                rotation: 180.0,
            },
        )?;
        // Add the back-side placement to the board model.
        if let Some(place) = original
            .components
            .iter_mut()
            .flat_map(|component| component.places.iter_mut())
            .find(|place| place.reference == "P2")
        {
            place.front = false;
            place.rotation = 180.0;
            place.y = 50_000;
        }
        let mut adjusted = original.clone();
        apply_component_pose(
            &mut adjusted,
            "P1",
            Pose {
                x: 30_000,
                y: 40_000,
                rotation: 0.0,
            },
        )?;
        // Back-side rotation 0 in DSN means 180 degrees in KiCad.
        apply_component_pose(
            &mut adjusted,
            "P2",
            Pose {
                x: 150_000,
                y: 60_000,
                rotation: 0.0,
            },
        )?;
        let moved = moved_poses(&original, &adjusted);
        let patched = patch_kicad_footprints(text, &original, &moved)?;
        assert!(patched.contains("(at 3.000000 -4.000000)"));
        assert!(patched.contains("(at 15.000000 -6.000000 180.000000)"));
        Ok(())
    }

    #[test]
    fn fixed_kicad_footprint_is_imported_as_locked() -> Result<(), String> {
        let text = r#"(kicad_pcb (version 20240108)
  (footprint "Pad" (locked yes) (layer "F.Cu") (at 2 5)
    (property "Reference" "P1" (at 0 0 0) (layer "F.SilkS")))
  (footprint "Pad" (layer "F.Cu") (at 14 5)
    (property "Reference" "P2" (at 0 0 0) (layer "F.SilkS")))
)"#;
        let mut board = simple_board();
        crate::kicad::apply_kicad_pcb(&mut board, text)?;
        let places = places_by_ref(&board);
        assert!(places.get("P1").is_some_and(|place| place.fixed));
        assert!(places.get("P2").is_some_and(|place| !place.fixed));
        Ok(())
    }

    fn board_with_large_component() -> Board {
        let mut board = simple_board();
        board.pads.push(Pad {
            net: None,
            pin: PinKey {
                component: "P2".to_string(),
                pin: "2".to_string(),
            },
            layer: 0,
            is_smd: true,
            shape: Shape::Circle {
                center: Point::new(140_000, 60_000),
                radius: 5_000,
            },
        });
        board
    }

    #[test]
    fn full_evaluation_uses_complete_candidate_routes() -> Result<(), String> {
        let board = simple_board();
        let config = RouteConfig {
            placement: PlacementConfig {
                enabled: true,
                evaluation: PlacementEvaluation::Full,
                radius_um: 200.0,
                step_um: 100.0,
                max_candidates: 4,
                max_rounds: 1,
                ..PlacementConfig::default()
            },
            ..RouteConfig::default()
        };
        let options = config.to_router_options(&board);
        let placement = config.placement.to_options(&board);
        let outcome = search_and_route(&board, &options, &placement, &RouteControl::unlimited());
        let report = outcome
            .report
            .as_ref()
            .ok_or_else(|| "missing placement report".to_string())?;
        assert_eq!(
            report.value().get("evaluation").and_then(Value::as_str),
            Some("full")
        );
        assert_eq!(
            report
                .value()
                .get("selected_placement")
                .and_then(Value::as_str),
            Some("adjusted")
        );
        assert_eq!(
            report
                .value()
                .get("moved_components")
                .and_then(Value::as_array)
                .map_or(0, Vec::len),
            1
        );
        assert!(
            report
                .value()
                .pointer("/trials/0/probe/drc_violations")
                .and_then(Value::as_u64)
                .is_some()
        );
        Ok(())
    }

    #[test]
    fn automatic_mode_protects_large_components() -> Result<(), String> {
        let board = board_with_large_component();
        let config = RouteConfig {
            placement: PlacementConfig {
                enabled: true,
                max_movable_pins: 1,
                radius_um: 200.0,
                step_um: 100.0,
                max_candidates: 8,
                max_rounds: 1,
                ..PlacementConfig::default()
            },
            ..RouteConfig::default()
        };
        let options = config.to_router_options(&board);
        let placement = config.placement.to_options(&board);
        let outcome = search_and_route(&board, &options, &placement, &RouteControl::unlimited());
        let report = outcome
            .report
            .as_ref()
            .ok_or_else(|| "missing placement report".to_string())?;
        let skipped = report
            .value()
            .get("skipped_components")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing skipped_components".to_string())?;
        assert!(skipped.iter().any(|entry| {
            entry.get("reference").and_then(Value::as_str) == Some("P2")
                && entry.get("reason").and_then(Value::as_str) == Some("large_part")
        }));
        let moved = report
            .value()
            .get("moved_components")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing moved_components".to_string())?;
        assert_eq!(moved.len(), 1);
        assert_eq!(
            moved[0].get("reference").and_then(Value::as_str),
            Some("P1")
        );
        Ok(())
    }

    #[test]
    fn movable_allowlist_overrides_large_part_guard() -> Result<(), String> {
        let board = board_with_large_component();
        let config = RouteConfig {
            placement: PlacementConfig {
                enabled: true,
                movable_components: vec!["P2".to_string()],
                max_movable_pins: 1,
                radius_um: 200.0,
                step_um: 100.0,
                max_candidates: 8,
                max_rounds: 1,
                ..PlacementConfig::default()
            },
            ..RouteConfig::default()
        };
        let options = config.to_router_options(&board);
        let placement = config.placement.to_options(&board);
        let outcome = search_and_route(&board, &options, &placement, &RouteControl::unlimited());
        let report = outcome
            .report
            .as_ref()
            .ok_or_else(|| "missing placement report".to_string())?;
        let moved = report
            .value()
            .get("moved_components")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing moved_components".to_string())?;
        assert_ne!(moved.len(), 0);
        assert!(
            moved
                .iter()
                .all(|entry| { entry.get("reference").and_then(Value::as_str) == Some("P2") })
        );
        let fixed = report
            .value()
            .get("fixed_components")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing fixed_components".to_string())?;
        assert!(!fixed.iter().any(|entry| entry.as_str() == Some("P1")));
        Ok(())
    }

    #[test]
    fn pad_pair_clearance_uses_net_class_floor_over_smd_exception() {
        let mut board = simple_board();
        let mut matrix = ClearanceMatrix::new(2_000);
        let smd = matrix.ensure_class("smd");
        let default = matrix.ensure_class("default");
        matrix.set(smd, smd, 500);
        matrix.set(default, default, 2_000);
        matrix.set(smd, default, 2_000);
        board.clearance_matrix = matrix;
        board.pads[1].net = None;
        let required = pad_pair_clearance(&board, &board.pads[0], &board.pads[1]);
        assert_eq!(required, 2_000);
    }

    #[test]
    fn probe_options_disable_gcell_for_quick_evaluation() {
        let options = RouterOptions {
            gcell: crate::gcell::GcellOptions {
                enabled: true,
                ..crate::gcell::GcellOptions::default()
            },
            ..RouterOptions::default()
        };
        let quick = probe_options(&options, PlacementEvaluation::Quick);
        assert!(!quick.gcell.enabled);
        let full = probe_options(&options, PlacementEvaluation::Full);
        assert!(full.gcell.enabled);
    }
}
