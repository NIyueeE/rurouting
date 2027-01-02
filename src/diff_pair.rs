//! Explicit differential-pair metadata, partner coupling guidance and length
//! equalization.
//!
//! Pair membership never comes from net names. A caller supplies a
//! `rurouting-diff-pairs/1` JSON document (`--diff_pairs` or MCP
//! `diff_pairs`/`diff_pairs_file`) with pair groups `{a, b, gap?, width?,
//! target_skew?}`; `a` is the leader routed first and `b` the follower that
//! receives a soft distance-band guide derived from the leader's routed copper.
//!
//! The router keeps the ordinary exact clearance map as the hard legality
//! gate. Pair metadata adds:
//!
//! * a pair trace width (must not exceed either net's class width or fall below
//!   the board default width, so the obstacle map stays conservative);
//! * a declared gap that must not exceed the pairwise class clearance (the map
//!   then enforces it as a hard minimum) and is verified by an exact post-route
//!   geometric gap check;
//! * leader-first connection ordering plus a soft distance-band coupling guide;
//! * a final meander post-pass on the shorter net with exact DRC, 45-degree and
//!   board-edge checks, followed by length/skew/gap/coupling reporting.
//!
//! Coupled dual-net negotiation and arbitrary multi-pin pairs are out of scope:
//! each net is still routed by the ordinary single-net A* with a soft partner
//! guide, and the meander post-pass adds length only to the shorter net.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use crate::drc;
use crate::geom::{Point, Shape, point_in_polygon, polygon_edges};
use crate::model::{Board, ClearanceItem, Trace, Via};
use crate::router::AngleRestriction;

/// Schema identifier for the explicit differential-pair metadata document.
pub const DIFF_PAIRS_SCHEMA: &str = "rurouting-diff-pairs/1";
/// Weight (step-cost units per deviated grid cell) of the follower coupling guide.
pub const DIFF_PAIR_GUIDE_WEIGHT: u32 = 4;
/// Tolerance in board units accepted as "equal" for a zero target skew.
const ZERO_SKEW_TOLERANCE: i64 = 1;

/// User-facing enable mode shared by pair routing and length equalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiffPairMode {
    /// Enable only when explicit pair metadata declares at least one pair.
    #[default]
    Auto,
    /// Require explicit pair metadata and enable; an absent or empty document
    /// is a validation error.
    On,
    /// Disable this pair stage even when metadata is present.
    Off,
}

impl DiffPairMode {
    /// Parses `auto`, `on` or `off`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "on" => Some(Self::On),
            "off" => Some(Self::Off),
            _ => None,
        }
    }

    /// Lowercase name used in JSON output and diagnostics.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::On => "on",
            Self::Off => "off",
        }
    }
}

/// One differential-pair group from the metadata document, in micrometres.
#[derive(Debug, Clone, PartialEq)]
pub struct DiffPairSpec {
    /// Optional group name; defaults to `a/b`.
    pub name: Option<String>,
    /// Leader net name (routed first).
    pub a: String,
    /// Follower net name (coupled to the leader).
    pub b: String,
    /// Declared edge-to-edge pair gap in micrometres, when present.
    pub gap: Option<f64>,
    /// Declared pair trace width in micrometres, when present.
    pub width: Option<f64>,
    /// Allowed absolute length skew in micrometres, when present.
    pub target_skew: Option<f64>,
}

impl DiffPairSpec {
    /// Canonical JSON object preserving the declared values.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut object = Map::new();
        if let Some(name) = &self.name {
            object.insert("name".to_string(), json!(name));
        }
        object.insert("a".to_string(), json!(self.a));
        object.insert("b".to_string(), json!(self.b));
        if let Some(gap) = self.gap {
            object.insert("gap".to_string(), json!(gap));
        }
        if let Some(width) = self.width {
            object.insert("width".to_string(), json!(width));
        }
        if let Some(skew) = self.target_skew {
            object.insert("target_skew".to_string(), json!(skew));
        }
        Value::Object(object)
    }

    /// Display name of the group.
    #[must_use]
    pub fn display_name(&self) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| format!("{}/{}", self.a, self.b))
    }
}

/// Parsed `rurouting-diff-pairs/1` metadata document.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DiffPairs {
    /// Schema identifier when a document was supplied.
    pub schema: Option<String>,
    /// Declared pair groups in document order.
    pub pairs: Vec<DiffPairSpec>,
}

impl DiffPairs {
    /// Parses metadata JSON text.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error for invalid JSON, an unsupported schema,
    /// malformed or unknown fields, a duplicate net, or a non-positive or
    /// non-finite numeric value.
    pub fn parse_str(text: &str, source: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(text)
            .map_err(|error| format!("{source} is not valid JSON: {error}"))?;
        Self::parse_value(&value, source)
    }

    /// Parses an already-decoded metadata object.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error for a missing or unsupported schema,
    /// malformed or unknown fields, a duplicate net, or a non-positive or
    /// non-finite numeric value.
    pub fn parse_value(value: &Value, source: &str) -> Result<Self, String> {
        let object = value
            .as_object()
            .ok_or_else(|| format!("{source} must be a JSON object"))?;
        for key in object.keys() {
            if !matches!(key.as_str(), "schema" | "pairs") {
                return Err(format!("{source}: unknown field '{key}'"));
            }
        }
        let schema = object
            .get("schema")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{source} is missing a string 'schema'"))?;
        if schema != DIFF_PAIRS_SCHEMA {
            return Err(format!(
                "{source} has unsupported schema {schema:?}; expected {DIFF_PAIRS_SCHEMA:?}"
            ));
        }
        let entries = object
            .get("pairs")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("{source} is missing an array 'pairs'"))?;
        if entries.is_empty() {
            return Err(format!("{source}: 'pairs' must declare at least one pair"));
        }
        let mut pairs = Vec::with_capacity(entries.len());
        let mut seen_nets = std::collections::BTreeSet::new();
        for (index, entry) in entries.iter().enumerate() {
            let context = format!("{source}: pairs[{index}]");
            let pair = parse_pair(entry, &context)?;
            for net in [&pair.a, &pair.b] {
                if !seen_nets.insert(net.clone()) {
                    return Err(format!(
                        "{context}: net '{net}' appears in more than one pair group"
                    ));
                }
            }
            pairs.push(pair);
        }
        Ok(Self {
            schema: Some(schema.to_string()),
            pairs,
        })
    }

    /// Returns true when a metadata document was supplied.
    #[must_use]
    pub fn is_declared(&self) -> bool {
        self.schema.is_some()
    }

    /// Canonical JSON object for option echoes and diagnostics.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "schema": self.schema,
            "pairs": self.pairs.iter().map(DiffPairSpec::to_json).collect::<Vec<_>>(),
        })
    }
}

