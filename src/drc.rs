//! Design-rule checking for routed copper.

use std::fmt::Write;

use crate::dfm::{DfmOptions, FixedInputDfmPolicy};
use crate::geom::{BBox, Shape};
use crate::intent::RoutingIntent;
use crate::model::{Board, ClearanceItem, Trace, Via, ViaDef};

/// One clearance violation.
#[derive(Debug, Clone, Default)]
pub struct Violation {
    /// `clearance` or `edge_clearance`.
    pub kind: &'static str,
    /// Board layer name.
    pub layer: String,
    /// First net name.
    pub net: Option<String>,
    /// Second net name.
    pub net2: Option<String>,
    /// First copper item type.
    pub item: &'static str,
    /// Second copper item type.
    pub item2: &'static str,
    /// Report position.
    pub x: i64,
    /// Report position.
    pub y: i64,
    /// Required clearance in board units.
    pub required: i64,
    /// True when both copper items belong to the fixed input (not routed
    /// traces or vias).
    pub fixed_input: bool,
    /// First pad's component reference, when the first item is a pad.
    pub component: Option<String>,
    /// First pad's pin name, when the first item is a pad.
    pub pin: Option<String>,
    /// Second pad's component reference, when the second item is a pad.
    pub component2: Option<String>,
    /// Second pad's pin name, when the second item is a pad.
    pub pin2: Option<String>,
    /// True/false when both items are pads of the same/different footprints;
    /// `None` when the finding is not a pad-pair finding.
    pub same_footprint: Option<bool>,
    /// True when moving components could fix a cross-footprint pad-pair
    /// finding; `None` for findings that placement cannot address.
    pub placement_fixable: Option<bool>,
    /// Net class of the first item's net, when it has one.
    pub class: Option<String>,
    /// Net class of the second item's net, when it has one.
    pub class2: Option<String>,
}

/// Result of a DRC run.
#[derive(Debug, Clone, Default)]
pub struct DrcReport {
    /// Blocking violations introduced or left by routing.
    pub violations: Vec<Violation>,
    /// Fixed-input via DFM findings reported separately under the active policy.
    pub fixed_input_violations: Vec<Violation>,
    /// Fixed-input findings that involve an ignored net class. They are
    /// reported for visibility but do not block routing under
    /// `ignore_net_classes`.
    pub ignored_class_violations: Vec<Violation>,
    /// Total fixed-input via DFM findings before policy filtering.
    pub fixed_input_dfm_findings: usize,
    /// Number of copper items checked.
    pub items_checked: usize,
}

impl DrcReport {
    /// Returns true when no violation was found.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.violations.is_empty()
    }

    /// Moves fixed-input findings that involve an ignored net class out of
    /// the blocking arrays. New-copper findings always stay blocking, even
    /// when the other side belongs to an ignored class.
    ///
    /// Nets declared physical by routing intent (pour-deferred or
    /// fixed-obstacle) stay in the real DRC arrays even when their class is
    /// also ignored. Their copper remains an obstacle, so hiding it from DRC
    /// would make the report lie.
    pub fn scope_ignored_classes_with_intent(
        &mut self,
        board: &Board,
        ignore_classes: &[String],
        intent: &RoutingIntent,
    ) {
        let keep_real = intent.physical_net_names();
        self.scope_ignored_classes_keeping(board, ignore_classes, &keep_real);
    }

    fn scope_ignored_classes_keeping(
        &mut self,
        board: &Board,
        ignore_classes: &[String],
        keep_real: &[String],
    ) {
        if ignore_classes.is_empty() {
            return;
        }
        let ignored = |name: Option<&str>| {
            let Some(name) = name else {
                return false;
            };
            let Some(net) = board.nets.iter().find(|net| net.name == name) else {
                return false;
            };
            board.classes.get(net.class).is_some_and(|class| {
                ignore_classes
                    .iter()
                    .any(|ignored| ignored.eq_ignore_ascii_case(&class.name))
            })
        };
        let physical =
            |name: Option<&str>| name.is_some_and(|name| keep_real.iter().any(|keep| keep == name));
        let mut keep = Vec::with_capacity(self.violations.len());
        for violation in self.violations.drain(..) {
            if violation.fixed_input
                && (ignored(violation.net.as_deref()) || ignored(violation.net2.as_deref()))
                && !physical(violation.net.as_deref())
                && !physical(violation.net2.as_deref())
            {
                self.ignored_class_violations.push(violation);
            } else {
                keep.push(violation);
            }
        }
        self.violations = keep;
        let mut keep = Vec::with_capacity(self.fixed_input_violations.len());
        for violation in self.fixed_input_violations.drain(..) {
            if (ignored(violation.net.as_deref()) || ignored(violation.net2.as_deref()))
                && !physical(violation.net.as_deref())
                && !physical(violation.net2.as_deref())
            {
                self.ignored_class_violations.push(violation);
            } else {
                keep.push(violation);
            }
        }
        self.fixed_input_violations = keep;
    }

    /// Blocking findings introduced by routed copper (at least one item is
    /// outside the fixed input).
    #[must_use]
    pub fn new_copper_violations(&self) -> usize {
        self.violations
            .iter()
            .filter(|violation| !violation.fixed_input)
            .count()
    }

    /// Blocking fixed-input clearance/edge findings that remain after routing.
    #[must_use]
    pub fn fixed_input_clearance_violations(&self) -> usize {
        self.violations
            .iter()
            .filter(|violation| violation.fixed_input)
            .count()
    }

    /// Blocking findings between two pads of the same footprint.
    #[must_use]
    pub fn same_footprint_violations(&self) -> usize {
        self.violations
            .iter()
            .filter(|violation| violation.same_footprint == Some(true))
            .count()
    }

    /// Blocking cross-footprint pad-pair findings that placement could address.
    #[must_use]
    pub fn placement_fixable_violations(&self) -> usize {
        self.violations
            .iter()
            .filter(|violation| violation.placement_fixable == Some(true))
            .count()
    }

    /// Serialises the report as a small JSON document.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut output = String::from("{\n  \"violations\": [\n");
        write_violation_array(&mut output, &self.violations);
        output.push_str("  ],\n  \"fixed_input_violations\": [\n");
        write_violation_array(&mut output, &self.fixed_input_violations);
        output.push_str("  ],\n  \"ignored_class_violations\": [\n");
        write_violation_array(&mut output, &self.ignored_class_violations);
        let _ = write!(
            output,
            "  ],\n  \"new_copper_violations\": {},\n  \"fixed_input_clearance_violations\": {},\n  \"same_footprint_violations\": {},\n  \"placement_fixable_violations\": {}\n}}\n",
            self.new_copper_violations(),
            self.fixed_input_clearance_violations(),
            self.same_footprint_violations(),
            self.placement_fixable_violations()
        );
        output
    }
}

