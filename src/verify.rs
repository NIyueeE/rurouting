//! Independent DSN-to-SES exact DRC verification.
//!
//! The verifier reloads the original design, parses the emitted Specctra SES
//! session with [`crate::ses::parse_ses`], reconstructs the placement-adjusted
//! board and the newly routed copper, and runs the exact DRC engine
//! [`crate::drc::check_board_with_options`] against the original design rules
//! and DFM options. It then compares the reloaded result with the in-memory
//! route DRC and with the in-memory routed geometry.
//!
//! Independence here means independence from routing state and from the
//! in-memory copper objects: the design is reloaded from its source, the SES
//! is re-parsed from its serialized text and the compare is against the
//! in-memory result. The exact geometry engine in [`crate::drc`] is shared, not
//! reimplemented.
//!
//! Fixed-copper classification: [`crate::ses::write_ses`] writes pre-existing
//! board copper and routed copper together in `network_out`, and only copper
//! marked (type protect) carries a marker. The verifier therefore matches SES
//! wires and vias one-to-one against the reloaded board's existing copper by
//! net, layer, width and points (wires) or net, padstack and center (vias).
//! Matched entries are fixed copper and are never added to the board again;
//! unmatched entries are the routed copper passed to DRC as new copper.
//! Protection flags are matched first and then checked separately so a dropped
//! or added protect marker is reported as a mismatch without double-counting
//! the fixed geometry.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;

use serde_json::{Value, json};

use crate::drc::{self, DrcReport};
use crate::engine::RouteConfig;
use crate::geom::{Point, Shape};
use crate::model::{Board, Diagnostic, Resolution, Trace, Via};
use crate::placement;
use crate::ses::{self, SesScale, SesSession};

/// Schema identifier of the structured verification report.
pub const SES_VERIFICATION_SCHEMA: &str = "rurouting-ses-verification/1";

/// SES verification policy selected by `--verify_ses` / `verify_ses`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VerifySesMode {
    /// Default: verify every routed run. A report or DRC request reports and
    /// gates on the verification result; a bare `-do` route verifies silently
    /// and gates only on verification failure, so DFM findings do not change
    /// pure-route output or exit status.
    #[default]
    Auto,
    /// Always verify, force routing when no output was requested, and gate on
    /// both verification failure and non-clean DRC regardless of outputs.
    Always,
    /// Never verify.
    Never,
}

impl VerifySesMode {
    /// Canonical option value echoed by reports (`auto`, `always`, `never`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Always => "always",
            Self::Never => "never",
        }
    }

    /// Parses `auto`, `always`/`true` or `never`/`false` (case-insensitive;
    /// boolean synonyms `1`/`0`, `on`/`off` and `yes`/`no` are accepted).
    ///
    /// # Errors
    ///
    /// Returns a human-readable error for any other value.
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" | "default" => Ok(Self::Auto),
            "always" | "true" | "1" | "on" | "yes" => Ok(Self::Always),
            "never" | "false" | "0" | "off" | "no" => Ok(Self::Never),
            _ => Err(format!(
                "invalid verify_ses mode '{value}': expected auto, always/true or never/false"
            )),
        }
    }
}

const SECTION_HEADER: &str = "header";
const SECTION_RESOLUTION: &str = "resolution";
const SECTION_PLACEMENT: &str = "placement";
const SECTION_COPPER: &str = "copper";
const SECTION_LIBRARY: &str = "library";
const SECTION_DRC: &str = "drc";
const SECTIONS: [&str; 6] = [
    SECTION_HEADER,
    SECTION_RESOLUTION,
    SECTION_PLACEMENT,
    SECTION_COPPER,
    SECTION_LIBRARY,
    SECTION_DRC,
];

/// In-memory route data used to compare the reloaded SES against the route.
#[derive(Debug, Clone, Copy)]
pub struct ExpectedRoute<'a> {
    /// Post-placement board used by the in-memory route and DRC.
    pub board: &'a Board,
    /// Newly routed traces returned by the router.
    pub traces: &'a [Trace],
    /// Newly routed vias returned by the router.
    pub vias: &'a [Via],
    /// In-memory DRC report, already scoped with ignore classes and intent.
    pub report: &'a DrcReport,
}

/// One structured verification finding.
#[derive(Debug, Clone)]
struct Mismatch {
    section: &'static str,
    code: &'static str,
    message: String,
    detail: Value,
}

fn mismatch(
    section: &'static str,
    code: &'static str,
    message: impl Into<String>,
    detail: Value,
) -> Mismatch {
    Mismatch {
        section,
        code,
        message: message.into(),
        detail,
    }
}

struct ResolutionReport {
    design: Resolution,
    placement: Option<Resolution>,
    routes: Option<Resolution>,
    placement_scale: f64,
    routes_scale: f64,
    matches_design: bool,
}

struct PlacementReport {
    design_places: usize,
    ses_places: usize,
    in_memory_places: Option<usize>,
    matched_places: usize,
    moved_places: usize,
    moved: Vec<Value>,
}

struct CopperReport {
    ses_wires: usize,
    ses_vias: usize,
    fixed_wires_expected: usize,
    fixed_wires_matched: usize,
    fixed_wires_match: bool,
    fixed_vias_expected: usize,
    fixed_vias_matched: usize,
    fixed_vias_match: bool,
    routed_wires: usize,
    routed_vias: usize,
    expected_routed_wires: Option<usize>,
    expected_routed_vias: Option<usize>,
    routed_wires_match: Option<bool>,
    routed_vias_match: Option<bool>,
    protected_routed_wires: usize,
    protected_routed_vias: usize,
}

struct LibraryReport {
    design: usize,
    ses: usize,
    matched: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct DrcCounts {
    violations: usize,
    fixed_input_violations: usize,
    ignored_class_violations: usize,
    new_copper_violations: usize,
    fixed_input_clearance_violations: usize,
    same_footprint_violations: usize,
    placement_fixable_violations: usize,
    items_checked: usize,
    fixed_input_dfm_findings: usize,
}

impl DrcCounts {
    fn from_report(report: &DrcReport) -> Self {
        Self {
            violations: report.violations.len(),
            fixed_input_violations: report.fixed_input_violations.len(),
            ignored_class_violations: report.ignored_class_violations.len(),
            new_copper_violations: report.new_copper_violations(),
            fixed_input_clearance_violations: report.fixed_input_clearance_violations(),
            same_footprint_violations: report.same_footprint_violations(),
            placement_fixable_violations: report.placement_fixable_violations(),
            items_checked: report.items_checked,
            fixed_input_dfm_findings: report.fixed_input_dfm_findings,
        }
    }

    fn to_json(self) -> Value {
        json!({
            "violations": self.violations,
            "fixed_input_violations": self.fixed_input_violations,
            "ignored_class_violations": self.ignored_class_violations,
            "new_copper_violations": self.new_copper_violations,
            "fixed_input_clearance_violations": self.fixed_input_clearance_violations,
            "same_footprint_violations": self.same_footprint_violations,
            "placement_fixable_violations": self.placement_fixable_violations,
            "items_checked": self.items_checked,
            "fixed_input_dfm_findings": self.fixed_input_dfm_findings,
        })
    }
}

struct DrcVerification {
    ses: Value,
    in_memory: Option<Value>,
    agreement: Option<bool>,
    ses_counts: DrcCounts,
    in_memory_counts: Option<DrcCounts>,
}

/// Result of verifying one serialized SES session against a design.
pub struct SesVerification {
    session: String,
    base_design: Option<String>,
    resolution: ResolutionReport,
    placement: PlacementReport,
    copper: CopperReport,
    library: LibraryReport,
    drc: DrcVerification,
    mismatches: Vec<Mismatch>,
    diagnostics: Vec<Diagnostic>,
    report: DrcReport,
}

impl SesVerification {
    /// Returns true when no structural, round-trip or DRC-agreement mismatch
    /// was found.
    #[must_use]
    pub fn verified(&self) -> bool {
        self.mismatches.is_empty()
    }

    /// Returns true when the reloaded SES DRC found no blocking violation.
    #[must_use]
    pub fn drc_clean(&self) -> bool {
        self.report.is_clean()
    }

    /// Returns the DRC report produced from the reloaded SES geometry.
    #[must_use]
    pub fn report(&self) -> &DrcReport {
        &self.report
    }