fn parse_pair(value: &Value, context: &str) -> Result<DiffPairSpec, String> {
    let object = value
        .as_object()
        .ok_or_else(|| format!("{context} must be an object"))?;
    for key in object.keys() {
        if !matches!(
            key.as_str(),
            "name" | "a" | "b" | "gap" | "width" | "target_skew"
        ) {
            return Err(format!("{context}: unknown field '{key}'"));
        }
    }
    let a = object
        .get("a")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| format!("{context} is missing a non-empty string 'a'"))?;
    let b = object
        .get("b")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| format!("{context} is missing a non-empty string 'b'"))?;
    if a == b {
        return Err(format!("{context}: 'a' and 'b' must be different nets"));
    }
    let name = match object.get("name") {
        None => None,
        Some(Value::String(text)) if !text.trim().is_empty() => Some(text.trim().to_string()),
        Some(_) => return Err(format!("{context}: 'name' must be a non-empty string")),
    };
    let gap = optional_number(object, "gap", context, true)?;
    let width = optional_number(object, "width", context, false)?;
    let target_skew = optional_number(object, "target_skew", context, true)?;
    Ok(DiffPairSpec {
        name,
        a: a.to_string(),
        b: b.to_string(),
        gap,
        width,
        target_skew,
    })
}

fn optional_number(
    object: &Map<String, Value>,
    key: &str,
    context: &str,
    allow_zero: bool,
) -> Result<Option<f64>, String> {
    let Some(value) = object.get(key) else {
        return Ok(None);
    };
    let number = value
        .as_f64()
        .ok_or_else(|| format!("{context}: '{key}' must be a number"))?;
    if !number.is_finite() || number < 0.0 || (!allow_zero && number == 0.0) {
        let bound = if allow_zero {
            "non-negative"
        } else {
            "positive"
        };
        return Err(format!(
            "{context}: '{key}' must be a finite {bound} number in micrometres"
        ));
    }
    Ok(Some(number))
}

/// Role of a net inside a resolved pair group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairRole {
    /// `a`: routed before the follower and used to derive the coupling guide.
    Leader,
    /// `b`: routed after the leader with the soft distance-band guide.
    Follower,
}

/// One pair group resolved to board indices and board units.
#[derive(Debug, Clone)]
pub struct ResolvedPair {
    /// Display name.
    pub name: String,
    /// Leader net index.
    pub a: usize,
    /// Follower net index.
    pub b: usize,
    /// Leader net name.
    pub a_name: String,
    /// Follower net name.
    pub b_name: String,
    /// Declared pair trace width in board units, when present.
    pub width: Option<i64>,
    /// Effective leader trace width (pair width or class width).
    pub width_a: i64,
    /// Effective follower trace width (pair width or class width).
    pub width_b: i64,
    /// Declared gap in board units, when present.
    pub declared_gap: Option<i64>,
    /// Pairwise class clearance in board units.
    pub class_gap: i64,
    /// Effective minimum edge-to-edge gap: the larger of declared gap and
    /// pairwise class clearance.
    pub gap: i64,
    /// Target centre-to-centre spacing of the coupling guide.
    pub pitch: i64,
    /// Allowed absolute length skew in board units (0 = as close as possible).
    pub target_skew: i64,
}

/// Resolved pair plan for one route.
#[derive(Debug, Clone, Default)]
pub struct ResolvedDiffPairs {
    /// Pair-aware routing is active.
    pub routing_enabled: bool,
    /// Length equalization is active.
    pub meander_enabled: bool,
    /// Resolved groups in document order.
    pub pairs: Vec<ResolvedPair>,
    /// Net index to (pair index, role).
    by_net: HashMap<usize, (usize, PairRole)>,
}

impl ResolvedDiffPairs {
    /// Pair group and role for a net, when the net belongs to a pair.
    #[must_use]
    pub fn membership(&self, net: usize) -> Option<(usize, PairRole)> {
        self.by_net.get(&net).copied()
    }

    /// Pair trace width for a net, when the pair declares one.
    #[must_use]
    pub fn width_for_net(&self, net: usize) -> Option<i64> {
        self.membership(net)
            .and_then(|(index, _)| self.pairs.get(index).and_then(|pair| pair.width))
    }

    /// True when the plan can change routing or equalization.
    #[must_use]
    pub fn is_active(&self) -> bool {
        !self.pairs.is_empty() && (self.routing_enabled || self.meander_enabled)
    }
}

/// Resolves metadata against a board and validates widths and gaps.
///
/// # Errors
///
/// Returns a human-readable error when an `on` mode has no metadata, a net is
/// missing, a net appears in more than one group, a declared width exceeds a
/// net class width or is below the board default width, or a declared gap
/// exceeds the pairwise class clearance (which the exact map would not enforce).
#[expect(
    clippy::too_many_lines,
    reason = "board resolution validates every declared pair field in one deterministic pass"
)]
pub fn resolve(
    board: &Board,
    metadata: &DiffPairs,
    routing: DiffPairMode,
    meander: DiffPairMode,
) -> Result<ResolvedDiffPairs, String> {
    let declared = metadata.is_declared() && !metadata.pairs.is_empty();
    if !declared {
        if routing == DiffPairMode::On {
            return Err(
                "diff_pair_routing=on requires explicit diff-pair metadata (--diff_pairs or diff_pairs_file)"
                    .to_string(),
            );
        }
        if meander == DiffPairMode::On {
            return Err(
                "diff_pair_meander=on requires explicit diff-pair metadata (--diff_pairs or diff_pairs_file)"
                    .to_string(),
            );
        }
        return Ok(ResolvedDiffPairs::default());
    }
    let routing_enabled = routing != DiffPairMode::Off;
    let meander_enabled = meander != DiffPairMode::Off;
    if !routing_enabled && !meander_enabled {
        return Ok(ResolvedDiffPairs::default());
    }
    let units_per_um = board.resolution.units_per_micrometer();
    if !units_per_um.is_finite() || units_per_um <= 0.0 {
        return Err("board resolution is not usable for diff-pair metadata".to_string());
    }
    let names: HashMap<&str, usize> = board
        .nets
        .iter()
        .enumerate()
        .map(|(index, net)| (net.name.as_str(), index))
        .collect();
    let mut pairs = Vec::with_capacity(metadata.pairs.len());
    let mut by_net = HashMap::new();
    for spec in &metadata.pairs {
        let context = format!("diff pair '{}'", spec.display_name());
        let a = *names
            .get(spec.a.as_str())
            .ok_or_else(|| format!("{context}: net '{}' is not in the design", spec.a))?;
        let b = *names
            .get(spec.b.as_str())
            .ok_or_else(|| format!("{context}: net '{}' is not in the design", spec.b))?;
        if a == b {
            return Err(format!("{context}: leader and follower are the same net"));
        }
        if by_net.contains_key(&a) || by_net.contains_key(&b) {
            return Err(format!(
                "{context}: a net already belongs to another pair group"
            ));
        }
        let class_a = board.nets[a].class;
        let class_b = board.nets[b].class;
        let class_width_a = board.class_width(class_a).max(1);
        let class_width_b = board.class_width(class_b).max(1);
        let class_gap = board
            .clearance_between(ClearanceItem::Trace(class_a), ClearanceItem::Trace(class_b))
            .max(0);
        let width = match spec.width {
            Some(value) => {
                let width = micrometres_to_units(value, units_per_um);
                if width <= 0 {
                    return Err(format!(
                        "{context}: width must round to at least one board unit"
                    ));
                }
                if width > class_width_a.min(class_width_b) {
                    return Err(format!(
                        "{context}: width {:.3} um exceeds the net class width ({:.3} um / {:.3} um); widen the class or lower the pair width",
                        value,
                        to_um(class_width_a, units_per_um),
                        to_um(class_width_b, units_per_um),
                    ));
                }
                if board.default_width > 0 && width < board.default_width {
                    return Err(format!(
                        "{context}: width {:.3} um is below the board default width {:.3} um",
                        value,
                        to_um(board.default_width, units_per_um),
                    ));
                }
                Some(width)
            }
            None => None,
        };
        let width_a = width.unwrap_or(class_width_a);
        let width_b = width.unwrap_or(class_width_b);
        let declared_gap = spec
            .gap
            .map(|value| micrometres_to_units(value, units_per_um));
        if let Some(gap) = declared_gap
            && gap > class_gap
        {
            return Err(format!(
                "{context}: declared gap {:.3} um exceeds the pairwise class clearance {:.3} um; the exact map only enforces the class clearance, so raise the clearance or lower the gap",
                spec.gap.unwrap_or(0.0),
                to_um(class_gap, units_per_um),
            ));
        }
        let gap = declared_gap.map_or(class_gap, |declared| declared.max(class_gap));
        let pitch = (width_a.saturating_add(width_b)) / 2 + gap;
        let target_skew = spec
            .target_skew
            .map_or(0, |value| micrometres_to_units(value, units_per_um));
        let index = pairs.len();
        by_net.insert(a, (index, PairRole::Leader));
        by_net.insert(b, (index, PairRole::Follower));
        pairs.push(ResolvedPair {
            name: spec.display_name(),
            a,
            b,
            a_name: spec.a.clone(),
            b_name: spec.b.clone(),
            width,
            width_a,
            width_b,
            declared_gap,
            class_gap,
            gap,
            pitch,
            target_skew,
        });
    }
    Ok(ResolvedDiffPairs {
        routing_enabled,
        meander_enabled,
        pairs,
        by_net,
    })
}