fn write_violation_array(output: &mut String, violations: &[Violation]) {
    for (index, violation) in violations.iter().enumerate() {
        let comma = if index + 1 == violations.len() {
            ""
        } else {
            ","
        };
        let _ = writeln!(
            output,
            "    {{\"type\": \"{}\", \"layer\": \"{}\", \"net\": {}, \"net2\": {}, \"item\": \"{}\", \"item2\": \"{}\", \"x\": {}, \"y\": {}, \"required\": {}, \"fixed_input\": {}, \"component\": {}, \"pin\": {}, \"component2\": {}, \"pin2\": {}, \"same_footprint\": {}, \"placement_fixable\": {}, \"class\": {}, \"class2\": {}}}{comma}",
            violation.kind,
            escape(&violation.layer),
            json_string(violation.net.as_deref()),
            json_string(violation.net2.as_deref()),
            violation.item,
            violation.item2,
            violation.x,
            violation.y,
            violation.required,
            violation.fixed_input,
            json_string(violation.component.as_deref()),
            json_string(violation.pin.as_deref()),
            json_string(violation.component2.as_deref()),
            json_string(violation.pin2.as_deref()),
            json_bool(violation.same_footprint),
            json_bool(violation.placement_fixable),
            json_string(violation.class.as_deref()),
            json_string(violation.class2.as_deref())
        );
    }
}

struct Item {
    net: Option<usize>,
    layer: usize,
    clearance: ClearanceItem,
    local_clearance: i64,
    pad: Option<usize>,
    shape: Shape,
    bbox: BBox,
    label: &'static str,
    fixed: bool,
}

/// Runs DRC on the existing board copper plus the newly routed copper,
/// including the configured via manufacturing constraints.
#[must_use]
pub fn check_board_with_options(
    board: &Board,
    traces: &[Trace],
    vias: &[Via],
    copper_to_edge: i64,
    dfm: &DfmOptions,
) -> DrcReport {
    let mut items = Vec::new();
    for (index, pad) in board.pads.iter().enumerate() {
        items.push(Item {
            net: pad.net,
            layer: pad.layer,
            clearance: board.pad_clearance_item(pad),
            local_clearance: board.pad_local_clearance(pad),
            pad: Some(index),
            shape: pad.shape.clone(),
            bbox: pad.shape.bbox(),
            label: "pad",
            fixed: true,
        });
    }
    for (trace, fixed) in board
        .traces
        .iter()
        .map(|trace| (trace, true))
        .chain(traces.iter().map(|trace| (trace, false)))
    {
        let shape = Shape::Path {
            points: trace.points.clone(),
            radius: trace.width / 2,
        };
        items.push(Item {
            net: Some(trace.net),
            layer: trace.layer,
            clearance: ClearanceItem::Trace(board.nets.get(trace.net).map_or(0, |net| net.class)),
            local_clearance: 0,
            pad: None,
            shape,
            bbox: trace_shape_bbox(trace),
            label: "trace",
            fixed,
        });
    }
    for (via, fixed) in board
        .placed_vias
        .iter()
        .map(|via| (via, true))
        .chain(vias.iter().map(|via| (via, false)))
    {
        let Some(definition) = board.vias.get(via.def) else {
            continue;
        };
        let shape = Shape::Circle {
            center: via.center,
            radius: definition.radius,
        };
        for (layer, _) in &definition.shapes {
            items.push(Item {
                net: Some(via.net),
                layer: *layer,
                clearance: board.via_clearance_item(via.net),
                local_clearance: 0,
                pad: None,
                shape: shape.clone(),
                bbox: shape.bbox(),
                label: "via",
                fixed,
            });
        }
    }
    let mut report = DrcReport {
        violations: Vec::new(),
        fixed_input_violations: Vec::new(),
        ignored_class_violations: Vec::new(),
        fixed_input_dfm_findings: 0,
        items_checked: items.len(),
    };
    let max_clearance = board
        .classes
        .iter()
        .map(|class| class.clearance)
        .chain(board.pad_local_clearances.values().copied())
        .fold(
            board
                .default_clearance
                .max(board.clearance_matrix.max_value()),
            i64::max,
        );
    for layer in 0..board.layers.len() {
        check_layer(board, &items, layer, max_clearance, &mut report);
    }
    check_via_dfm(board, traces, vias, dfm, &mut report);
    check_outline(board, &items, copper_to_edge, &mut report);
    report
}