    /// Returns the verification diagnostics emitted with the report.
    #[must_use]
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    /// Serialises the structured report.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let verified = self.verified();
        let mut by_section = serde_json::Map::new();
        for section in SECTIONS {
            let count = self
                .mismatches
                .iter()
                .filter(|entry| entry.section == section)
                .count();
            by_section.insert(section.to_string(), json!(count));
        }
        let section_count = |section: &str| {
            self.mismatches
                .iter()
                .filter(|entry| entry.section == section)
                .count()
        };
        json!({
            "schema": SES_VERIFICATION_SCHEMA,
            "status": if verified { "passed" } else { "failed" },
            "verified": verified,
            "drc_clean": self.drc_clean(),
            "session": self.session,
            "base_design": self.base_design,
            "resolution": {
                "design": resolution_json(self.resolution.design),
                "placement": self.resolution.placement.map(resolution_json),
                "routes": self.resolution.routes.map(resolution_json),
                "placement_scale": self.resolution.placement_scale,
                "routes_scale": self.resolution.routes_scale,
                "matches_design": self.resolution.matches_design,
            },
            "placement": {
                "design_places": self.placement.design_places,
                "ses_places": self.placement.ses_places,
                "in_memory_places": self.placement.in_memory_places,
                "matched_places": self.placement.matched_places,
                "moved_places": self.placement.moved_places,
                "moved": self.placement.moved,
                "mismatches": section_count(SECTION_PLACEMENT),
            },
            "copper": {
                "ses_wires": self.copper.ses_wires,
                "ses_vias": self.copper.ses_vias,
                "fixed_wires_expected": self.copper.fixed_wires_expected,
                "fixed_wires_matched": self.copper.fixed_wires_matched,
                "fixed_wires_match": self.copper.fixed_wires_match,
                "fixed_vias_expected": self.copper.fixed_vias_expected,
                "fixed_vias_matched": self.copper.fixed_vias_matched,
                "fixed_vias_match": self.copper.fixed_vias_match,
                "routed_wires": self.copper.routed_wires,
                "routed_vias": self.copper.routed_vias,
                "expected_routed_wires": self.copper.expected_routed_wires,
                "expected_routed_vias": self.copper.expected_routed_vias,
                "routed_wires_match": self.copper.routed_wires_match,
                "routed_vias_match": self.copper.routed_vias_match,
                "protected_routed_wires": self.copper.protected_routed_wires,
                "protected_routed_vias": self.copper.protected_routed_vias,
                "mismatches": section_count(SECTION_COPPER),
            },
            "library": {
                "design_padstacks": self.library.design,
                "ses_padstacks": self.library.ses,
                "matched_padstacks": self.library.matched,
                "mismatches": section_count(SECTION_LIBRARY),
            },
            "drc": {
                "ses": self.drc.ses,
                "in_memory": self.drc.in_memory,
                "agreement": self.drc.agreement,
                "counts": {
                    "ses": self.drc.ses_counts.to_json(),
                    "in_memory": self.drc.in_memory_counts.map(DrcCounts::to_json),
                },
                "mismatches": section_count(SECTION_DRC),
            },
            "counts": {
                "mismatches": self.mismatches.len(),
                "by_section": Value::Object(by_section),
                "ses_wires": self.copper.ses_wires,
                "ses_vias": self.copper.ses_vias,
                "fixed_wires_expected": self.copper.fixed_wires_expected,
                "fixed_wires_matched": self.copper.fixed_wires_matched,
                "fixed_vias_expected": self.copper.fixed_vias_expected,
                "fixed_vias_matched": self.copper.fixed_vias_matched,
                "routed_wires": self.copper.routed_wires,
                "routed_vias": self.copper.routed_vias,
                "expected_routed_wires": self.copper.expected_routed_wires,
                "expected_routed_vias": self.copper.expected_routed_vias,
                "moved_places": self.placement.moved_places,
                "ses_violations": self.drc.ses_counts.violations,
                "in_memory_violations": self.drc.in_memory_counts.map(|counts| counts.violations),
                "drc_agreement": self.drc.agreement,
            },
            "mismatches": self.mismatches.iter().map(mismatch_json).collect::<Vec<Value>>(),
            "diagnostics": crate::engine::diagnostics_json(&self.diagnostics),
        })
    }
}

/// Verifies one serialized SES session against the reloaded original design.
///
/// The caller must pass the freshly loaded original design (not the mutated
/// routing board). When the in-memory route data is supplied, the reloaded
/// placement, routed copper and DRC report are compared with it; otherwise the
/// verifier performs the independent structural and exact DRC checks only.
///
/// # Errors
///
/// Returns a human-readable error when the SES text cannot be parsed.
pub fn verify_ses(
    board: &Board,
    session_name: &str,
    config: &RouteConfig,
    ses_text: &str,
    expected: Option<&ExpectedRoute<'_>>,
) -> Result<SesVerification, String> {
    let session = ses::parse_ses(ses_text)?;
    let mut mismatches = Vec::new();
    let design_resolution = board.resolution;
    let placement_scale = SesScale::new(
        session.placement_resolution.unwrap_or(design_resolution),
        board,
    );
    let routes_scale = SesScale::new(
        session.routes_resolution.unwrap_or(design_resolution),
        board,
    );
    let resolution = verify_resolution(
        board,
        &session,
        placement_scale,
        routes_scale,
        &mut mismatches,
    );
    verify_header(
        board,
        session_name,
        &session,
        expected.is_some(),
        &mut mismatches,
    );
    let (reconstructed_board, placement) =
        verify_placement(board, &session, placement_scale, expected, &mut mismatches);
    let library = verify_library(board, &session, routes_scale, &mut mismatches);
    let (copper, new_traces, new_vias) =
        verify_copper(board, &session, routes_scale, expected, &mut mismatches);
    let options = config.to_router_options(&reconstructed_board);
    let mut report = drc::check_board_with_options(
        &reconstructed_board,
        &new_traces,
        &new_vias,
        options.map.copper_to_edge,
        &options.dfm,
    );
    report.scope_ignored_classes_with_intent(
        &reconstructed_board,
        &options.ignore_net_classes,
        &options.routing_intent,
    );
    let drc = compare_drc(&report, expected, &mut mismatches);
    let diagnostics = build_diagnostics(&copper, &placement, &drc, &mismatches);
    Ok(SesVerification {
        session: session.name.clone(),
        base_design: session.base_design.clone(),
        resolution,
        placement,
        copper,
        library,
        drc,
        mismatches,
        diagnostics,
        report,
    })
}

fn resolution_json(resolution: Resolution) -> Value {
    json!({
        "unit": resolution.unit.as_str(),
        "value": resolution.value,
    })
}

fn verify_resolution(
    board: &Board,
    session: &SesSession,
    placement_scale: SesScale,
    routes_scale: SesScale,
    mismatches: &mut Vec<Mismatch>,
) -> ResolutionReport {
    let design = board.resolution;
    for (scope, actual) in [
        ("placement", session.placement_resolution),
        ("routes", session.routes_resolution),
    ] {
        match actual {
            None => mismatches.push(mismatch(
                SECTION_RESOLUTION,
                "resolution_missing",
                format!("SES {scope} scope has no (resolution ...) declaration"),
                json!({"scope": scope, "design": resolution_json(design)}),
            )),
            Some(value) if value != design => mismatches.push(mismatch(
                SECTION_RESOLUTION,
                "resolution_mismatch",
                format!(
                    "SES {scope} resolution {} {} does not match design resolution {} {}",
                    value.unit.as_str(),
                    value.value,
                    design.unit.as_str(),
                    design.value
                ),
                json!({
                    "scope": scope,
                    "design": resolution_json(design),
                    "ses": resolution_json(value),
                }),
            )),
            Some(_) => {}
        }
    }
    ResolutionReport {
        design,
        placement: session.placement_resolution,
        routes: session.routes_resolution,
        placement_scale: placement_scale.factor(),
        routes_scale: routes_scale.factor(),
        matches_design: session.placement_resolution == Some(design)
            && session.routes_resolution == Some(design),
    }
}

fn verify_header(
    board: &Board,
    session_name: &str,
    session: &SesSession,
    has_expectation: bool,
    mismatches: &mut Vec<Mismatch>,
) {
    match session.base_design.as_deref() {
        Some(name) if name != board.name => mismatches.push(mismatch(
            SECTION_HEADER,
            "base_design_mismatch",
            format!(
                "SES base_design '{name}' does not match design name '{}'",
                board.name
            ),
            json!({"expected": board.name, "actual": name}),
        )),
        None => mismatches.push(mismatch(
            SECTION_HEADER,
            "base_design_missing",
            "SES has no (base_design ...) declaration",
            json!({"expected": board.name}),
        )),
        Some(_) => {}
    }
    if has_expectation && session.name != session_name {
        mismatches.push(mismatch(
            SECTION_HEADER,
            "session_name_mismatch",
            format!(
                "SES session name '{}' does not match expected session '{session_name}'",
                session.name
            ),
            json!({"expected": session_name, "actual": session.name}),
        ));
    }
}

#[derive(Debug, Clone)]
struct PlaceView {
    image: String,
    x: i64,
    y: i64,
    front: bool,
    rotation: f64,
    fixed: bool,
}

impl PlaceView {
    fn to_json(&self) -> Value {
        json!({
            "x": self.x,
            "y": self.y,
            "front": self.front,
            "rotation": self.rotation,
            "fixed": self.fixed,
        })
    }
}

fn design_places(board: &Board) -> BTreeMap<String, PlaceView> {
    let mut places = BTreeMap::new();
    for component in &board.components {
        for place in &component.places {
            places
                .entry(place.reference.clone())
                .or_insert_with(|| PlaceView {
                    image: component.image.clone(),
                    x: place.x,
                    y: place.y,
                    front: place.front,
                    rotation: place.rotation,
                    fixed: place.fixed,
                });
        }
    }
    places
}

fn ses_places(
    session: &SesSession,
    scale: SesScale,
    mismatches: &mut Vec<Mismatch>,
) -> BTreeMap<String, PlaceView> {
    let mut places = BTreeMap::new();
    for component in &session.components {
        for place in &component.places {
            let view = PlaceView {
                image: component.image.clone(),
                x: scale.length(place.x),
                y: scale.length(place.y),
                front: place.front,
                rotation: place.rotation,
                fixed: place.fixed,
            };
            if places.contains_key(&place.reference) {
                mismatches.push(mismatch(
                    SECTION_PLACEMENT,
                    "placement_duplicate",
                    format!("SES places component '{}' more than once", place.reference),
                    json!({"reference": place.reference, "image": component.image}),
                ));
            } else {
                places.insert(place.reference.clone(), view);
            }
        }
    }
    places
}

fn rotation_equivalent(first: f64, second: f64) -> bool {
    let difference = (first - second).rem_euclid(360.0);
    difference < 1.0e-7 || (360.0 - difference) < 1.0e-7
}