fn micrometres_to_units(value: f64, units_per_um: f64) -> i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "mirrors engine rounding of finite micrometre options"
    )]
    let rounded = (value * units_per_um).round() as i64;
    rounded.max(0)
}

/// Result of one meander attempt for a pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeanderStatus {
    /// Equalization is disabled by policy.
    Disabled,
    /// Initial skew was already within the target.
    AlreadyWithinTarget,
    /// A legal meander brought the skew within the target.
    Equalized,
    /// A legal meander reduced skew but could not reach the target.
    BestEffort,
    /// No legal meander geometry was found or space was insufficient.
    Infeasible,
    /// One or both nets have no routed copper.
    MissingCopper,
}

impl MeanderStatus {
    /// Lowercase name used in JSON reports.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::AlreadyWithinTarget => "already_within_target",
            Self::Equalized => "equalized",
            Self::BestEffort => "best_effort",
            Self::Infeasible => "infeasible",
            Self::MissingCopper => "missing_copper",
        }
    }
}

/// Geometric and meander metrics for one resolved pair.
#[derive(Debug, Clone)]
pub struct PairReport {
    /// Display name.
    pub name: String,
    /// Leader net name.
    pub a: String,
    /// Follower net name.
    pub b: String,
    /// Declared trace width in micrometres, when present.
    pub width_um: Option<f64>,
    /// Declared gap in micrometres, when present.
    pub declared_gap_um: Option<f64>,
    /// Pairwise class clearance in micrometres.
    pub class_clearance_um: f64,
    /// Effective minimum gap in micrometres.
    pub gap_um: f64,
    /// Target coupling centre spacing in micrometres.
    pub pitch_um: f64,
    /// Allowed absolute skew in micrometres.
    pub target_skew_um: f64,
    /// Routed copper length of the leader in micrometres.
    pub length_a_um: f64,
    /// Routed copper length of the follower in micrometres.
    pub length_b_um: f64,
    /// Absolute skew before equalization in micrometres.
    pub skew_before_um: f64,
    /// Absolute skew after equalization in micrometres.
    pub skew_after_um: f64,
    /// True when the final skew meets the target (1 board unit tolerance for 0).
    pub skew_ok: bool,
    /// Smallest same-layer edge-to-edge gap found, when the pair shares a layer.
    pub min_gap_um: Option<f64>,
    /// True when the exact post-route gap meets the effective minimum gap.
    pub gap_ok: bool,
    /// Fraction of pair copper length running within a band of the target pitch.
    pub coupling_ratio: f64,
    /// Meander post-pass status.
    pub meander_status: MeanderStatus,
    /// Meander bumps inserted.
    pub meander_bumps: usize,
    /// Copper length added by the meander in micrometres.
    pub meander_added_um: f64,
    /// Meander geometry candidates rejected by clearance/edge/space checks.
    pub meander_rejected: usize,
}

impl PairReport {
    /// Canonical JSON object for routing output and diagnostics.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "a": self.a,
            "b": self.b,
            "width_um": self.width_um,
            "declared_gap_um": self.declared_gap_um,
            "class_clearance_um": self.class_clearance_um,
            "gap_um": self.gap_um,
            "pitch_um": self.pitch_um,
            "target_skew_um": self.target_skew_um,
            "length_a_um": self.length_a_um,
            "length_b_um": self.length_b_um,
            "skew_before_um": self.skew_before_um,
            "skew_after_um": self.skew_after_um,
            "skew_ok": self.skew_ok,
            "min_gap_um": self.min_gap_um,
            "gap_ok": self.gap_ok,
            "coupling_ratio": self.coupling_ratio,
            "meander_status": self.meander_status.as_str(),
            "meander_bumps": self.meander_bumps,
            "meander_added_um": self.meander_added_um,
            "meander_rejected": self.meander_rejected,
        })
    }
}

/// Full diff-pair stage report for one route.
#[derive(Debug, Clone, Default)]
pub struct DiffPairReport {
    /// Effective routing mode name.
    pub routing_mode: String,
    /// Effective meander mode name.
    pub meander_mode: String,
    /// Whether explicit metadata was declared.
    pub declared: bool,
    /// Error text when metadata could not be resolved for this board.
    pub error: Option<String>,
    /// Per-pair reports in document order.
    pub pairs: Vec<PairReport>,
}

impl DiffPairReport {
    /// Canonical JSON object for routing output and diagnostics.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "routing_mode": self.routing_mode,
            "meander_mode": self.meander_mode,
            "declared": self.declared,
            "error": self.error,
            "pairs": self.pairs.iter().map(PairReport::to_json).collect::<Vec<_>>(),
        })
    }
}

/// Length of a polyline in board units.
#[must_use]
pub fn polyline_length(points: &[Point]) -> f64 {
    points
        .windows(2)
        .map(|pair| {
            let dx = f64_from_i64(pair[1].x - pair[0].x);
            let dy = f64_from_i64(pair[1].y - pair[0].y);
            (dx * dx + dy * dy).sqrt()
        })
        .sum()
}