fn check_via_dfm(
    board: &Board,
    traces: &[Trace],
    routed_vias: &[Via],
    dfm: &DfmOptions,
    report: &mut DrcReport,
) {
    let all_vias: Vec<(&Via, bool)> = board
        .placed_vias
        .iter()
        .map(|via| (via, true))
        .chain(routed_vias.iter().map(|via| (via, false)))
        .collect();
    check_via_pad_rules(board, &all_vias, dfm, report);
    let holes: Vec<((&Via, bool), &ViaDef, i64)> = all_vias
        .iter()
        .filter_map(|&(via, fixed)| {
            let definition = board.vias.get(via.def)?;
            let radius = dfm.hole_radius_for(board, via.def)?;
            Some(((via, fixed), definition, radius))
        })
        .collect();
    check_via_hole_spacing(board, &holes, dfm, report);
    if dfm.hole_clearance > 0 {
        check_via_hole_clearance(board, traces, &all_vias, &holes, dfm, report);
    }
}

fn check_via_pad_rules(
    board: &Board,
    all_vias: &[(&Via, bool)],
    dfm: &DfmOptions,
    report: &mut DrcReport,
) {
    if dfm.via_in_pad && dfm.via_touching_pad {
        return;
    }
    for &(via, fixed_input) in all_vias {
        let Some(definition) = board.vias.get(via.def) else {
            continue;
        };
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
            let layer = board
                .layers
                .get(pad.layer)
                .map_or_else(String::new, |entry| entry.name.clone());
            if !dfm.via_in_pad && pad.shape.contains_point(via.center) {
                push_dfm_violation(
                    report,
                    dfm,
                    fixed_input,
                    Violation {
                        kind: "via_in_pad",
                        layer: layer.clone(),
                        net: net_name(board, via.net),
                        net2: net_name(board, via.net),
                        item: "via",
                        item2: "pad",
                        x: via.center.x,
                        y: via.center.y,
                        required: 0,
                        fixed_input,
                        class: net_class_name(board, Some(via.net)),
                        class2: net_class_name(board, Some(via.net)),
                        ..Violation::default()
                    },
                );
            }
            if !dfm.via_touching_pad && via_shape.violates(&pad.shape, 0) {
                push_dfm_violation(
                    report,
                    dfm,
                    fixed_input,
                    Violation {
                        kind: "via_touching_pad",
                        layer,
                        net: net_name(board, via.net),
                        net2: net_name(board, via.net),
                        item: "via",
                        item2: "pad",
                        x: via.center.x,
                        y: via.center.y,
                        required: 0,
                        fixed_input,
                        class: net_class_name(board, Some(via.net)),
                        class2: net_class_name(board, Some(via.net)),
                        ..Violation::default()
                    },
                );
            }
        }
    }
}

fn check_via_hole_spacing(
    board: &Board,
    holes: &[((&Via, bool), &ViaDef, i64)],
    dfm: &DfmOptions,
    report: &mut DrcReport,
) {
    for (index, &((first, first_fixed), _, first_radius)) in holes.iter().enumerate() {
        for &((second, second_fixed), _, second_radius) in holes.iter().skip(index + 1) {
            if !dfm.vias_conflict_hole_spacing(board, first, second) {
                continue;
            }
            push_dfm_violation(
                report,
                dfm,
                first_fixed && second_fixed,
                Violation {
                    kind: "hole_to_hole",
                    layer: "all".to_string(),
                    net: net_name(board, first.net),
                    net2: net_name(board, second.net),
                    item: "via_hole",
                    item2: "via_hole",
                    x: first.center.x,
                    y: first.center.y,
                    required: first_radius
                        .saturating_add(second_radius)
                        .saturating_add(dfm.hole_to_hole_clearance.max(0)),
                    fixed_input: first_fixed && second_fixed,
                    class: net_class_name(board, Some(first.net)),
                    class2: net_class_name(board, Some(second.net)),
                    ..Violation::default()
                },
            );
        }
    }
}

fn check_via_hole_clearance(
    board: &Board,
    traces: &[Trace],
    all_vias: &[(&Via, bool)],
    holes: &[((&Via, bool), &ViaDef, i64)],
    dfm: &DfmOptions,
    report: &mut DrcReport,
) {
    for &((via, via_fixed), definition, hole_radius) in holes {
        let hole = Shape::Circle {
            center: via.center,
            radius: hole_radius,
        };
        check_hole_against_pads(board, via, via_fixed, definition, &hole, dfm, report);
        check_hole_against_traces(
            board,
            traces,
            (via, via_fixed),
            definition,
            &hole,
            dfm,
            report,
        );
        check_hole_against_vias(board, all_vias, via, via_fixed, &hole, dfm, report);
    }
}

fn check_hole_against_pads(
    board: &Board,
    via: &Via,
    via_fixed: bool,
    definition: &ViaDef,
    hole: &Shape,
    dfm: &DfmOptions,
    report: &mut DrcReport,
) {
    for pad in &board.pads {
        if pad.net == Some(via.net)
            || !definition
                .shapes
                .iter()
                .any(|(layer, _)| *layer == pad.layer)
            || !hole.violates(&pad.shape, dfm.hole_clearance)
        {
            continue;
        }
        push_dfm_violation(
            report,
            dfm,
            via_fixed,
            Violation {
                kind: "hole_clearance",
                layer: board
                    .layers
                    .get(pad.layer)
                    .map_or_else(String::new, |entry| entry.name.clone()),
                net: net_name(board, via.net),
                net2: pad.net.and_then(|net| net_name(board, net)),
                item: "via_hole",
                item2: "pad",
                x: via.center.x,
                y: via.center.y,
                required: dfm.hole_clearance,
                fixed_input: via_fixed,
                class: net_class_name(board, Some(via.net)),
                class2: net_class_name(board, pad.net),
                ..Violation::default()
            },
        );
    }
}