#[expect(
    clippy::too_many_lines,
    reason = "placement reconstruction and both placement comparisons share one ordered walk"
)]
fn verify_placement(
    board: &Board,
    session: &SesSession,
    scale: SesScale,
    expected: Option<&ExpectedRoute<'_>>,
    mismatches: &mut Vec<Mismatch>,
) -> (Board, PlacementReport) {
    let design = design_places(board);
    let ses = ses_places(session, scale, mismatches);
    let mut reconstructed = board.clone();
    let mut moved = Vec::new();
    let mut matched = 0_usize;
    for (reference, original) in &design {
        let Some(actual) = ses.get(reference) else {
            mismatches.push(mismatch(
                SECTION_PLACEMENT,
                "placement_missing",
                format!("SES does not place component '{reference}' from the design"),
                json!({"reference": reference, "image": original.image}),
            ));
            continue;
        };
        matched += 1;
        if actual.image != original.image {
            mismatches.push(mismatch(
                SECTION_PLACEMENT,
                "placement_image_mismatch",
                format!(
                    "SES places component '{reference}' with image '{}' instead of '{}'",
                    actual.image, original.image
                ),
                json!({
                    "reference": reference,
                    "expected": original.image,
                    "actual": actual.image,
                }),
            ));
        }
        if actual.fixed != original.fixed {
            mismatches.push(mismatch(
                SECTION_PLACEMENT,
                "placement_lock_mismatch",
                format!(
                    "SES lock state for component '{reference}' is {} instead of {}",
                    actual.fixed, original.fixed
                ),
                json!({
                    "reference": reference,
                    "expected": original.fixed,
                    "actual": actual.fixed,
                }),
            ));
        }
        let rotation_moved = !rotation_equivalent(actual.rotation, original.rotation);
        let front_moved = actual.front != original.front;
        let position_moved = actual.x != original.x || actual.y != original.y;
        if front_moved {
            mismatches.push(mismatch(
                SECTION_PLACEMENT,
                "placement_side_mismatch",
                format!(
                    "SES places component '{reference}' on the {} side instead of the {} side; side flips are not reconstructed",
                    if actual.front { "front" } else { "back" },
                    if original.front { "front" } else { "back" }
                ),
                json!({
                    "reference": reference,
                    "expected": original.front,
                    "actual": actual.front,
                }),
            ));
        }
        if position_moved || rotation_moved || front_moved {
            moved.push(json!({
                "reference": reference,
                "from": original.to_json(),
                "to": actual.to_json(),
            }));
        }
        if !front_moved
            && (position_moved || rotation_moved || actual.fixed != original.fixed)
            && let Err(error) = placement::apply_component_placement(
                &mut reconstructed,
                reference,
                actual.x,
                actual.y,
                actual.rotation,
                actual.fixed,
            )
        {
            mismatches.push(mismatch(
                SECTION_PLACEMENT,
                "placement_apply_failed",
                format!("cannot apply SES placement for component '{reference}': {error}"),
                json!({"reference": reference}),
            ));
        }
    }
    for reference in ses.keys() {
        if !design.contains_key(reference) {
            mismatches.push(mismatch(
                SECTION_PLACEMENT,
                "placement_extra",
                format!("SES places component '{reference}' that is not in the design"),
                json!({"reference": reference}),
            ));
        }
    }
    let in_memory = expected.map(|expectation| design_places(expectation.board));
    if let Some(in_memory) = &in_memory {
        for (reference, actual) in &ses {
            if !design.contains_key(reference) {
                continue;
            }
            let Some(memory) = in_memory.get(reference) else {
                mismatches.push(mismatch(
                    SECTION_PLACEMENT,
                    "placement_in_memory_extra",
                    format!(
                        "SES places component '{reference}' that the in-memory route board does not place"
                    ),
                    json!({"reference": reference}),
                ));
                continue;
            };
            compare_place_with_memory(reference, actual, memory, mismatches);
        }
    }
    let report = PlacementReport {
        design_places: design.len(),
        ses_places: ses.len(),
        in_memory_places: in_memory.as_ref().map(BTreeMap::len),
        matched_places: matched,
        moved_places: moved.len(),
        moved,
    };
    (reconstructed, report)
}

fn compare_place_with_memory(
    reference: &str,
    actual: &PlaceView,
    memory: &PlaceView,
    mismatches: &mut Vec<Mismatch>,
) {
    let comparisons: [(&str, Value, Value, bool); 6] = [
        (
            "image",
            json!(memory.image),
            json!(actual.image),
            actual.image != memory.image,
        ),
        ("x", json!(memory.x), json!(actual.x), actual.x != memory.x),
        ("y", json!(memory.y), json!(actual.y), actual.y != memory.y),
        (
            "front",
            json!(memory.front),
            json!(actual.front),
            actual.front != memory.front,
        ),
        (
            "rotation",
            json!(memory.rotation),
            json!(actual.rotation),
            !rotation_equivalent(actual.rotation, memory.rotation),
        ),
        (
            "fixed",
            json!(memory.fixed),
            json!(actual.fixed),
            actual.fixed != memory.fixed,
        ),
    ];
    for (field, expected_value, actual_value, differs) in comparisons {
        if differs {
            mismatches.push(mismatch(
                SECTION_PLACEMENT,
                "placement_in_memory_mismatch",
                format!(
                    "SES placement {field} for component '{reference}' differs from the in-memory route"
                ),
                json!({
                    "reference": reference,
                    "field": field,
                    "in_memory": expected_value,
                    "ses": actual_value,
                }),
            ));
        }
    }
}

fn verify_library(
    board: &Board,
    session: &SesSession,
    scale: SesScale,
    mismatches: &mut Vec<Mismatch>,
) -> LibraryReport {
    let mut expected: BTreeMap<String, Vec<(String, Shape)>> = BTreeMap::new();
    for definition in &board.vias {
        let shapes = definition
            .shapes
            .iter()
            .filter_map(|(layer, shape)| {
                board
                    .layers
                    .get(*layer)
                    .map(|layer| (layer.name.clone(), shape.clone()))
            })
            .collect();
        expected.insert(definition.name.clone(), shapes);
    }
    let mut actual: BTreeMap<String, Vec<(String, Shape)>> = BTreeMap::new();
    for padstack in &session.padstacks {
        if actual.contains_key(&padstack.name) {
            mismatches.push(mismatch(
                SECTION_LIBRARY,
                "library_padstack_duplicate",
                format!(
                    "SES library_out defines padstack '{}' more than once",
                    padstack.name
                ),
                json!({"padstack": padstack.name}),
            ));
            continue;
        }
        let mut shapes = Vec::new();
        for shape in &padstack.shapes {
            if board.layers.iter().any(|layer| layer.name == shape.layer) {
                shapes.push((shape.layer.clone(), scale.shape(&shape.shape)));
            } else {
                mismatches.push(mismatch(
                    SECTION_LIBRARY,
                    "library_unknown_layer",
                    format!(
                        "SES padstack '{}' uses layer '{}' that is not in the design",
                        padstack.name, shape.layer
                    ),
                    json!({"padstack": padstack.name, "layer": shape.layer}),
                ));
            }
        }
        actual.insert(padstack.name.clone(), shapes);
    }
    let mut matched = 0_usize;
    for (name, expected_shapes) in &expected {
        let Some(actual_shapes) = actual.get(name) else {
            mismatches.push(mismatch(
                SECTION_LIBRARY,
                "library_padstack_missing",
                format!("SES library_out does not define padstack '{name}'"),
                json!({
                    "padstack": name,
                    "expected_shapes": expected_shapes.iter().map(|(layer, shape)| json!({"layer": layer, "shape": shape_json(shape)})).collect::<Vec<Value>>(),
                }),
            ));
            continue;
        };
        matched += 1;
        if expected_shapes != actual_shapes {
            mismatches.push(mismatch(
                SECTION_LIBRARY,
                "library_shape_mismatch",
                format!("SES library_out padstack '{name}' shapes differ from the design"),
                json!({
                    "padstack": name,
                    "expected": expected_shapes.iter().map(|(layer, shape)| json!({"layer": layer, "shape": shape_json(shape)})).collect::<Vec<Value>>(),
                    "actual": actual_shapes.iter().map(|(layer, shape)| json!({"layer": layer, "shape": shape_json(shape)})).collect::<Vec<Value>>(),
                }),
            ));
        }
    }
    for name in actual.keys() {
        if !expected.contains_key(name) {
            mismatches.push(mismatch(
                SECTION_LIBRARY,
                "library_padstack_extra",
                format!("SES library_out defines padstack '{name}' that is not in the design"),
                json!({"padstack": name}),
            ));
        }
    }
    LibraryReport {
        design: expected.len(),
        ses: actual.len(),
        matched,
    }
}

fn shape_json(shape: &Shape) -> Value {
    match shape {
        Shape::Circle { center, radius } => json!({
            "kind": "circle",
            "center": [center.x, center.y],
            "radius": radius,
        }),
        Shape::Polygon { points } => json!({
            "kind": "polygon",
            "points": points.iter().map(|point| json!([point.x, point.y])).collect::<Vec<Value>>(),
        }),
        Shape::Path { points, radius } => json!({
            "kind": "path",
            "points": points.iter().map(|point| json!([point.x, point.y])).collect::<Vec<Value>>(),
            "radius": radius,
        }),
    }
}

#[derive(Debug, Clone)]
struct ExpectedWire {
    net: String,
    layer: String,
    width: i64,
    points: Vec<Point>,
    protected: bool,
    fixed: bool,
}

#[derive(Debug, Clone)]
struct SesWireEntry {
    net: String,
    net_index: usize,
    layer: String,
    layer_index: usize,
    width: i64,
    points: Vec<Point>,
    protected: bool,
}

#[derive(Debug, Clone)]
struct ExpectedVia {
    net: String,
    padstack: String,
    center: Point,
    protected: bool,
    fixed: bool,
}

#[derive(Debug, Clone)]
struct SesViaEntry {
    net: String,
    net_index: usize,
    padstack: String,
    def_index: usize,
    center: Point,
    protected: bool,
}

struct WireOutcome {
    fixed_matched: usize,
    fixed_protect_mismatches: usize,
    routed_matched: usize,
    routed_protect_mismatches: usize,
    routed_extra: usize,
    new_entries: Vec<SesWireEntry>,
}

struct ViaOutcome {
    fixed_matched: usize,
    fixed_protect_mismatches: usize,
    routed_matched: usize,
    routed_protect_mismatches: usize,
    routed_extra: usize,
    new_entries: Vec<SesViaEntry>,
}

