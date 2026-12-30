//! Read-only static layout profile for agent route review.
//!
//! The profile is deterministic and read-only: it never routes, never edits the
//! design and never claims routability or infeasibility. The hard gate checks
//! board outline, net/pin/pad integrity, fixed-input DRC and via-drill DFM
//! coverage, and lists what it does not check. Risk is exposed as separate
//! dimensions and localized issues instead of one opaque score.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use crate::drc::{self, Violation};
use crate::engine::RouteConfig;
use crate::geom::{BBox, Point, Shape, point_in_polygon, polygon_edges, segments_within};
use crate::model::{Board, FixedCopperSummary, PinKey};
use crate::router::{
    ConnectionSummary, PinEscapeSummary, RouterOptions, connection_summaries, pin_escape_summary,
    planning_grid,
};

/// Schema identifier emitted in every `BoardProfile`.
pub const PROFILE_SCHEMA_VERSION: &str = "rurouting-profile/1";

/// Hard-gate checks performed by this module, in contract order.
const HARD_GATE_CHECKED: [&str; 5] = [
    "board_outline",
    "net_pin_integrity",
    "pad_layer_integrity",
    "fixed_input_drc",
    "dfm_coverage",
];

/// Static checks deliberately left to a human or another tool.
const HARD_GATE_NOT_CHECKED: [&str; 4] = [
    "plane_topology",
    "footprint_body_keepout",
    "thermal_emi",
    "manufacturing_signoff",
];

const CONNECTIVITY_NOTE: &str = "Residual connections use the router's connection model (existing copper and planes included), not naive pin-pair counts.";
const CROSSINGS_METHOD: &str = "Straight-line airwire segment intersections; a routing-pressure indicator, not a routability verdict.";
const RISK_NOTE: &str = "Static risk profile only; it is not a routability probability or an infeasibility certificate.";

/// Window side length used for the local pin-density peak.
const PEAK_WINDOW_MM: f64 = 10.0;
/// Peak pins in the density window that immediately classify as high.
const PEAK_PINS_HIGH: usize = 24;
/// Peak pins in the density window that classify as moderate.
const PEAK_PINS_MODERATE: usize = 12;
/// Pins on one component that classify local density as high.
const COMPONENT_PINS_HIGH: usize = 40;
/// Pins on one component that classify local density as moderate.
const COMPONENT_PINS_MODERATE: usize = 20;
/// Pin density (pins per 100 mm2) that classifies as high above the pin floor.
const PIN_RATE_HIGH: f64 = 25.0;
/// Pin density (pins per 100 mm2) that classifies as moderate above the pin floor.
const PIN_RATE_MODERATE: f64 = 12.0;
/// Minimum physical pins before the area-normalized rate can be high.
const PIN_RATE_MIN_PINS_HIGH: usize = 16;
/// Minimum physical pins before the area-normalized rate can be moderate.
const PIN_RATE_MIN_PINS_MODERATE: usize = 8;
/// Fine-pitch threshold in millimetres.
const FINE_PITCH_MM: f64 = 0.8;
/// High escape-risk pitch threshold for very dense parts in millimetres.
const ESCAPE_HIGH_PITCH_MM: f64 = 0.65;
/// Very fine pitch threshold in millimetres.
const ESCAPE_VERY_FINE_MM: f64 = 0.5;
/// High airwire-crossing pressure threshold (crossings per measured connection).
const CROSSINGS_HIGH_PER_CONNECTION: f64 = 2.0;
/// Moderate airwire-crossing pressure threshold (crossings per measured connection).
const CROSSINGS_MODERATE_PER_CONNECTION: f64 = 0.5;
/// Board area in mm2 that classifies board scale as high.
const SCALE_AREA_HIGH_MM2: f64 = 5_000.0;
/// Board area in mm2 that classifies board scale as moderate.
const SCALE_AREA_MODERATE_MM2: f64 = 500.0;
/// Physical pins that classify board scale as high.
const SCALE_PINS_HIGH: usize = 1_000;
/// Physical pins that classify board scale as moderate.
const SCALE_PINS_MODERATE: usize = 100;
/// Connections that classify board scale as high.
const SCALE_CONNECTIONS_HIGH: usize = 500;
/// Connections that classify board scale as moderate.
const SCALE_CONNECTIONS_MODERATE: usize = 60;
/// Layers that classify board scale as high.
const SCALE_LAYERS_HIGH: usize = 8;
/// Layers that classify board scale as moderate.
const SCALE_LAYERS_MODERATE: usize = 4;
/// Maximum number of longest-airwire entries returned.
const LONGEST_LIMIT: usize = 10;
/// Maximum number of largest components returned.
const LARGEST_COMPONENTS_LIMIT: usize = 10;
/// Maximum examples included in a hard-gate message.
const EXAMPLE_LIMIT: usize = 5;

/// Severity used by risk dimensions, escape risk and the overall tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum RiskSeverity {
    /// Low risk or pressure.
    Low,
    /// Moderate risk or pressure.
    Moderate,
    /// High risk or pressure.
    High,
}

impl RiskSeverity {
    /// Returns the lowercase value used in JSON.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Moderate => "moderate",
            Self::High => "high",
        }
    }
}

/// A hard-gate reason.
struct HardGateReason {
    code: &'static str,
    severity: &'static str,
    message: String,
}

/// A localized risk or hard-gate issue.
struct RiskIssue {
    code: &'static str,
    severity: &'static str,
    component: Option<String>,
    net: Option<String>,
    location: Option<Point>,
    message: String,
    action: &'static str,
}

/// Per-component pin and escape facts.
struct ComponentInfo {
    reference: String,
    pins: usize,
    min_pitch_mm: Option<f64>,
    center: Point,
    fine_pitch: bool,
    escape_risk: RiskSeverity,
}

/// Board outline facts.
struct OutlineInfo {
    has_outline: bool,
    valid: bool,
    area_mm2: f64,
    min_pad_to_edge_mm: Option<f64>,
}

/// Net, pin and pad integrity findings.
struct IntegrityInfo {
    dangling_pins: usize,
    dangling_nets: Vec<String>,
    dangling_details: Vec<(String, PinKey)>,
    multi_net_pins: Vec<(PinKey, Vec<String>)>,
    invalid_pad_nets: usize,
    unlisted_pad_pins: Vec<PinKey>,
    bad_layer_pads: usize,
    bad_shape_pads: usize,
    first_bad_pad: Option<PinKey>,
}

/// One connection that has measurable airwire endpoints.
struct MeasuredConnection {
    net: usize,
    net_name: String,
    class_name: String,
    from_label: String,
    to_label: String,
    from_center: Point,
    to_center: Point,
    hpwl_units: i128,
    mst_units: f64,
}

/// Density analysis result.
struct DensityInfo {
    pin_pads: usize,
    pins_per_100mm2: f64,
    connections_per_100mm2: f64,
    peak_pins: usize,
    peak_center: Option<Point>,
    peak_component: Option<String>,
    pins_per_component_max: usize,
    min_pin_pitch_mm: Option<f64>,
    min_pad_to_edge_mm: Option<f64>,
    level: RiskSeverity,
}

/// Escape analysis result.
struct EscapeInfo {
    risk: RiskSeverity,
    fine_pitch_components: Vec<EscapeComponentInfo>,
    fine_pitch_count: usize,
    high_risk_count: usize,
}

/// Fine-pitch component entry.
struct EscapeComponentInfo {
    reference: String,
    pins: usize,
    min_pitch_mm: Option<f64>,
    center: Point,
    risk: RiskSeverity,
}

/// Airwire-crossing hotspot.
struct CrossingHotspot {
    net: String,
    connections: usize,
    location: Point,
}

/// Crossing analysis result.
struct CrossingInfo {
    total: usize,
    measured: usize,
    ratio: f64,
    hotspot: Option<CrossingHotspot>,
}

/// Facts collected once from the board and shared by the profile sections.
struct BoardFacts {
    units_per_um: f64,
    physical_pins: BTreeMap<PinKey, Point>,
    components: Vec<ComponentInfo>,
    outline: OutlineInfo,
    connections: Vec<ConnectionSummary>,
    integrity: IntegrityInfo,
    measured: Vec<MeasuredConnection>,
}

impl BoardFacts {
    fn collect(board: &Board, options: &RouterOptions) -> Self {
        let units_per_um = units_per_micrometer(board);
        let physical_pins = physical_pin_points(board);
        let components = component_infos(&physical_pins, units_per_um);
        let outline = analyze_outline(board, units_per_um);
        let connections = connection_summaries(board, options);
        let integrity = analyze_integrity(board, &physical_pins);
        let measured = measured_connections(board, &connections);
        Self {
            units_per_um,
            physical_pins,
            components,
            outline,
            connections,
            integrity,
            measured,
        }
    }
}

/// Builds the read-only `rurouting-profile/1` `BoardProfile` for `board`.
///
/// The profile resolves `config` into router options first, so DRC, DFM,
/// copper-to-edge and ignored-class behavior match routing exactly.
#[must_use]
pub fn build_board_profile(
    board: &Board,
    config: &RouteConfig,
    fixed_copper: Option<&FixedCopperSummary>,
) -> Value {
    build_board_profile_with_budget(board, config, fixed_copper, None)
}

/// Builds the read-only `rurouting-profile/1` `BoardProfile` for a specific
/// finite route time budget.
///
/// `time_budget_ms` feeds the layout completion-probability estimate; `None`
/// uses the default score budget. The profile itself never routes.
#[must_use]
pub fn build_board_profile_with_budget(
    board: &Board,
    config: &RouteConfig,
    fixed_copper: Option<&FixedCopperSummary>,
    time_budget_ms: Option<u64>,
) -> Value {
    let options = config.to_router_options(board);
    build_board_profile_internal(board, &options, fixed_copper, time_budget_ms)
}

/// Builds the read-only `rurouting-profile/1` `BoardProfile` from resolved
/// [`RouterOptions`].
///
/// Callers that already hold router options (for example the placement
/// report) can use this directly; `ignore_net_classes`, copper-to-edge and DFM
/// constraints are taken from `options`.
#[must_use]
pub fn build_board_profile_with_options(
    board: &Board,
    options: &RouterOptions,
    fixed_copper: Option<&FixedCopperSummary>,
) -> Value {
    build_board_profile_internal(board, options, fixed_copper, None)
}

fn build_board_profile_internal(
    board: &Board,
    options: &RouterOptions,
    fixed_copper: Option<&FixedCopperSummary>,
    time_budget_ms: Option<u64>,
) -> Value {
    let facts = BoardFacts::collect(board, options);
    let pin_escape = pin_escape_summary(board, options);
    let pin_escape_value = pin_escape.to_json();
    let connectivity = connectivity_json(board, options, &facts);
    let airwire = airwire_json(&facts, facts.connections.len());
    let crossing_info = crossing_info(&facts);
    let crossings = crossings_json(&crossing_info);
    let density = density_info(&facts);
    let density_value = density_json(&facts, &density);
    let escape = escape_info(&facts);
    let escape_value = escape_json(&facts, &escape);
    let (hard_gate, hard_gate_issues) = hard_gate_json(board, options, fixed_copper, &facts);
    let board_scale = board_scale_level(board, &facts);
    let (risk, risk_codes) = risk_json(
        &facts,
        hard_gate_issues,
        &density,
        &escape,
        &crossing_info,
        board_scale,
        &pin_escape,
    );
    let mut reason_codes = vec![
        if hard_gate["ok"].as_bool() == Some(true) {
            "profile_ok"
        } else {
            "profile_blocked"
        }
        .to_string(),
    ];
    reason_codes.extend(risk_codes);
    reason_codes.sort();
    let layout_score = layout_score_json(&hard_gate, &risk, board, options, &facts, time_budget_ms);
    json!({
        "schema_version": PROFILE_SCHEMA_VERSION,
        "reason_codes": reason_codes,
        "design": design_json(board, &facts),
        "hard_gate": hard_gate,
        "connectivity": connectivity,
        "airwire": airwire,
        "density": density_value,
        "escape": escape_value,
        "crossings": crossings,
        "risk": risk,
        "pin_escape": pin_escape_value,
        "layout_score": layout_score,
    })
}

/// Converts board units to millimetres per micrometre.
fn units_per_micrometer(board: &Board) -> f64 {
    let value = board.resolution.units_per_micrometer();
    if value.is_finite() && value > 0.0 {
        value
    } else {
        1.0
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "board coordinates are bounded well below 2^53"
)]
fn i64_to_f64(value: i64) -> f64 {
    value as f64
}

#[expect(
    clippy::cast_precision_loss,
    reason = "aggregate lengths are bounded well below 2^53"
)]
fn i128_to_f64(value: i128) -> f64 {
    value as f64
}

#[expect(
    clippy::cast_precision_loss,
    reason = "counts are bounded well below 2^53"
)]
fn usize_to_f64(value: usize) -> f64 {
    value as f64
}

#[expect(
    clippy::cast_precision_loss,
    reason = "time budgets are bounded well below 2^53"
)]
fn u64_to_f64(value: u64) -> f64 {
    value as f64
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "probability is clamped to 0..1 and rounded to an integer percent"
)]
fn probability_percent(value: f64) -> u32 {
    (value.clamp(0.0, 1.0) * 100.0).round() as u32
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "window lengths are rounded to board units"
)]
fn mm_to_units(mm: f64, units_per_um: f64) -> i64 {
    (mm * units_per_um * 1_000.0).round() as i64
}

fn round_to(value: f64, decimals: i32) -> f64 {
    let factor = 10.0_f64.powi(decimals);
    (value * factor).round() / factor
}

fn units_to_mm(units: f64, units_per_um: f64) -> f64 {
    units / units_per_um / 1_000.0
}

fn length_mm(units: i128, units_per_um: f64) -> f64 {
    round_to(units_to_mm(i128_to_f64(units), units_per_um), 3)
}

fn length_mm_f64(units: f64, units_per_um: f64) -> f64 {
    round_to(units_to_mm(units, units_per_um), 3)
}

fn point_mm(point: Point, units_per_um: f64) -> (f64, f64) {
    (
        round_to(units_to_mm(i64_to_f64(point.x), units_per_um), 3),
        round_to(units_to_mm(i64_to_f64(point.y), units_per_um), 3),
    )
}

fn point_json(point: Point, units_per_um: f64) -> Value {
    let (x, y) = point_mm(point, units_per_um);
    json!({"x": x, "y": y})
}

fn physical_pin_points(board: &Board) -> BTreeMap<PinKey, Point> {
    let mut result = BTreeMap::new();
    for pad in &board.pads {
        result
            .entry(pad.pin.clone())
            .or_insert_with(|| pad.shape.report_center());
    }
    result
}

#[expect(
    clippy::cast_precision_loss,
    reason = "squared board distances are bounded well below 2^53"
)]
fn pitch_mm(squared: i128, units_per_um: f64) -> f64 {
    let units = (squared.max(0) as f64).sqrt();
    round_to(units_to_mm(units, units_per_um), 3)
}