fn check_hole_against_traces(
    board: &Board,
    traces: &[Trace],
    via_probe: (&Via, bool),
    definition: &ViaDef,
    hole: &Shape,
    dfm: &DfmOptions,
    report: &mut DrcReport,
) {
    let (via, via_fixed) = via_probe;
    for (trace, trace_fixed) in board
        .traces
        .iter()
        .map(|trace| (trace, true))
        .chain(traces.iter().map(|trace| (trace, false)))
    {
        if trace.net == via.net
            || !definition
                .shapes
                .iter()
                .any(|(layer, _)| *layer == trace.layer)
        {
            continue;
        }
        let trace_shape = Shape::Path {
            points: trace.points.clone(),
            radius: trace.width / 2,
        };
        if !hole.violates(&trace_shape, dfm.hole_clearance) {
            continue;
        }
        push_dfm_violation(
            report,
            dfm,
            via_fixed && trace_fixed,
            Violation {
                kind: "hole_clearance",
                layer: board
                    .layers
                    .get(trace.layer)
                    .map_or_else(String::new, |entry| entry.name.clone()),
                net: net_name(board, via.net),
                net2: net_name(board, trace.net),
                item: "via_hole",
                item2: "trace",
                x: via.center.x,
                y: via.center.y,
                required: dfm.hole_clearance,
                fixed_input: via_fixed && trace_fixed,
                class: net_class_name(board, Some(via.net)),
                class2: net_class_name(board, Some(trace.net)),
                ..Violation::default()
            },
        );
    }
}

fn check_hole_against_vias(
    board: &Board,
    all_vias: &[(&Via, bool)],
    via: &Via,
    via_fixed: bool,
    hole: &Shape,
    dfm: &DfmOptions,
    report: &mut DrcReport,
) {
    for &(other, other_fixed) in all_vias {
        if other.net == via.net {
            continue;
        }
        let Some(other_definition) = board.vias.get(other.def) else {
            continue;
        };
        let other_shape = Shape::Circle {
            center: other.center,
            radius: other_definition.radius,
        };
        if !hole.violates(&other_shape, dfm.hole_clearance) {
            continue;
        }
        push_dfm_violation(
            report,
            dfm,
            via_fixed && other_fixed,
            Violation {
                kind: "hole_clearance",
                layer: "all".to_string(),
                net: net_name(board, via.net),
                net2: net_name(board, other.net),
                item: "via_hole",
                item2: "via",
                x: via.center.x,
                y: via.center.y,
                required: dfm.hole_clearance,
                fixed_input: via_fixed && other_fixed,
                class: net_class_name(board, Some(via.net)),
                class2: net_class_name(board, Some(other.net)),
                ..Violation::default()
            },
        );
    }
}

fn push_dfm_violation(
    report: &mut DrcReport,
    dfm: &DfmOptions,
    fixed_input: bool,
    violation: Violation,
) {
    if !fixed_input {
        report.violations.push(violation);
        return;
    }
    report.fixed_input_dfm_findings += 1;
    match dfm.fixed_copper_policy {
        FixedInputDfmPolicy::Error => report.violations.push(violation),
        FixedInputDfmPolicy::Warn => report.fixed_input_violations.push(violation),
        FixedInputDfmPolicy::Ignore => {}
    }
}

/// Returns true when a candidate copper shape of `net` on `layer` keeps the
/// required clearance from all foreign pads, traces and vias.
#[must_use]
pub fn shape_is_clear(
    board: &Board,
    traces: &[Trace],
    vias: &[Via],
    net: usize,
    layer: usize,
    shape: &Shape,
) -> bool {
    let Some(net_entry) = board.nets.get(net) else {
        return false;
    };
    let candidate = ClearanceItem::Trace(net_entry.class);
    for pad in &board.pads {
        if pad.net == Some(net) || pad.layer != layer {
            continue;
        }
        let required = board
            .clearance_between(candidate, board.pad_clearance_item(pad))
            .max(board.pad_local_clearance(pad));
        if shape.violates(&pad.shape, required) {
            return false;
        }
    }
    for trace in board.traces.iter().chain(traces.iter()) {
        if trace.net == net || trace.layer != layer {
            continue;
        }
        let Some(other_net) = board.nets.get(trace.net) else {
            continue;
        };
        let other = ClearanceItem::Trace(other_net.class);
        let required = board.clearance_between(candidate, other);
        let other_shape = Shape::Path {
            points: trace.points.clone(),
            radius: trace.width / 2,
        };
        if shape.violates(&other_shape, required) {
            return false;
        }
    }
    for via in board.placed_vias.iter().chain(vias.iter()) {
        if via.net == net {
            continue;
        }
        let Some(definition) = board.vias.get(via.def) else {
            continue;
        };
        if !definition
            .shapes
            .iter()
            .any(|(via_layer, _)| *via_layer == layer)
        {
            continue;
        }
        let required = board.clearance_between(candidate, board.via_clearance_item(via.net));
        let other = Shape::Circle {
            center: via.center,
            radius: definition.radius,
        };
        if shape.violates(&other, required) {
            return false;
        }
    }
    true
}

fn trace_shape_bbox(trace: &Trace) -> BBox {
    let Some(first) = trace.points.first() else {
        return BBox::new(crate::geom::Point::new(0, 0), crate::geom::Point::new(0, 0));
    };
    let mut bbox = BBox::new(*first, *first);
    for point in trace.points.iter().skip(1) {
        bbox = bbox.union(BBox::new(*point, *point));
    }
    bbox.expanded(trace.width / 2)
}