/// Total routed copper length of one net across fixed and routed traces.
///
/// A trace endpoint that sits inside a same-net pad is extended to that pad's
/// centre for the length computation (without changing geometry): two pair
/// nets can legitimately enter their pads through different pad cells, and
/// measuring copper only would report that cell-choice difference as skew even
/// though both pads are conductors. Vias and intermediate layer segments are
/// not extended.
#[must_use]
pub fn net_length(board: &Board, traces: &[Trace], net: usize) -> f64 {
    let mut total = 0.0;
    for trace in board
        .traces
        .iter()
        .chain(traces.iter())
        .filter(|trace| trace.net == net)
    {
        total += polyline_length(&trace.points);
        for endpoint in [trace.points.first(), trace.points.last()]
            .into_iter()
            .flatten()
        {
            if let Some(center) = pad_center_under(board, net, trace.layer, *endpoint) {
                total += point_distance(*endpoint, center);
            }
        }
    }
    total
}

/// Returns the centre of the nearest same-net pad on `layer` that contains
/// `point` (with one trace-width tolerance), when one exists.
fn pad_center_under(board: &Board, net: usize, layer: usize, point: Point) -> Option<Point> {
    let mut best: Option<(i128, Point)> = None;
    for pad in &board.pads {
        if pad.net != Some(net) || pad.layer != layer {
            continue;
        }
        let tolerance = 1_000;
        if !pad.shape.contains_inflated(point, tolerance) {
            continue;
        }
        let center = pad.shape.report_center();
        let distance = point.distance_sq(center);
        if best.is_none_or(|(current, _)| distance < current) {
            best = Some((distance, center));
        }
    }
    best.map(|(_, center)| center)
}

/// Metrics describing gap and coupling of a routed pair.
#[derive(Debug, Clone, Copy, Default)]
pub struct GapMetrics {
    /// Smallest same-layer edge-to-edge gap in board units.
    pub min_gap: Option<f64>,
    /// Fraction of pair copper length running within the coupling band.
    pub coupling_ratio: f64,
}