fn round_div_i128(sum: i128, count: i128) -> i64 {
    let divisor = count.max(1);
    let rounded = if sum >= 0 {
        (sum + divisor / 2) / divisor
    } else {
        (sum - divisor / 2) / divisor
    };
    i64::try_from(rounded).unwrap_or(if rounded < 0 { i64::MIN } else { i64::MAX })
}

fn average_point(points: &[Point]) -> Point {
    if points.is_empty() {
        return Point::new(0, 0);
    }
    let count = i128::try_from(points.len()).unwrap_or(i128::MAX).max(1);
    let sum_x: i128 = points.iter().map(|point| i128::from(point.x)).sum();
    let sum_y: i128 = points.iter().map(|point| i128::from(point.y)).sum();
    Point::new(round_div_i128(sum_x, count), round_div_i128(sum_y, count))
}

fn midpoint(first: Point, second: Point) -> Point {
    let x = i128::from(first.x) + i128::from(second.x);
    let y = i128::from(first.y) + i128::from(second.y);
    Point::new(round_div_i128(x, 2), round_div_i128(y, 2))
}

fn signed_double_area(points: &[Point]) -> i128 {
    let mut sum = 0_i128;
    if points.len() < 3 {
        return 0;
    }
    for (index, &start) in points.iter().enumerate() {
        let end = points[(index + 1) % points.len()];
        sum += i128::from(start.x) * i128::from(end.y) - i128::from(end.x) * i128::from(start.y);
    }
    sum
}

fn shape_is_valid(shape: &Shape) -> bool {
    match shape {
        Shape::Circle { radius, .. } => *radius > 0,
        Shape::Polygon { points } => points.len() >= 3 && signed_double_area(points) != 0,
        Shape::Path { points, radius } => points.len() >= 2 && *radius >= 0,
    }
}

fn classify_escape_risk(pins: usize, min_pitch_mm: Option<f64>) -> RiskSeverity {
    let Some(pitch) = min_pitch_mm else {
        return RiskSeverity::Low;
    };
    if (pins >= 32 && pitch <= ESCAPE_HIGH_PITCH_MM)
        || (pins >= 64 && pitch <= FINE_PITCH_MM)
        || (pins >= 24 && pitch <= ESCAPE_VERY_FINE_MM)
    {
        RiskSeverity::High
    } else if (pins >= 8 && pitch <= FINE_PITCH_MM)
        || (pins >= 24 && pitch <= 1.0)
        || (pins >= 4 && pitch <= ESCAPE_VERY_FINE_MM)
    {
        RiskSeverity::Moderate
    } else {
        RiskSeverity::Low
    }
}

fn component_infos(
    physical_pins: &BTreeMap<PinKey, Point>,
    units_per_um: f64,
) -> Vec<ComponentInfo> {
    let mut grouped: BTreeMap<&str, Vec<Point>> = BTreeMap::new();
    for (pin, point) in physical_pins {
        grouped
            .entry(pin.component.as_str())
            .or_default()
            .push(*point);
    }
    let mut components = Vec::with_capacity(grouped.len());
    for (reference, points) in grouped {
        let pins = points.len();
        let mut min_pitch_sq: Option<i128> = None;
        for (index, first) in points.iter().enumerate() {
            for second in points.iter().skip(index + 1) {
                let distance = first.distance_sq(*second);
                min_pitch_sq = Some(min_pitch_sq.map_or(distance, |current| current.min(distance)));
            }
        }
        let min_pitch_mm = min_pitch_sq.map(|squared| pitch_mm(squared, units_per_um));
        let fine_pitch = pins >= 2 && min_pitch_mm.is_some_and(|pitch| pitch <= FINE_PITCH_MM);
        let escape_risk = classify_escape_risk(pins, min_pitch_mm);
        components.push(ComponentInfo {
            reference: reference.to_string(),
            pins,
            min_pitch_mm,
            center: average_point(&points),
            fine_pitch,
            escape_risk,
        });
    }
    components
}

fn analyze_outline(board: &Board, units_per_um: f64) -> OutlineInfo {
    if board.outlines.is_empty() {
        return OutlineInfo {
            has_outline: false,
            valid: false,
            area_mm2: 0.0,
            min_pad_to_edge_mm: None,
        };
    }
    let loops_valid = board
        .outlines
        .iter()
        .all(|points| points.len() >= 3 && signed_double_area(points) != 0);
    let outer = signed_double_area(&board.outlines[0]).abs();
    let holes: i128 = board
        .outlines
        .iter()
        .skip(1)
        .map(|points| signed_double_area(points).abs())
        .sum();
    let valid = loops_valid && outer > holes;
    if !valid {
        return OutlineInfo {
            has_outline: true,
            valid: false,
            area_mm2: 0.0,
            min_pad_to_edge_mm: None,
        };
    }
    let double_area = outer - holes;
    let area_mm2 = (i128_to_f64(double_area) / 2.0) / (units_per_um * units_per_um * 1_000_000.0);
    let min_pad_to_edge_mm = min_pad_to_edge(board, units_per_um);
    OutlineInfo {
        has_outline: true,
        valid: true,
        area_mm2,
        min_pad_to_edge_mm,
    }
}

fn min_pad_to_edge(board: &Board, units_per_um: f64) -> Option<f64> {
    let outer = board.outlines.first()?;
    let holes = board.outlines.get(1..).unwrap_or(&[]);
    let mut minimum: Option<f64> = None;
    for pad in &board.pads {
        let center = pad.shape.report_center();
        let inside = point_in_polygon(center, outer)
            && !holes.iter().any(|hole| point_in_polygon(center, hole));
        let distance = if inside {
            let mut nearest = f64::INFINITY;
            for loop_points in &board.outlines {
                for (start, end) in polygon_edges(loop_points) {
                    let candidate = shape_segment_distance(&pad.shape, start, end);
                    if candidate < nearest {
                        nearest = candidate;
                    }
                }
            }
            if nearest.is_finite() { nearest } else { 0.0 }
        } else {
            0.0
        };
        minimum = Some(minimum.map_or(distance, |current| current.min(distance)));
    }
    minimum.map(|units| round_to(units_to_mm(units, units_per_um), 3))
}

fn shape_segment_distance(shape: &Shape, start: Point, end: Point) -> f64 {
    match shape {
        Shape::Circle { center, radius } => {
            (point_segment_distance(*center, start, end) - i64_to_f64(*radius)).max(0.0)
        }
        Shape::Polygon { points } => {
            if point_in_polygon(start, points) || point_in_polygon(end, points) {
                return 0.0;
            }
            polygon_edges(points)
                .map(|(first, second)| segment_segment_distance(first, second, start, end))
                .fold(f64::INFINITY, f64::min)
        }
        Shape::Path { points, radius } => {
            let centerline = points
                .windows(2)
                .filter_map(|pair| {
                    let (&first, &second) = (pair.first()?, pair.get(1)?);
                    Some(segment_segment_distance(first, second, start, end))
                })
                .fold(f64::INFINITY, f64::min);
            (centerline - i64_to_f64(*radius)).max(0.0)
        }
    }
}

fn segment_segment_distance(
    first_start: Point,
    first_end: Point,
    second_start: Point,
    second_end: Point,
) -> f64 {
    if segments_within(first_start, first_end, second_start, second_end, 0) {
        return 0.0;
    }
    let mut best = point_segment_distance(first_start, second_start, second_end);
    best = best.min(point_segment_distance(first_end, second_start, second_end));
    best = best.min(point_segment_distance(second_start, first_start, first_end));
    best = best.min(point_segment_distance(second_end, first_start, first_end));
    best
}

fn point_segment_distance(point: Point, start: Point, end: Point) -> f64 {
    let px = i64_to_f64(point.x);
    let py = i64_to_f64(point.y);
    let sx = i64_to_f64(start.x);
    let sy = i64_to_f64(start.y);
    let ex = i64_to_f64(end.x);
    let ey = i64_to_f64(end.y);
    let vx = ex - sx;
    let vy = ey - sy;
    let wx = px - sx;
    let wy = py - sy;
    let length_sq = vx * vx + vy * vy;
    if length_sq <= f64::EPSILON {
        return (wx * wx + wy * wy).sqrt();
    }
    let projection = wx * vx + wy * vy;
    let t = (projection / length_sq).clamp(0.0, 1.0);
    let closest_x = sx + t * vx;
    let closest_y = sy + t * vy;
    let dx = px - closest_x;
    let dy = py - closest_y;
    (dx * dx + dy * dy).sqrt()
}

fn analyze_integrity(board: &Board, physical_pins: &BTreeMap<PinKey, Point>) -> IntegrityInfo {
    let mut net_refs: Vec<BTreeSet<PinKey>> = Vec::with_capacity(board.nets.len());
    for net in &board.nets {
        let mut refs: BTreeSet<PinKey> = net.pins.iter().cloned().collect();
        for (from, to) in &net.fromto {
            refs.insert(from.clone());
            refs.insert(to.clone());
        }
        net_refs.push(refs);
    }
    let mut dangling_details: Vec<(String, PinKey)> = Vec::new();
    let mut pin_net_map: BTreeMap<PinKey, Vec<String>> = BTreeMap::new();
    for (index, refs) in net_refs.iter().enumerate() {
        let net_name = net_label(board, index);
        for pin in refs {
            pin_net_map
                .entry(pin.clone())
                .or_default()
                .push(net_name.clone());
            if !physical_pins.contains_key(pin) {
                dangling_details.push((net_name.clone(), pin.clone()));
            }
        }
    }
    dangling_details
        .sort_by(|first, second| first.0.cmp(&second.0).then_with(|| first.1.cmp(&second.1)));
    let mut dangling_nets: Vec<String> = dangling_details
        .iter()
        .map(|(net, _)| net.clone())
        .collect();
    dangling_nets.sort();
    dangling_nets.dedup();
    let mut multi_net_pins = Vec::new();
    for (pin, mut nets) in pin_net_map {
        nets.sort();
        nets.dedup();
        if nets.len() > 1 {
            multi_net_pins.push((pin, nets));
        }
    }
    let mut invalid_pad_nets = 0_usize;
    let mut unlisted: BTreeSet<PinKey> = BTreeSet::new();
    let mut bad_layer_pads = 0_usize;
    let mut bad_shape_pads = 0_usize;
    let mut first_bad_pad: Option<PinKey> = None;
    for pad in &board.pads {
        match pad.net {
            Some(index) if index >= board.nets.len() => invalid_pad_nets += 1,
            Some(index)
                if !net_refs
                    .get(index)
                    .is_some_and(|refs| refs.contains(&pad.pin)) =>
            {
                unlisted.insert(pad.pin.clone());
            }
            Some(_) | None => {}
        }
        let bad_layer = pad.layer >= board.layers.len();
        let bad_shape = !shape_is_valid(&pad.shape);
        if bad_layer {
            bad_layer_pads += 1;
        }
        if bad_shape {
            bad_shape_pads += 1;
        }
        if (bad_layer || bad_shape) && first_bad_pad.is_none() {
            first_bad_pad = Some(pad.pin.clone());
        }
    }
    IntegrityInfo {
        dangling_pins: dangling_details.len(),
        dangling_nets,
        dangling_details,
        multi_net_pins,
        invalid_pad_nets,
        unlisted_pad_pins: unlisted.into_iter().collect(),
        bad_layer_pads,
        bad_shape_pads,
        first_bad_pad,
    }
}

fn net_label(board: &Board, net: usize) -> String {
    board
        .nets
        .get(net)
        .map_or_else(|| format!("net#{net}"), |entry| entry.name.clone())
}

fn class_label(board: &Board, net: usize) -> String {
    board
        .nets
        .get(net)
        .and_then(|entry| board.classes.get(entry.class))
        .map_or_else(|| "default".to_string(), |class| class.name.clone())
}

fn pin_label(pin: &PinKey) -> String {
    format!("{}-{}", pin.component, pin.pin)
}

fn measured_connections(
    board: &Board,
    connections: &[ConnectionSummary],
) -> Vec<MeasuredConnection> {
    let mut result = Vec::new();
    for connection in connections {
        let (Some(from_center), Some(to_center), Some(to)) = (
            connection.from_center,
            connection.to_center,
            connection.to.as_ref(),
        ) else {
            continue;
        };
        let dx = i128::from(from_center.x) - i128::from(to_center.x);
        let dy = i128::from(from_center.y) - i128::from(to_center.y);
        let hpwl_units = dx.abs() + dy.abs();
        let horizontal = i128_to_f64(dx);
        let vertical = i128_to_f64(dy);
        let mst_units = (horizontal * horizontal + vertical * vertical).sqrt();
        result.push(MeasuredConnection {
            net: connection.net,
            net_name: net_label(board, connection.net),
            class_name: class_label(board, connection.net),
            from_label: pin_label(&connection.from),
            to_label: pin_label(to),
            from_center,
            to_center,
            hpwl_units,
            mst_units,
        });
    }
    result
}

fn connectivity_json(board: &Board, options: &RouterOptions, facts: &BoardFacts) -> Value {
    let pin_connections = facts
        .connections
        .iter()
        .filter(|connection| connection.to.is_some())
        .count();
    let plane_connections = facts.connections.len().saturating_sub(pin_connections);
    let mut nets_with_connections: BTreeSet<usize> = BTreeSet::new();
    for connection in &facts.connections {
        nets_with_connections.insert(connection.net);
    }
    let mut existing_copper_nets: BTreeSet<usize> = BTreeSet::new();
    for trace in &board.traces {
        if trace.net < board.nets.len() {
            existing_copper_nets.insert(trace.net);
        }
    }
    for via in &board.placed_vias {
        if via.net < board.nets.len() {
            existing_copper_nets.insert(via.net);
        }
    }
    for plane in &board.planes {
        if plane.net < board.nets.len() {
            existing_copper_nets.insert(plane.net);
        }
    }
    let mut ignored_classes = options.ignore_net_classes.clone();
    ignored_classes.sort();
    ignored_classes.dedup();
    let pour_deferred_nets = options.routing_intent.pour_net_names();
    let fixed_obstacle_nets = options.routing_intent.fixed_obstacle_net_names(board);
    let do_not_route_nets = options.routing_intent.do_not_route_net_names(board);
    json!({
        "connections": facts.connections.len(),
        "pin_connections": pin_connections,
        "plane_connections": plane_connections,
        "nets_with_connections": nets_with_connections.len(),
        "dangling_pins": facts.integrity.dangling_pins,
        "nets_with_dangling_pins": facts.integrity.dangling_nets,
        "existing_copper_nets": existing_copper_nets.len(),
        "ignored_classes": ignored_classes,
        "pour_deferred_nets": pour_deferred_nets,
        "fixed_obstacle_nets": fixed_obstacle_nets,
        "do_not_route_nets": do_not_route_nets,
        "routing_intent": options.routing_intent.to_json(),
        "note": CONNECTIVITY_NOTE,
    })
}