fn check_layer(
    board: &Board,
    items: &[Item],
    layer: usize,
    max_clearance: i64,
    report: &mut DrcReport,
) {
    let mut indices: Vec<usize> = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| (item.layer == layer).then_some(index))
        .collect();
    indices.sort_by_key(|&index| items[index].bbox.min.x);
    for position in 0..indices.len() {
        let Some(&first_index) = indices.get(position) else {
            continue;
        };
        let Some(first) = items.get(first_index) else {
            continue;
        };
        let limit = first.bbox.max.x.saturating_add(max_clearance);
        for &second_index in indices.iter().skip(position + 1) {
            let Some(second) = items.get(second_index) else {
                continue;
            };
            if second.bbox.min.x > limit {
                break;
            }
            if second.bbox.min.y > first.bbox.max.y.saturating_add(max_clearance)
                || second.bbox.max.y < first.bbox.min.y.saturating_sub(max_clearance)
            {
                continue;
            }
            if first.net.is_some() && first.net == second.net {
                continue;
            }
            let modeled_clearance = match (first.pad, second.pad) {
                (Some(first_pad), Some(second_pad)) => {
                    board.pad_pair_clearance(&board.pads[first_pad], &board.pads[second_pad])
                }
                _ => board.clearance_between(first.clearance, second.clearance),
            };
            let clearance = modeled_clearance
                .max(first.local_clearance)
                .max(second.local_clearance);
            if first.shape.violates(&second.shape, clearance) {
                let center = first.shape.report_center();
                let (component, pin) = pad_identity(board, first.pad);
                let (component2, pin2) = pad_identity(board, second.pad);
                let (same_footprint, placement_fixable) =
                    pad_pair_classification(board, first.pad, second.pad);
                report.violations.push(Violation {
                    kind: "clearance",
                    layer: board
                        .layers
                        .get(layer)
                        .map_or_else(String::new, |entry| entry.name.clone()),
                    net: first.net.and_then(|net| net_name(board, net)),
                    net2: second.net.and_then(|net| net_name(board, net)),
                    item: first.label,
                    item2: second.label,
                    x: center.x,
                    y: center.y,
                    required: clearance,
                    fixed_input: first.fixed && second.fixed,
                    component,
                    pin,
                    component2,
                    pin2,
                    same_footprint,
                    placement_fixable,
                    class: net_class_name(board, first.net),
                    class2: net_class_name(board, second.net),
                });
            }
        }
    }
}

fn check_outline(board: &Board, items: &[Item], copper_to_edge: i64, report: &mut DrcReport) {
    if copper_to_edge <= 0 {
        return;
    }
    for outline in &board.outlines {
        for (start, end) in crate::geom::polygon_edges(outline) {
            let edge = Shape::Path {
                points: vec![start, end],
                radius: 0,
            };
            for item in items {
                let required = copper_to_edge
                    .max(board.clearance_between(item.clearance, ClearanceItem::Boundary));
                if item.shape.violates(&edge, required) {
                    let center = item.shape.report_center();
                    let (component, pin) = pad_identity(board, item.pad);
                    report.violations.push(Violation {
                        kind: "edge_clearance",
                        layer: board
                            .layers
                            .get(item.layer)
                            .map_or_else(String::new, |entry| entry.name.clone()),
                        net: item.net.and_then(|net| net_name(board, net)),
                        net2: None,
                        item: item.label,
                        item2: "board_edge",
                        x: center.x,
                        y: center.y,
                        required,
                        fixed_input: item.fixed,
                        component,
                        pin,
                        component2: None,
                        pin2: None,
                        same_footprint: None,
                        placement_fixable: None,
                        class: net_class_name(board, item.net),
                        class2: None,
                    });
                }
            }
        }
    }
}

fn net_name(board: &Board, net: usize) -> Option<String> {
    board.nets.get(net).map(|entry| entry.name.clone())
}

fn net_class_name(board: &Board, net: Option<usize>) -> Option<String> {
    let net = net.and_then(|index| board.nets.get(index))?;
    board.classes.get(net.class).map(|class| class.name.clone())
}

fn pad_identity(board: &Board, pad: Option<usize>) -> (Option<String>, Option<String>) {
    pad.and_then(|index| board.pads.get(index))
        .map_or((None, None), |pad| {
            (Some(pad.pin.component.clone()), Some(pad.pin.pin.clone()))
        })
}

fn pad_pair_classification(
    board: &Board,
    first: Option<usize>,
    second: Option<usize>,
) -> (Option<bool>, Option<bool>) {
    let (Some(first), Some(second)) = (first, second) else {
        return (None, None);
    };
    let (Some(first), Some(second)) = (board.pads.get(first), board.pads.get(second)) else {
        return (None, None);
    };
    let same_footprint = first.pin.component == second.pin.component;
    (Some(same_footprint), Some(!same_footprint))
}

fn json_string(value: Option<&str>) -> String {
    match value {
        Some(value) => format!("\"{}\"", escape(value)),
        None => "null".to_string(),
    }
}

fn json_bool(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "true",
        Some(false) => "false",
        None => "null",
    }
}