fn verify_copper(
    board: &Board,
    session: &SesSession,
    scale: SesScale,
    expected: Option<&ExpectedRoute<'_>>,
    mismatches: &mut Vec<Mismatch>,
) -> (CopperReport, Vec<Trace>, Vec<Via>) {
    let (ses_wires, ses_vias) = collect_ses_entries(board, session, scale, mismatches);
    let mut expected_wires: Vec<ExpectedWire> = board
        .traces
        .iter()
        .map(|trace| expected_wire_from_trace(board, trace, true))
        .collect();
    let fixed_wires_expected = expected_wires.len();
    if let Some(expectation) = expected {
        expected_wires.extend(
            expectation
                .traces
                .iter()
                .map(|trace| expected_wire_from_trace(board, trace, false)),
        );
    }
    let expected_routed_wires = expected.map(|expectation| expectation.traces.len());
    let wire_outcome = match_wires(&ses_wires, &expected_wires, expected.is_some(), mismatches);
    let mut expected_vias: Vec<ExpectedVia> = board
        .placed_vias
        .iter()
        .map(|via| expected_via_from_via(board, via, true))
        .collect();
    let fixed_vias_expected = expected_vias.len();
    if let Some(expectation) = expected {
        expected_vias.extend(
            expectation
                .vias
                .iter()
                .map(|via| expected_via_from_via(board, via, false)),
        );
    }
    let expected_routed_vias = expected.map(|expectation| expectation.vias.len());
    let via_outcome = match_vias(&ses_vias, &expected_vias, expected.is_some(), mismatches);
    let fixed_wires_match = wire_outcome.fixed_matched == fixed_wires_expected
        && wire_outcome.fixed_protect_mismatches == 0;
    let fixed_vias_match = via_outcome.fixed_matched == fixed_vias_expected
        && via_outcome.fixed_protect_mismatches == 0;
    let routed_wires_match = expected.map(|_| {
        wire_outcome.routed_matched == expected_routed_wires.unwrap_or(0)
            && wire_outcome.routed_extra == 0
            && wire_outcome.routed_protect_mismatches == 0
    });
    let routed_vias_match = expected.map(|_| {
        via_outcome.routed_matched == expected_routed_vias.unwrap_or(0)
            && via_outcome.routed_extra == 0
            && via_outcome.routed_protect_mismatches == 0
    });
    let protected_routed_wires = wire_outcome
        .new_entries
        .iter()
        .filter(|entry| entry.protected)
        .count();
    let protected_routed_vias = via_outcome
        .new_entries
        .iter()
        .filter(|entry| entry.protected)
        .count();
    let new_traces: Vec<Trace> = wire_outcome
        .new_entries
        .iter()
        .map(|entry| Trace {
            net: entry.net_index,
            layer: entry.layer_index,
            width: entry.width,
            points: entry.points.clone(),
            protected: entry.protected,
        })
        .collect();
    let new_vias: Vec<Via> = via_outcome
        .new_entries
        .iter()
        .map(|entry| Via {
            net: entry.net_index,
            def: entry.def_index,
            center: entry.center,
            protected: entry.protected,
        })
        .collect();
    let report = CopperReport {
        ses_wires: session.wire_count(),
        ses_vias: session.via_count(),
        fixed_wires_expected,
        fixed_wires_matched: wire_outcome.fixed_matched,
        fixed_wires_match,
        fixed_vias_expected,
        fixed_vias_matched: via_outcome.fixed_matched,
        fixed_vias_match,
        routed_wires: wire_outcome.new_entries.len(),
        routed_vias: via_outcome.new_entries.len(),
        expected_routed_wires,
        expected_routed_vias,
        routed_wires_match,
        routed_vias_match,
        protected_routed_wires,
        protected_routed_vias,
    };
    (report, new_traces, new_vias)
}

fn expected_wire_from_trace(board: &Board, trace: &Trace, fixed: bool) -> ExpectedWire {
    ExpectedWire {
        net: net_name(board, trace.net),
        layer: layer_name(board, trace.layer),
        width: trace.width,
        points: trace.points.clone(),
        protected: trace.protected,
        fixed,
    }
}

fn expected_via_from_via(board: &Board, via: &Via, fixed: bool) -> ExpectedVia {
    ExpectedVia {
        net: net_name(board, via.net),
        padstack: via_name(board, via.def),
        center: via.center,
        protected: via.protected,
        fixed,
    }
}

fn net_name(board: &Board, index: usize) -> String {
    board
        .nets
        .get(index)
        .map_or_else(|| format!("#{index}"), |net| net.name.clone())
}

fn layer_name(board: &Board, index: usize) -> String {
    board
        .layers
        .get(index)
        .map_or_else(|| format!("#{index}"), |layer| layer.name.clone())
}

fn via_name(board: &Board, index: usize) -> String {
    board
        .vias
        .get(index)
        .map_or_else(|| format!("#{index}"), |definition| definition.name.clone())
}

#[expect(
    clippy::too_many_lines,
    reason = "wire and via validation share the net/layer/padstack lookup in one ordered pass"
)]
fn collect_ses_entries(
    board: &Board,
    session: &SesSession,
    scale: SesScale,
    mismatches: &mut Vec<Mismatch>,
) -> (Vec<SesWireEntry>, Vec<SesViaEntry>) {
    let mut wires = Vec::new();
    let mut vias_out = Vec::new();
    for net in &session.nets {
        let Some(net_index) = board.nets.iter().position(|entry| entry.name == net.name) else {
            for wire in &net.wires {
                mismatches.push(mismatch(
                    SECTION_COPPER,
                    "unknown_net",
                    format!("SES wire references unknown net '{}'", net.name),
                    json!({
                        "item": "wire",
                        "net": net.name,
                        "layer": wire.layer,
                        "width": scale.length(wire.width),
                        "points": wire.points.iter().map(|point| scale.point(*point)).map(point_json).collect::<Vec<Value>>(),
                    }),
                ));
            }
            for via in &net.vias {
                mismatches.push(mismatch(
                    SECTION_COPPER,
                    "unknown_net",
                    format!("SES via references unknown net '{}'", net.name),
                    json!({
                        "item": "via",
                        "net": net.name,
                        "padstack": via.padstack,
                        "center": point_json(scale.point(via.center)),
                    }),
                ));
            }
            continue;
        };
        for wire in &net.wires {
            let Some(layer_index) = board
                .layers
                .iter()
                .position(|entry| entry.name == wire.layer)
            else {
                mismatches.push(mismatch(
                    SECTION_COPPER,
                    "unknown_layer",
                    format!(
                        "SES wire on net '{}' references unknown layer '{}'",
                        net.name, wire.layer
                    ),
                    json!({
                        "item": "wire",
                        "net": net.name,
                        "layer": wire.layer,
                    }),
                ));
                continue;
            };
            let width = scale.length(wire.width);
            let points: Vec<Point> = wire
                .points
                .iter()
                .map(|point| scale.point(*point))
                .collect();
            if width <= 0 {
                mismatches.push(mismatch(
                    SECTION_COPPER,
                    "invalid_wire_width",
                    format!(
                        "SES wire on net '{}' layer '{}' has non-positive width {width} board units",
                        net.name, wire.layer
                    ),
                    json!({
                        "item": "wire",
                        "net": net.name,
                        "layer": wire.layer,
                        "width": width,
                    }),
                ));
                continue;
            }
            wires.push(SesWireEntry {
                net: net.name.clone(),
                net_index,
                layer: wire.layer.clone(),
                layer_index,
                width,
                points,
                protected: wire.protected,
            });
        }
        for via in &net.vias {
            let Some(def_index) = board
                .vias
                .iter()
                .position(|entry| entry.name == via.padstack)
            else {
                mismatches.push(mismatch(
                    SECTION_COPPER,
                    "unknown_padstack",
                    format!(
                        "SES via on net '{}' references unknown padstack '{}'",
                        net.name, via.padstack
                    ),
                    json!({
                        "item": "via",
                        "net": net.name,
                        "padstack": via.padstack,
                        "center": point_json(scale.point(via.center)),
                    }),
                ));
                continue;
            };
            vias_out.push(SesViaEntry {
                net: net.name.clone(),
                net_index,
                padstack: via.padstack.clone(),
                def_index,
                center: scale.point(via.center),
                protected: via.protected,
            });
        }
    }
    (wires, vias_out)
}

fn wire_key(net: &str, layer: &str, width: i64, points: &[Point], protected: bool) -> String {
    let mut key = format!("{net}\u{1f}{layer}\u{1f}{width}");
    for point in points {
        let _ = write!(key, "\u{1f}{},{}", point.x, point.y);
    }
    if protected {
        key.push_str("\u{1f}protect");
    }
    key
}

fn via_key(net: &str, padstack: &str, center: Point, protected: bool) -> String {
    format!("{net}\u{1f}{padstack}\u{1f}{},{}", center.x, center.y)
        + if protected { "\u{1f}protect" } else { "" }
}

fn expected_wire_key(entry: &ExpectedWire, include_protected: bool) -> String {
    wire_key(
        &entry.net,
        &entry.layer,
        entry.width,
        &entry.points,
        include_protected && entry.protected,
    )
}

fn ses_wire_key(entry: &SesWireEntry, include_protected: bool) -> String {
    wire_key(
        &entry.net,
        &entry.layer,
        entry.width,
        &entry.points,
        include_protected && entry.protected,
    )
}

fn expected_via_key(entry: &ExpectedVia, include_protected: bool) -> String {
    via_key(
        &entry.net,
        &entry.padstack,
        entry.center,
        include_protected && entry.protected,
    )
}

fn ses_via_key(entry: &SesViaEntry, include_protected: bool) -> String {
    via_key(
        &entry.net,
        &entry.padstack,
        entry.center,
        include_protected && entry.protected,
    )
}

fn point_json(point: Point) -> Value {
    json!([point.x, point.y])
}

fn points_json(points: &[Point]) -> Vec<Value> {
    points.iter().map(|point| point_json(*point)).collect()
}

fn wire_detail(entry: &ExpectedWire) -> Value {
    json!({
        "net": entry.net,
        "layer": entry.layer,
        "width": entry.width,
        "points": points_json(&entry.points),
        "protected": entry.protected,
        "fixed": entry.fixed,
    })
}