fn percentile(sorted: &[i128], percent: u32) -> i128 {
    if sorted.is_empty() {
        return 0;
    }
    let count = i128::try_from(sorted.len()).unwrap_or(i128::MAX);
    let numerator = i128::from(percent) * count;
    let rank = ((numerator + 99) / 100).clamp(1, count);
    let index = usize::try_from(rank - 1).unwrap_or(0).min(sorted.len() - 1);
    sorted[index]
}

fn airwire_json(facts: &BoardFacts, total_connections: usize) -> Value {
    let measured = &facts.measured;
    let mut hpwls: Vec<i128> = measured.iter().map(|entry| entry.hpwl_units).collect();
    hpwls.sort_unstable();
    let hpwl_total_units: i128 = hpwls.iter().sum();
    let mst_total_units: f64 = measured.iter().map(|entry| entry.mst_units).sum();
    let mut classes: BTreeMap<String, (usize, i128, f64)> = BTreeMap::new();
    for connection in measured {
        let entry = classes
            .entry(connection.class_name.clone())
            .or_insert((0, 0, 0.0));
        entry.0 += 1;
        entry.1 += connection.hpwl_units;
        entry.2 += connection.mst_units;
    }
    let by_class: Vec<Value> = classes
        .into_iter()
        .map(|(class, (connections, hpwl, mst))| {
            json!({
                "class": class,
                "connections": connections,
                "hpwl_total_mm": length_mm(hpwl, facts.units_per_um),
                "mst_total_mm": length_mm_f64(mst, facts.units_per_um),
            })
        })
        .collect();
    let mut sorted: Vec<&MeasuredConnection> = measured.iter().collect();
    sorted.sort_by(|first, second| {
        second
            .hpwl_units
            .cmp(&first.hpwl_units)
            .then_with(|| first.net_name.cmp(&second.net_name))
            .then_with(|| first.from_label.cmp(&second.from_label))
            .then_with(|| first.to_label.cmp(&second.to_label))
    });
    let longest: Vec<Value> = sorted
        .into_iter()
        .take(LONGEST_LIMIT)
        .map(|connection| {
            json!({
                "net": connection.net_name.as_str(),
                "from": connection.from_label.as_str(),
                "to": connection.to_label.as_str(),
                "hpwl_mm": length_mm(connection.hpwl_units, facts.units_per_um),
            })
        })
        .collect();
    let p50 = percentile(&hpwls, 50);
    let p95 = percentile(&hpwls, 95);
    let maximum = hpwls.last().copied().unwrap_or(0);
    json!({
        "unit": "mm",
        "connections_measured": measured.len(),
        "connections_without_airwire": total_connections.saturating_sub(measured.len()),
        "hpwl_total_mm": length_mm(hpwl_total_units, facts.units_per_um),
        "hpwl_p50_mm": length_mm(p50, facts.units_per_um),
        "hpwl_p95_mm": length_mm(p95, facts.units_per_um),
        "hpwl_max_mm": length_mm(maximum, facts.units_per_um),
        "mst_total_mm": length_mm_f64(mst_total_units, facts.units_per_um),
        "by_class": by_class,
        "longest": longest,
    })
}

fn crossing_info(facts: &BoardFacts) -> CrossingInfo {
    let measured = &facts.measured;
    let count = measured.len();
    let mut per_connection = vec![0_usize; count];
    let mut total = 0_usize;
    for first in 0..count {
        let connection = &measured[first];
        if connection.from_center == connection.to_center {
            continue;
        }
        let box_first = BBox::new(connection.from_center, connection.to_center);
        for second in (first + 1)..count {
            let other = &measured[second];
            if connection.net == other.net || other.from_center == other.to_center {
                continue;
            }
            let box_second = BBox::new(other.from_center, other.to_center);
            if !box_first.intersects(box_second) {
                continue;
            }
            if segments_within(
                connection.from_center,
                connection.to_center,
                other.from_center,
                other.to_center,
                0,
            ) {
                total += 1;
                per_connection[first] += 1;
                per_connection[second] += 1;
            }
        }
    }
    let mut candidates: Vec<(usize, &MeasuredConnection)> = per_connection
        .iter()
        .copied()
        .enumerate()
        .filter_map(|(index, crossings)| (crossings > 0).then_some((crossings, &measured[index])))
        .collect();
    candidates.sort_by(|first, second| {
        second
            .0
            .cmp(&first.0)
            .then_with(|| first.1.net_name.cmp(&second.1.net_name))
            .then_with(|| first.1.from_label.cmp(&second.1.from_label))
            .then_with(|| first.1.to_label.cmp(&second.1.to_label))
    });
    let hotspot = candidates
        .first()
        .map(|(crossings, connection)| CrossingHotspot {
            net: connection.net_name.clone(),
            connections: *crossings,
            location: midpoint(connection.from_center, connection.to_center),
        });
    let ratio = if count == 0 {
        0.0
    } else {
        usize_to_f64(total) / usize_to_f64(count)
    };
    CrossingInfo {
        total,
        measured: count,
        ratio,
        hotspot,
    }
}

fn crossings_json(info: &CrossingInfo) -> Value {
    json!({
        "estimated_foreign_crossings": info.total,
        "connections_measured": info.measured,
        "crossings_per_connection": round_to(info.ratio, 2),
        "method": CROSSINGS_METHOD,
    })
}

fn density_info(facts: &BoardFacts) -> DensityInfo {
    let pin_pads = facts.physical_pins.len();
    let area = facts.outline.area_mm2;
    let pin_rate = if area > 0.0 {
        usize_to_f64(pin_pads) / area * 100.0
    } else {
        0.0
    };
    let connection_rate = if area > 0.0 {
        usize_to_f64(facts.connections.len()) / area * 100.0
    } else {
        0.0
    };
    let (peak_pins, peak_center, peak_component) = peak_density_window(facts);
    let pins_per_component_max = facts
        .components
        .iter()
        .map(|component| component.pins)
        .max()
        .unwrap_or(0);
    let min_pin_pitch_mm = facts
        .components
        .iter()
        .filter_map(|component| component.min_pitch_mm)
        .min_by(f64::total_cmp);
    let level = density_level(pin_pads, pin_rate, peak_pins, pins_per_component_max);
    DensityInfo {
        pin_pads,
        pins_per_100mm2: round_to(pin_rate, 1),
        connections_per_100mm2: round_to(connection_rate, 1),
        peak_pins,
        peak_center,
        peak_component,
        pins_per_component_max,
        min_pin_pitch_mm,
        min_pad_to_edge_mm: facts.outline.min_pad_to_edge_mm,
        level,
    }
}

fn density_level(
    pin_pads: usize,
    pin_rate: f64,
    peak_pins: usize,
    pins_per_component_max: usize,
) -> RiskSeverity {
    if peak_pins >= PEAK_PINS_HIGH
        || pins_per_component_max >= COMPONENT_PINS_HIGH
        || (pin_rate >= PIN_RATE_HIGH && pin_pads >= PIN_RATE_MIN_PINS_HIGH)
    {
        RiskSeverity::High
    } else if peak_pins >= PEAK_PINS_MODERATE
        || pins_per_component_max >= COMPONENT_PINS_MODERATE
        || (pin_rate >= PIN_RATE_MODERATE && pin_pads >= PIN_RATE_MIN_PINS_MODERATE)
    {
        RiskSeverity::Moderate
    } else {
        RiskSeverity::Low
    }
}

fn peak_density_window(facts: &BoardFacts) -> (usize, Option<Point>, Option<String>) {
    if facts.physical_pins.is_empty() {
        return (0, None, None);
    }
    let window_units = mm_to_units(PEAK_WINDOW_MM, facts.units_per_um);
    let half = u64::try_from(window_units / 2).unwrap_or(0);
    let points: Vec<(Point, &str)> = facts
        .physical_pins
        .iter()
        .map(|(pin, point)| (*point, pin.component.as_str()))
        .collect();
    // Candidate centers are every physical pin plus every component pin
    // centroid. Component centroids keep the peak centered on a dense part
    // instead of only on one of its edge pins; ties pick the smallest center.
    let mut candidates: Vec<Point> = points.iter().map(|(point, _)| *point).collect();
    candidates.extend(facts.components.iter().map(|component| component.center));
    candidates.sort_by_key(|point| (point.x, point.y));
    candidates.dedup();
    let mut best_count = 0_usize;
    let mut best_center: Option<Point> = None;
    for center in candidates {
        let count = points
            .iter()
            .filter(|(point, _)| {
                point.x.abs_diff(center.x) <= half && point.y.abs_diff(center.y) <= half
            })
            .count();
        if count > best_count {
            best_count = count;
            best_center = Some(center);
        }
    }
    let peak_component = best_center.and_then(|center| {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for (point, component) in &points {
            if point.x.abs_diff(center.x) <= half && point.y.abs_diff(center.y) <= half {
                *counts.entry(component).or_insert(0) += 1;
            }
        }
        counts
            .into_iter()
            .max_by(|first, second| first.1.cmp(&second.1).then_with(|| second.0.cmp(first.0)))
            .map(|(component, _)| component.to_string())
    });
    (best_count, best_center, peak_component)
}

fn density_json(facts: &BoardFacts, info: &DensityInfo) -> Value {
    let mut components: Vec<&ComponentInfo> = facts.components.iter().collect();
    components.sort_by(|first, second| {
        second
            .pins
            .cmp(&first.pins)
            .then_with(|| first.reference.cmp(&second.reference))
    });
    let largest: Vec<Value> = components
        .into_iter()
        .take(LARGEST_COMPONENTS_LIMIT)
        .map(|component| {
            json!({
                "reference": component.reference.as_str(),
                "pins": component.pins,
                "min_pin_pitch_mm": component.min_pitch_mm,
                "center_mm": point_json(component.center, facts.units_per_um),
                "fine_pitch": component.fine_pitch,
            })
        })
        .collect();
    json!({
        "pin_pads": info.pin_pads,
        "pins_per_100mm2": info.pins_per_100mm2,
        "connections_per_100mm2": info.connections_per_100mm2,
        "peak_pins_in_10mm_window": info.peak_pins,
        "peak_window_center_mm": match info.peak_center {
            Some(center) => point_json(center, facts.units_per_um),
            None => Value::Null,
        },
        "pins_per_component_max": info.pins_per_component_max,
        "min_pin_pitch_mm": info.min_pin_pitch_mm,
        "min_pad_to_edge_mm": info.min_pad_to_edge_mm,
        "largest_components": largest,
    })
}

fn escape_info(facts: &BoardFacts) -> EscapeInfo {
    let mut fine_pitch_components: Vec<EscapeComponentInfo> = facts
        .components
        .iter()
        .filter(|component| component.fine_pitch)
        .map(|component| EscapeComponentInfo {
            reference: component.reference.clone(),
            pins: component.pins,
            min_pitch_mm: component.min_pitch_mm,
            center: component.center,
            risk: component.escape_risk,
        })
        .collect();
    fine_pitch_components.sort_by(|first, second| first.reference.cmp(&second.reference));
    let risk = facts
        .components
        .iter()
        .map(|component| component.escape_risk)
        .max()
        .unwrap_or(RiskSeverity::Low);
    let high_risk_count = fine_pitch_components
        .iter()
        .filter(|component| component.risk == RiskSeverity::High)
        .count();
    EscapeInfo {
        risk,
        fine_pitch_count: fine_pitch_components.len(),
        fine_pitch_components,
        high_risk_count,
    }
}

fn escape_json(facts: &BoardFacts, info: &EscapeInfo) -> Value {
    let components: Vec<Value> = info
        .fine_pitch_components
        .iter()
        .map(|component| {
            json!({
                "reference": component.reference.as_str(),
                "pins": component.pins,
                "min_pin_pitch_mm": component.min_pitch_mm,
                "center_mm": point_json(component.center, facts.units_per_um),
                "risk": component.risk.as_str(),
            })
        })
        .collect();
    json!({
        "risk": info.risk.as_str(),
        "fine_pitch_components": components,
        "fine_pitch_component_count": info.fine_pitch_count,
        "high_risk_component_count": info.high_risk_count,
    })
}

fn summarize_examples(examples: &[String]) -> String {
    if examples.len() <= EXAMPLE_LIMIT {
        return examples.join(", ");
    }
    let shown = examples
        .iter()
        .take(EXAMPLE_LIMIT)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    format!("{shown}, +{} more", examples.len() - EXAMPLE_LIMIT)
}

fn violation_summary(violation: &Violation, units_per_um: f64) -> String {
    let x = round_to(units_to_mm(i64_to_f64(violation.x), units_per_um), 3);
    let y = round_to(units_to_mm(i64_to_f64(violation.y), units_per_um), 3);
    let required = round_to(units_to_mm(i64_to_f64(violation.required), units_per_um), 3);
    format!(
        "{} on {} between {} ({}) and {} ({}) at ({x:.3}, {y:.3}) mm, required {required:.3} mm",
        violation.kind,
        violation.layer,
        violation.item,
        violation.net.as_deref().unwrap_or("-"),
        violation.item2,
        violation.net2.as_deref().unwrap_or("-"),
    )
}