/// Computes the exact same-layer minimum gap and the coupling ratio for a pair.
#[must_use]
pub fn pair_metrics(board: &Board, traces: &[Trace], pair: &ResolvedPair) -> GapMetrics {
    let segments = |net: usize| -> Vec<(usize, Point, Point)> {
        let mut result = Vec::new();
        for trace in board
            .traces
            .iter()
            .chain(traces.iter())
            .filter(|trace| trace.net == net)
        {
            for window in trace.points.windows(2) {
                if window[0] != window[1] {
                    result.push((trace.layer, window[0], window[1]));
                }
            }
        }
        result
    };
    let a_segments = segments(pair.a);
    let b_segments = segments(pair.b);
    let mut min_gap: Option<f64> = None;
    for (layer_a, a0, a1) in &a_segments {
        for (layer_b, b0, b1) in &b_segments {
            if layer_a != layer_b {
                continue;
            }
            let distance = segment_distance(*a0, *a1, *b0, *b1);
            let edge_gap = distance - f64_from_i64(pair.width_a.saturating_add(pair.width_b)) / 2.0;
            min_gap = Some(min_gap.map_or(edge_gap, |current: f64| current.min(edge_gap)));
        }
    }
    let band = f64_from_i64(pair.pitch.max(1)) * 2.0;
    let coupled_length = |own: &[(usize, Point, Point)], other: &[(usize, Point, Point)]| -> f64 {
        let mut total = 0.0;
        for (layer, start, end) in own {
            let length = point_distance(*start, *end);
            if length <= 0.0 {
                continue;
            }
            let samples = usize_from_f64((length / band.max(1.0)).ceil()).max(2);
            let mut hits = 0_usize;
            for sample in 0..samples {
                let t = (f64_from_usize(sample) + 0.5) / f64_from_usize(samples);
                let point = Point::new(
                    start.x + i64_from_f64(f64_from_i64(end.x - start.x) * t),
                    start.y + i64_from_f64(f64_from_i64(end.y - start.y) * t),
                );
                let near = other.iter().any(|(other_layer, b0, b1)| {
                    other_layer == layer && point_segment_distance(point, *b0, *b1) <= band
                });
                if near {
                    hits += 1;
                }
            }
            total += length * (f64_from_usize(hits) / f64_from_usize(samples));
        }
        total
    };
    let total_a: f64 = a_segments
        .iter()
        .map(|(_, start, end)| point_distance(*start, *end))
        .sum();
    let total_b: f64 = b_segments
        .iter()
        .map(|(_, start, end)| point_distance(*start, *end))
        .sum();
    let coupled_a = coupled_length(&a_segments, &b_segments);
    let coupled_b = coupled_length(&b_segments, &a_segments);
    let coupling_ratio = if total_a + total_b > 0.0 {
        ((coupled_a + coupled_b) / (total_a + total_b)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    GapMetrics {
        min_gap,
        coupling_ratio,
    }
}

/// Shortest distance between two line segments in board units.
fn segment_distance(a0: Point, a1: Point, b0: Point, b1: Point) -> f64 {
    // Segment intersection yields zero distance; otherwise the minimum is
    // attained at one of the four endpoint-to-segment distances.
    if crate::geom::segments_intersect(a0, a1, b0, b1) {
        return 0.0;
    }
    point_segment_distance(a0, b0, b1)
        .min(point_segment_distance(a1, b0, b1))
        .min(point_segment_distance(b0, a0, a1))
        .min(point_segment_distance(b1, a0, a1))
}

fn point_segment_distance(point: Point, start: Point, end: Point) -> f64 {
    let dx = f64_from_i64(end.x - start.x);
    let dy = f64_from_i64(end.y - start.y);
    let length_sq = dx * dx + dy * dy;
    if length_sq <= 0.0 {
        let px = f64_from_i64(point.x - start.x);
        let py = f64_from_i64(point.y - start.y);
        return (px * px + py * py).sqrt();
    }
    let px = f64_from_i64(point.x - start.x);
    let py = f64_from_i64(point.y - start.y);
    let t = ((px * dx + py * dy) / length_sq).clamp(0.0, 1.0);
    let qx = px - dx * t;
    let qy = py - dy * t;
    (qx * qx + qy * qy).sqrt()
}

/// Parameters for the length-equalization post-pass.
#[derive(Debug, Clone, Copy)]
pub struct MeanderContext {
    /// Copper-to-board-edge clearance in board units (0 disables the edge check).
    pub copper_to_edge: i64,
    /// Active board trace-angle policy.
    pub angle_restriction: AngleRestriction,
    /// Grid pitch in board units, used to size bumps and margins.
    pub grid_pitch: i64,
}

/// Equalizes the shorter net of a pair with legal 45-degree meanders.
///
/// The pass mutates `traces` in place (replacing one trace of the shorter net
/// with a meandered polyline) and returns the post-pass metrics. Every
/// candidate segment is checked with the exact clearance engine
/// ([`drc::shape_is_clear`]) and the board-edge rule before it is accepted;
/// rejected candidates are counted, not silently ignored.
pub fn equalize_pair(
    board: &Board,
    traces: &mut [Trace],
    vias: &[Via],
    pair: &ResolvedPair,
    context: &MeanderContext,
    enabled: bool,
) -> PairReport {
    let units_per_um = board.resolution.units_per_micrometer();
    let length_a = net_length(board, traces, pair.a);
    let length_b = net_length(board, traces, pair.b);
    let initial_skew = (length_a - length_b).abs();
    let metrics_before = pair_metrics(board, traces, pair);
    let mut report = PairReport {
        name: pair.name.clone(),
        a: pair.a_name.clone(),
        b: pair.b_name.clone(),
        width_um: pair.width.map(|width| to_um(width, units_per_um)),
        declared_gap_um: pair.declared_gap.map(|gap| to_um(gap, units_per_um)),
        class_clearance_um: to_um(pair.class_gap, units_per_um),
        gap_um: to_um(pair.gap, units_per_um),
        pitch_um: to_um(pair.pitch, units_per_um),
        target_skew_um: to_um(pair.target_skew, units_per_um),
        length_a_um: to_um_f64(length_a, units_per_um),
        length_b_um: to_um_f64(length_b, units_per_um),
        skew_before_um: to_um_f64(initial_skew, units_per_um),
        skew_after_um: to_um_f64(initial_skew, units_per_um),
        skew_ok: false,
        min_gap_um: metrics_before
            .min_gap
            .map(|gap| to_um_f64(gap, units_per_um)),
        gap_ok: false,
        coupling_ratio: metrics_before.coupling_ratio,
        meander_status: MeanderStatus::Disabled,
        meander_bumps: 0,
        meander_added_um: 0.0,
        meander_rejected: 0,
    };
    let finalize = |report: &mut PairReport, metrics: GapMetrics| {
        report.min_gap_um = metrics.min_gap.map(|gap| to_um_f64(gap, units_per_um));
        report.coupling_ratio = metrics.coupling_ratio;
        report.gap_ok = metrics
            .min_gap
            .is_none_or(|gap| gap + 1.0 >= f64_from_i64(pair.gap));
        let tolerance = if pair.target_skew == 0 {
            f64_from_i64(ZERO_SKEW_TOLERANCE)
        } else {
            f64_from_i64(pair.target_skew)
        };
        let skew_after = (report.length_a_um - report.length_b_um).abs() * units_per_um;
        report.skew_ok = skew_after <= tolerance + 1e-6;
    };
    if !enabled {
        finalize(&mut report, metrics_before);
        return report;
    }
    if length_a <= 0.0 || length_b <= 0.0 {
        report.meander_status = MeanderStatus::MissingCopper;
        finalize(&mut report, metrics_before);
        return report;
    }
    let tolerance = if pair.target_skew == 0 {
        f64_from_i64(ZERO_SKEW_TOLERANCE)
    } else {
        f64_from_i64(pair.target_skew)
    };
    if initial_skew <= tolerance {
        report.meander_status = MeanderStatus::AlreadyWithinTarget;
        finalize(&mut report, metrics_before);
        return report;
    }
    let (short_net, delta) = if length_a < length_b {
        (pair.a, length_b - length_a)
    } else {
        (pair.b, length_a - length_b)
    };
    let Some(plan) = find_meander(board, traces, vias, short_net, delta, tolerance, context) else {
        report.meander_status = MeanderStatus::Infeasible;
        finalize(&mut report, metrics_before);
        return report;
    };
    report.meander_rejected = plan.rejected;
    let trace = &mut traces[plan.trace_index];
    trace.points = plan.points;
    report.meander_bumps = plan.bumps;
    report.meander_added_um = to_um_f64(plan.added, units_per_um);
    let after_a = net_length(board, traces, pair.a);
    let after_b = net_length(board, traces, pair.b);
    let final_skew = (after_a - after_b).abs();
    report.length_a_um = to_um_f64(after_a, units_per_um);
    report.length_b_um = to_um_f64(after_b, units_per_um);
    report.skew_after_um = to_um_f64(final_skew, units_per_um);
    report.meander_status = if final_skew <= tolerance {
        MeanderStatus::Equalized
    } else {
        MeanderStatus::BestEffort
    };
    let metrics_after = pair_metrics(board, traces, pair);
    finalize(&mut report, metrics_after);
    report
}

fn to_um(value: i64, units_per_um: f64) -> f64 {
    f64_from_i64(value) / units_per_um
}

fn to_um_f64(value: f64, units_per_um: f64) -> f64 {
    value / units_per_um
}

struct MeanderPlan {
    trace_index: usize,
    points: Vec<Point>,
    added: f64,
    bumps: usize,
    rejected: usize,
}

/// Maximum number of meander geometry candidates the exact DRC may evaluate.
const MAX_MEANDER_CANDIDATES: usize = 240;

#[expect(
    clippy::too_many_lines,
    reason = "meander search keeps candidate ordering, fit limits and exact checks in one pass"
)]
fn find_meander(
    board: &Board,
    traces: &[Trace],
    vias: &[Via],
    short_net: usize,
    delta: f64,
    tolerance: f64,
    context: &MeanderContext,
) -> Option<MeanderPlan> {
    if delta <= 0.0 {
        return None;
    }
    let pitch = context.grid_pitch.max(1);
    let angle = context.angle_restriction;
    let mut rejected = 0_usize;
    let mut attempted = 0_usize;
    // Candidate traces of the shorter net, longest first, deterministic order.
    let mut trace_order: Vec<(usize, f64)> = traces
        .iter()
        .enumerate()
        .filter(|(_, trace)| trace.net == short_net && trace.points.len() >= 2)
        .map(|(index, trace)| (index, polyline_length(&trace.points)))
        .collect();
    trace_order.sort_by(|(first_index, first_len), (second_index, second_len)| {
        second_len
            .partial_cmp(first_len)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| first_index.cmp(second_index))
    });
    trace_order.truncate(4);
    let mut best: Option<(f64, MeanderPlan)> = None;
    'traces: for (trace_index, _) in trace_order {
        let trace = &traces[trace_index];
        let mut segment_order: Vec<(usize, f64)> = trace
            .points
            .windows(2)
            .enumerate()
            .filter_map(|(index, window)| {
                let (dx, dy) = segment_axis(window[0], window[1]);
                let allowed = match angle {
                    AngleRestriction::NinetyDegree => dx == 0 || dy == 0,
                    AngleRestriction::FortyFiveDegree | AngleRestriction::AnyAngle => {
                        dx == 0 || dy == 0 || dx.abs() == dy.abs()
                    }
                };
                let length = point_distance(window[0], window[1]);
                (allowed && length > 0.0).then_some((index, length))
            })
            .collect();
        segment_order.sort_by(|(first_index, first_len), (second_index, second_len)| {
            second_len
                .partial_cmp(first_len)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| first_index.cmp(second_index))
        });
        segment_order.truncate(6);
        for (segment_index, segment_length) in segment_order {
            let start = trace.points[segment_index];
            let end = trace.points[segment_index + 1];
            let (dx, dy) = segment_axis(start, end);
            let diagonal = dx != 0 && dy != 0;
            // Small amplitude first (compact footprint); widen only when needed.
            let base_amplitude = (pitch * 2).max(trace.width).max(1);
            for step in 0..=12_i64 {
                let amplitude = base_amplitude + step * pitch.max(1);
                let lateral = if diagonal {
                    f64_from_i64(amplitude) / std::f64::consts::SQRT_2
                } else {
                    f64_from_i64(amplitude)
                };
                if 2.0 * lateral + f64_from_i64(pitch) > segment_length {
                    break;
                }
                let flat = (amplitude).max(pitch * 2);
                for side in [1_i64, -1_i64] {
                    let extra = match (diagonal, angle == AngleRestriction::NinetyDegree) {
                        (true, _) => f64_from_i64(amplitude) * (2.0 - std::f64::consts::SQRT_2),
                        (false, true) => f64_from_i64(amplitude) * 2.0,
                        (false, false) => {
                            f64_from_i64(amplitude) * 2.0 * (std::f64::consts::SQRT_2 - 1.0)
                        }
                    };
                    if extra <= 0.0 {
                        continue;
                    }
                    let base_count = i64_from_f64((delta / extra).round().max(1.0));
                    for count_delta in [-1_i64, 0, 1] {
                        let count = base_count + count_delta;
                        if count < 1 {
                            continue;
                        }
                        if attempted >= MAX_MEANDER_CANDIDATES {
                            break 'traces;
                        }
                        let Some(plan) = build_plan(
                            board,
                            traces,
                            vias,
                            trace_index,
                            segment_index,
                            start,
                            end,
                            (dx, dy),
                            amplitude,
                            flat,
                            side,
                            angle,
                            pitch,
                            count,
                            short_net,
                            context,
                            &mut rejected,
                            &mut attempted,
                        ) else {
                            continue;
                        };
                        let residual = (delta - plan.added).abs();
                        let better = best.as_ref().is_none_or(|(best_residual, best_plan)| {
                            (residual, plan.points.len()) < (*best_residual, best_plan.points.len())
                        });
                        if better {
                            best = Some((residual, plan));
                        }
                        if residual <= tolerance && best.is_some() {
                            // A compact legal candidate already meets the target.
                            break 'traces;
                        }
                    }
                }
            }
        }
    }
    best.map(|(_, mut plan)| {
        plan.rejected = rejected;
        plan
    })
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "one meander candidate must be built and checked against the exact board rules"
)]
fn build_plan(
    board: &Board,
    traces: &[Trace],
    vias: &[Via],
    trace_index: usize,
    segment_index: usize,
    start: Point,
    end: Point,
    direction: (i64, i64),
    amplitude: i64,
    flat: i64,
    side: i64,
    angle: AngleRestriction,
    pitch: i64,
    count: i64,
    net: usize,
    context: &MeanderContext,
    rejected: &mut usize,
    attempted: &mut usize,
) -> Option<MeanderPlan> {
    let (ux, uy) = direction;
    let trace = &traces[trace_index];
    let segment_length = point_distance(start, end);
    let diagonal = ux != 0 && uy != 0;
    let axis_legs = angle == AngleRestriction::NinetyDegree;
    let (extra, footprint_along) = match (diagonal, axis_legs) {
        (true, _) => (
            f64_from_i64(amplitude) * (2.0 - std::f64::consts::SQRT_2),
            f64_from_i64(amplitude + flat) * std::f64::consts::SQRT_2,
        ),
        (false, true) => (
            f64_from_i64(amplitude) * 2.0,
            f64_from_i64(2 * amplitude + flat),
        ),
        (false, false) => (
            f64_from_i64(amplitude) * 2.0 * (std::f64::consts::SQRT_2 - 1.0),
            f64_from_i64(2 * amplitude + flat),
        ),
    };
    if extra <= 0.0 {
        return None;
    }
    let gap = (pitch * 2).max(trace.width).max(1);
    let margin = pitch.max(trace.width).max(1);
    let total = f64_from_i64(margin) * 2.0
        + f64_from_i64(count) * footprint_along
        + f64_from_i64(count - 1) * f64_from_i64(gap);
    if total > segment_length {
        return None;
    }
    let (dx, dy) = (end.x - start.x, end.y - start.y);
    let project = |distance: f64| -> Point {
        let t = distance / segment_length;
        Point::new(
            start.x + i64_from_f64(f64_from_i64(dx) * t),
            start.y + i64_from_f64(f64_from_i64(dy) * t),
        )
    };
    let mut points =
        Vec::with_capacity(trace.points.len() + usize::try_from(count).unwrap_or(1) * 4);
    points.extend_from_slice(&trace.points[..=segment_index]);
    let mut cursor = f64_from_i64(margin);
    for bump in 0..count {
        let base_start = project(cursor);
        let (out, parallel, back) = if diagonal {
            if side > 0 {
                (
                    (ux * amplitude, 0),
                    (ux * flat, uy * flat),
                    (0, uy * amplitude),
                )
            } else {
                (
                    (0, uy * amplitude),
                    (ux * flat, uy * flat),
                    (ux * amplitude, 0),
                )
            }
        } else if axis_legs {
            let (perp_x, perp_y) = (-uy, ux);
            (
                (perp_x * side * amplitude, perp_y * side * amplitude),
                (ux * flat, uy * flat),
                (-perp_x * side * amplitude, -perp_y * side * amplitude),
            )
        } else if ux != 0 {
            (
                (ux * amplitude, side * amplitude),
                (ux * flat, uy * flat),
                (ux * amplitude, -side * amplitude),
            )
        } else {
            (
                (side * amplitude, uy * amplitude),
                (ux * flat, uy * flat),
                (-side * amplitude, uy * amplitude),
            )
        };
        let p1 = Point::new(base_start.x + out.0, base_start.y + out.1);
        let p2 = Point::new(p1.x + parallel.0, p1.y + parallel.1);
        let p3 = Point::new(p2.x + back.0, p2.y + back.1);
        points.push(base_start);
        points.push(p1);
        points.push(p2);
        points.push(p3);
        cursor += footprint_along;
        if bump + 1 < count {
            cursor += f64_from_i64(gap);
        }
    }
    points.extend_from_slice(&trace.points[segment_index + 1..]);
    let mut deduped: Vec<Point> = Vec::with_capacity(points.len());
    for point in points {
        if deduped.last().copied() != Some(point) {
            deduped.push(point);
        }
    }
    let candidate = Trace {
        net,
        layer: trace.layer,
        width: trace.width,
        points: deduped.clone(),
        protected: trace.protected,
    };
    *attempted += 1;
    if !trace_is_legal(board, traces, vias, trace_index, &candidate, context) {
        *rejected += 1;
        return None;
    }
    let added = polyline_length(&candidate.points) - polyline_length(&trace.points);
    Some(MeanderPlan {
        trace_index,
        points: deduped,
        added,
        bumps: usize::try_from(count).unwrap_or(0),
        rejected: 0,
    })
}

