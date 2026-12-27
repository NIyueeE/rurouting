//! Design-rule checking for routed copper.

use std::fmt::Write;

use crate::geom::{BBox, Shape};
use crate::model::{Board, ClearanceItem, Trace, Via};

/// One clearance violation.
#[derive(Debug, Clone)]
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
}

/// Result of a DRC run.
#[derive(Debug, Clone, Default)]
pub struct DrcReport {
    /// Detected violations.
    pub violations: Vec<Violation>,
    /// Number of copper items checked.
    pub items_checked: usize,
}

impl DrcReport {
    /// Returns true when no violation was found.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.violations.is_empty()
    }

    /// Serialises the report as a small JSON document.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut output = String::from("{\n  \"violations\": [\n");
        for (index, violation) in self.violations.iter().enumerate() {
            let comma = if index + 1 == self.violations.len() {
                ""
            } else {
                ","
            };
            let _ = writeln!(
                output,
                "    {{\"type\": \"{}\", \"layer\": \"{}\", \"net\": {}, \"net2\": {}, \"item\": \"{}\", \"item2\": \"{}\", \"x\": {}, \"y\": {}, \"required\": {}}}{comma}",
                violation.kind,
                escape(&violation.layer),
                json_string(violation.net.as_deref()),
                json_string(violation.net2.as_deref()),
                violation.item,
                violation.item2,
                violation.x,
                violation.y,
                violation.required
            );
        }
        let _ = write!(output, "  ]\n}}\n");
        output
    }
}

struct Item {
    net: Option<usize>,
    layer: usize,
    clearance: ClearanceItem,
    shape: Shape,
    bbox: BBox,
    label: &'static str,
}

/// Runs DRC on the existing board copper plus the newly routed copper.
#[must_use]
pub fn check_board(
    board: &Board,
    traces: &[Trace],
    vias: &[Via],
    copper_to_edge: i64,
) -> DrcReport {
    let mut items = Vec::new();
    for pad in &board.pads {
        items.push(Item {
            net: pad.net,
            layer: pad.layer,
            clearance: board.pad_clearance_item(pad),
            shape: pad.shape.clone(),
            bbox: pad.shape.bbox(),
            label: "pad",
        });
    }
    for trace in board.traces.iter().chain(traces.iter()) {
        let shape = Shape::Path {
            points: trace.points.clone(),
            radius: trace.width / 2,
        };
        items.push(Item {
            net: Some(trace.net),
            layer: trace.layer,
            clearance: ClearanceItem::Trace(board.nets.get(trace.net).map_or(0, |net| net.class)),
            shape,
            bbox: trace_shape_bbox(trace),
            label: "trace",
        });
    }
    for via in board.placed_vias.iter().chain(vias.iter()) {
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
                shape: shape.clone(),
                bbox: shape.bbox(),
                label: "via",
            });
        }
    }
    let mut report = DrcReport {
        violations: Vec::new(),
        items_checked: items.len(),
    };
    let max_clearance = board.classes.iter().map(|class| class.clearance).fold(
        board
            .default_clearance
            .max(board.clearance_matrix.max_value()),
        i64::max,
    );
    for layer in 0..board.layers.len() {
        check_layer(board, &items, layer, max_clearance, &mut report);
    }
    check_outline(board, &items, copper_to_edge, &mut report);
    report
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
        let required = board.clearance_between(candidate, board.pad_clearance_item(pad));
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
            let clearance = board.clearance_between(first.clearance, second.clearance);
            if first.shape.violates(&second.shape, clearance) {
                let center = first.shape.report_center();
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
                    });
                }
            }
        }
    }
}

fn net_name(board: &Board, net: usize) -> Option<String> {
    board.nets.get(net).map(|entry| entry.name.clone())
}

fn json_string(value: Option<&str>) -> String {
    match value {
        Some(value) => format!("\"{}\"", escape(value)),
        None => "null".to_string(),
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
    use crate::model::{Board, Layer, Net, NetClass, Pad, PinKey, Resolution, Unit};

    use super::check_board;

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
        }
    }

    #[test]
    fn detects_pad_clearance_violation() {
        let board = board_with_two_pads();
        let report = check_board(&board, &[], &[], 0);
        assert!(!report.is_clean());
        assert!(report.to_json().contains("clearance"));
    }
}