#[expect(
    clippy::too_many_lines,
    reason = "the hard gate assembles its six independent checks in contract order"
)]
fn hard_gate_json(
    board: &Board,
    options: &RouterOptions,
    fixed_copper: Option<&FixedCopperSummary>,
    facts: &BoardFacts,
) -> (Value, Vec<RiskIssue>) {
    let units_per_um = facts.units_per_um;
    let mut reasons: Vec<HardGateReason> = Vec::new();
    let mut issues: Vec<RiskIssue> = Vec::new();

    if !facts.outline.has_outline {
        let message =
            "Board has no outline; board area, pad-to-edge distance and boundary checks cannot be evaluated."
                .to_string();
        reasons.push(HardGateReason {
            code: "hard_gate_outline_missing",
            severity: "error",
            message: message.clone(),
        });
        issues.push(RiskIssue {
            code: "hard_gate_outline_missing",
            severity: "error",
            component: None,
            net: None,
            location: None,
            message,
            action: "Add a closed board boundary/outline before routing.",
        });
    } else if !facts.outline.valid {
        let message =
            "Board outline is invalid; loops need at least three points and positive area, with holes smaller than the outer boundary."
                .to_string();
        reasons.push(HardGateReason {
            code: "hard_gate_outline_invalid",
            severity: "error",
            message: message.clone(),
        });
        issues.push(RiskIssue {
            code: "hard_gate_outline_invalid",
            severity: "error",
            component: None,
            net: None,
            location: None,
            message,
            action: "Repair the board outline so every loop is closed and has non-zero area.",
        });
    }

    let mut integrity_problems: Vec<String> = Vec::new();
    let mut integrity_examples: Vec<String> = Vec::new();
    let mut integrity_component: Option<String> = None;
    let mut integrity_net: Option<String> = None;
    if facts.integrity.dangling_pins > 0 {
        let examples: Vec<String> = facts
            .integrity
            .dangling_details
            .iter()
            .map(|(net, pin)| format!("{net}:{}", pin_label(pin)))
            .collect();
        integrity_problems.push(format!(
            "{} net pin reference(s) have no physical pad ({})",
            facts.integrity.dangling_pins,
            summarize_examples(&examples)
        ));
        if integrity_component.is_none()
            && let Some((net, pin)) = facts.integrity.dangling_details.first()
        {
            integrity_component = Some(pin.component.clone());
            integrity_net = Some(net.clone());
        }
        integrity_examples.extend(examples);
    }
    if !facts.integrity.multi_net_pins.is_empty() {
        let examples: Vec<String> = facts
            .integrity
            .multi_net_pins
            .iter()
            .map(|(pin, nets)| format!("{} on [{}]", pin_label(pin), nets.join(", ")))
            .collect();
        integrity_problems.push(format!(
            "{} pin(s) are listed on more than one net ({})",
            examples.len(),
            summarize_examples(&examples)
        ));
        if integrity_component.is_none()
            && let Some((pin, _)) = facts.integrity.multi_net_pins.first()
        {
            integrity_component = Some(pin.component.clone());
        }
        integrity_examples.extend(examples);
    }
    if facts.integrity.invalid_pad_nets > 0 {
        integrity_problems.push(format!(
            "{} pad(s) reference a net index that does not exist",
            facts.integrity.invalid_pad_nets
        ));
    }
    if !facts.integrity.unlisted_pad_pins.is_empty() {
        let examples: Vec<String> = facts
            .integrity
            .unlisted_pad_pins
            .iter()
            .map(pin_label)
            .collect();
        integrity_problems.push(format!(
            "{} pad pin(s) are not listed on their assigned net ({})",
            examples.len(),
            summarize_examples(&examples)
        ));
        if integrity_component.is_none()
            && let Some(pin) = facts.integrity.unlisted_pad_pins.first()
        {
            integrity_component = Some(pin.component.clone());
        }
        integrity_examples.extend(examples);
    }
    if !integrity_problems.is_empty() {
        let message = format!(
            "Net/pin/pad integrity failed: {}.",
            integrity_problems.join("; ")
        );
        reasons.push(HardGateReason {
            code: "hard_gate_net_pin_integrity",
            severity: "error",
            message: message.clone(),
        });
        issues.push(RiskIssue {
            code: "hard_gate_net_pin_integrity",
            severity: "error",
            component: integrity_component,
            net: integrity_net,
            location: None,
            message,
            action: "Fix missing pads, duplicate net assignments or unlisted pad pins before routing.",
        });
    }

    if facts.integrity.bad_layer_pads > 0 || facts.integrity.bad_shape_pads > 0 {
        let mut parts: Vec<String> = Vec::new();
        if facts.integrity.bad_layer_pads > 0 {
            parts.push(format!(
                "{} pad layer shape(s) reference a missing layer",
                facts.integrity.bad_layer_pads
            ));
        }
        if facts.integrity.bad_shape_pads > 0 {
            parts.push(format!(
                "{} pad(s) have an invalid or degenerate shape",
                facts.integrity.bad_shape_pads
            ));
        }
        let message = format!("Pad integrity failed: {}.", parts.join("; "));
        reasons.push(HardGateReason {
            code: "hard_gate_pad_layer_integrity",
            severity: "error",
            message: message.clone(),
        });
        issues.push(RiskIssue {
            code: "hard_gate_pad_layer_integrity",
            severity: "error",
            component: facts
                .integrity
                .first_bad_pad
                .as_ref()
                .map(|pin| pin.component.clone()),
            net: None,
            location: None,
            message,
            action: "Fix pads on missing layers and pads without usable copper area before routing.",
        });
    }

    let mut report =
        drc::check_board_with_options(board, &[], &[], options.map.copper_to_edge, &options.dfm);
    report.scope_ignored_classes_with_intent(
        board,
        &options.ignore_net_classes,
        &options.routing_intent,
    );
    if !report.violations.is_empty() {
        let first = &report.violations[0];
        let same_footprint = report.same_footprint_violations();
        let placement_fixable = report.placement_fixable_violations();
        let two_terminal = two_terminal_component_violations(board, &report);
        let other = report
            .violations
            .len()
            .saturating_sub(same_footprint)
            .saturating_sub(placement_fixable);
        let breakdown = if other > 0 {
            format!(
                "{same_footprint} are within one footprint ({two_terminal} on two-pin components), {placement_fixable} are cross-footprint placement-fixable and {other} other finding(s) are not placement-fixable"
            )
        } else {
            format!(
                "{same_footprint} are within one footprint ({two_terminal} on two-pin components) and {placement_fixable} are cross-footprint placement-fixable"
            )
        };
        let message = format!(
            "{} fixed-input DRC violation(s) with empty routed copper; {}; first: {}",
            report.violations.len(),
            breakdown,
            violation_summary(first, units_per_um)
        );
        reasons.push(HardGateReason {
            code: "hard_gate_fixed_input_drc",
            severity: "error",
            message: message.clone(),
        });
        issues.push(RiskIssue {
            code: "hard_gate_fixed_input_drc",
            severity: "error",
            component: None,
            net: first.net.clone(),
            location: Some(Point::new(first.x, first.y)),
            message,
            action: "Fix fixed-input clearance or board-edge violations before routing.",
        });
        if same_footprint > 0 {
            issues.push(RiskIssue {
                code: "fixed_input_drc_intra_footprint",
                severity: "warning",
                component: None,
                net: None,
                location: None,
                message: if other > 0 {
                    format!(
                        "{} of {} fixed-input DRC finding(s) are within one footprint ({} on two-pin components); moving components cannot fix them. {} cross-footprint finding(s) are placement-fixable and {} other (for example board-edge) finding(s) are not placement-fixable.",
                        same_footprint,
                        report.violations.len(),
                        two_terminal,
                        placement_fixable,
                        other,
                    )
                } else {
                    format!(
                        "{} of {} fixed-input DRC finding(s) are within one footprint ({} on two-pin components); moving components cannot fix them. Only {} cross-footprint finding(s) are placement-fixable.",
                        same_footprint,
                        report.violations.len(),
                        two_terminal,
                        placement_fixable,
                    )
                },
                action: "Fix footprint/class rules for intra-footprint findings or accept them; restrict placement optimization to cross-footprint findings.",
            });
        }
    }
    if !report.fixed_input_violations.is_empty() {
        let first = &report.fixed_input_violations[0];
        let message = format!(
            "{} fixed-input via DFM finding(s) are non-blocking under via_dfm_fixed_copper={}; first: {}",
            report.fixed_input_violations.len(),
            options.dfm.fixed_copper_policy.as_str(),
            violation_summary(first, units_per_um)
        );
        reasons.push(HardGateReason {
            code: "hard_gate_fixed_input_via_dfm",
            severity: "warning",
            message: message.clone(),
        });
        issues.push(RiskIssue {
            code: "hard_gate_fixed_input_via_dfm",
            severity: "warning",
            component: None,
            net: first.net.clone(),
            location: Some(Point::new(first.x, first.y)),
            message,
            action: "Resolve or explicitly accept the fixed-input via DFM findings before routing.",
        });
    }
    if !report.ignored_class_violations.is_empty() {
        let first = &report.ignored_class_violations[0];
        let message = format!(
            "{} fixed-input DRC violation(s) involve ignored net classes and do not block the routing hard gate; first: {}",
            report.ignored_class_violations.len(),
            violation_summary(first, units_per_um)
        );
        reasons.push(HardGateReason {
            code: "hard_gate_ignored_class_drc",
            severity: "warning",
            message: message.clone(),
        });
        issues.push(RiskIssue {
            code: "hard_gate_ignored_class_drc",
            severity: "warning",
            component: None,
            net: first.net.clone(),
            location: Some(Point::new(first.x, first.y)),
            message,
            action: "Review ignored-class fixed-input findings; they are outside the routing scope but remain visible in DRC.",
        });
    }

    let (resolved_drills, total_drills) = options.dfm.drill_coverage(board);
    if resolved_drills < total_drills {
        let mut missing = options.dfm.missing_drills(board);
        missing.sort();
        let message = format!(
            "Via drill data covers {resolved_drills}/{total_drills} via padstack(s); missing: {}. Hole-to-hole and hole-to-copper DFM checks cannot cover routes that use them.",
            missing.join(", ")
        );
        reasons.push(HardGateReason {
            code: "hard_gate_dfm_coverage",
            severity: "warning",
            message: message.clone(),
        });
        issues.push(RiskIssue {
            code: "hard_gate_dfm_coverage",
            severity: "warning",
            component: None,
            net: None,
            location: None,
            message,
            action: "Provide via_drills_um, default_via_drill_um or KiCad project drill data for full hole DFM coverage.",
        });
    }

    if let Some(summary) = fixed_copper {
        let mut unknown = summary.unknown_keys.clone();
        unknown.sort();
        unknown.dedup();
        let mut unconverted = summary.unconverted_keys.clone();
        unconverted.sort();
        unconverted.dedup();
        let mut multiple = summary.multiple_matches.clone();
        multiple.sort();
        multiple.dedup();
        if !unknown.is_empty() || !unconverted.is_empty() || !multiple.is_empty() {
            let message = format!(
                "Fixed-copper mapping has unmatched or unconverted entries: unknown [{}], unconverted [{}], multiple-match [{}].",
                unknown.join(", "),
                unconverted.join(", "),
                multiple.join(", ")
            );
            reasons.push(HardGateReason {
                code: "hard_gate_fixed_copper_map",
                severity: "warning",
                message: message.clone(),
            });
            issues.push(RiskIssue {
                code: "hard_gate_fixed_copper_map",
                severity: "warning",
                component: None,
                net: None,
                location: None,
                message,
                action: "Check fixed_copper_nets keys against inspect diagnostics; unmapped fixed copper may remain a keepout.",
            });
        }
    }

    reasons.sort_by(|first, second| {
        severity_rank(first.severity)
            .cmp(&severity_rank(second.severity))
            .then_with(|| first.code.cmp(second.code))
            .then_with(|| first.message.cmp(&second.message))
    });
    let ok = reasons.iter().all(|reason| reason.severity != "error");
    let reasons_json: Vec<Value> = reasons
        .iter()
        .map(|reason| {
            json!({
                "code": reason.code,
                "severity": reason.severity,
                "message": reason.message.as_str(),
            })
        })
        .collect();
    let hard_gate = json!({
        "ok": ok,
        "reasons": reasons_json,
        "checked": HARD_GATE_CHECKED,
        "not_checked": HARD_GATE_NOT_CHECKED,
    });
    (hard_gate, issues)
}

fn two_terminal_component_violations(board: &Board, report: &drc::DrcReport) -> usize {
    let mut pins: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for pad in &board.pads {
        pins.entry(pad.pin.component.as_str())
            .or_default()
            .insert(pad.pin.pin.as_str());
    }
    report
        .violations
        .iter()
        .filter(|violation| violation.same_footprint == Some(true))
        .filter(|violation| {
            violation
                .component
                .as_deref()
                .and_then(|component| pins.get(component))
                .is_some_and(|pins| pins.len() == 2)
        })
        .count()
}

fn severity_rank(severity: &str) -> u8 {
    u8::from(severity != "error")
}

fn board_scale_level(board: &Board, facts: &BoardFacts) -> RiskSeverity {
    let area = facts.outline.area_mm2;
    let pins = facts.physical_pins.len();
    let connections = facts.connections.len();
    let layers = board.layers.len();
    if area >= SCALE_AREA_HIGH_MM2
        || pins >= SCALE_PINS_HIGH
        || connections >= SCALE_CONNECTIONS_HIGH
        || layers >= SCALE_LAYERS_HIGH
    {
        RiskSeverity::High
    } else if area >= SCALE_AREA_MODERATE_MM2
        || pins >= SCALE_PINS_MODERATE
        || connections >= SCALE_CONNECTIONS_MODERATE
        || layers >= SCALE_LAYERS_MODERATE
    {
        RiskSeverity::Moderate
    } else {
        RiskSeverity::Low
    }
}

fn crossing_level(info: &CrossingInfo) -> RiskSeverity {
    if info.measured == 0 {
        return RiskSeverity::Low;
    }
    if info.ratio >= CROSSINGS_HIGH_PER_CONNECTION {
        RiskSeverity::High
    } else if info.ratio >= CROSSINGS_MODERATE_PER_CONNECTION {
        RiskSeverity::Moderate
    } else {
        RiskSeverity::Low
    }
}

fn escape_issues(escape: &EscapeInfo) -> Vec<RiskIssue> {
    let mut issues = Vec::new();
    for component in &escape.fine_pitch_components {
        if component.risk == RiskSeverity::Low {
            continue;
        }
        let pitch = component
            .min_pitch_mm
            .map_or_else(|| "unknown".to_string(), |value| format!("{value:.3}"));
        let message = format!(
            "{} has {} pins at {} mm minimum pitch; expect pad-exit congestion.",
            component.reference, component.pins, pitch
        );
        issues.push(RiskIssue {
            code: "fine_pitch_escape_risk",
            severity: "warning",
            component: Some(component.reference.clone()),
            net: None,
            location: Some(component.center),
            message,
            action: "Budget fanout/escape and the automatic pad-escape neckdown retry; do not increase route passes first.",
        });
    }
    issues
}

fn pin_escape_risk_issue(pin_escape: &PinEscapeSummary) -> Option<RiskIssue> {
    if pin_escape.unreachable_connections == 0 {
        return None;
    }
    let top = pin_escape
        .top_components
        .first()
        .map_or_else(String::new, |entry| {
            format!(
                "; top component {} has {} unreachable endpoint(s)",
                entry.component, entry.unreachable_endpoints
            )
        });
    let message = format!(
        "{} of {} connection(s) have at least one endpoint with no passable pin cell at the planned {:.3} um grid ({} source-only, {} target-only, {} both; {} distinct pin(s)){top}.",
        pin_escape.unreachable_connections,
        pin_escape.connections,
        pin_escape.grid_pitch_um,
        pin_escape
            .unreachable_sources
            .saturating_sub(pin_escape.unreachable_both),
        pin_escape
            .unreachable_targets
            .saturating_sub(pin_escape.unreachable_both),
        pin_escape.unreachable_both,
        pin_escape.unreachable_pins,
    );
    Some(RiskIssue {
        code: "pin_escape_unreachable",
        severity: "warning",
        component: pin_escape
            .top_components
            .first()
            .map(|entry| entry.component.clone()),
        net: None,
        location: None,
        message,
        action: "At the planned grid, more negotiation time cannot start them; finer-grid refinement and pad-escape neckdown may recover some. If the final route result still reports them unreachable, change the net-class width/clearance or footprint geometry, or accept these connections.",
    })
}