fn ses_wire_detail(entry: &SesWireEntry) -> Value {
    json!({
        "net": entry.net,
        "layer": entry.layer,
        "width": entry.width,
        "points": points_json(&entry.points),
        "protected": entry.protected,
    })
}

fn via_detail(entry: &ExpectedVia) -> Value {
    json!({
        "net": entry.net,
        "padstack": entry.padstack,
        "center": point_json(entry.center),
        "protected": entry.protected,
        "fixed": entry.fixed,
    })
}

fn ses_via_detail(entry: &SesViaEntry) -> Value {
    json!({
        "net": entry.net,
        "padstack": entry.padstack,
        "center": point_json(entry.center),
        "protected": entry.protected,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "exact, geometry-only and missing/extra wire classification share one deterministic pass"
)]
fn match_wires(
    ses: &[SesWireEntry],
    expected: &[ExpectedWire],
    has_expectation: bool,
    mismatches: &mut Vec<Mismatch>,
) -> WireOutcome {
    let mut ses_used = vec![false; ses.len()];
    let mut ses_fixed = vec![false; ses.len()];
    let mut expected_used = vec![false; expected.len()];
    let mut fixed_matched = 0_usize;
    let mut routed_matched = 0_usize;
    let mut fixed_protect_mismatches = 0_usize;
    let mut routed_protect_mismatches = 0_usize;
    let mut by_exact: BTreeMap<String, VecDeque<usize>> = BTreeMap::new();
    for (index, entry) in ses.iter().enumerate() {
        by_exact
            .entry(ses_wire_key(entry, true))
            .or_default()
            .push_back(index);
    }
    for (index, entry) in expected.iter().enumerate() {
        let key = expected_wire_key(entry, true);
        let Some(queue) = by_exact.get_mut(&key) else {
            continue;
        };
        if let Some(ses_index) = queue.pop_front() {
            ses_used[ses_index] = true;
            expected_used[index] = true;
            if entry.fixed {
                ses_fixed[ses_index] = true;
                fixed_matched += 1;
            } else {
                routed_matched += 1;
            }
        }
    }
    let mut by_geometry: BTreeMap<String, VecDeque<usize>> = BTreeMap::new();
    for (index, entry) in ses.iter().enumerate() {
        if !ses_used[index] {
            by_geometry
                .entry(ses_wire_key(entry, false))
                .or_default()
                .push_back(index);
        }
    }
    for (index, entry) in expected.iter().enumerate() {
        if expected_used[index] {
            continue;
        }
        let key = expected_wire_key(entry, false);
        let Some(queue) = by_geometry.get_mut(&key) else {
            continue;
        };
        let mut found = None;
        while let Some(ses_index) = queue.pop_front() {
            if !ses_used[ses_index] {
                found = Some(ses_index);
                break;
            }
        }
        let Some(ses_index) = found else {
            continue;
        };
        ses_used[ses_index] = true;
        expected_used[index] = true;
        if entry.fixed {
            ses_fixed[ses_index] = true;
            fixed_matched += 1;
        } else {
            routed_matched += 1;
        }
        if entry.protected != ses[ses_index].protected {
            let mut detail = ses_wire_detail(&ses[ses_index]);
            if let Some(object) = detail.as_object_mut() {
                object.insert("fixed".to_string(), json!(entry.fixed));
                object.insert("expected_protected".to_string(), json!(entry.protected));
                object.insert(
                    "actual_protected".to_string(),
                    json!(ses[ses_index].protected),
                );
            }
            mismatches.push(mismatch(
                SECTION_COPPER,
                "wire_protect_mismatch",
                format!(
                    "protect marker mismatch for {} wire on net '{}' layer '{}': expected protected={}, SES has protected={}",
                    if entry.fixed { "fixed" } else { "routed" },
                    entry.net,
                    entry.layer,
                    entry.protected,
                    ses[ses_index].protected
                ),
                detail,
            ));
            if entry.fixed {
                fixed_protect_mismatches += 1;
            } else {
                routed_protect_mismatches += 1;
            }
        }
    }
    for (index, entry) in expected.iter().enumerate() {
        if expected_used[index] {
            continue;
        }
        if entry.fixed {
            mismatches.push(mismatch(
                SECTION_COPPER,
                "fixed_wire_missing",
                format!(
                    "fixed wire on net '{}' layer '{}' (width {}, {} point(s)) is missing or changed in the SES",
                    entry.net,
                    entry.layer,
                    entry.width,
                    entry.points.len()
                ),
                wire_detail(entry),
            ));
        } else {
            mismatches.push(mismatch(
                SECTION_COPPER,
                "wire_missing",
                format!(
                    "routed wire on net '{}' layer '{}' (width {}, {} point(s)) is missing in the SES",
                    entry.net,
                    entry.layer,
                    entry.width,
                    entry.points.len()
                ),
                wire_detail(entry),
            ));
        }
    }
    let mut routed_extra = 0_usize;
    for (index, entry) in ses.iter().enumerate() {
        if ses_used[index] {
            continue;
        }
        if has_expectation {
            routed_extra += 1;
            mismatches.push(mismatch(
                SECTION_COPPER,
                "wire_extra",
                format!(
                    "SES contains a routed wire not present in the in-memory route on net '{}' layer '{}' (width {}, {} point(s))",
                    entry.net,
                    entry.layer,
                    entry.width,
                    entry.points.len()
                ),
                ses_wire_detail(entry),
            ));
        }
    }
    let new_entries = ses
        .iter()
        .enumerate()
        .filter(|(index, _)| !ses_fixed[*index])
        .map(|(_, entry)| entry.clone())
        .collect();
    WireOutcome {
        fixed_matched,
        fixed_protect_mismatches,
        routed_matched,
        routed_protect_mismatches,
        routed_extra,
        new_entries,
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "exact, geometry-only and missing/extra via classification share one deterministic pass"
)]
fn match_vias(
    ses: &[SesViaEntry],
    expected: &[ExpectedVia],
    has_expectation: bool,
    mismatches: &mut Vec<Mismatch>,
) -> ViaOutcome {
    let mut ses_used = vec![false; ses.len()];
    let mut ses_fixed = vec![false; ses.len()];
    let mut expected_used = vec![false; expected.len()];
    let mut fixed_matched = 0_usize;
    let mut routed_matched = 0_usize;
    let mut fixed_protect_mismatches = 0_usize;
    let mut routed_protect_mismatches = 0_usize;
    let mut by_exact: BTreeMap<String, VecDeque<usize>> = BTreeMap::new();
    for (index, entry) in ses.iter().enumerate() {
        by_exact
            .entry(ses_via_key(entry, true))
            .or_default()
            .push_back(index);
    }
    for (index, entry) in expected.iter().enumerate() {
        let key = expected_via_key(entry, true);
        let Some(queue) = by_exact.get_mut(&key) else {
            continue;
        };
        if let Some(ses_index) = queue.pop_front() {
            ses_used[ses_index] = true;
            expected_used[index] = true;
            if entry.fixed {
                ses_fixed[ses_index] = true;
                fixed_matched += 1;
            } else {
                routed_matched += 1;
            }
        }
    }
    let mut by_geometry: BTreeMap<String, VecDeque<usize>> = BTreeMap::new();
    for (index, entry) in ses.iter().enumerate() {
        if !ses_used[index] {
            by_geometry
                .entry(ses_via_key(entry, false))
                .or_default()
                .push_back(index);
        }
    }
    for (index, entry) in expected.iter().enumerate() {
        if expected_used[index] {
            continue;
        }
        let key = expected_via_key(entry, false);
        let Some(queue) = by_geometry.get_mut(&key) else {
            continue;
        };
        let mut found = None;
        while let Some(ses_index) = queue.pop_front() {
            if !ses_used[ses_index] {
                found = Some(ses_index);
                break;
            }
        }
        let Some(ses_index) = found else {
            continue;
        };
        ses_used[ses_index] = true;
        expected_used[index] = true;
        if entry.fixed {
            ses_fixed[ses_index] = true;
            fixed_matched += 1;
        } else {
            routed_matched += 1;
        }
        if entry.protected != ses[ses_index].protected {
            let mut detail = ses_via_detail(&ses[ses_index]);
            if let Some(object) = detail.as_object_mut() {
                object.insert("fixed".to_string(), json!(entry.fixed));
                object.insert("expected_protected".to_string(), json!(entry.protected));
                object.insert(
                    "actual_protected".to_string(),
                    json!(ses[ses_index].protected),
                );
            }
            mismatches.push(mismatch(
                SECTION_COPPER,
                "via_protect_mismatch",
                format!(
                    "protect marker mismatch for {} via on net '{}' padstack '{}': expected protected={}, SES has protected={}",
                    if entry.fixed { "fixed" } else { "routed" },
                    entry.net,
                    entry.padstack,
                    entry.protected,
                    ses[ses_index].protected
                ),
                detail,
            ));
            if entry.fixed {
                fixed_protect_mismatches += 1;
            } else {
                routed_protect_mismatches += 1;
            }
        }
    }
    for (index, entry) in expected.iter().enumerate() {
        if expected_used[index] {
            continue;
        }
        if entry.fixed {
            mismatches.push(mismatch(
                SECTION_COPPER,
                "fixed_via_missing",
                format!(
                    "fixed via on net '{}' padstack '{}' at ({}, {}) is missing or changed in the SES",
                    entry.net, entry.padstack, entry.center.x, entry.center.y
                ),
                via_detail(entry),
            ));
        } else {
            mismatches.push(mismatch(
                SECTION_COPPER,
                "via_missing",
                format!(
                    "routed via on net '{}' padstack '{}' at ({}, {}) is missing in the SES",
                    entry.net, entry.padstack, entry.center.x, entry.center.y
                ),
                via_detail(entry),
            ));
        }
    }
    let mut routed_extra = 0_usize;
    for (index, entry) in ses.iter().enumerate() {
        if ses_used[index] {
            continue;
        }
        if has_expectation {
            routed_extra += 1;
            mismatches.push(mismatch(
                SECTION_COPPER,
                "via_extra",
                format!(
                    "SES contains a routed via not present in the in-memory route on net '{}' padstack '{}' at ({}, {})",
                    entry.net, entry.padstack, entry.center.x, entry.center.y
                ),
                ses_via_detail(entry),
            ));
        }
    }
    let new_entries = ses
        .iter()
        .enumerate()
        .filter(|(index, _)| !ses_fixed[*index])
        .map(|(_, entry)| entry.clone())
        .collect();
    ViaOutcome {
        fixed_matched,
        fixed_protect_mismatches,
        routed_matched,
        routed_protect_mismatches,
        routed_extra,
        new_entries,
    }
}

fn report_json(report: &DrcReport) -> Value {
    serde_json::from_str::<Value>(&report.to_json()).unwrap_or(Value::Null)
}

#[expect(
    clippy::too_many_lines,
    reason = "violation-multiset and scalar-count comparison follow one ordered list of report fields"
)]
fn compare_drc(
    ses_report: &DrcReport,
    expected: Option<&ExpectedRoute<'_>>,
    mismatches: &mut Vec<Mismatch>,
) -> DrcVerification {
    let ses_counts = DrcCounts::from_report(ses_report);
    let ses_json = report_json(ses_report);
    let Some(expectation) = expected else {
        return DrcVerification {
            ses: ses_json,
            in_memory: None,
            agreement: None,
            ses_counts,
            in_memory_counts: None,
        };
    };
    let in_memory_report = expectation.report;
    let in_memory_counts = DrcCounts::from_report(in_memory_report);
    let in_memory_json = report_json(in_memory_report);
    let mut agreement = true;
    for list in [
        "violations",
        "fixed_input_violations",
        "ignored_class_violations",
    ] {
        let in_memory_list = in_memory_json
            .get(list)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let ses_list = ses_json
            .get(list)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let (missing, extra) = diff_violation_lists(&in_memory_list, &ses_list);
        if !missing.is_empty() || !extra.is_empty() {
            agreement = false;
            mismatches.push(mismatch(
                SECTION_DRC,
                "drc_violation_list_mismatch",
                format!(
                    "SES DRC '{list}' differs from the in-memory route DRC: {} missing, {} extra",
                    missing.len(),
                    extra.len()
                ),
                json!({
                    "list": list,
                    "in_memory": in_memory_list.len(),
                    "ses": ses_list.len(),
                    "missing_count": missing.len(),
                    "extra_count": extra.len(),
                    "missing": missing.iter().take(20).collect::<Vec<&Value>>(),
                    "extra": extra.iter().take(20).collect::<Vec<&Value>>(),
                }),
            ));
        }
    }
    let comparisons = [
        (
            "new_copper_violations",
            in_memory_counts.new_copper_violations,
            ses_counts.new_copper_violations,
        ),
        (
            "fixed_input_clearance_violations",
            in_memory_counts.fixed_input_clearance_violations,
            ses_counts.fixed_input_clearance_violations,
        ),
        (
            "same_footprint_violations",
            in_memory_counts.same_footprint_violations,
            ses_counts.same_footprint_violations,
        ),
        (
            "placement_fixable_violations",
            in_memory_counts.placement_fixable_violations,
            ses_counts.placement_fixable_violations,
        ),
        (
            "items_checked",
            in_memory_counts.items_checked,
            ses_counts.items_checked,
        ),
        (
            "fixed_input_dfm_findings",
            in_memory_counts.fixed_input_dfm_findings,
            ses_counts.fixed_input_dfm_findings,
        ),
    ];
    for (field, in_memory, ses) in comparisons {
        if in_memory != ses {
            agreement = false;
            mismatches.push(mismatch(
                SECTION_DRC,
                "drc_count_mismatch",
                format!(
                    "SES DRC count '{field}' ({ses}) differs from the in-memory route DRC ({in_memory})"
                ),
                json!({
                    "field": field,
                    "in_memory": in_memory,
                    "ses": ses,
                }),
            ));
        }
    }
    DrcVerification {
        ses: ses_json,
        in_memory: Some(in_memory_json),
        agreement: Some(agreement),
        ses_counts,
        in_memory_counts: Some(in_memory_counts),
    }
}