fn point_distance(start: Point, end: Point) -> f64 {
    let dx = f64_from_i64(end.x - start.x);
    let dy = f64_from_i64(end.y - start.y);
    (dx * dx + dy * dy).sqrt()
}

fn trace_is_legal(
    board: &Board,
    traces: &[Trace],
    vias: &[Via],
    original_index: usize,
    candidate: &Trace,
    context: &MeanderContext,
) -> bool {
    if candidate.points.len() < 2 {
        return false;
    }
    // New vertices must stay inside the board outline and keep edge clearance.
    for point in &candidate.points {
        if !board.outlines.is_empty()
            && !board
                .outlines
                .iter()
                .any(|outline| point_in_polygon(*point, outline))
        {
            return false;
        }
    }
    // The candidate replaces its original trace; check each segment against the
    // exact clearance engine, ignoring the old copy of the same net.
    let others: Vec<Trace> = traces
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != original_index)
        .map(|(_, trace)| trace.clone())
        .collect();
    for window in candidate.points.windows(2) {
        if window[0] == window[1] {
            continue;
        }
        let shape = Shape::Path {
            points: vec![window[0], window[1]],
            radius: candidate.width / 2,
        };
        if !drc::shape_is_clear(board, &others, vias, candidate.net, candidate.layer, &shape) {
            return false;
        }
        if !shape_keeps_edge_clearance(board, candidate.net, &shape, context.copper_to_edge) {
            return false;
        }
    }
    true
}