fn density_issue(facts: &BoardFacts, density: &DensityInfo) -> Option<RiskIssue> {
    if density.level == RiskSeverity::Low {
        return None;
    }
    let center = density.peak_center?;
    let (x, y) = point_mm(center, facts.units_per_um);
    let message = format!(
        "{} pins lie in a {:.1} mm window centered at ({x:.3}, {y:.3}) mm; local pad density is {}.",
        density.peak_pins,
        PEAK_WINDOW_MM,
        density.level.as_str()
    );
    Some(RiskIssue {
        code: "local_pin_density_risk",
        severity: "warning",
        component: density.peak_component.clone(),
        net: None,
        location: Some(center),
        message,
        action: "Expect local congestion near the peak window; route dense components first and budget negotiation/rip-up repair.",
    })
}

fn crossing_issue(info: &CrossingInfo) -> Option<RiskIssue> {
    let level = crossing_level(info);
    if level == RiskSeverity::Low {
        return None;
    }
    let hotspot = info.hotspot.as_ref()?;
    let message = format!(
        "{} foreign straight-line airwire crossing(s) across {} measured connection(s) ({:.2} per connection); {} is the hotspot with {} crossing(s).",
        info.total,
        info.measured,
        round_to(info.ratio, 2),
        hotspot.net,
        hotspot.connections
    );
    Some(RiskIssue {
        code: "airwire_crossing_pressure",
        severity: "warning",
        component: None,
        net: Some(hotspot.net.clone()),
        location: Some(hotspot.location),
        message,
        action: "Treat crossings as routing pressure only: expect detours and budget negotiation/rip-up repair rather than extra unguided passes.",
    })
}

fn board_scale_issue(facts: &BoardFacts, level: RiskSeverity) -> Option<RiskIssue> {
    if level != RiskSeverity::High {
        return None;
    }
    let area = round_to(facts.outline.area_mm2, 2);
    let message = format!(
        "Board scale is high ({area:.2} mm2, {} physical pins, {} connections); expect longer searches and larger memory use.",
        facts.physical_pins.len(),
        facts.connections.len()
    );
    Some(RiskIssue {
        code: "board_scale_risk",
        severity: "warning",
        component: None,
        net: None,
        location: None,
        message,
        action: "Budget time and memory for the board size; use negotiated rip-up and grid refinement deliberately.",
    })
}

fn sort_issues(issues: &mut [RiskIssue]) {
    issues.sort_by(|first, second| {
        severity_rank(first.severity)
            .cmp(&severity_rank(second.severity))
            .then_with(|| first.code.cmp(second.code))
            .then_with(|| {
                first
                    .component
                    .as_deref()
                    .unwrap_or("")
                    .cmp(second.component.as_deref().unwrap_or(""))
            })
            .then_with(|| {
                first
                    .net
                    .as_deref()
                    .unwrap_or("")
                    .cmp(second.net.as_deref().unwrap_or(""))
            })
            .then_with(|| {
                first
                    .location
                    .map(|point| (point.x, point.y))
                    .cmp(&second.location.map(|point| (point.x, point.y)))
            })
            .then_with(|| first.message.cmp(&second.message))
    });
}

fn issues_json(issues: &[RiskIssue], units_per_um: f64) -> Vec<Value> {
    issues
        .iter()
        .map(|issue| {
            let location = match issue.location {
                Some(point) => point_json(point, units_per_um),
                None => Value::Null,
            };
            json!({
                "code": issue.code,
                "severity": issue.severity,
                "component": issue.component.as_deref(),
                "net": issue.net.as_deref(),
                "location_mm": location,
                "message": issue.message.as_str(),
                "action": issue.action,
            })
        })
        .collect()
}

fn risk_json(
    facts: &BoardFacts,
    hard_gate_issues: Vec<RiskIssue>,
    density: &DensityInfo,
    escape: &EscapeInfo,
    crossings: &CrossingInfo,
    board_scale: RiskSeverity,
    pin_escape: &PinEscapeSummary,
) -> (Value, Vec<String>) {
    let hard_gate_ok = !hard_gate_issues
        .iter()
        .any(|issue| issue.severity == "error");
    let hard_gate_dimension = if hard_gate_ok { "ok" } else { "blocked" };
    let crossing_severity = crossing_level(crossings);
    let mut reason_codes: Vec<String> = Vec::new();
    if !hard_gate_ok {
        reason_codes.push("risk_blocked_hard_gate".to_string());
    }
    let dimensions = [
        ("fine_pitch_escape", escape.risk),
        ("local_density", density.level),
        ("airwire_crossings", crossing_severity),
        ("board_scale", board_scale),
    ];
    for (name, level) in dimensions {
        match level {
            RiskSeverity::High => reason_codes.push(format!("risk_high_{name}")),
            RiskSeverity::Moderate => reason_codes.push(format!("risk_moderate_{name}")),
            RiskSeverity::Low => {}
        }
    }
    let pin_escape_issue = pin_escape_risk_issue(pin_escape);
    if pin_escape_issue.is_some() {
        reason_codes.push("pin_escape_unreachable".to_string());
    }
    reason_codes.sort();
    let mut issues = hard_gate_issues;
    issues.extend(escape_issues(escape));
    if let Some(issue) = pin_escape_issue {
        issues.push(issue);
    }
    if let Some(issue) = density_issue(facts, density) {
        issues.push(issue);
    }
    if let Some(issue) = crossing_issue(crossings) {
        issues.push(issue);
    }
    if let Some(issue) = board_scale_issue(facts, board_scale) {
        issues.push(issue);
    }
    sort_issues(&mut issues);
    let tier = if !hard_gate_ok
        || dimensions
            .iter()
            .any(|(_, level)| *level == RiskSeverity::High)
    {
        "high"
    } else if dimensions
        .iter()
        .any(|(_, level)| *level == RiskSeverity::Moderate)
    {
        "moderate"
    } else {
        "low"
    };
    let risk = json!({
        "tier": tier,
        "dimensions": {
            "hard_gate": hard_gate_dimension,
            "fine_pitch_escape": escape.risk.as_str(),
            "local_density": density.level.as_str(),
            "airwire_crossings": crossing_severity.as_str(),
            "board_scale": board_scale.as_str(),
        },
        "reason_codes": reason_codes,
        "issues": issues_json(&issues, facts.units_per_um),
        "note": RISK_NOTE,
    });
    (risk, reason_codes)
}

/// Default finite route budget used by layout-feedback estimates when the
/// caller does not supply one.
const DEFAULT_LAYOUT_SCORE_TIME_BUDGET_MS: u64 = 900_000;
/// Budgets reported alongside the requested-budget probability.
const LAYOUT_SCORE_BUDGETS_MS: [u64; 4] = [60_000, 300_000, 900_000, 1_800_000];
/// Conservative calibrated router work throughput, in work units per second,
/// observed on the local D2/D3 benchmark classes. This is a static planning
/// estimate, not a guarantee.
const ROUTER_WORK_UNITS_PER_SECOND: f64 = 2_000_000.0;
/// Average A* corridor expansions per airwire grid step at the planned pitch.
/// A static planning constant for the router's search work, not a runtime
/// measurement.
const A_STAR_NODES_PER_STEP: f64 = 400.0;

fn round_probability(value: f64) -> f64 {
    (value.clamp(0.0, 1.0) * 1_000.0).round() / 1_000.0
}

fn layout_factor(level: &str, high: f64, moderate: f64) -> f64 {
    match level {
        "high" => high,
        "moderate" => moderate,
        _ => 1.0,
    }
}

fn time_budget_factor(budget_ms: u64, estimated_route_ms: f64) -> f64 {
    if estimated_route_ms <= 0.0 {
        return 1.0;
    }
    let budget = u64_to_f64(budget_ms).max(1.0);
    1.0 - (-(budget / estimated_route_ms)).exp()
}

fn time_budget_level(factor: f64) -> &'static str {
    if factor >= 0.8 {
        "sufficient"
    } else if factor >= 0.5 {
        "tight"
    } else {
        "insufficient"
    }
}

fn layout_factor_json(name: &str, level: &str, factor: f64) -> Value {
    json!({
        "name": name,
        "level": level,
        "factor": round_probability(factor),
    })
}

/// Computes a transparent static completion-probability estimate for the
/// current route policy and a finite time budget.
///
/// The model is aligned with the router pipeline: residual connections come
/// from the router connection model, the search space and pitch come from the
/// real adaptive grid builder, and the policy fields match the router
/// defaults (45-degree rule, via DFM, optimizer, refinement and negotiation).
/// Baseline work is the A* corridor search implied by the airwire HPWL at the
/// planned grid pitch. Expected negotiation and rip-up work is the full-grid
/// capacity estimate scaled by failure pressure (`1 - structural`). Fine-pitch
/// and escape, local density, airwire crossings and board scale then scale the
/// completion probability. This is static triage, not a runtime prediction.
#[expect(
    clippy::too_many_lines,
    reason = "the layout probability exposes its router-aligned inputs and factors in one transparent object"
)]
fn layout_score_json(
    hard_gate: &Value,
    risk: &Value,
    board: &Board,
    options: &RouterOptions,
    facts: &BoardFacts,
    requested_budget_ms: Option<u64>,
) -> Value {
    let hard_ok = hard_gate
        .get("ok")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let budget_ms = requested_budget_ms.unwrap_or(DEFAULT_LAYOUT_SCORE_TIME_BUDGET_MS);
    let dimension = |name: &str| {
        risk.pointer(&format!("/dimensions/{name}"))
            .and_then(Value::as_str)
            .unwrap_or("low")
    };
    let fine = dimension("fine_pitch_escape");
    let density = dimension("local_density");
    let crossings = dimension("airwire_crossings");
    let scale = dimension("board_scale");
    let connections = facts.connections.len();
    let layers = board.layers.len().max(1);
    let (base_grid, grid_reason) = crate::grid::build_grid_with_reason(board, &options.map);
    let (grid, refinement_levels) = planning_grid(board, options);
    let grid_cells = grid.cells();
    let capacity_work_units =
        usize_to_f64(connections) * usize_to_f64(grid_cells) * usize_to_f64(layers);
    let hpwl_total_units: i128 = facts.measured.iter().map(|entry| entry.hpwl_units).sum();
    let hpwl_total_mm = length_mm(hpwl_total_units, facts.units_per_um);
    let planned_pitch_um = i64_to_f64(grid.pitch) / facts.units_per_um;
    let airwire_grid_steps = if planned_pitch_um > 0.0 {
        hpwl_total_mm * 1_000.0 / planned_pitch_um
    } else {
        0.0
    };
    let a_star_work_units = airwire_grid_steps * A_STAR_NODES_PER_STEP;
    let structural = if hard_ok {
        if connections == 0 {
            1.0
        } else {
            layout_factor(fine, 0.55, 0.9)
                * layout_factor(density, 0.75, 0.95)
                * layout_factor(crossings, 0.70, 0.9)
                * layout_factor(scale, 0.9, 0.97)
        }
    } else {
        0.0
    };
    let failure_pressure = if hard_ok { 1.0 - structural } else { 1.0 };
    let work_units = a_star_work_units + failure_pressure * capacity_work_units;
    let estimated_route_ms = if work_units <= 0.0 {
        0.0
    } else {
        (work_units / ROUTER_WORK_UNITS_PER_SECOND) * 1_000.0
    };
    let probability_for = |budget: u64| -> f64 {
        if !hard_ok {
            return 0.0;
        }
        if connections == 0 {
            return 1.0;
        }
        round_probability(structural * time_budget_factor(budget, estimated_route_ms))
    };
    let probability = probability_for(budget_ms);
    let percent = probability_percent(probability);
    let band = if !hard_ok {
        "blocked"
    } else if probability >= 0.75 {
        "likely"
    } else if probability >= 0.45 {
        "possible"
    } else {
        "unlikely"
    };
    let (priority, recommended) = if !hard_ok {
        ("required", true)
    } else if probability < 0.45 {
        ("recommended", true)
    } else if probability < 0.75 {
        ("consider", false)
    } else {
        ("none", false)
    };
    let time_factor = time_budget_factor(budget_ms, estimated_route_ms);
    let time_level = time_budget_level(time_factor);
    let mut factor_entries = vec![
        layout_factor_json(
            "hard_gate",
            if hard_ok { "ok" } else { "blocked" },
            if hard_ok { 1.0 } else { 0.0 },
        ),
        layout_factor_json("fine_pitch_escape", fine, layout_factor(fine, 0.55, 0.9)),
        layout_factor_json("local_density", density, layout_factor(density, 0.75, 0.95)),
        layout_factor_json(
            "airwire_crossings",
            crossings,
            layout_factor(crossings, 0.70, 0.9),
        ),
        layout_factor_json("board_scale", scale, layout_factor(scale, 0.9, 0.97)),
        layout_factor_json("time_budget", time_level, time_factor),
    ];
    if connections == 0 && hard_ok {
        factor_entries = vec![
            layout_factor_json("hard_gate", "ok", 1.0),
            layout_factor_json("connections", "none", 1.0),
            layout_factor_json("time_budget", "sufficient", 1.0),
        ];
    }
    let mut budgets = BTreeMap::new();
    for budget in LAYOUT_SCORE_BUDGETS_MS
        .iter()
        .copied()
        .chain(std::iter::once(budget_ms))
    {
        budgets.insert(budget, probability_for(budget));
    }
    let probability_by_budget: BTreeMap<String, f64> = budgets
        .into_iter()
        .map(|(budget, value)| (budget.to_string(), value))
        .collect();
    let mut reasons: Vec<String> = Vec::new();
    if !hard_ok {
        reasons.push("hard gate blocked".to_string());
    }
    for (label, level) in [
        ("fine-pitch/escape", fine),
        ("local density", density),
        ("airwire crossings", crossings),
        ("board scale", scale),
    ] {
        if level != "low" {
            reasons.push(format!("{level} {label}"));
        }
    }
    // A hard-gate failure already zeroes the probability at every budget.
    // Reporting the budget as another blocking reason would imply that more
    // time could unlock routing, which is not true until the gate is fixed.
    if hard_ok && time_factor < 0.8 && estimated_route_ms > 0.0 {
        reasons.push(format!("{time_level} {budget_ms} ms budget"));
    }
    let reason_text = if reasons.is_empty() {
        "no static router-pressure factors".to_string()
    } else {
        reasons.join(", ")
    };
    let summary = if connections == 0 && hard_ok {
        "No residual connections; routing is already complete for this layout.".to_string()
    } else {
        format!(
            "Estimated {percent}% probability of routing all {connections} connection(s) within {budget_ms} ms under the current router policy ({band}); {reason_text}."
        )
    };
    let message = match priority {
        "required" => format!(
            "Hard-gate findings block routing ({reason_text}). Fix the input layout or input data, then re-run layout feedback."
        ),
        "recommended" => format!(
            "Estimated {percent}% completion probability within {budget_ms} ms under the current router policy ({reason_text}). If the layout can be changed, improve the input layout externally and re-run layout feedback before routing; otherwise route with the recommended tuning and expect partial results. rurouting routes the supplied layout and does not move parts."
        ),
        "consider" => format!(
            "Estimated {percent}% completion probability within {budget_ms} ms under the current router policy ({reason_text}). If a layout editor is available, consider improving the input layout before routing, then re-run layout feedback."
        ),
        _ => format!(
            "Estimated {percent}% completion probability within {budget_ms} ms under the current router policy; no layout rework is indicated before routing."
        ),
    };
    let policy = json!({
        "angle_restriction": options.angle_restriction.as_str(),
        "fanout_enabled": options.fanout,
        "max_grid_refinements": options.max_grid_refinements,
        "negotiation_rounds": options.negotiation_rounds,
        "optimizer_enabled": options.optimizer,
        "sequential_retry_enabled": options.sequential_retry_enabled,
        "via_in_pad": options.dfm.via_in_pad,
        "via_touching_pad": options.dfm.via_touching_pad,
    });
    let estimated = json!({
        "connections": connections,
        "layers": layers,
        "base_grid_pitch_um": round_to(i64_to_f64(base_grid.pitch) / facts.units_per_um, 3),
        "base_grid_cells_per_layer": base_grid.cells(),
        "grid_pitch_um": round_to(i64_to_f64(grid.pitch) / facts.units_per_um, 3),
        "grid_pitch_reason": if refinement_levels > 0 { "refinement" } else { grid_reason.as_str() },
        "grid_refinement_levels": refinement_levels,
        "grid_width": grid.width,
        "grid_height": grid.height,
        "grid_cells_per_layer": grid_cells,
        "airwire_grid_steps": round_to(airwire_grid_steps, 0),
        "a_star_nodes_per_step": A_STAR_NODES_PER_STEP,
        "a_star_work_units": round_to(a_star_work_units, 0),
        "capacity_work_units": round_to(capacity_work_units, 0),
        "failure_pressure": round_probability(failure_pressure),
        "work_units": round_to(work_units, 0),
        "throughput_units_per_second": ROUTER_WORK_UNITS_PER_SECOND,
        "estimated_route_ms": round_to(estimated_route_ms, 0),
    });
    json!({
        "schema_version": "rurouting-layout-score/1",
        "semantics": "Estimated probability that the current router policy completes all residual connections within time_budget_ms, from router connections, planned-grid A* work, failure-pressure retries and layout pressure factors.",
        "time_budget_ms": budget_ms,
        "probability": probability,
        "percent": percent,
        "band": band,
        "probability_by_budget_ms": probability_by_budget,
        "structural_factor": round_probability(structural),
        "factors": factor_entries,
        "router_policy": policy,
        "estimated": estimated,
        "optimization": {
            "priority": priority,
            "recommended": recommended,
            "message": message,
            "note": "Advisory static triage only; rurouting does not rework the layout or move parts. Re-run layout feedback after external layout changes and treat route/DRC as ground truth.",
        },
        "summary": summary,
        "note": "Router-aligned static estimate, not a routability guarantee or infeasibility certificate; A* work and retry pressure are planning approximations and route/DRC remains ground truth.",
    })
}