fn escape(value: &str) -> String {
    let mut result = String::new();
    for character in value.chars() {
        match character {
            '"' => result.push_str("\\\""),
            '\\' => result.push_str("\\\\"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            _ => result.push(character),
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use crate::geom::{Point, Shape};
    use crate::intent::{IntentNet, NO_CONNECT_OBSTACLE_NET, RoutingIntent};
    use crate::model::{Board, Layer, Net, NetClass, Pad, PinKey, Resolution, Trace, Unit};

    use super::check_board_with_options;

    fn board_with_two_pads() -> Board {
        Board {
            name: "drc".to_string(),
            resolution: Resolution {
                unit: Unit::Um,
                value: 10,
            },
            layers: vec![Layer {
                name: "F.Cu".to_string(),
                signal: true,
            }],
            outlines: vec![vec![
                Point::new(-10_000, -10_000),
                Point::new(10_000, -10_000),
                Point::new(10_000, 10_000),
                Point::new(-10_000, 10_000),
            ]],
            pads: vec![
                Pad {
                    net: Some(0),
                    pin: PinKey {
                        component: "U1".to_string(),
                        pin: "1".to_string(),
                    },
                    layer: 0,
                    is_smd: true,
                    shape: Shape::Circle {
                        center: Point::new(0, 0),
                        radius: 500,
                    },
                },
                Pad {
                    net: Some(1),
                    pin: PinKey {
                        component: "U2".to_string(),
                        pin: "1".to_string(),
                    },
                    layer: 0,
                    is_smd: true,
                    shape: Shape::Circle {
                        center: Point::new(700, 0),
                        radius: 500,
                    },
                },
            ],
            nets: vec![
                Net {
                    name: "A".to_string(),
                    class: 0,
                    pins: Vec::new(),
                    fromto: Vec::new(),
                },
                Net {
                    name: "B".to_string(),
                    class: 0,
                    pins: Vec::new(),
                    fromto: Vec::new(),
                },
            ],
            classes: vec![NetClass {
                name: "default".to_string(),
                width: 100,
                clearance: 100,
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
            default_width: 100,
            default_clearance: 100,
            pad_local_clearances: std::collections::HashMap::new(),
        }
    }

    #[test]
    fn detects_pad_clearance_violation() {
        let board = board_with_two_pads();
        let report =
            check_board_with_options(&board, &[], &[], 0, &crate::dfm::DfmOptions::default());
        assert!(!report.is_clean());
        assert!(report.to_json().contains("clearance"));
    }

    #[test]
    fn reports_pad_references_and_classification_counts() {
        let mut board = board_with_two_pads();
        let report =
            check_board_with_options(&board, &[], &[], 0, &crate::dfm::DfmOptions::default());
        assert_eq!(report.violations.len(), 1);
        let violation = &report.violations[0];
        assert_eq!(violation.component.as_deref(), Some("U1"));
        assert_eq!(violation.pin.as_deref(), Some("1"));
        assert_eq!(violation.component2.as_deref(), Some("U2"));
        assert_eq!(violation.pin2.as_deref(), Some("1"));
        assert_eq!(violation.same_footprint, Some(false));
        assert_eq!(violation.placement_fixable, Some(true));
        assert_eq!(violation.class.as_deref(), Some("default"));
        assert_eq!(violation.class2.as_deref(), Some("default"));
        assert_eq!(report.new_copper_violations(), 0);
        assert_eq!(report.fixed_input_clearance_violations(), 1);
        assert_eq!(report.same_footprint_violations(), 0);
        assert_eq!(report.placement_fixable_violations(), 1);
        let json = report.to_json();
        for expected in [
            "\"new_copper_violations\": 0",
            "\"fixed_input_clearance_violations\": 1",
            "\"same_footprint_violations\": 0",
            "\"placement_fixable_violations\": 1",
            "\"component\": \"U1\"",
            "\"pin\": \"1\"",
            "\"component2\": \"U2\"",
            "\"pin2\": \"1\"",
            "\"same_footprint\": false",
            "\"placement_fixable\": true",
            "\"class\": \"default\"",
            "\"class2\": \"default\"",
            "\"fixed_input\": true",
        ] {
            assert!(json.contains(expected), "missing {expected:?}: {json}");
        }

        board.pads[1].pin.component = "U1".to_string();
        let report =
            check_board_with_options(&board, &[], &[], 0, &crate::dfm::DfmOptions::default());
        assert_eq!(report.violations.len(), 1);
        assert_eq!(report.violations[0].same_footprint, Some(true));
        assert_eq!(report.violations[0].placement_fixable, Some(false));
        assert_eq!(report.same_footprint_violations(), 1);
        assert_eq!(report.placement_fixable_violations(), 0);

        let trace = Trace {
            net: 0,
            layer: 0,
            width: 100,
            points: vec![Point::new(500, 0), Point::new(500, 1_000)],
            protected: false,
        };
        let report =
            check_board_with_options(&board, &[trace], &[], 0, &crate::dfm::DfmOptions::default());
        assert!(report.new_copper_violations() >= 1);
        assert!(report.fixed_input_clearance_violations() >= 1);
    }

    #[test]
    fn ignored_class_scope_moves_only_fixed_input_findings() {
        let mut board = board_with_two_pads();
        board.nets[1].class = 1;
        board.classes[0].nets = vec![0];
        board.classes.push(NetClass {
            name: "SKIP".to_string(),
            width: 100,
            clearance: 300,
            nets: vec![1],
            explicit_clearance: true,
            use_via: None,
            via_drill: None,
        });
        let mut report =
            check_board_with_options(&board, &[], &[], 0, &crate::dfm::DfmOptions::default());
        assert!(!report.is_clean());
        report.scope_ignored_classes_with_intent(
            &board,
            &["SKIP".to_string()],
            &RoutingIntent::default(),
        );
        assert!(report.is_clean(), "{}", report.to_json());
        assert_eq!(report.ignored_class_violations.len(), 1);
        assert!(report.ignored_class_violations[0].fixed_input);
        assert!(report.to_json().contains("ignored_class_violations"));

        // New copper near an ignored pad stays blocking even though the pad's
        // class is ignored.
        let trace = Trace {
            net: 0,
            layer: 0,
            width: 100,
            points: vec![Point::new(0, 0), Point::new(0, 2_000)],
            protected: false,
        };
        let mut report =
            check_board_with_options(&board, &[trace], &[], 0, &crate::dfm::DfmOptions::default());
        report.scope_ignored_classes_with_intent(
            &board,
            &["SKIP".to_string()],
            &RoutingIntent::default(),
        );
        assert_eq!(report.ignored_class_violations.len(), 1);
        assert_eq!(report.violations.len(), 1);
        assert!(!report.violations[0].fixed_input);
    }

    #[test]
    fn intent_physical_nets_stay_in_real_drc_when_class_ignored() {
        let mut board = board_with_two_pads();
        board.nets[1].class = 1;
        board.classes[0].nets = vec![0];
        board.classes.push(NetClass {
            name: "SKIP".to_string(),
            width: 100,
            clearance: 300,
            nets: vec![1],
            explicit_clearance: true,
            use_via: None,
            via_drill: None,
        });
        let intent = RoutingIntent {
            schema: Some("easyeda-routing-intent/1".to_string()),
            pour_nets: vec![IntentNet {
                net: "B".to_string(),
                router_action: "do-not-route".to_string(),
                connection: None,
                unrouted_status: None,
                drc: None,
            }],
            fixed_obstacle_nets: Vec::new(),
        };

        // Without intent, an ignored class hides fixed-input findings.
        let mut ignored =
            check_board_with_options(&board, &[], &[], 0, &crate::dfm::DfmOptions::default());
        ignored.scope_ignored_classes_with_intent(
            &board,
            &["SKIP".to_string()],
            &RoutingIntent::default(),
        );
        assert!(ignored.is_clean(), "{}", ignored.to_json());
        assert_eq!(ignored.ignored_class_violations.len(), 1);

        // A pour-deferred intent net stays in real DRC even though its class
        // is ignored; its copper remains a physical obstacle.
        let mut real =
            check_board_with_options(&board, &[], &[], 0, &crate::dfm::DfmOptions::default());
        real.scope_ignored_classes_with_intent(&board, &["SKIP".to_string()], &intent);
        assert_eq!(real.violations.len(), 1);
        assert!(real.violations[0].fixed_input);
        assert!(real.ignored_class_violations.is_empty());
    }

    #[test]
    fn sentinel_no_connect_net_stays_in_real_drc_without_an_intent_file() {
        let mut board = board_with_two_pads();
        board.nets[1].name = NO_CONNECT_OBSTACLE_NET.to_string();
        board.nets[1].class = 1;
        board.classes[0].nets = vec![0];
        board.classes.push(NetClass {
            name: "SKIP".to_string(),
            width: 100,
            clearance: 300,
            nets: vec![1],
            explicit_clearance: true,
            use_via: None,
            via_drill: None,
        });
        let mut report =
            check_board_with_options(&board, &[], &[], 0, &crate::dfm::DfmOptions::default());
        report.scope_ignored_classes_with_intent(
            &board,
            &["SKIP".to_string()],
            &RoutingIntent::default(),
        );
        assert_eq!(report.violations.len(), 1);
        assert!(report.ignored_class_violations.is_empty());
    }

    #[test]
    fn local_pad_clearance_raises_required_clearance() {
        let mut board = board_with_two_pads();
        // Surface gap is 200 board units, so the base 100-unit clearance is
        // legal.
        board.pads[1].shape = Shape::Circle {
            center: Point::new(1_200, 0),
            radius: 500,
        };
        let clean =
            check_board_with_options(&board, &[], &[], 0, &crate::dfm::DfmOptions::default());
        assert!(clean.is_clean(), "{}", clean.to_json());
        board.pad_local_clearances.insert(
            PinKey {
                component: "U1".to_string(),
                pin: "1".to_string(),
            },
            300,
        );
        let report =
            check_board_with_options(&board, &[], &[], 0, &crate::dfm::DfmOptions::default());
        assert!(!report.is_clean());
        assert!(
            report
                .violations
                .iter()
                .any(|violation| violation.kind == "clearance" && violation.required >= 300)
        );
    }

    #[test]
    fn class_local_smd_clearance_uses_typed_rule() {
        let dsn = r"(pcb class_local_smd
          (resolution um 10)
          (unit um)
          (structure
            (layer F.Cu (type signal) (property (index 0)))
            (boundary (path pcb 0 0 0 10000 0 10000 10000 0 10000 0 0))
            (rule (width 200) (clearance 300))
          )
          (placement
            (component PAD
              (place U1 3000 5000 front 0)
              (place U2 4000 5000 front 0)
            )
          )
          (library
            (image PAD (pin p 1 0 0))
            (padstack p (shape (rect F.Cu -150 -150 150 150)))
          )
          (network
            (net A (pins U1-1))
            (net B (pins U2-1))
            (class FAST A B
              (rule (width 200) (clearance 1000) (clearance 200 (type smd_smd)))
            )
          )
        )";
        let board = crate::dsn::parse_dsn(dsn, "class_local_smd")
            .unwrap_or_else(|error| panic!("parse class_local_smd: {error}"));
        let report =
            check_board_with_options(&board, &[], &[], 0, &crate::dfm::DfmOptions::default());
        assert!(report.is_clean(), "{}", report.to_json());
    }

    #[test]
    fn cross_class_smd_clearance_keeps_class_pair_rule() {
        let dsn = r"(pcb cross_class_smd
          (resolution um 10)
          (unit um)
          (structure
            (layer F.Cu (type signal) (property (index 0)))
            (boundary (path pcb 0 0 0 10000 0 10000 10000 0 10000 0 0))
            (rule (width 200) (clearance 300))
          )
          (placement
            (component PAD
              (place U1 3000 5000 front 0)
              (place U2 4000 5000 front 0)
            )
          )
          (library
            (image PAD (pin p 1 0 0))
            (padstack p (shape (rect F.Cu -150 -150 150 150)))
          )
          (network
            (net A (pins U1-1))
            (net B (pins U2-1))
            (class FAST A
              (rule (width 200) (clearance 1000) (clearance 200 (type smd_smd)))
            )
            (class FAST2 B
              (rule (width 200) (clearance 1000) (clearance 200 (type smd_smd)))
            )
          )
        )";
        let board = crate::dsn::parse_dsn(dsn, "cross_class_smd")
            .unwrap_or_else(|error| panic!("parse cross_class_smd: {error}"));
        let report =
            check_board_with_options(&board, &[], &[], 0, &crate::dfm::DfmOptions::default());
        assert!(
            report
                .violations
                .iter()
                .any(|violation| violation.kind == "clearance" && violation.required == 10_000),
            "{}",
            report.to_json()
        );
    }

    #[test]
    fn reports_configured_via_dfm_violations() {
        use crate::dfm::DfmOptions;
        use crate::model::ViaDef;

        let mut board = board_with_two_pads();
        board.layers.push(Layer {
            name: "B.Cu".to_string(),
            signal: true,
        });
        board.vias.push(ViaDef {
            name: "via_pwr".to_string(),
            shapes: vec![
                (
                    0,
                    Shape::Circle {
                        center: Point::new(0, 0),
                        radius: 800,
                    },
                ),
                (
                    1,
                    Shape::Circle {
                        center: Point::new(0, 0),
                        radius: 800,
                    },
                ),
            ],
            radius: 800,
            drill: Some(400),
        });
        board.placed_vias = vec![
            crate::model::Via {
                net: 0,
                def: 0,
                center: Point::new(0, 0),
                protected: false,
            },
            crate::model::Via {
                net: 0,
                def: 0,
                center: Point::new(1_000, 0),
                protected: false,
            },
            crate::model::Via {
                net: 0,
                def: 0,
                center: Point::new(1_600, 0),
                protected: false,
            },
        ];
        let dfm = DfmOptions {
            via_in_pad: false,
            via_touching_pad: false,
            hole_to_hole_clearance: 2_540,
            hole_clearance: 0,
            via_drills: vec![Some(400)],
            fixed_copper_policy: crate::dfm::FixedInputDfmPolicy::Error,
        };
        let report = check_board_with_options(&board, &[], &[], 0, &dfm);
        let kinds: Vec<&str> = report
            .violations
            .iter()
            .map(|violation| violation.kind)
            .collect();
        assert!(kinds.contains(&"via_in_pad"), "{kinds:?}");
        assert!(kinds.contains(&"via_touching_pad"), "{kinds:?}");
        assert!(kinds.contains(&"hole_to_hole"), "{kinds:?}");

        let relaxed = DfmOptions {
            via_in_pad: true,
            via_touching_pad: true,
            hole_to_hole_clearance: 0,
            hole_clearance: 0,
            via_drills: vec![Some(400)],
            fixed_copper_policy: crate::dfm::FixedInputDfmPolicy::Error,
        };
        let report = check_board_with_options(&board, &[], &[], 0, &relaxed);
        assert!(!report.violations.iter().any(|violation| matches!(
            violation.kind,
            "via_in_pad" | "via_touching_pad" | "hole_to_hole" | "hole_clearance"
        )));
    }

    #[test]
    fn separates_fixed_input_via_findings_from_new_copper() {
        use crate::dfm::{DfmOptions, FixedInputDfmPolicy};
        use crate::model::ViaDef;

        let mut board = board_with_two_pads();
        board.layers.push(Layer {
            name: "B.Cu".to_string(),
            signal: true,
        });
        board.vias.push(ViaDef {
            name: "via_sig".to_string(),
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
            drill: Some(200),
        });
        board.placed_vias = vec![crate::model::Via {
            net: 0,
            def: 0,
            center: Point::new(0, 0),
            protected: true,
        }];
        let warn = DfmOptions {
            via_in_pad: false,
            via_touching_pad: false,
            hole_to_hole_clearance: 0,
            hole_clearance: 0,
            via_drills: vec![Some(200)],
            fixed_copper_policy: FixedInputDfmPolicy::Warn,
        };
        let report = check_board_with_options(&board, &[], &[], 0, &warn);
        assert!(
            !report
                .violations
                .iter()
                .any(|violation| matches!(violation.kind, "via_in_pad" | "via_touching_pad")),
            "{:?}",
            report.violations
        );
        assert!(report.fixed_input_dfm_findings >= 1);
        assert!(
            report
                .fixed_input_violations
                .iter()
                .any(|violation| violation.kind == "via_touching_pad")
        );

        let error = DfmOptions {
            fixed_copper_policy: FixedInputDfmPolicy::Error,
            ..warn.clone()
        };
        let report = check_board_with_options(&board, &[], &[], 0, &error);
        assert!(
            report
                .violations
                .iter()
                .any(|violation| violation.kind == "via_touching_pad")
        );
        assert!(report.fixed_input_violations.is_empty());

        let ignore = DfmOptions {
            fixed_copper_policy: FixedInputDfmPolicy::Ignore,
            ..warn.clone()
        };
        let report = check_board_with_options(&board, &[], &[], 0, &ignore);
        assert!(
            !report
                .violations
                .iter()
                .any(|violation| matches!(violation.kind, "via_in_pad" | "via_touching_pad"))
        );
        assert!(report.fixed_input_violations.is_empty());
        assert!(report.fixed_input_dfm_findings >= 1);

        let routed = crate::model::Via {
            net: 1,
            def: 0,
            center: Point::new(700, 0),
            protected: false,
        };
        let report = check_board_with_options(&board, &[], std::slice::from_ref(&routed), 0, &warn);
        assert!(report.violations.iter().any(
            |violation| violation.kind == "via_in_pad" && violation.net.as_deref() == Some("B")
        ));
        assert!(
            report
                .fixed_input_violations
                .iter()
                .any(|violation| violation.kind == "via_touching_pad")
        );
    }
}