/// Returns true when `shape` keeps the board-edge clearance on any outline.
fn shape_keeps_edge_clearance(
    board: &Board,
    net: usize,
    shape: &Shape,
    copper_to_edge: i64,
) -> bool {
    if copper_to_edge <= 0 {
        return true;
    }
    let Some(entry) = board.nets.get(net) else {
        return false;
    };
    let required = copper_to_edge
        .max(board.clearance_between(ClearanceItem::Trace(entry.class), ClearanceItem::Boundary));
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
    true
}

fn segment_axis(start: Point, end: Point) -> (i64, i64) {
    ((end.x - start.x).signum(), (end.y - start.y).signum())
}

fn f64_from_usize(value: usize) -> f64 {
    #[expect(
        clippy::cast_precision_loss,
        reason = "sample counts are tiny and exactly representable in f64"
    )]
    let result = value as f64;
    result
}

fn usize_from_f64(value: f64) -> usize {
    if value.is_finite() && value >= 0.0 {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "callers pass non-negative finite sample counts"
        )]
        let result = value as usize;
        result
    } else {
        0
    }
}

fn f64_from_i64(value: i64) -> f64 {
    #[expect(
        clippy::cast_precision_loss,
        reason = "board coordinates fit exactly in f64 for practical boards"
    )]
    let result = value as f64;
    result
}