fn design_json(board: &Board, facts: &BoardFacts) -> Value {
    let mut component_refs: BTreeSet<&str> = BTreeSet::new();
    for component in &board.components {
        for place in &component.places {
            component_refs.insert(place.reference.as_str());
        }
    }
    for pad in &board.pads {
        component_refs.insert(pad.pin.component.as_str());
    }
    let placements: usize = board
        .components
        .iter()
        .map(|component| component.places.len())
        .sum();
    json!({
        "name": board.name.as_str(),
        "layers": board.layers.len(),
        "signal_layers": board.layers.iter().filter(|layer| layer.signal).count(),
        "nets": board.nets.len(),
        "components": component_refs.len(),
        "placements": placements,
        "physical_pads": facts.physical_pins.len(),
        "connections": facts.connections.len(),
        "existing_traces": board.traces.len(),
        "existing_vias": board.placed_vias.len(),
        "planes": board.planes.len(),
        "keepouts": board.keepouts.len(),
        "outline_present": facts.outline.valid,
        "board_area_mm2": round_to(facts.outline.area_mm2, 2),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::Value;

    use super::{
        PROFILE_SCHEMA_VERSION, build_board_profile, build_board_profile_with_budget,
        build_board_profile_with_options,
    };
    use crate::engine::RouteConfig;
    use crate::geom::{Point, Shape};
    use crate::intent::{IntentNet, RoutingIntent};
    use crate::model::{
        Board, ClearanceMatrix, ComponentPlacement, Layer, Net, NetClass, Pad, PinKey, Place,
        Plane, Resolution, Trace, Unit,
    };

    fn pin(component: &str, pin: &str) -> PinKey {
        PinKey {
            component: component.to_string(),
            pin: pin.to_string(),
        }
    }

    fn blank_board() -> Board {
        Board {
            name: "test-board".to_string(),
            resolution: Resolution {
                unit: Unit::Um,
                value: 1,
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
                Point::new(20_000, 20_000),
                Point::new(0, 20_000),
            ]],
            pads: Vec::new(),
            nets: Vec::new(),
            classes: vec![NetClass {
                name: "default".to_string(),
                width: 200,
                clearance: 150,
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
            pad_local_clearances: std::collections::HashMap::new(),
            components: Vec::new(),
            default_width: 200,
            default_clearance: 150,
        }
    }

    fn add_placement(board: &mut Board, reference: &str, x: i64, y: i64) {
        board.components.push(ComponentPlacement {
            image: format!("image-{reference}"),
            places: vec![Place {
                reference: reference.to_string(),
                x,
                y,
                front: true,
                rotation: 0.0,
                fixed: false,
            }],
        });
    }

    fn smd_pad(
        net: Option<usize>,
        component: &str,
        pin_name: &str,
        x: i64,
        y: i64,
        radius: i64,
    ) -> Pad {
        Pad {
            net,
            pin: pin(component, pin_name),
            layer: 0,
            is_smd: true,
            shape: Shape::Circle {
                center: Point::new(x, y),
                radius,
            },
        }
    }

    fn clean_two_pin_board() -> Board {
        let mut board = blank_board();
        let first = pin("U1", "1");
        let second = pin("U2", "1");
        board.pads = vec![
            smd_pad(Some(0), "U1", "1", 8_000, 10_000, 500),
            smd_pad(Some(0), "U2", "1", 12_000, 10_000, 500),
        ];
        board.nets = vec![Net {
            name: "SIG".to_string(),
            class: 0,
            pins: vec![first, second],
            fromto: Vec::new(),
        }];
        add_placement(&mut board, "U1", 8_000, 10_000);
        add_placement(&mut board, "U2", 12_000, 10_000);
        board
    }

    fn fine_pitch_board() -> Board {
        let mut board = blank_board();
        let mut pads = Vec::new();
        let mut nets = Vec::new();
        for row in 0..8_i64 {
            let mut pins = Vec::new();
            for column in 0..8_i64 {
                let component = "U1";
                let pin_name = format!("{row}x{column}");
                pads.push(smd_pad(
                    Some(usize::try_from(row).unwrap_or(0)),
                    component,
                    &pin_name,
                    6_000 + column * 500,
                    6_000 + row * 500,
                    125,
                ));
                pins.push(pin(component, &pin_name));
            }
            nets.push(Net {
                name: format!("ROW{row}"),
                class: 0,
                pins,
                fromto: Vec::new(),
            });
        }
        board.pads = pads;
        board.nets = nets;
        board
    }

    fn has_string(value: &Value, needle: &str) -> bool {
        value
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(needle)))
    }

    fn has_issue(profile: &Value, code: &str, component: Option<&str>) -> bool {
        profile
            .pointer("/risk/issues")
            .and_then(Value::as_array)
            .is_some_and(|issues| {
                issues.iter().any(|issue| {
                    issue.get("code").and_then(Value::as_str) == Some(code)
                        && component.is_none_or(|expected| {
                            issue.get("component").and_then(Value::as_str) == Some(expected)
                        })
                })
            })
    }

    fn has_hard_gate_reason(profile: &Value, code: &str, severity: &str) -> bool {
        profile
            .pointer("/hard_gate/reasons")
            .and_then(Value::as_array)
            .is_some_and(|reasons| {
                reasons.iter().any(|reason| {
                    reason.get("code").and_then(Value::as_str) == Some(code)
                        && reason.get("severity").and_then(Value::as_str) == Some(severity)
                })
            })
    }

    fn find_component<'a>(profile: &'a Value, pointer: &str, reference: &str) -> Option<&'a Value> {
        profile
            .pointer(pointer)
            .and_then(Value::as_array)
            .and_then(|items| {
                items
                    .iter()
                    .find(|item| item.get("reference").and_then(Value::as_str) == Some(reference))
            })
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "the clean-board test asserts the complete low-risk profile shape"
    )]
    fn clean_two_pin_board_is_profile_ok_and_low_risk() {
        let board = clean_two_pin_board();
        let profile = build_board_profile(&board, &RouteConfig::default(), None);
        assert_eq!(
            profile.get("schema_version").and_then(Value::as_str),
            Some(PROFILE_SCHEMA_VERSION)
        );
        assert_eq!(
            profile.pointer("/hard_gate/ok").and_then(Value::as_bool),
            Some(true)
        );
        assert!(
            profile
                .pointer("/hard_gate/reasons")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
        );
        assert_eq!(
            profile
                .pointer("/hard_gate/checked")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(5)
        );
        assert_eq!(
            profile
                .pointer("/hard_gate/not_checked")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(4)
        );
        assert_eq!(
            profile
                .pointer("/connectivity/connections")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            profile
                .pointer("/connectivity/pin_connections")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            profile
                .pointer("/connectivity/plane_connections")
                .and_then(Value::as_u64),
            Some(0)
        );
        assert_eq!(
            profile
                .pointer("/design/components")
                .and_then(Value::as_u64),
            Some(2)
        );
        assert_eq!(
            profile
                .pointer("/design/placements")
                .and_then(Value::as_u64),
            Some(2)
        );
        assert_eq!(
            profile
                .pointer("/design/physical_pads")
                .and_then(Value::as_u64),
            Some(2)
        );
        assert_eq!(
            profile
                .pointer("/airwire/connections_measured")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            profile
                .pointer("/airwire/connections_without_airwire")
                .and_then(Value::as_u64),
            Some(0)
        );
        assert_eq!(
            profile.pointer("/risk/tier").and_then(Value::as_str),
            Some("low")
        );
        assert_eq!(
            profile
                .pointer("/risk/dimensions/hard_gate")
                .and_then(Value::as_str),
            Some("ok")
        );
        assert_eq!(
            profile
                .pointer("/risk/dimensions/fine_pitch_escape")
                .and_then(Value::as_str),
            Some("low")
        );
        assert_eq!(
            profile
                .pointer("/risk/dimensions/local_density")
                .and_then(Value::as_str),
            Some("low")
        );
        assert_eq!(
            profile
                .pointer("/risk/dimensions/airwire_crossings")
                .and_then(Value::as_str),
            Some("low")
        );
        assert_eq!(
            profile
                .pointer("/risk/dimensions/board_scale")
                .and_then(Value::as_str),
            Some("low")
        );
        assert_eq!(
            profile
                .pointer("/layout_score/probability")
                .and_then(Value::as_f64),
            Some(1.0)
        );
        assert_eq!(
            profile
                .pointer("/layout_score/band")
                .and_then(Value::as_str),
            Some("likely")
        );
        assert_eq!(
            profile
                .pointer("/layout_score/optimization/priority")
                .and_then(Value::as_str),
            Some("none")
        );
        assert_eq!(
            profile
                .pointer("/layout_score/optimization/recommended")
                .and_then(Value::as_bool),
            Some(false)
        );
        assert!(has_string(
            profile.get("reason_codes").unwrap_or(&Value::Null),
            "profile_ok"
        ));
        assert!(
            profile
                .pointer("/risk/reason_codes")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
        );
        assert!(
            profile
                .pointer("/risk/issues")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
        );
        assert_eq!(
            profile.pointer("/risk/note").and_then(Value::as_str),
            Some(super::RISK_NOTE)
        );
        assert_eq!(
            profile
                .pointer("/connectivity/note")
                .and_then(Value::as_str),
            Some(super::CONNECTIVITY_NOTE)
        );
        assert_eq!(
            profile.pointer("/crossings/method").and_then(Value::as_str),
            Some(super::CROSSINGS_METHOD)
        );
        assert_eq!(
            profile
                .pointer("/density/peak_pins_in_10mm_window")
                .and_then(Value::as_u64),
            Some(2)
        );
        assert!(
            profile
                .pointer("/density/min_pin_pitch_mm")
                .is_some_and(Value::is_null)
        );
        assert_eq!(
            profile
                .pointer("/density/pins_per_100mm2")
                .and_then(Value::as_f64),
            Some(0.5)
        );
    }

    #[test]
    fn missing_outline_fails_hard_gate() {
        let mut board = clean_two_pin_board();
        board.outlines.clear();
        let profile = build_board_profile(&board, &RouteConfig::default(), None);
        assert_eq!(
            profile.pointer("/hard_gate/ok").and_then(Value::as_bool),
            Some(false)
        );
        assert!(has_hard_gate_reason(
            &profile,
            "hard_gate_outline_missing",
            "error"
        ));
        assert_eq!(
            profile
                .pointer("/design/outline_present")
                .and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            profile
                .pointer("/design/board_area_mm2")
                .and_then(Value::as_f64),
            Some(0.0)
        );
        assert_eq!(
            profile
                .pointer("/risk/dimensions/hard_gate")
                .and_then(Value::as_str),
            Some("blocked")
        );
        assert_eq!(
            profile.pointer("/risk/tier").and_then(Value::as_str),
            Some("high")
        );
        assert_eq!(
            profile
                .pointer("/layout_score/band")
                .and_then(Value::as_str),
            Some("blocked")
        );
        assert_eq!(
            profile
                .pointer("/layout_score/probability")
                .and_then(Value::as_f64),
            Some(0.0)
        );
        assert_eq!(
            profile
                .pointer("/layout_score/optimization/priority")
                .and_then(Value::as_str),
            Some("required")
        );
        assert_eq!(
            profile
                .pointer("/layout_score/optimization/recommended")
                .and_then(Value::as_bool),
            Some(true)
        );
        assert!(has_string(
            profile.get("reason_codes").unwrap_or(&Value::Null),
            "profile_blocked"
        ));
        assert!(has_string(
            profile.get("reason_codes").unwrap_or(&Value::Null),
            "risk_blocked_hard_gate"
        ));
        assert!(has_issue(&profile, "hard_gate_outline_missing", None));
    }

    #[test]
    fn blocked_layout_score_does_not_blame_budget() {
        let mut board = clean_two_pin_board();
        board.outlines.clear();
        let profile =
            build_board_profile_with_budget(&board, &RouteConfig::default(), None, Some(1));
        let summary = profile
            .pointer("/layout_score/summary")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(summary.contains("hard gate blocked"), "{summary}");
        assert!(!summary.contains("ms budget"), "{summary}");
        assert_eq!(
            profile
                .pointer("/layout_score/factors")
                .and_then(Value::as_array)
                .and_then(|factors| factors.last())
                .and_then(|factor| factor.get("name"))
                .and_then(Value::as_str),
            Some("time_budget"),
            "the time-budget factor should still be reported"
        );
    }

    #[test]
    fn bad_net_pin_fails_hard_gate_and_counts_dangling_pins() {
        let mut board = clean_two_pin_board();
        board.nets[0].pins.push(pin("U3", "1"));
        let profile = build_board_profile(&board, &RouteConfig::default(), None);
        assert_eq!(
            profile.pointer("/hard_gate/ok").and_then(Value::as_bool),
            Some(false)
        );
        assert!(has_hard_gate_reason(
            &profile,
            "hard_gate_net_pin_integrity",
            "error"
        ));
        assert_eq!(
            profile
                .pointer("/connectivity/dangling_pins")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert!(has_string(
            profile
                .pointer("/connectivity/nets_with_dangling_pins")
                .unwrap_or(&Value::Null),
            "SIG"
        ));
        assert_eq!(
            profile
                .pointer("/connectivity/connections")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            profile
                .pointer("/risk/dimensions/hard_gate")
                .and_then(Value::as_str),
            Some("blocked")
        );
        assert_eq!(
            profile.pointer("/risk/tier").and_then(Value::as_str),
            Some("high")
        );
        assert!(has_issue(
            &profile,
            "hard_gate_net_pin_integrity",
            Some("U3")
        ));
    }

    #[test]
    fn existing_copper_reduces_residual_connections() {
        let mut board = clean_two_pin_board();
        board.pads = vec![
            smd_pad(Some(0), "U1", "1", 5_000, 5_000, 500),
            smd_pad(Some(0), "U1", "2", 10_000, 5_000, 500),
            smd_pad(Some(0), "U1", "3", 15_000, 5_000, 500),
        ];
        board.nets = vec![Net {
            name: "SIG".to_string(),
            class: 0,
            pins: vec![pin("U1", "1"), pin("U1", "2"), pin("U1", "3")],
            fromto: Vec::new(),
        }];
        board.traces = vec![Trace {
            net: 0,
            layer: 0,
            width: 200,
            points: vec![Point::new(5_000, 5_000), Point::new(10_000, 5_000)],
            protected: false,
        }];
        let profile = build_board_profile(&board, &RouteConfig::default(), None);
        assert_eq!(
            profile
                .pointer("/connectivity/connections")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            profile
                .pointer("/connectivity/existing_copper_nets")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            profile
                .pointer("/design/existing_traces")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            profile
                .pointer("/airwire/connections_measured")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            profile.pointer("/hard_gate/ok").and_then(Value::as_bool),
            Some(true)
        );
    }

    #[test]
    fn plane_connections_are_counted_without_airwire() {
        let mut board = blank_board();
        board.pads = vec![
            smd_pad(Some(0), "U1", "1", 5_000, 5_000, 500),
            smd_pad(Some(0), "U1", "2", 12_000, 5_000, 500),
            smd_pad(Some(0), "U1", "3", 16_000, 5_000, 500),
        ];
        board.nets = vec![Net {
            name: "GND".to_string(),
            class: 0,
            pins: vec![pin("U1", "1"), pin("U1", "2"), pin("U1", "3")],
            fromto: Vec::new(),
        }];
        board.planes = vec![Plane {
            net: 0,
            layer: 0,
            shape: Shape::Polygon {
                points: vec![
                    Point::new(4_000, 4_000),
                    Point::new(6_000, 4_000),
                    Point::new(6_000, 6_000),
                    Point::new(4_000, 6_000),
                ],
            },
        }];
        let profile = build_board_profile(&board, &RouteConfig::default(), None);
        assert_eq!(
            profile
                .pointer("/connectivity/connections")
                .and_then(Value::as_u64),
            Some(2)
        );
        assert_eq!(
            profile
                .pointer("/connectivity/pin_connections")
                .and_then(Value::as_u64),
            Some(0)
        );
        assert_eq!(
            profile
                .pointer("/connectivity/plane_connections")
                .and_then(Value::as_u64),
            Some(2)
        );
        assert_eq!(
            profile
                .pointer("/connectivity/existing_copper_nets")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            profile
                .pointer("/airwire/connections_measured")
                .and_then(Value::as_u64),
            Some(0)
        );
        assert_eq!(
            profile
                .pointer("/airwire/connections_without_airwire")
                .and_then(Value::as_u64),
            Some(2)
        );
        assert_eq!(
            profile
                .pointer("/airwire/hpwl_total_mm")
                .and_then(Value::as_f64),
            Some(0.0)
        );
        assert_eq!(
            profile
                .pointer("/crossings/connections_measured")
                .and_then(Value::as_u64),
            Some(0)
        );
        assert_eq!(
            profile.pointer("/hard_gate/ok").and_then(Value::as_bool),
            Some(true)
        );
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "the synthetic fine-pitch test asserts escape, density, risk and layout-score shape together"
    )]
    fn synthetic_fine_pitch_fixture_reports_high_escape_and_density() {
        let board = fine_pitch_board();
        let profile = build_board_profile(&board, &RouteConfig::default(), None);
        assert_eq!(
            profile.pointer("/hard_gate/ok").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            profile.pointer("/escape/risk").and_then(Value::as_str),
            Some("high")
        );
        assert_eq!(
            profile
                .pointer("/escape/high_risk_component_count")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert!(
            profile
                .pointer("/escape/fine_pitch_component_count")
                .and_then(Value::as_u64)
                .is_some_and(|count| count >= 1)
        );
        assert_eq!(
            profile
                .pointer("/escape/fine_pitch_components/0/reference")
                .and_then(Value::as_str),
            Some("U1")
        );
        assert_eq!(
            profile
                .pointer("/escape/fine_pitch_components/0/risk")
                .and_then(Value::as_str),
            Some("high")
        );
        assert_eq!(
            profile
                .pointer("/escape/fine_pitch_components/0/min_pin_pitch_mm")
                .and_then(Value::as_f64),
            Some(0.5)
        );
        assert_eq!(
            profile
                .pointer("/density/peak_pins_in_10mm_window")
                .and_then(Value::as_u64),
            Some(64)
        );
        assert_eq!(
            profile
                .pointer("/density/pins_per_component_max")
                .and_then(Value::as_u64),
            Some(64)
        );
        assert_eq!(
            profile
                .pointer("/density/min_pin_pitch_mm")
                .and_then(Value::as_f64),
            Some(0.5)
        );
        assert_eq!(
            profile
                .pointer("/risk/dimensions/fine_pitch_escape")
                .and_then(Value::as_str),
            Some("high")
        );
        assert_eq!(
            profile
                .pointer("/risk/dimensions/local_density")
                .and_then(Value::as_str),
            Some("high")
        );
        assert_eq!(
            profile.pointer("/risk/tier").and_then(Value::as_str),
            Some("high")
        );
        let codes = profile.get("reason_codes").unwrap_or(&Value::Null);
        assert!(has_string(codes, "profile_ok"));
        assert!(has_string(codes, "risk_high_fine_pitch_escape"));
        assert!(has_string(codes, "risk_high_local_density"));
        assert_eq!(
            profile
                .pointer("/layout_score/band")
                .and_then(Value::as_str),
            Some("unlikely")
        );
        assert_eq!(
            profile
                .pointer("/layout_score/optimization/priority")
                .and_then(Value::as_str),
            Some("recommended")
        );
        assert_eq!(
            profile
                .pointer("/layout_score/optimization/recommended")
                .and_then(Value::as_bool),
            Some(true)
        );
        assert!(
            profile
                .pointer("/layout_score/probability")
                .and_then(Value::as_f64)
                .is_some_and(|value| (0.35..0.45).contains(&value))
        );
        let tight_budget =
            build_board_profile_with_budget(&board, &RouteConfig::default(), None, Some(1_000));
        assert_eq!(
            tight_budget
                .pointer("/layout_score/time_budget_ms")
                .and_then(Value::as_u64),
            Some(1_000)
        );
        assert!(
            tight_budget
                .pointer("/layout_score/probability")
                .and_then(Value::as_f64)
                .is_some_and(|value| value < 0.41),
            "a tighter time budget must lower the completion probability"
        );
        assert!(has_issue(&profile, "fine_pitch_escape_risk", Some("U1")));
        assert!(has_issue(&profile, "local_pin_density_risk", Some("U1")));
        assert_eq!(
            profile
                .pointer("/connectivity/connections")
                .and_then(Value::as_u64),
            Some(56)
        );
        assert_eq!(
            profile
                .pointer("/crossings/estimated_foreign_crossings")
                .and_then(Value::as_u64),
            Some(0)
        );
    }

    #[test]
    fn crossing_estimate_counts_foreign_airwire_intersections() {
        let mut board = blank_board();
        board.pads = vec![
            smd_pad(Some(0), "A1", "1", 4_000, 4_000, 500),
            smd_pad(Some(0), "A2", "1", 12_000, 12_000, 500),
            smd_pad(Some(1), "B1", "1", 4_000, 12_000, 500),
            smd_pad(Some(1), "B2", "1", 12_000, 4_000, 500),
        ];
        board.nets = vec![
            Net {
                name: "NET_A".to_string(),
                class: 0,
                pins: vec![pin("A1", "1"), pin("A2", "1")],
                fromto: Vec::new(),
            },
            Net {
                name: "NET_B".to_string(),
                class: 0,
                pins: vec![pin("B1", "1"), pin("B2", "1")],
                fromto: Vec::new(),
            },
        ];
        let profile = build_board_profile(&board, &RouteConfig::default(), None);
        assert_eq!(
            profile
                .pointer("/crossings/estimated_foreign_crossings")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            profile
                .pointer("/crossings/connections_measured")
                .and_then(Value::as_u64),
            Some(2)
        );
        assert_eq!(
            profile
                .pointer("/crossings/crossings_per_connection")
                .and_then(Value::as_f64),
            Some(0.5)
        );
        assert_eq!(
            profile
                .pointer("/risk/dimensions/airwire_crossings")
                .and_then(Value::as_str),
            Some("moderate")
        );
        assert_eq!(
            profile.pointer("/risk/tier").and_then(Value::as_str),
            Some("moderate")
        );
        assert!(has_issue(&profile, "airwire_crossing_pressure", None));
        assert!(has_string(
            profile.get("reason_codes").unwrap_or(&Value::Null),
            "risk_moderate_airwire_crossings"
        ));
    }

    #[test]
    fn output_is_deterministic_and_options_api_matches_config_api() {
        let board = fine_pitch_board();
        let config = RouteConfig::default();
        let first = build_board_profile(&board, &config, None);
        let second = build_board_profile(&board, &config, None);
        let serialized_first =
            serde_json::to_string(&first).unwrap_or_else(|_| String::from("unserializable"));
        let serialized_second =
            serde_json::to_string(&second).unwrap_or_else(|_| String::from("unserializable"));
        assert_eq!(serialized_first, serialized_second);
        let options = config.to_router_options(&board);
        let via_options = build_board_profile_with_options(&board, &options, None);
        let serialized_options =
            serde_json::to_string(&via_options).unwrap_or_else(|_| String::from("unserializable"));
        assert_eq!(serialized_first, serialized_options);
    }

    #[test]
    fn options_api_keeps_ignored_net_classes() {
        let board = clean_two_pin_board();
        let config = RouteConfig {
            ignore_net_classes: vec!["default".to_string()],
            ..RouteConfig::default()
        };
        let options = config.to_router_options(&board);
        let profile = build_board_profile_with_options(&board, &options, None);
        assert_eq!(
            profile
                .pointer("/connectivity/connections")
                .and_then(Value::as_u64),
            Some(0)
        );
        assert!(has_string(
            profile
                .pointer("/connectivity/ignored_classes")
                .unwrap_or(&Value::Null),
            "default"
        ));
        assert_eq!(
            profile
                .pointer("/airwire/connections_measured")
                .and_then(Value::as_u64),
            Some(0)
        );
        assert_eq!(
            profile
                .pointer("/airwire/connections_without_airwire")
                .and_then(Value::as_u64),
            Some(0)
        );
    }

    #[test]
    fn profile_reports_pin_escape_preflight() {
        let board = clean_two_pin_board();
        let profile = build_board_profile(&board, &RouteConfig::default(), None);
        assert_eq!(
            profile
                .pointer("/pin_escape/connections")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            profile
                .pointer("/pin_escape/reachable_connections")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            profile
                .pointer("/pin_escape/unreachable_connections")
                .and_then(Value::as_u64),
            Some(0)
        );
        assert_eq!(
            profile
                .pointer("/pin_escape/by_class/0/class")
                .and_then(Value::as_str),
            Some("default")
        );
        assert!(!has_issue(&profile, "pin_escape_unreachable", None));
        assert_eq!(
            profile
                .pointer("/pin_escape/unreachable_pin_refs")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(0)
        );
        assert!(
            profile
                .pointer("/pin_escape/pad_escape")
                .is_some_and(Value::is_null)
        );
        let escape = build_board_profile(
            &board,
            &RouteConfig {
                pad_escape_width_um: Some(100.0),
                ..RouteConfig::default()
            },
            None,
        );
        assert_eq!(
            escape
                .pointer("/pin_escape/pad_escape/width_um")
                .and_then(Value::as_f64),
            Some(100.0)
        );
        assert_eq!(
            escape
                .pointer("/pin_escape/pad_escape/recoverable_connections")
                .and_then(Value::as_u64),
            Some(0)
        );
        assert_eq!(
            escape
                .pointer("/pin_escape/pad_escape/reachable_connections")
                .and_then(Value::as_u64),
            Some(1)
        );
    }

    #[test]
    fn profile_accounts_for_edge_findings_in_placement_breakdown() {
        let mut board = clean_two_pin_board();
        board.pads[0].shape = Shape::Circle {
            center: Point::new(200, 10_000),
            radius: 500,
        };
        let profile = build_board_profile(&board, &RouteConfig::default(), None);
        let message = profile
            .pointer("/hard_gate/reasons/0/message")
            .and_then(Value::as_str)
            .unwrap_or("");
        assert!(
            message.contains("1 other finding(s) are not placement-fixable"),
            "edge findings must be accounted for: {message}"
        );
        assert!(
            !has_issue(&profile, "fixed_input_drc_intra_footprint", None),
            "an edge-only finding has no intra-footprint share"
        );
    }

    #[test]
    fn ignored_net_classes_scope_the_fixed_input_hard_gate() {
        let mut board = blank_board();
        board.pads = vec![
            smd_pad(Some(0), "U1", "1", 8_000, 10_000, 500),
            smd_pad(Some(0), "U2", "1", 12_000, 10_000, 500),
            smd_pad(Some(1), "U3", "1", 8_900, 10_000, 500),
            smd_pad(Some(1), "U4", "1", 15_000, 10_000, 500),
        ];
        board.nets = vec![
            Net {
                name: "SIG".to_string(),
                class: 0,
                pins: vec![pin("U1", "1"), pin("U2", "1")],
                fromto: Vec::new(),
            },
            Net {
                name: "GND".to_string(),
                class: 1,
                pins: vec![pin("U3", "1"), pin("U4", "1")],
                fromto: Vec::new(),
            },
        ];
        board.classes[0].nets = vec![0];
        board.classes.push(NetClass {
            name: "SKIP".to_string(),
            width: 200,
            clearance: 500,
            nets: vec![1],
            explicit_clearance: true,
            use_via: None,
            via_drill: None,
        });
        for (reference, x) in [("U1", 8_000), ("U2", 12_000), ("U3", 8_900), ("U4", 15_000)] {
            add_placement(&mut board, reference, x, 10_000);
        }

        let default = build_board_profile(&board, &RouteConfig::default(), None);
        assert_eq!(
            default.pointer("/hard_gate/ok").and_then(Value::as_bool),
            Some(false)
        );
        assert!(has_hard_gate_reason(
            &default,
            "hard_gate_fixed_input_drc",
            "error"
        ));

        let config = RouteConfig {
            ignore_net_classes: vec!["SKIP".to_string()],
            ..RouteConfig::default()
        };
        let scoped = build_board_profile(&board, &config, None);
        assert_eq!(
            scoped.pointer("/hard_gate/ok").and_then(Value::as_bool),
            Some(true),
            "ignored-class fixed DRC must not block the hard gate"
        );
        assert!(!has_hard_gate_reason(
            &scoped,
            "hard_gate_fixed_input_drc",
            "error"
        ));
        assert!(has_hard_gate_reason(
            &scoped,
            "hard_gate_ignored_class_drc",
            "warning"
        ));
        assert_eq!(
            scoped
                .pointer("/connectivity/connections")
                .and_then(Value::as_u64),
            Some(1)
        );
    }

    #[test]
    fn routing_intent_pour_net_stays_in_real_drc_and_out_of_connections() {
        let mut board = blank_board();
        board.pads = vec![
            smd_pad(Some(0), "U1", "1", 8_000, 10_000, 500),
            smd_pad(Some(0), "U2", "1", 12_000, 10_000, 500),
            smd_pad(Some(1), "U3", "1", 8_900, 10_000, 500),
            smd_pad(Some(1), "U4", "1", 15_000, 10_000, 500),
        ];
        board.nets = vec![
            Net {
                name: "SIG".to_string(),
                class: 0,
                pins: vec![pin("U1", "1"), pin("U2", "1")],
                fromto: Vec::new(),
            },
            Net {
                name: "GND".to_string(),
                class: 1,
                pins: vec![pin("U3", "1"), pin("U4", "1")],
                fromto: Vec::new(),
            },
        ];
        board.classes[0].nets = vec![0];
        board.classes.push(NetClass {
            name: "SKIP".to_string(),
            width: 200,
            clearance: 500,
            nets: vec![1],
            explicit_clearance: true,
            use_via: None,
            via_drill: None,
        });
        for (reference, x) in [("U1", 8_000), ("U2", 12_000), ("U3", 8_900), ("U4", 15_000)] {
            add_placement(&mut board, reference, x, 10_000);
        }
        let config = RouteConfig {
            ignore_net_classes: vec!["SKIP".to_string()],
            routing_intent: RoutingIntent {
                schema: Some("easyeda-routing-intent/1".to_string()),
                pour_nets: vec![IntentNet {
                    net: "GND".to_string(),
                    router_action: "do-not-route".to_string(),
                    connection: None,
                    unrouted_status: None,
                    drc: None,
                }],
                fixed_obstacle_nets: Vec::new(),
            },
            ..RouteConfig::default()
        };
        let profile = build_board_profile(&board, &config, None);
        assert_eq!(
            profile
                .pointer("/connectivity/connections")
                .and_then(Value::as_u64),
            Some(1),
            "the pour-deferred net must not be a routing connection target"
        );
        assert!(has_string(
            profile
                .pointer("/connectivity/pour_deferred_nets")
                .unwrap_or(&Value::Null),
            "GND"
        ));
        assert!(has_string(
            profile
                .pointer("/connectivity/do_not_route_nets")
                .unwrap_or(&Value::Null),
            "GND"
        ));
        assert_eq!(
            profile
                .pointer("/connectivity/routing_intent/schema")
                .and_then(Value::as_str),
            Some("easyeda-routing-intent/1")
        );
        // The ignored class no longer hides GND's real fixed-input DRC.
        assert_eq!(
            profile.pointer("/hard_gate/ok").and_then(Value::as_bool),
            Some(false),
            "pour-deferred copper must stay in real DRC"
        );
        assert!(has_hard_gate_reason(
            &profile,
            "hard_gate_fixed_input_drc",
            "error"
        ));
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "the reference-board test asserts every 0496 acceptance metric"
    )]
    fn local_0496_profile_reports_high_risk_when_reference_is_present() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let path = root.join(
            "reference/pcbworld_data_d3c/pcbench/exacad_sorted_dsn/0496_kitspace_f-91w/processed_v9_guide_v3_unrouted.dsn",
        );
        let Ok(text) = std::fs::read_to_string(&path) else {
            return;
        };
        let (board, _diagnostics, fixed_copper) = match crate::dsn::parse_dsn_with_fixed_copper_map(
            &text,
            "0496_kitspace_f-91w",
            &BTreeMap::new(),
        ) {
            Ok(parsed) => parsed,
            Err(error) => panic!("parse {}: {error}", path.display()),
        };
        let profile = build_board_profile(&board, &RouteConfig::default(), Some(&fixed_copper));
        if std::env::var_os("RURROUTING_PROFILE_DUMP").is_some() {
            let pretty = serde_json::to_string_pretty(&profile)
                .unwrap_or_else(|_| String::from("unserializable profile"));
            println!("{pretty}");
        }
        assert_eq!(
            profile.pointer("/hard_gate/ok").and_then(Value::as_bool),
            Some(true)
        );
        assert!(!has_hard_gate_reason(
            &profile,
            "hard_gate_dfm_coverage",
            "error"
        ));
        assert!(has_hard_gate_reason(
            &profile,
            "hard_gate_dfm_coverage",
            "warning"
        ));
        assert_eq!(
            profile
                .pointer("/connectivity/connections")
                .and_then(Value::as_u64),
            Some(83)
        );
        assert_eq!(
            profile
                .pointer("/connectivity/pin_connections")
                .and_then(Value::as_u64),
            Some(83)
        );
        assert_eq!(
            profile
                .pointer("/connectivity/plane_connections")
                .and_then(Value::as_u64),
            Some(0)
        );
        assert_eq!(
            profile
                .pointer("/connectivity/dangling_pins")
                .and_then(Value::as_u64),
            Some(0)
        );
        assert_eq!(
            profile
                .pointer("/connectivity/existing_copper_nets")
                .and_then(Value::as_u64),
            Some(0)
        );
        assert_eq!(
            profile
                .pointer("/design/physical_pads")
                .and_then(Value::as_u64),
            Some(160)
        );
        assert_eq!(
            profile
                .pointer("/design/components")
                .and_then(Value::as_u64),
            Some(37)
        );
        assert_eq!(
            profile
                .pointer("/design/placements")
                .and_then(Value::as_u64),
            Some(37)
        );
        assert_eq!(
            profile
                .pointer("/airwire/connections_measured")
                .and_then(Value::as_u64),
            Some(83)
        );
        assert_eq!(
            profile
                .pointer("/airwire/connections_without_airwire")
                .and_then(Value::as_u64),
            Some(0)
        );
        assert_eq!(
            profile
                .pointer("/crossings/connections_measured")
                .and_then(Value::as_u64),
            Some(83)
        );
        assert_eq!(
            profile.pointer("/escape/risk").and_then(Value::as_str),
            Some("high")
        );
        assert_eq!(
            profile
                .pointer("/escape/high_risk_component_count")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert!(
            profile
                .pointer("/escape/fine_pitch_component_count")
                .and_then(Value::as_u64)
                .is_some_and(|count| count >= 2)
        );
        let u1 =
            find_component(&profile, "/escape/fine_pitch_components", "U1").unwrap_or(&Value::Null);
        assert_eq!(u1.get("pins").and_then(Value::as_u64), Some(80));
        assert_eq!(
            u1.get("min_pin_pitch_mm").and_then(Value::as_f64),
            Some(0.5)
        );
        assert_eq!(u1.get("risk").and_then(Value::as_str), Some("high"));
        assert_eq!(
            profile
                .pointer("/density/pins_per_component_max")
                .and_then(Value::as_u64),
            Some(80)
        );
        assert!(
            profile
                .pointer("/density/peak_pins_in_10mm_window")
                .and_then(Value::as_u64)
                .is_some_and(|peak| peak >= 24)
        );
        assert_eq!(
            profile.pointer("/risk/tier").and_then(Value::as_str),
            Some("high")
        );
        assert_eq!(
            profile
                .pointer("/risk/dimensions/hard_gate")
                .and_then(Value::as_str),
            Some("ok")
        );
        assert_eq!(
            profile
                .pointer("/risk/dimensions/fine_pitch_escape")
                .and_then(Value::as_str),
            Some("high")
        );
        assert_eq!(
            profile
                .pointer("/risk/dimensions/local_density")
                .and_then(Value::as_str),
            Some("high")
        );
        let codes = profile.get("reason_codes").unwrap_or(&Value::Null);
        assert!(has_string(codes, "profile_ok"));
        assert!(has_string(codes, "risk_high_fine_pitch_escape"));
        assert!(has_string(codes, "risk_high_local_density"));
        assert!(has_issue(&profile, "fine_pitch_escape_risk", Some("U1")));
        assert!(has_issue(&profile, "local_pin_density_risk", None));
        assert_eq!(
            profile
                .pointer("/layout_score/band")
                .and_then(Value::as_str),
            Some("unlikely")
        );
        assert_eq!(
            profile
                .pointer("/layout_score/percent")
                .and_then(Value::as_u64),
            Some(27)
        );
        assert_eq!(
            profile
                .pointer("/layout_score/optimization/priority")
                .and_then(Value::as_str),
            Some("recommended")
        );
        assert_eq!(
            profile
                .pointer("/layout_score/optimization/recommended")
                .and_then(Value::as_bool),
            Some(true)
        );
        assert!(
            profile
                .pointer("/layout_score/probability")
                .and_then(Value::as_f64)
                .is_some_and(|value| (0.27..0.28).contains(&value))
        );
        assert_eq!(
            profile
                .pointer("/layout_score/estimated/a_star_nodes_per_step")
                .and_then(Value::as_f64),
            Some(400.0)
        );
        assert!(
            profile
                .pointer("/layout_score/estimated/airwire_grid_steps")
                .and_then(Value::as_f64)
                .is_some_and(|steps| steps > 0.0)
        );
        assert!(
            profile
                .pointer("/layout_score/estimated/work_units")
                .and_then(Value::as_f64)
                .zip(
                    profile
                        .pointer("/layout_score/estimated/a_star_work_units")
                        .and_then(Value::as_f64)
                )
                .is_some_and(|(work, a_star)| work > a_star),
            "expected negotiation/rip-up work must exceed the baseline A* work"
        );
        assert_eq!(
            profile
                .pointer("/layout_score/estimated/failure_pressure")
                .and_then(Value::as_f64),
            Some(0.72)
        );
        assert_eq!(
            profile.pointer("/risk/note").and_then(Value::as_str),
            Some(super::RISK_NOTE)
        );
        println!(
            "0496: tier={} connections={} hard_gate_ok={} escape={} density={} crossings={} reason_codes={}",
            profile
                .pointer("/risk/tier")
                .and_then(Value::as_str)
                .unwrap_or("?"),
            profile
                .pointer("/connectivity/connections")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            profile
                .pointer("/hard_gate/ok")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            profile
                .pointer("/escape/risk")
                .and_then(Value::as_str)
                .unwrap_or("?"),
            profile
                .pointer("/risk/dimensions/local_density")
                .and_then(Value::as_str)
                .unwrap_or("?"),
            profile
                .pointer("/crossings/estimated_foreign_crossings")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            serde_json::to_string(codes).unwrap_or_default(),
        );
    }

    #[test]
    fn local_d_star_0045_hard_gate_passes_after_exact_clearance_fix() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let dsn = root.join(
            "reference/pcbworld_data_d_star/d3a/dsn/0045_retroreflectors_TANGOFLOCK/processed_v9_guide_v3_unrouted.dsn",
        );
        let project = root.join(
            "reference/pcbworld_data_d_star/d3a/boards/0045_retroreflectors_TANGOFLOCK/processed_v9_guide_v3.kicad_pro",
        );
        let pcb = root.join(
            "reference/pcbworld_data_d_star/d3a/boards/0045_retroreflectors_TANGOFLOCK/processed_v9_guide_v3_unrouted.kicad_pcb",
        );
        if !dsn.is_file() || !project.is_file() || !pcb.is_file() {
            return;
        }
        let loaded = match crate::engine::load_design_with_fixed_copper(
            &[dsn, project, pcb],
            &BTreeMap::new(),
        ) {
            Ok(loaded) => loaded,
            Err(error) => panic!("load 0045: {error}"),
        };
        let profile = build_board_profile(
            &loaded.board,
            &RouteConfig::default(),
            Some(&loaded.fixed_copper),
        );
        // 0045's only fixed-input DRC finding was a gap exactly equal to the
        // required clearance. A positive clearance is a minimum, so the board
        // now passes the hard gate instead of being reported as blocked.
        assert_eq!(
            profile.pointer("/hard_gate/ok").and_then(Value::as_bool),
            Some(true)
        );
        assert!(!has_hard_gate_reason(
            &profile,
            "hard_gate_fixed_input_drc",
            "error"
        ));
        assert_eq!(
            profile
                .pointer("/layout_score/band")
                .and_then(Value::as_str),
            Some("likely")
        );
        assert_eq!(
            profile
                .pointer("/layout_score/probability")
                .and_then(Value::as_f64),
            Some(0.97)
        );
        assert_eq!(
            profile
                .pointer("/layout_score/optimization/priority")
                .and_then(Value::as_str),
            Some("none")
        );
    }
}