fn canonical_json(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

fn diff_violation_lists(expected: &[Value], actual: &[Value]) -> (Vec<Value>, Vec<Value>) {
    let mut expected_sorted: Vec<(String, Value)> = expected
        .iter()
        .map(|value| (canonical_json(value), value.clone()))
        .collect();
    let mut actual_sorted: Vec<(String, Value)> = actual
        .iter()
        .map(|value| (canonical_json(value), value.clone()))
        .collect();
    expected_sorted.sort_by(|left, right| left.0.cmp(&right.0));
    actual_sorted.sort_by(|left, right| left.0.cmp(&right.0));
    let mut missing = Vec::new();
    let mut extra = Vec::new();
    let mut expected_index = 0_usize;
    let mut actual_index = 0_usize;
    while expected_index < expected_sorted.len() && actual_index < actual_sorted.len() {
        match expected_sorted[expected_index]
            .0
            .cmp(&actual_sorted[actual_index].0)
        {
            Ordering::Equal => {
                expected_index += 1;
                actual_index += 1;
            }
            Ordering::Less => {
                missing.push(expected_sorted[expected_index].1.clone());
                expected_index += 1;
            }
            Ordering::Greater => {
                extra.push(actual_sorted[actual_index].1.clone());
                actual_index += 1;
            }
        }
    }
    missing.extend(
        expected_sorted[expected_index..]
            .iter()
            .map(|(_, value)| value.clone()),
    );
    extra.extend(
        actual_sorted[actual_index..]
            .iter()
            .map(|(_, value)| value.clone()),
    );
    (missing, extra)
}

fn build_diagnostics(
    copper: &CopperReport,
    placement: &PlacementReport,
    drc: &DrcVerification,
    mismatches: &[Mismatch],
) -> Vec<Diagnostic> {
    let drc_check = match drc.agreement {
        Some(true) => "DRC agrees with the in-memory route DRC",
        Some(false) => "DRC disagrees with the in-memory route DRC",
        None => "no in-memory route comparison was supplied",
    };
    if mismatches.is_empty() {
        vec![Diagnostic {
            code: "ses_verification_passed".to_string(),
            severity: "info".to_string(),
            message: format!(
                "independent SES verification passed: {} routed wire(s), {} routed via(s), {} moved placement(s); {}; {} blocking violation(s)",
                copper.routed_wires,
                copper.routed_vias,
                placement.moved_places,
                drc_check,
                drc.ses_counts.violations
            ),
        }]
    } else {
        let mut codes = BTreeSet::new();
        for entry in mismatches {
            codes.insert(entry.code);
        }
        let listed: Vec<&str> = codes.into_iter().take(8).collect();
        vec![Diagnostic::warning(
            "ses_verification_failed",
            format!(
                "independent SES verification failed with {} mismatch(es) [{}]; {} ({} SES blocking violation(s))",
                mismatches.len(),
                listed.join(", "),
                drc_check,
                drc.ses_counts.violations
            ),
        )]
    }
}

fn mismatch_json(entry: &Mismatch) -> Value {
    json!({
        "section": entry.section,
        "code": entry.code,
        "message": entry.message,
        "detail": entry.detail,
    })
}

#[cfg(test)]
mod tests {
    use super::{ExpectedRoute, SES_VERIFICATION_SCHEMA, VerifySesMode, verify_ses};
    use crate::drc::check_board_with_options;
    use crate::engine::RouteConfig;
    use crate::model::{Board, Trace, Via};
    use crate::placement;
    use crate::ses::write_ses;

    #[test]
    fn verify_ses_mode_parses_modes_aliases_and_rejects_unknown() {
        for (value, expected) in [
            ("auto", VerifySesMode::Auto),
            ("AUTO", VerifySesMode::Auto),
            ("always", VerifySesMode::Always),
            ("true", VerifySesMode::Always),
            ("1", VerifySesMode::Always),
            ("on", VerifySesMode::Always),
            ("never", VerifySesMode::Never),
            ("false", VerifySesMode::Never),
            ("0", VerifySesMode::Never),
            ("off", VerifySesMode::Never),
            ("no", VerifySesMode::Never),
        ] {
            assert_eq!(VerifySesMode::parse(value), Ok(expected), "{value}");
        }
        assert!(VerifySesMode::parse("sometimes").is_err());
        assert!(VerifySesMode::parse("").is_err());
        assert_eq!(VerifySesMode::default(), VerifySesMode::Auto);
        assert_eq!(VerifySesMode::Auto.as_str(), "auto");
        assert_eq!(VerifySesMode::Always.as_str(), "always");
        assert_eq!(VerifySesMode::Never.as_str(), "never");
    }

    fn fixture(name: &str) -> String {
        let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {path}: {error}"))
    }

    fn route_config() -> RouteConfig {
        RouteConfig {
            max_passes: 2,
            negotiation_rounds: 1,
            max_steps: 200_000,
            max_threads: 1,
            gpu: false,
            ..RouteConfig::default()
        }
    }

    fn unprotected_fixed_board() -> Board {
        let dsn = r"(pcb unprotected_fixed
          (resolution um 10)
          (unit um)
          (structure
            (layer F.Cu (type signal) (property (index 0)))
            (layer B.Cu (type signal) (property (index 1)))
            (boundary (rect pcb 0 0 20000 10000))
            (via pvia)
            (rule (width 250) (clearance 200))
          )
          (placement
            (component Pad
              (place U1 3000 3000 front 0)
              (place U2 15000 3000 front 0)
              (place U3 3000 7000 front 0)
              (place U4 15000 7000 front 0)
            )
          )
          (library
            (image Pad (pin Pad 1 0 0))
            (padstack Pad (shape (circle F.Cu 800)) (attach off))
            (padstack pvia (shape (circle F.Cu 1200)) (shape (circle B.Cu 1200)) (attach off))
          )
          (network
            (net PWR (pins U1-1 U2-1))
            (net SIG (pins U3-1 U4-1))
            (class default PWR SIG (rule (width 250) (clearance 200)) (circuit (use_via pvia)))
          )
          (wiring
            (wire (path F.Cu 250 3000 3000 9000 3000) (net PWR))
            (via pvia 9000 7000 (net PWR))
          )
        )";
        crate::dsn::parse_dsn(dsn, "unprotected_fixed")
            .unwrap_or_else(|error| panic!("parse: {error}"))
    }

    fn mismatch_codes(json: &serde_json::Value) -> Vec<&str> {
        json["mismatches"].as_array().map_or_default(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry["code"].as_str())
                .collect()
        })
    }

    struct Routed {
        board: Board,
        traces: Vec<Trace>,
        vias: Vec<Via>,
        report: crate::drc::DrcReport,
        ses: String,
    }

    fn route(board: Board, config: &RouteConfig, session_name: &str) -> Routed {
        let options = config.to_router_options(&board);
        let routing = crate::router::route_board(&board, &options);
        let mut report = check_board_with_options(
            &board,
            &routing.traces,
            &routing.vias,
            options.map.copper_to_edge,
            &options.dfm,
        );
        report.scope_ignored_classes_with_intent(
            &board,
            &options.ignore_net_classes,
            &options.routing_intent,
        );
        let ses = write_ses(&board, &routing.traces, &routing.vias, session_name);
        Routed {
            board,
            traces: routing.traces,
            vias: routing.vias,
            report,
            ses,
        }
    }

    fn verify_routed(
        original: &Board,
        config: &RouteConfig,
        session_name: &str,
        routed: &Routed,
    ) -> super::SesVerification {
        let expected = ExpectedRoute {
            board: &routed.board,
            traces: &routed.traces,
            vias: &routed.vias,
            report: &routed.report,
        };
        verify_ses(original, session_name, config, &routed.ses, Some(&expected))
            .unwrap_or_else(|error| panic!("verify: {error}"))
    }

    #[test]
    fn two_pin_round_trips_and_agrees_with_in_memory_drc() {
        let config = route_config();
        let original = crate::dsn::parse_dsn(&fixture("two_pin.dsn"), "two_pin")
            .unwrap_or_else(|error| panic!("parse: {error}"));
        let routed = route(original.clone(), &config, "two_pin");
        let verification = verify_routed(&original, &config, "two_pin", &routed);
        assert!(verification.verified(), "{}", verification.to_json());
        let json = verification.to_json();
        assert_eq!(json["schema"], SES_VERIFICATION_SCHEMA);
        assert_eq!(json["status"], "passed");
        assert_eq!(json["copper"]["ses_wires"], 1);
        assert_eq!(json["copper"]["routed_wires"], 1);
        assert_eq!(json["drc"]["agreement"], true);
        assert_eq!(json["counts"]["mismatches"], 0);
        assert_eq!(json["placement"]["moved_places"], 0);
    }

    #[test]
    fn quoted_non_ascii_image_name_round_trips_through_verify() {
        let dsn = r#"(pcb non_ascii
          (resolution um 10)
          (unit um)
          (structure
            (layer F.Cu (type signal) (property (index 0)))
            (boundary (path pcb 0  0 0  20000 0  20000 -20000  0 -20000  0 0))
            (rule (width 250) (clearance 200))
          )
          (placement
            (component "logo beehive 7_2х6_7mm"
              (place U1 3000 -10000 front 0)
              (place U2 17000 -10000 front 0)
            )
          )
          (library
            (image "logo beehive 7_2х6_7mm"
              (pin Pad800 1 0 0)
            )
            (padstack Pad800
              (shape (circle F.Cu 800))
              (attach off)
            )
          )
          (network
            (net SIG (pins U1-1 U2-1))
            (class default SIG (rule (width 250) (clearance 200)))
          )
        )"#;
        let config = route_config();
        let original = crate::dsn::parse_dsn(dsn, "non_ascii")
            .unwrap_or_else(|error| panic!("parse: {error}"));
        assert_eq!(
            original.components[0].image, "logo beehive 7_2х6_7mm",
            "quoted UTF-8 image names must not decode as Latin-1 mojibake"
        );
        let routed = route(original.clone(), &config, "non_ascii");
        assert_eq!(routed.board.components[0].image, "logo beehive 7_2х6_7mm");
        assert!(
            routed.ses.contains("(component \"logo beehive 7_2х6_7mm\""),
            "{}",
            routed.ses
        );
        assert!(!routed.ses.contains('Ã'));
        assert!(!routed.ses.contains('Â'));
        let parsed = crate::ses::parse_ses(&routed.ses)
            .unwrap_or_else(|error| panic!("parse SES: {error}\n{}", routed.ses));
        assert_eq!(parsed.components[0].image, "logo beehive 7_2х6_7mm");
        let verification = verify_routed(&original, &config, "non_ascii", &routed);
        let json = verification.to_json();
        assert!(verification.verified(), "{json}");
        assert_eq!(json["counts"]["mismatches"], 0);
        assert_eq!(json["placement"]["mismatches"], 0);
        assert_eq!(json["drc"]["agreement"], true);
    }

    #[test]
    fn fixed_copper_is_not_double_counted() {
        let config = route_config();
        let map = [
            ("kodb_pwr".to_string(), "PWR".to_string()),
            ("kodb_gnd".to_string(), "GND".to_string()),
            ("w_fixed".to_string(), "GND".to_string()),
            ("v_fixed".to_string(), "PWR".to_string()),
        ]
        .into_iter()
        .collect();
        let (original, _, _) = crate::dsn::parse_dsn_with_fixed_copper_map(
            &fixture("fixed_copper_map.dsn"),
            "fixed_copper_map",
            &map,
        )
        .unwrap_or_else(|error| panic!("parse: {error}"));
        let routed = route(original.clone(), &config, "fixed_copper_map");
        let verification = verify_routed(&original, &config, "fixed_copper_map", &routed);
        assert!(verification.verified(), "{}", verification.to_json());
        let json = verification.to_json();
        assert_eq!(json["copper"]["fixed_wires_expected"], 3);
        assert_eq!(json["copper"]["fixed_wires_matched"], 3);
        assert_eq!(json["copper"]["fixed_vias_expected"], 1);
        assert_eq!(json["copper"]["fixed_vias_matched"], 1);
        assert_eq!(
            json["copper"]["routed_wires"],
            1,
            "{}",
            verification.to_json()
        );
        assert_eq!(json["copper"]["routed_vias"], 0);
        assert_eq!(json["copper"]["protected_routed_wires"], 0);
        assert_eq!(json["drc"]["agreement"], true);
        assert_eq!(json["drc"]["counts"]["ses"]["items_checked"], 12);
        assert_eq!(json["drc"]["counts"]["in_memory"]["items_checked"], 12);
    }

    #[test]
    fn width_mutation_in_ses_is_reported() {
        let config = route_config();
        let original = crate::dsn::parse_dsn(&fixture("two_pin.dsn"), "two_pin")
            .unwrap_or_else(|error| panic!("parse: {error}"));
        let routed = route(original.clone(), &config, "two_pin");
        let mutated = routed.ses.replace("(path F.Cu 2500", "(path F.Cu 3000");
        assert_ne!(mutated, routed.ses);
        let expected = ExpectedRoute {
            board: &routed.board,
            traces: &routed.traces,
            vias: &routed.vias,
            report: &routed.report,
        };
        let verification = verify_ses(&original, "two_pin", &config, &mutated, Some(&expected))
            .unwrap_or_else(|error| panic!("verify: {error}"));
        assert!(!verification.verified());
        let json = verification.to_json();
        let codes = mismatch_codes(&json);
        assert!(codes.contains(&"wire_missing"), "{codes:?}");
        assert!(codes.contains(&"wire_extra"), "{codes:?}");
        assert_eq!(json["copper"]["routed_wires_match"], false);
    }

    #[test]
    fn dropped_protect_marker_is_reported_without_double_counting() {
        let config = route_config();
        let map = [
            ("kodb_pwr".to_string(), "PWR".to_string()),
            ("kodb_gnd".to_string(), "GND".to_string()),
            ("w_fixed".to_string(), "GND".to_string()),
            ("v_fixed".to_string(), "PWR".to_string()),
        ]
        .into_iter()
        .collect();
        let (original, _, _) = crate::dsn::parse_dsn_with_fixed_copper_map(
            &fixture("fixed_copper_map.dsn"),
            "fixed_copper_map",
            &map,
        )
        .unwrap_or_else(|error| panic!("parse: {error}"));
        let routed = route(original.clone(), &config, "fixed_copper_map");
        let mutated = routed.ses.replacen(
            "(wire (path TopLayer 4000 40000 40000 160000 40000) (type protect))",
            "(wire (path TopLayer 4000 40000 40000 160000 40000))",
            1,
        );
        assert_ne!(mutated, routed.ses);
        let expected = ExpectedRoute {
            board: &routed.board,
            traces: &routed.traces,
            vias: &routed.vias,
            report: &routed.report,
        };
        let verification = verify_ses(
            &original,
            "fixed_copper_map",
            &config,
            &mutated,
            Some(&expected),
        )
        .unwrap_or_else(|error| panic!("verify: {error}"));
        assert!(!verification.verified(), "{}", verification.to_json());
        let json = verification.to_json();
        let codes = mismatch_codes(&json);
        assert!(codes.contains(&"wire_protect_mismatch"), "{codes:?}");
        assert_eq!(json["copper"]["fixed_wires_matched"], 3);
        assert_eq!(json["copper"]["fixed_wires_match"], false);
        assert_eq!(json["copper"]["routed_wires"], 1);
        assert_eq!(json["drc"]["agreement"], true);
    }

    #[test]
    fn unprotected_fixed_copper_is_classified_once() {
        let config = route_config();
        let original = unprotected_fixed_board();
        assert_eq!(original.traces.len(), 1);
        assert!(!original.traces[0].protected);
        assert_eq!(original.placed_vias.len(), 1);
        assert!(!original.placed_vias[0].protected);
        let routed = route(original.clone(), &config, "unprotected_fixed");
        assert!(
            !routed.ses.contains("(type protect)"),
            "unprotected fixed copper must not gain a protect marker: {}",
            routed.ses
        );
        let verification = verify_routed(&original, &config, "unprotected_fixed", &routed);
        assert!(verification.verified(), "{}", verification.to_json());
        let json = verification.to_json();
        assert_eq!(json["copper"]["fixed_wires_expected"], 1);
        assert_eq!(json["copper"]["fixed_wires_matched"], 1);
        assert_eq!(json["copper"]["fixed_vias_expected"], 1);
        assert_eq!(json["copper"]["fixed_vias_matched"], 1);
        assert_eq!(json["copper"]["fixed_wires_match"], true);
        assert_eq!(json["copper"]["fixed_vias_match"], true);
        assert_eq!(
            json["drc"]["counts"]["ses"]["items_checked"],
            json["drc"]["counts"]["in_memory"]["items_checked"]
        );
        assert_eq!(json["drc"]["agreement"], true);
    }

    #[test]
    fn identical_fixed_and_routed_copper_is_classified_deterministically() {
        let config = route_config();
        let original = unprotected_fixed_board();
        let traces = original.traces.clone();
        let vias = original.placed_vias.clone();
        let options = config.to_router_options(&original);
        let mut report = check_board_with_options(
            &original,
            &traces,
            &vias,
            options.map.copper_to_edge,
            &options.dfm,
        );
        report.scope_ignored_classes_with_intent(
            &original,
            &options.ignore_net_classes,
            &options.routing_intent,
        );
        let ses = write_ses(&original, &traces, &vias, "duplicate_geometry");
        let expected = ExpectedRoute {
            board: &original,
            traces: &traces,
            vias: &vias,
            report: &report,
        };
        let verification = verify_ses(
            &original,
            "duplicate_geometry",
            &config,
            &ses,
            Some(&expected),
        )
        .unwrap_or_else(|error| panic!("verify: {error}"));
        assert!(verification.verified(), "{}", verification.to_json());
        let json = verification.to_json();
        assert_eq!(json["copper"]["fixed_wires_expected"], 1);
        assert_eq!(json["copper"]["fixed_wires_matched"], 1);
        assert_eq!(json["copper"]["routed_wires"], 1);
        assert_eq!(json["copper"]["expected_routed_wires"], 1);
        assert_eq!(json["copper"]["routed_wires_match"], true);
        assert_eq!(json["copper"]["fixed_vias_expected"], 1);
        assert_eq!(json["copper"]["fixed_vias_matched"], 1);
        assert_eq!(json["copper"]["routed_vias"], 1);
        assert_eq!(json["copper"]["expected_routed_vias"], 1);
        assert_eq!(json["copper"]["routed_vias_match"], true);
        assert_eq!(json["drc"]["agreement"], true);
        assert_eq!(
            json["drc"]["counts"]["ses"]["items_checked"],
            json["drc"]["counts"]["in_memory"]["items_checked"]
        );
    }

    #[test]
    fn moved_placement_is_reconstructed_from_ses() {
        let config = route_config();
        let original = crate::dsn::parse_dsn(&fixture("two_pin.dsn"), "two_pin")
            .unwrap_or_else(|error| panic!("parse: {error}"));
        let mut moved = original.clone();
        placement::apply_component_placement(&mut moved, "U1", 35_000, -100_000, 0.0, false)
            .unwrap_or_else(|error| panic!("move: {error}"));
        let routed = route(moved, &config, "two_pin");
        let verification = verify_routed(&original, &config, "two_pin", &routed);
        assert!(verification.verified(), "{}", verification.to_json());
        let json = verification.to_json();
        assert_eq!(json["placement"]["moved_places"], 1);
        assert_eq!(json["placement"]["moved"][0]["reference"], "U1");
        assert_eq!(json["placement"]["mismatches"], 0);
        assert_eq!(json["drc"]["agreement"], true);
    }

    #[test]
    fn dropped_routed_wire_is_detected_in_route_mode() {
        let config = route_config();
        let original = crate::dsn::parse_dsn(&fixture("two_pin.dsn"), "two_pin")
            .unwrap_or_else(|error| panic!("parse: {error}"));
        let routed = route(original.clone(), &config, "two_pin");
        let dropped = routed
            .ses
            .lines()
            .filter(|line| !line.contains("(wire "))
            .collect::<Vec<_>>()
            .join("\n");
        assert_ne!(dropped, routed.ses);
        let expected = ExpectedRoute {
            board: &routed.board,
            traces: &routed.traces,
            vias: &routed.vias,
            report: &routed.report,
        };
        let verification = verify_ses(&original, "two_pin", &config, &dropped, Some(&expected))
            .unwrap_or_else(|error| panic!("verify: {error}"));
        assert!(!verification.verified());
        let json = verification.to_json();
        let codes = mismatch_codes(&json);
        assert!(codes.contains(&"wire_missing"), "{codes:?}");
        assert_eq!(json["copper"]["routed_wires"], 0);
        assert_eq!(json["copper"]["expected_routed_wires"], 1);
        assert_eq!(json["copper"]["routed_wires_match"], false);
        assert_eq!(json["drc"]["agreement"], false);
    }

    #[test]
    fn dropped_and_reprotected_vias_are_detected_in_route_mode() {
        let config = route_config();
        let original = crate::dsn::parse_dsn(&fixture("two_layer.dsn"), "two_layer")
            .unwrap_or_else(|error| panic!("parse: {error}"));
        let routed = route(original.clone(), &config, "two_layer");
        assert!(
            routed.ses.contains("(via Via800"),
            "two_layer route should use a via: {}",
            routed.ses
        );
        let expected = ExpectedRoute {
            board: &routed.board,
            traces: &routed.traces,
            vias: &routed.vias,
            report: &routed.report,
        };
        let dropped = routed
            .ses
            .lines()
            .filter(|line| !line.contains("(via "))
            .collect::<Vec<_>>()
            .join("\n");
        assert_ne!(dropped, routed.ses);
        let dropped_verification =
            verify_ses(&original, "two_layer", &config, &dropped, Some(&expected))
                .unwrap_or_else(|error| panic!("verify: {error}"));
        assert!(!dropped_verification.verified());
        let dropped_json = dropped_verification.to_json();
        let dropped_codes = mismatch_codes(&dropped_json);
        assert!(dropped_codes.contains(&"via_missing"), "{dropped_codes:?}");
        assert_eq!(dropped_json["copper"]["routed_vias"], 0);
        assert_eq!(dropped_json["copper"]["expected_routed_vias"], 1);
        assert_eq!(dropped_json["copper"]["routed_vias_match"], false);

        let protected = routed
            .ses
            .lines()
            .map(|line| {
                if line.contains("(via Via800 ") && !line.contains("(type protect)") {
                    line.replacen(')', " (type protect))", 1)
                } else {
                    line.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert_ne!(protected, routed.ses);
        let protected_verification =
            verify_ses(&original, "two_layer", &config, &protected, Some(&expected))
                .unwrap_or_else(|error| panic!("verify: {error}"));
        assert!(!protected_verification.verified());
        let protected_json = protected_verification.to_json();
        let protected_codes = mismatch_codes(&protected_json);
        assert!(
            protected_codes.contains(&"via_protect_mismatch"),
            "{protected_codes:?}"
        );
        assert_eq!(protected_json["copper"]["fixed_vias_matched"], 0);
        assert_eq!(protected_json["copper"]["routed_vias"], 1);
        assert_eq!(protected_json["copper"]["routed_vias_match"], false);
        assert_eq!(protected_json["drc"]["agreement"], true);
    }

    #[test]
    fn rotated_and_locked_placement_is_reconstructed() {
        let config = route_config();
        let dsn = r"(pcb rotation_case
          (resolution um 10)
          (unit um)
          (structure
            (layer F.Cu (type signal) (property (index 0)))
            (boundary (rect pcb 0 0 20000 20000))
            (rule (width 250) (clearance 200))
          )
          (placement
            (component P
              (place U1 4000 10000 front 0 (lock_type position))
              (place U2 16000 10000 front 0)
            )
          )
          (library
            (image P (pin P 1 200 0))
            (padstack P (shape (circle F.Cu 800)) (attach off))
          )
          (network
            (net SIG (pins U1-1 U2-1))
            (class default SIG (rule (width 250) (clearance 200)))
          )
        )";
        let original = crate::dsn::parse_dsn(dsn, "rotation_case")
            .unwrap_or_else(|error| panic!("parse: {error}"));
        let mut moved = original.clone();
        placement::apply_component_placement(&mut moved, "U1", 4000, 10000, 90.0, true)
            .unwrap_or_else(|error| panic!("move: {error}"));
        let routed = route(moved, &config, "rotation_case");
        assert!(
            routed.ses.contains("(lock_type position)"),
            "locked placement should round-trip: {}",
            routed.ses
        );
        let verification = verify_routed(&original, &config, "rotation_case", &routed);
        assert!(verification.verified(), "{}", verification.to_json());
        let json = verification.to_json();
        assert_eq!(json["placement"]["moved_places"], 1);
        assert_eq!(json["placement"]["mismatches"], 0);
        assert_eq!(json["copper"]["routed_wires"], 1);
        assert_eq!(json["drc"]["agreement"], true);

        let unlocked = routed.ses.replace(" (lock_type position)", "");
        assert_ne!(unlocked, routed.ses);
        let expected = ExpectedRoute {
            board: &routed.board,
            traces: &routed.traces,
            vias: &routed.vias,
            report: &routed.report,
        };
        let unlocked_verification = verify_ses(
            &original,
            "rotation_case",
            &config,
            &unlocked,
            Some(&expected),
        )
        .unwrap_or_else(|error| panic!("verify: {error}"));
        assert!(!unlocked_verification.verified());
        let unlocked_json = unlocked_verification.to_json();
        let codes = mismatch_codes(&unlocked_json);
        assert!(codes.contains(&"placement_lock_mismatch"), "{codes:?}");
        assert!(codes.contains(&"placement_in_memory_mismatch"), "{codes:?}");
    }
}