fn i64_from_f64(value: f64) -> i64 {
    if value.is_finite() {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "meander geometry rounds finite board-unit distances"
        )]
        let result = value.round() as i64;
        result
    } else {
        0
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ClearanceMatrix, Layer, Net, NetClass, PinKey, Resolution, Unit, ViaDef};

    fn board_with_nets(names: &[&str]) -> Board {
        let nets = names
            .iter()
            .enumerate()
            .map(|(index, name)| Net {
                name: (*name).to_string(),
                class: 0,
                pins: vec![PinKey {
                    component: "U1".to_string(),
                    pin: format!("{}", index + 1),
                }],
                fromto: Vec::new(),
            })
            .collect::<Vec<_>>();
        Board {
            name: "diff-pair-test".to_string(),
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
                Point::new(20_000, 0),
                Point::new(20_000, 12_000),
                Point::new(0, 12_000),
            ]],
            pads: Vec::new(),
            nets,
            classes: vec![NetClass {
                name: "default".to_string(),
                width: 1_000,
                clearance: 1_000,
                nets: (0..names.len()).collect(),
                explicit_clearance: true,
                use_via: None,
                via_drill: None,
            }],
            clearance_matrix: ClearanceMatrix::default(),
            vias: vec![ViaDef {
                name: "Via".to_string(),
                shapes: vec![
                    (
                        0,
                        Shape::Circle {
                            center: Point::new(0, 0),
                            radius: 1_500,
                        },
                    ),
                    (
                        1,
                        Shape::Circle {
                            center: Point::new(0, 0),
                            radius: 1_500,
                        },
                    ),
                ],
                radius: 1_500,
                drill: None,
            }],
            keepouts: Vec::new(),
            planes: Vec::new(),
            traces: Vec::new(),
            placed_vias: Vec::new(),
            components: Vec::new(),
            default_width: 1_000,
            default_clearance: 1_000,
            pad_local_clearances: std::collections::HashMap::new(),
        }
    }

    fn metadata(pair: &Value) -> Value {
        json!({"schema": DIFF_PAIRS_SCHEMA, "pairs": [pair]})
    }

    fn context() -> MeanderContext {
        MeanderContext {
            copper_to_edge: 0,
            angle_restriction: AngleRestriction::FortyFiveDegree,
            grid_pitch: 1_000,
        }
    }

    #[test]
    fn metadata_parses_and_rejects_malformed_documents() -> Result<(), String> {
        let parsed = DiffPairs::parse_value(
            &metadata(
                &json!({"name": "TX", "a": "A", "b": "B", "gap": 200, "width": 150, "target_skew": 50}),
            ),
            "test",
        )?;
        assert!(parsed.is_declared());
        assert_eq!(parsed.pairs.len(), 1);
        assert_eq!(parsed.pairs[0].display_name(), "TX");
        assert_eq!(parsed.pairs[0].gap, Some(200.0));
        assert_eq!(parsed.pairs[0].width, Some(150.0));
        assert_eq!(parsed.pairs[0].target_skew, Some(50.0));

        for bad in [
            json!({"schema": "rurouting-diff-pairs/2", "pairs": [{"a": "A", "b": "B"}]}),
            json!({"schema": DIFF_PAIRS_SCHEMA, "pairs": []}),
            json!({"schema": DIFF_PAIRS_SCHEMA, "pairs": [{"a": "A", "b": "B"}], "extra": 1}),
            json!({"schema": DIFF_PAIRS_SCHEMA, "pairs": [{"a": "A", "b": "A"}]}),
            json!({"schema": DIFF_PAIRS_SCHEMA, "pairs": [{"a": "A", "b": "B", "gap": -1}]}),
            json!({"schema": DIFF_PAIRS_SCHEMA, "pairs": [{"a": "A", "b": "B", "width": 0}]}),
            json!({"schema": DIFF_PAIRS_SCHEMA, "pairs": [{"a": "A", "b": "B", "unknown": 1}]}),
            json!({"schema": DIFF_PAIRS_SCHEMA, "pairs": [{"a": "A", "b": "B"}, {"a": "B", "b": "C"}]}),
        ] {
            assert!(
                DiffPairs::parse_value(&bad, "test").is_err(),
                "expected rejection for {bad}"
            );
        }
        Ok(())
    }

    #[test]
    fn resolve_checks_board_rules_and_modes() -> Result<(), String> {
        let board = board_with_nets(&["A", "B", "C"]);
        let good = DiffPairs::parse_value(
            &metadata(&json!({"a": "A", "b": "B", "gap": 100, "width": 100, "target_skew": 50})),
            "test",
        )?;
        let plan = resolve(&board, &good, DiffPairMode::Auto, DiffPairMode::Auto)?;
        assert!(plan.routing_enabled && plan.meander_enabled);
        assert_eq!(plan.pairs.len(), 1);
        let pair = plan.pairs.first().ok_or("missing resolved pair")?;
        assert_eq!(pair.gap, 1_000);
        assert_eq!(pair.class_gap, 1_000);
        assert_eq!(pair.pitch, 2_000);
        assert_eq!(pair.width_a, 1_000);
        assert_eq!(pair.target_skew, 500);
        assert_eq!(plan.membership(0), Some((0, PairRole::Leader)));
        assert_eq!(plan.membership(1), Some((0, PairRole::Follower)));
        assert_eq!(plan.width_for_net(0), Some(1_000));
        assert_eq!(plan.width_for_net(2), None);

        // Off modes disable both stages without inspecting pair nets.
        let off = resolve(&board, &good, DiffPairMode::Off, DiffPairMode::Off)?;
        assert!(!off.is_active());

        // On mode without metadata is an error.
        let empty = DiffPairs::default();
        for (routing, meander) in [
            (DiffPairMode::On, DiffPairMode::Auto),
            (DiffPairMode::Auto, DiffPairMode::On),
        ] {
            assert!(resolve(&board, &empty, routing, meander).is_err());
        }
        assert!(!resolve(&board, &empty, DiffPairMode::Auto, DiffPairMode::Auto)?.is_active());

        for (spec, needle) in [
            (json!({"a": "A", "b": "MISSING"}), "is not in the design"),
            (
                json!({"a": "A", "b": "B", "gap": 150}),
                "exceeds the pairwise class clearance",
            ),
            (
                json!({"a": "A", "b": "B", "width": 150}),
                "exceeds the net class width",
            ),
            (
                json!({"a": "A", "b": "B", "width": 50}),
                "below the board default width",
            ),
        ] {
            let parsed = DiffPairs::parse_value(&metadata(&spec), "test")?;
            let error = resolve(&board, &parsed, DiffPairMode::Auto, DiffPairMode::Auto)
                .err()
                .ok_or_else(|| format!("expected rejection for {spec}"))?;
            assert!(error.contains(needle), "unexpected error: {error}");
        }
        Ok(())
    }

    #[test]
    fn pair_metrics_measure_gap_and_coupling() -> Result<(), String> {
        let board = board_with_nets(&["A", "B"]);
        let parsed = DiffPairs::parse_value(
            &metadata(&json!({"a": "A", "b": "B", "gap": 100, "width": 100})),
            "test",
        )?;
        let plan = resolve(&board, &parsed, DiffPairMode::Auto, DiffPairMode::Auto)?;
        let pair = plan.pairs.first().ok_or("missing resolved pair")?;
        let trace = |net: usize, y: i64, x: i64| Trace {
            net,
            layer: 0,
            width: 1_000,
            points: vec![Point::new(2_000, y), Point::new(x, y)],
            protected: false,
        };
        // Centre distance 2000 with width 1000 each => edge gap 1000 at the
        // target pitch, fully coupled.
        let traces = vec![trace(0, 6_000, 18_000), trace(1, 8_000, 18_000)];
        let metrics = pair_metrics(&board, &traces, pair);
        let gap = metrics.min_gap.ok_or("missing same-layer gap")?;
        assert!((gap - 1_000.0).abs() < 1.0);
        assert!(metrics.coupling_ratio > 0.95);
        // Far apart: no coupling and a larger gap.
        let far = vec![trace(0, 1_000, 18_000), trace(1, 11_000, 18_000)];
        let metrics = pair_metrics(&board, &far, pair);
        let gap = metrics.min_gap.ok_or("missing same-layer gap")?;
        assert!((gap - 9_000.0).abs() < 1.0);
        assert!(metrics.coupling_ratio < 0.05);
        Ok(())
    }

    #[test]
    fn meander_equalizes_shorter_net_with_legal_geometry() -> Result<(), String> {
        let board = board_with_nets(&["A", "B"]);
        let parsed = DiffPairs::parse_value(
            &metadata(&json!({"a": "A", "b": "B", "gap": 100, "width": 100, "target_skew": 50})),
            "test",
        )?;
        let plan = resolve(&board, &parsed, DiffPairMode::Auto, DiffPairMode::Auto)?;
        let pair = plan.pairs.first().ok_or("missing resolved pair")?;
        let context = context();
        let mut traces = vec![
            Trace {
                net: 0,
                layer: 0,
                width: 1_000,
                points: vec![
                    Point::new(2_000, 9_000),
                    Point::new(18_000, 9_000),
                    Point::new(18_000, 12_312),
                ],
                protected: false,
            },
            Trace {
                net: 1,
                layer: 0,
                width: 1_000,
                points: vec![Point::new(2_000, 3_000), Point::new(18_000, 3_000)],
                protected: false,
            },
        ];
        let report = equalize_pair(&board, &mut traces, &[], pair, &context, true);
        assert_eq!(
            report.meander_status,
            MeanderStatus::Equalized,
            "report: {report:?}"
        );
        assert!(report.meander_bumps >= 1);
        assert!(report.meander_added_um > 0.0);
        assert!(report.skew_ok);
        assert!(report.skew_after_um <= 50.0 + 1e-6);
        assert!(report.gap_ok, "min gap {:?}", report.min_gap_um);
        // The meandered trace keeps only axis and 45-degree segments.
        let meandered = traces.get(1).ok_or("missing meandered trace")?;
        for window in meandered.points.windows(2) {
            let dx = window[1].x - window[0].x;
            let dy = window[1].y - window[0].y;
            assert!(dx == 0 || dy == 0 || dx.abs() == dy.abs());
        }
        // Disabled policy leaves the copper untouched and reports disabled.
        let mut disabled_traces = traces.clone();
        let disabled = equalize_pair(&board, &mut disabled_traces, &[], pair, &context, false);
        assert_eq!(disabled.meander_status, MeanderStatus::Disabled);
        assert_eq!(
            disabled_traces.get(1).map(|trace| &trace.points),
            Some(&meandered.points)
        );
        Ok(())
    }

    #[test]
    fn meander_reports_missing_copper_and_already_within_target() -> Result<(), String> {
        let board = board_with_nets(&["A", "B"]);
        let parsed = DiffPairs::parse_value(
            &metadata(&json!({"a": "A", "b": "B", "gap": 100, "width": 100, "target_skew": 50})),
            "test",
        )?;
        let plan = resolve(&board, &parsed, DiffPairMode::Auto, DiffPairMode::Auto)?;
        let pair = plan.pairs.first().ok_or("missing resolved pair")?;
        let context = context();
        let mut traces = vec![Trace {
            net: 0,
            layer: 0,
            width: 1_000,
            points: vec![Point::new(2_000, 3_000), Point::new(18_000, 3_000)],
            protected: false,
        }];
        let missing = equalize_pair(&board, &mut traces, &[], pair, &context, true);
        assert_eq!(missing.meander_status, MeanderStatus::MissingCopper);
        traces.push(Trace {
            net: 1,
            layer: 0,
            width: 1_000,
            points: vec![Point::new(2_000, 5_000), Point::new(18_000, 5_000)],
            protected: false,
        });
        let within = equalize_pair(&board, &mut traces, &[], pair, &context, true);
        assert_eq!(within.meander_status, MeanderStatus::AlreadyWithinTarget);
        assert!(within.skew_ok);
        Ok(())
    }
}
