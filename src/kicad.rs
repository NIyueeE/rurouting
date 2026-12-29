//! `KiCad` project, rules and JSON board readers.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::dsn::parse_document;
use crate::geom::{BBox, Point, Shape, rotate_point};
use crate::model::{
    Board, ClearanceMatrix, ComponentPlacement, Keepout, Layer, Net, NetClass, Pad, PinKey, Place,
    Plane, Resolution, Trace, Unit, Via, ViaDef,
};
use crate::sexpr::Sexp;

/// Settings overridden by a `.kicad_pro` project file.
#[derive(Debug, Clone, Default)]
pub struct ProjectOverrides {
    /// Copper-to-board-edge clearance in micrometres.
    pub copper_to_edge_um: Option<f64>,
}

/// Parses a `KiCad` JSON board document.
///
/// # Errors
///
/// Returns an error when the JSON document is malformed or has no usable
/// outline or layers.
#[expect(
    clippy::too_many_lines,
    reason = "KiCad JSON boards are built as one linear pass over the schema"
)]
pub fn parse_kicad_json(text: &str, fallback_name: &str) -> Result<Board, String> {
    let value: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let name = str_field(&value, "designName")
        .filter(|name| !name.is_empty())
        .unwrap_or(fallback_name)
        .to_string();
    let unit = match str_field(&value, "unit").map(str::to_ascii_uppercase) {
        Some(unit) if unit == "MIL" => Unit::Mil,
        Some(unit) if unit == "UM" => Unit::Um,
        _ => Unit::Mm,
    };
    let mut resolution_value = f64_field(&value, "resolution")
        .filter(|resolution| *resolution > 0.0)
        .unwrap_or(1.0);
    if (resolution_value - 1.0).abs() < 1e-9 && matches!(unit, Unit::Mm) {
        resolution_value = 10_000.0;
    }
    let resolution = Resolution {
        unit,
        value: round_u32(resolution_value).max(1),
    };
    let scale = f64::from(resolution.value);
    let layers: Vec<Layer> = {
        let entries = array_field(&value, "layers");
        if entries.is_empty() {
            vec![
                Layer {
                    name: "F.Cu".to_string(),
                    signal: true,
                },
                Layer {
                    name: "B.Cu".to_string(),
                    signal: true,
                },
            ]
        } else {
            entries
                .iter()
                .map(|entry| Layer {
                    name: str_field(entry, "name").unwrap_or("F.Cu").to_string(),
                    signal: !str_field(entry, "type")
                        .is_some_and(|kind| kind.eq_ignore_ascii_case("plane")),
                })
                .collect()
        }
    };
    let layer_index_by_name: HashMap<&str, usize> = layers
        .iter()
        .enumerate()
        .map(|(index, layer)| (layer.name.as_str(), index))
        .collect();
    let classes_entries = array_field(&value, "netClasses");
    let default_entry = classes_entries.iter().find(|entry| {
        str_field(entry, "name").is_some_and(|class_name| {
            class_name.eq_ignore_ascii_case("default")
                || class_name.eq_ignore_ascii_case("kicad_default")
        })
    });
    let default_width = default_entry
        .and_then(|entry| f64_field(entry, "traceWidth"))
        .map_or(0, |value| scaled(value, scale));
    let default_clearance = default_entry
        .and_then(|entry| f64_field(entry, "clearance"))
        .map_or(0, |value| scaled(value, scale));
    let mut classes = vec![NetClass {
        name: "default".to_string(),
        width: default_width,
        clearance: default_clearance,
        nets: Vec::new(),
        explicit_clearance: false,
        use_via: None,
        via_drill: None,
    }];
    let mut class_by_name: HashMap<String, usize> = HashMap::new();
    class_by_name.insert("default".to_string(), 0);
    class_by_name.insert("kicad_default".to_string(), 0);
    for entry in classes_entries {
        let Some(class_name) = str_field(entry, "name") else {
            continue;
        };
        if class_name.eq_ignore_ascii_case("default")
            || class_name.eq_ignore_ascii_case("kicad_default")
        {
            continue;
        }
        let clearance = f64_field(entry, "clearance").map_or(0, |value| scaled(value, scale));
        let width =
            f64_field(entry, "traceWidth").map_or(default_width, |value| scaled(value, scale));
        let index = classes.len();
        classes.push(NetClass {
            name: class_name.to_string(),
            width,
            clearance,
            nets: Vec::new(),
            explicit_clearance: clearance > 0,
            use_via: None,
            via_drill: None,
        });
        class_by_name.insert(class_name.to_string(), index);
    }
    let mut net_names: Vec<String> = Vec::new();
    let mut net_classes: HashMap<String, usize> = HashMap::new();
    for entry in array_field(&value, "nets") {
        let Some(net_name) = str_field(entry, "name") else {
            continue;
        };
        if !net_names.iter().any(|existing| existing == net_name) {
            net_names.push(net_name.to_string());
        }
        let class_index = str_field(entry, "className")
            .and_then(|class_name| class_by_name.get(class_name).copied())
            .unwrap_or(0);
        net_classes.insert(net_name.to_string(), class_index);
    }
    let mut register_net = |net_name: &str| -> usize {
        if let Some(&index) = net_classes.get(net_name) {
            return index;
        }
        let index = net_names.len();
        net_names.push(net_name.to_string());
        net_classes.insert(net_name.to_string(), 0);
        index
    };
    for entry in array_field(&value, "components") {
        for pad in array_field(entry, "pads") {
            if let Some(net_name) = str_field(pad, "netName").filter(|name| !name.is_empty()) {
                let net_index = register_net(net_name);
                let _ = net_index;
            }
        }
    }
    for entry in array_field(&value, "traces") {
        if let Some(net_name) = str_field(entry, "netName").filter(|name| !name.is_empty()) {
            register_net(net_name);
        }
    }
    for entry in array_field(&value, "vias") {
        if let Some(net_name) = str_field(entry, "netName").filter(|name| !name.is_empty()) {
            register_net(net_name);
        }
    }
    for entry in array_field(&value, "conductionAreas") {
        if let Some(net_name) = str_field(entry, "netName").filter(|name| !name.is_empty()) {
            register_net(net_name);
        }
    }
    let net_index_by_name: HashMap<String, usize> = net_names
        .iter()
        .enumerate()
        .map(|(index, name)| (name.clone(), index))
        .collect();
    let mut nets: Vec<Net> = net_names
        .iter()
        .map(|net_name| Net {
            name: net_name.clone(),
            class: net_classes.get(net_name).copied().unwrap_or(0),
            pins: Vec::new(),
            fromto: Vec::new(),
        })
        .collect();
    let mut pads: Vec<Pad> = Vec::new();
    let mut components_placements: Vec<ComponentPlacement> = Vec::new();
    for component in array_field(&value, "components") {
        let reference = str_field(component, "reference")
            .unwrap_or("U?")
            .to_string();
        let footprint = str_field(component, "footprint")
            .unwrap_or("Package")
            .to_string();
        let component_position = component
            .get("position")
            .and_then(point_from)
            .unwrap_or((0.0, 0.0));
        let rotation = f64_field(component, "rotation").unwrap_or(0.0);
        let component_layer = str_field(component, "layer");
        let is_front = !component_layer.is_some_and(|layer| layer.starts_with('B'));
        let component_board_position = to_board_point(component_position, scale);
        if let Some(entry) = components_placements
            .iter_mut()
            .find(|entry| entry.image == footprint)
        {
            entry.places.push(Place {
                reference: reference.clone(),
                x: component_board_position.x,
                y: component_board_position.y,
                front: is_front,
                rotation,
                fixed: false,
            });
        } else {
            components_placements.push(ComponentPlacement {
                image: footprint,
                places: vec![Place {
                    reference: reference.clone(),
                    x: component_board_position.x,
                    y: component_board_position.y,
                    front: is_front,
                    rotation,
                    fixed: false,
                }],
            });
        }
        for pad in array_field(component, "pads") {
            let pad_name = str_field(pad, "name").unwrap_or("1").to_string();
            let net_name = str_field(pad, "netName").filter(|name| !name.is_empty());
            let net = net_name.and_then(|name| net_index_by_name.get(name).copied());
            let pad_position = pad.get("position").and_then(point_from).unwrap_or_else(|| {
                let offset = pad.get("offset").and_then(point_from).unwrap_or((0.0, 0.0));
                let rotated = rotate_f64(offset.0, offset.1, rotation);
                (
                    component_position.0 + rotated.0,
                    component_position.1 + rotated.1,
                )
            });
            let center = to_board_point(pad_position, scale);
            let size = pad.get("size").and_then(point_from).unwrap_or((0.0, 0.0));
            let shape_kind = str_field(pad, "shape").unwrap_or("rect");
            let shape = pad_shape(shape_kind, size, rotation, center, scale);
            let drill = f64_field(pad, "drill").unwrap_or(0.0);
            let mut pad_layers: Vec<usize> = array_field(pad, "layers")
                .iter()
                .filter_map(Value::as_str)
                .filter_map(|layer_name| layer_index_by_name.get(layer_name).copied())
                .collect();
            if pad_layers.is_empty() {
                if drill > 0.0 {
                    pad_layers = (0..layers.len()).collect();
                } else if let Some(layer_name) = component_layer
                    && let Some(&index) = layer_index_by_name.get(layer_name)
                {
                    pad_layers.push(index);
                } else {
                    pad_layers.push(0);
                }
            }
            pad_layers.sort_unstable();
            pad_layers.dedup();
            let is_smd = pad_layers.len() <= 1;
            let pin = PinKey {
                component: reference.clone(),
                pin: pad_name,
            };
            if let Some(net_index) = net
                && let Some(entry) = nets.get_mut(net_index)
                && !entry.pins.contains(&pin)
            {
                entry.pins.push(pin.clone());
            }
            for layer in pad_layers {
                pads.push(Pad {
                    net,
                    pin: pin.clone(),
                    layer,
                    is_smd,
                    shape: shape.clone(),
                });
            }
        }
    }
    let mut traces = Vec::new();
    for entry in array_field(&value, "traces") {
        let Some(net_name) = str_field(entry, "netName") else {
            continue;
        };
        let Some(&net) = net_index_by_name.get(net_name) else {
            continue;
        };
        let Some(layer) = entry
            .get("layerIndex")
            .and_then(Value::as_u64)
            .and_then(|index| usize::try_from(index).ok())
            .filter(|index| *index < layers.len())
        else {
            continue;
        };
        let width = f64_field(entry, "width").map_or(0, |value| scaled(value, scale));
        let points: Vec<Point> = array_field(entry, "points")
            .iter()
            .filter_map(point_from)
            .map(|point| to_board_point(point, scale))
            .collect();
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
    let mut via_defs: Vec<ViaDef> = Vec::new();
    let mut via_def_by_key: HashMap<(usize, usize, i64, Option<i64>), usize> = HashMap::new();
    let mut placed_vias = Vec::new();
    for entry in array_field(&value, "vias") {
        let Some(net_name) = str_field(entry, "netName") else {
            continue;
        };
        let Some(&net) = net_index_by_name.get(net_name) else {
            continue;
        };
        let center = entry
            .get("position")
            .and_then(point_from)
            .map_or_else(|| Point::new(0, 0), |point| to_board_point(point, scale));
        let diameter = f64_field(entry, "diameter").map_or(0, |value| scaled(value, scale));
        let radius = (diameter / 2).max(1);
        let drill = f64_field(entry, "drill")
            .map(|value| scaled(value, scale))
            .filter(|value| *value > 0);
        let start = entry
            .get("startLayerIndex")
            .and_then(Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(0)
            .min(layers.len().saturating_sub(1));
        let end = entry
            .get("endLayerIndex")
            .and_then(Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or_else(|| layers.len().saturating_sub(1))
            .min(layers.len().saturating_sub(1))
            .max(start);
        let key = (start, end, radius, drill);
        let def_index = if let Some(&index) = via_def_by_key.get(&key) {
            index
        } else {
            let index = via_defs.len();
            let name = format!("Via[{start}-{end}]_d{radius}");
            let shapes = (start..=end)
                .map(|layer| {
                    (
                        layer,
                        Shape::Circle {
                            center: Point::new(0, 0),
                            radius,
                        },
                    )
                })
                .collect();
            via_defs.push(ViaDef {
                name,
                shapes,
                radius,
                drill,
            });
            via_def_by_key.insert(key, index);
            index
        };
        placed_vias.push(Via {
            net,
            def: def_index,
            center,
            protected: false,
        });
    }
    let mut planes = Vec::new();
    for entry in array_field(&value, "conductionAreas") {
        let Some(net_name) = str_field(entry, "netName") else {
            continue;
        };
        let Some(&net) = net_index_by_name.get(net_name) else {
            continue;
        };
        let Some(layer) = entry
            .get("layerIndex")
            .and_then(Value::as_u64)
            .and_then(|index| usize::try_from(index).ok())
            .filter(|index| *index < layers.len())
        else {
            continue;
        };
        let points: Vec<Point> = array_field(entry, "polygon")
            .iter()
            .filter_map(point_from)
            .map(|point| to_board_point(point, scale))
            .collect();
        if points.len() >= 3 {
            planes.push(Plane {
                net,
                layer,
                shape: Shape::Polygon { points },
            });
        }
    }
    let outlines = {
        let corners: Vec<Point> =
            array_field(value.get("outline").unwrap_or(&Value::Null), "corners")
                .iter()
                .filter_map(point_from)
                .map(|point| to_board_point(point, scale))
                .collect();
        if corners.len() >= 3 {
            vec![corners]
        } else {
            let mut bbox: Option<BBox> = None;
            for pad in &pads {
                bbox = Some(match bbox {
                    Some(current) => current.union(pad.shape.bbox()),
                    None => pad.shape.bbox(),
                });
            }
            for trace in &traces {
                for point in &trace.points {
                    let point_box = BBox::new(*point, *point).expanded(trace.width / 2);
                    bbox = Some(match bbox {
                        Some(current) => current.union(point_box),
                        None => point_box,
                    });
                }
            }
            let Some(bbox) = bbox else {
                return Err("KiCad JSON has no outline or geometry".to_string());
            };
            let margin = 2_000;
            let min = Point::new(bbox.min.x - margin, bbox.min.y - margin);
            let max = Point::new(bbox.max.x + margin, bbox.max.y + margin);
            vec![vec![
                min,
                Point::new(max.x, min.y),
                max,
                Point::new(min.x, max.y),
            ]]
        }
    };
    let outline_clearance = value
        .get("outline")
        .and_then(|outline| f64_field(outline, "clearance"))
        .map_or(0, |clearance| scaled(clearance, scale));
    let clearance_matrix = build_json_clearance_matrix(
        &value,
        &classes,
        &class_by_name,
        default_clearance,
        outline_clearance,
        scale,
    );
    for (index, net) in nets.iter().enumerate() {
        if let Some(class) = classes.get_mut(net.class) {
            class.nets.push(index);
        }
    }
    let mut default_width = default_width;
    let mut default_clearance = default_clearance;
    if let Some(first) = classes.first() {
        default_width = first.width;
        default_clearance = first.clearance;
    }
    Ok(Board {
        name,
        resolution,
        layers,
        outlines,
        pads,
        nets,
        classes,
        clearance_matrix,
        vias: via_defs,
        keepouts: Vec::new(),
        planes,
        traces,
        placed_vias,
        components: components_placements,
        default_width,
        default_clearance,
        pad_local_clearances: HashMap::default(),
    })
}

fn build_json_clearance_matrix(
    value: &Value,
    classes: &[NetClass],
    class_by_name: &HashMap<String, usize>,
    default_clearance: i64,
    outline_clearance: i64,
    scale: f64,
) -> ClearanceMatrix {
    let mut matrix = ClearanceMatrix::new(default_clearance);
    for name in ["default", "smd", "pin", "via", "area", "boundary"] {
        matrix.ensure_class(name);
    }
    let default_id = matrix.id("default").unwrap_or(0);
    matrix.set_base(default_id, default_clearance);
    matrix.set(default_id, default_id, default_clearance);
    let mut trace_ids = Vec::with_capacity(classes.len());
    for (index, class) in classes.iter().enumerate() {
        if index == 0 || !class.explicit_clearance {
            trace_ids.push(default_id);
            continue;
        }
        let id = matrix.ensure_class(&class.name);
        matrix.set_base(id, class.clearance);
        matrix.set(id, id, class.clearance);
        trace_ids.push(id);
    }
    for (first_index, &first_id) in trace_ids.iter().enumerate() {
        for (&second_id, second_class) in trace_ids.iter().zip(classes.iter()).skip(first_index + 1)
        {
            let value = classes[first_index].clearance.max(second_class.clearance);
            matrix.set(first_id, second_id, value);
        }
    }
    for rule in array_field(value, "clearanceRules") {
        let (Some(first), Some(second)) = (str_field(rule, "classA"), str_field(rule, "classB"))
        else {
            continue;
        };
        let Some(clearance) = f64_field(rule, "clearance") else {
            continue;
        };
        let first_name = class_by_name.get(first).map_or_else(
            || map_json_class_name(first),
            |index| map_json_class_name(&classes[*index].name),
        );
        let second_name = class_by_name.get(second).map_or_else(
            || map_json_class_name(second),
            |index| map_json_class_name(&classes[*index].name),
        );
        matrix.set_by_name(&first_name, &second_name, scaled(clearance, scale));
    }
    if outline_clearance > 0 {
        for (index, class) in classes.iter().enumerate() {
            let trace_name = if index == 0 || !class.explicit_clearance {
                "default"
            } else {
                class.name.as_str()
            };
            matrix.set_by_name(trace_name, "boundary", outline_clearance);
        }
    }
    matrix
}

fn map_json_class_name(name: &str) -> String {
    if name.eq_ignore_ascii_case("default") || name.eq_ignore_ascii_case("kicad_default") {
        "default".to_string()
    } else {
        name.to_string()
    }
}

fn pad_shape(kind: &str, size: (f64, f64), rotation: f64, center: Point, scale: f64) -> Shape {
    if kind.eq_ignore_ascii_case("circle") {
        let radius = round_i64(size.0.min(size.1) * scale / 2.0).max(1);
        return Shape::Circle { center, radius };
    }
    if kind.eq_ignore_ascii_case("oval") {
        let half_major = (size.0 - size.1).abs() * scale / 2.0;
        let radius = round_i64(size.0.min(size.1) * scale / 2.0).max(1);
        let (dx, dy) = if size.0 >= size.1 {
            rotate_f64(-half_major, 0.0, -rotation)
        } else {
            rotate_f64(0.0, half_major, -rotation)
        };
        let dx = round_i64(dx);
        let dy = round_i64(dy);
        return Shape::Path {
            points: vec![
                Point::new(center.x - dx, center.y - dy),
                Point::new(center.x + dx, center.y + dy),
            ],
            radius,
        };
    }
    let half_x = size.0 * scale / 2.0;
    let half_y = size.1 * scale / 2.0;
    let local = [
        (-half_x, -half_y),
        (half_x, -half_y),
        (half_x, half_y),
        (-half_x, half_y),
    ];
    let points = local
        .iter()
        .map(|&(x, y)| {
            let (rotated_x, rotated_y) = rotate_f64(x, y, -rotation);
            Point::new(
                center.x + round_i64(rotated_x),
                center.y + round_i64(rotated_y),
            )
        })
        .collect();
    Shape::Polygon { points }
}

fn rotate_f64(x: f64, y: f64, degrees: f64) -> (f64, f64) {
    let radians = degrees.to_radians();
    let (sin, cos) = radians.sin_cos();
    (x.mul_add(cos, -y * sin), x.mul_add(sin, y * cos))
}

fn to_board_point(point: (f64, f64), scale: f64) -> Point {
    Point::new(round_i64(point.0 * scale), round_i64(-point.1 * scale))
}

fn point_from(value: &Value) -> Option<(f64, f64)> {
    Some((f64_field(value, "x")?, f64_field(value, "y")?))
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn f64_field(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(Value::as_f64)
}

fn array_field<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn scaled(value: f64, scale: f64) -> i64 {
    round_i64(value * scale)
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "KiCad coordinates fit in board units"
)]
fn round_i64(value: f64) -> i64 {
    value.round() as i64
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "resolution values are positive and bounded"
)]
fn round_u32(value: f64) -> u32 {
    value.round() as u32
}

/// Applies a `.kicad_pro` project file to a board and returns settings that
/// belong to routing options rather than the board model.
///
/// # Errors
///
/// Returns an error when the JSON document is malformed.
pub fn apply_kicad_pro(board: &mut Board, text: &str) -> Result<ProjectOverrides, String> {
    let value: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let units_per_micrometer = board.resolution.units_per_micrometer();
    let mut copper_to_edge_um = None;
    if let Some(rules) = value.pointer("/board/design_settings/rules") {
        let min_track = f64_field(rules, "min_track_width").unwrap_or(0.0);
        let min_connection = f64_field(rules, "min_connection").unwrap_or(0.0);
        let min_width_mm = min_track.max(min_connection);
        if min_width_mm > 0.0 {
            let min_width = round_i64(min_width_mm * 1000.0 * units_per_micrometer).max(1);
            apply_width_floor(board, min_width);
        }
        copper_to_edge_um =
            f64_field(rules, "min_copper_edge_clearance").map(|value| value.max(0.0) * 1000.0);
    }
    if let Some(classes) = value
        .pointer("/net_settings/classes")
        .and_then(Value::as_array)
    {
        for entry in classes {
            let Some(name) = str_field(entry, "name") else {
                continue;
            };
            let Some(drill) = f64_field(entry, "via_drill")
                .filter(|value| *value > 0.0)
                .map(|value| round_i64(value * 1000.0 * units_per_micrometer).max(1))
            else {
                continue;
            };
            if let Some(class) = board.classes.iter_mut().find(|class| {
                class.name.eq_ignore_ascii_case(name)
                    || (name.eq_ignore_ascii_case("default")
                        && class.name.eq_ignore_ascii_case("kicad_default"))
            }) {
                class.via_drill = Some(drill);
            }
        }
    }
    Ok(ProjectOverrides { copper_to_edge_um })
}

/// Applies `KiCad` custom rules from a `.kicad_dru` document.
///
/// # Errors
///
/// Returns an error when the document cannot be parsed.
pub fn apply_kicad_dru(board: &mut Board, text: &str) -> Result<(), String> {
    let cleaned = strip_comments(text);
    let document = format!("(root {cleaned})");
    let root = parse_document(&document)?;
    let Some(items) = root.list() else {
        return Ok(());
    };
    let units_per_micrometer = board.resolution.units_per_micrometer();
    for item in items.iter().skip(1) {
        if item.head() != Some("rule") {
            continue;
        }
        let Some(parts) = item.list() else {
            continue;
        };
        let mut clearances = Vec::new();
        let mut condition = String::new();
        for part in parts.iter().skip(1) {
            match part.head() {
                Some("constraint") => {
                    let kind = part.atom_at(1).unwrap_or_default();
                    if !kind.eq_ignore_ascii_case("clearance")
                        && !kind.eq_ignore_ascii_case("creepage")
                    {
                        continue;
                    }
                    let min = part.list().and_then(|items| {
                        items.iter().find_map(|item| {
                            (item.head() == Some("min"))
                                .then(|| item.atom_at(1))
                                .flatten()
                        })
                    });
                    if let Some(value) = min
                        && let Some(clearance) = parse_length(value, units_per_micrometer)
                    {
                        clearances.push(clearance);
                    }
                }
                Some("condition") => {
                    if let Some(text) = part.atom_at(1) {
                        condition = text.to_string();
                    }
                }
                _ => {}
            }
        }
        if clearances.is_empty() {
            continue;
        }
        let clearance = clearances.into_iter().max().unwrap_or(0);
        apply_dru_rule(board, &condition, clearance);
    }
    Ok(())
}

fn apply_dru_rule(board: &mut Board, condition: &str, clearance: i64) {
    let targets = condition_targets(condition);
    let has_target_terms = !targets.nets_a.is_empty()
        || !targets.nets_b.is_empty()
        || !targets.classes_a.is_empty()
        || !targets.classes_b.is_empty()
        || !targets.common_classes.is_empty();
    let classes_a = resolve_condition_classes(
        board,
        &targets.nets_a,
        &targets.classes_a,
        &targets.common_classes,
    );
    let classes_b = resolve_condition_classes(
        board,
        &targets.nets_b,
        &targets.classes_b,
        &targets.common_classes,
    );
    if !has_target_terms {
        board.raise_global_clearance(clearance);
        return;
    }
    if classes_a.is_empty() && classes_b.is_empty() {
        return;
    }
    let all_classes: Vec<usize> = (0..board.classes.len()).collect();
    if condition.contains("||") || classes_a.is_empty() || classes_b.is_empty() {
        let mut targets: HashSet<usize> = HashSet::new();
        targets.extend(classes_a);
        targets.extend(classes_b);
        for first in targets {
            for &second in &all_classes {
                board.raise_clearance(first, second, clearance);
            }
        }
    } else {
        for &first in &classes_a {
            for &second in &classes_b {
                board.raise_clearance(first, second, clearance);
            }
        }
    }
}

#[derive(Default)]
struct ConditionTargets {
    nets_a: Vec<String>,
    nets_b: Vec<String>,
    classes_a: Vec<String>,
    classes_b: Vec<String>,
    common_classes: Vec<String>,
}

fn condition_targets(condition: &str) -> ConditionTargets {
    ConditionTargets {
        nets_a: extract_quoted(condition, "A.NetName"),
        nets_b: extract_quoted(condition, "B.NetName"),
        classes_a: extract_quoted(condition, "A.NetClass"),
        classes_b: extract_quoted(condition, "B.NetClass"),
        common_classes: extract_quoted(condition, "hasNetclass(")
            .into_iter()
            .chain(extract_quoted(condition, "hasNetClass("))
            .collect(),
    }
}

fn extract_quoted(text: &str, marker: &str) -> Vec<String> {
    let mut results = Vec::new();
    let mut search_from = 0_usize;
    while let Some(relative) = text[search_from..].find(marker) {
        let position = search_from + relative + marker.len();
        let rest = &text[position..];
        let quote = rest.find(['\'', '"']);
        if let Some(quote_index) = quote {
            let quote_char = rest.as_bytes()[quote_index];
            let after_quote = &rest[quote_index + 1..];
            if let Some(end_index) = after_quote.find(char::from(quote_char)) {
                results.push(after_quote[..end_index].to_string());
            }
        }
        search_from = position;
    }
    results
}

fn resolve_condition_classes(
    board: &Board,
    nets: &[String],
    class_names: &[String],
    common_classes: &[String],
) -> Vec<usize> {
    let mut result = Vec::new();
    for net_name in nets {
        for net in &board.nets {
            if &net.name == net_name && !result.contains(&net.class) {
                result.push(net.class);
            }
        }
    }
    for class_name in class_names.iter().chain(common_classes) {
        if let Some(index) = board.net_class_index(class_name)
            && !result.contains(&index)
        {
            result.push(index);
        }
    }
    result
}

fn parse_length(text: &str, units_per_micrometer: f64) -> Option<i64> {
    let trimmed = text.trim().to_ascii_lowercase();
    let (number_text, factor_um) = if let Some(value) = trimmed.strip_suffix("mm") {
        (value, 1000.0)
    } else if let Some(value) = trimmed.strip_suffix("mil") {
        (value, 25.4)
    } else if let Some(value) = trimmed.strip_suffix("um") {
        (value, 1.0)
    } else if let Some(value) = trimmed.strip_suffix("in") {
        (value, 25_400.0)
    } else {
        (trimmed.as_str(), 1000.0)
    };
    let number = number_text.trim().parse::<f64>().ok()?;
    Some(round_i64(number * factor_um * units_per_micrometer).max(0))
}

/// Applies `.kicad_pcb` supplemental constraints (setup minima and zone
/// clearance floors).
///
/// # Errors
///
/// Returns an error when the document cannot be parsed.
pub fn apply_kicad_pcb(board: &mut Board, text: &str) -> Result<(), String> {
    let cleaned = strip_comments(text);
    let root = parse_document(&cleaned)?;
    let Some(items) = root.list() else {
        return Ok(());
    };
    let units_per_micrometer = board.resolution.units_per_micrometer();
    for item in items.iter().skip(1) {
        let Some(parts) = item.list() else {
            continue;
        };
        match item.head() {
            Some("setup") => {
                for setting in parts.iter().skip(1) {
                    if setting.list().is_none() {
                        continue;
                    }
                    let Some(value) = setting.atom_at(1) else {
                        continue;
                    };
                    let Ok(number) = value.parse::<f64>() else {
                        continue;
                    };
                    let board_value = round_i64(number * 1000.0 * units_per_micrometer);
                    match setting.head() {
                        Some("trace_min") => apply_width_floor(board, board_value.max(1)),
                        Some("trace_clearance") => {
                            board.raise_global_clearance(board_value.max(0));
                        }
                        _ => {}
                    }
                }
            }
            Some("zone") => {
                let mut net_name = None;
                let mut clearance = None;
                for field in parts.iter().skip(1) {
                    if field.list().is_none() {
                        continue;
                    }
                    match field.head() {
                        Some("net_name") => {
                            net_name = field.atom_at(1).map(str::to_string);
                        }
                        Some("clearance") => {
                            if let Some(value) = field.atom_at(1)
                                && let Ok(number) = value.parse::<f64>()
                            {
                                clearance = Some(round_i64(number * 1000.0 * units_per_micrometer));
                            }
                        }
                        _ => {}
                    }
                }
                if let (Some(net_name), Some(clearance)) = (net_name, clearance)
                    && let Some(net) = board.nets.iter().find(|net| net.name == net_name)
                {
                    let class = net.class;
                    let all_classes: Vec<usize> = (0..board.classes.len()).collect();
                    for other in all_classes {
                        board.raise_clearance(class, other, clearance);
                    }
                }
            }
            Some("gr_text") => {
                if let Some(keepout) = copper_text_keepout(board, parts, units_per_micrometer) {
                    board.keepouts.push(keepout);
                }
            }
            Some("footprint" | "module") => {
                apply_footprint_local_clearances(board, parts, units_per_micrometer);
                apply_footprint_lock(board, parts);
            }
            _ => {}
        }
    }
    Ok(())
}

/// Copies a footprint's `(locked yes)` flag onto the matching DSN placement.
///
/// The DSN is the primary geometry input, but a supplemental `.kicad_pcb`
/// often carries the locks a user set in `KiCad`. Respecting them keeps
/// placement micro-adjustment from moving parts the board author locked.
fn apply_footprint_lock(board: &mut Board, parts: &[Sexp]) {
    let mut reference = None;
    let mut locked = false;
    for child in parts.iter().skip(1) {
        let Some(fields) = child.list() else {
            continue;
        };
        match child.head() {
            Some("property") => {
                if reference.is_none() && fields.get(1).and_then(Sexp::atom) == Some("Reference") {
                    reference = fields.get(2).and_then(Sexp::atom).map(str::to_string);
                }
            }
            Some("fp_text") => {
                if reference.is_none() && fields.get(1).and_then(Sexp::atom) == Some("reference") {
                    reference = fields.get(2).and_then(Sexp::atom).map(str::to_string);
                }
            }
            Some("locked") => {
                locked = fields
                    .get(1)
                    .and_then(Sexp::atom)
                    .is_none_or(|value| matches!(value, "yes" | "true" | "1"));
            }
            _ => {}
        }
    }
    let Some(reference) = reference else {
        return;
    };
    if !locked {
        return;
    }
    for component in &mut board.components {
        for place in &mut component.places {
            if place.reference == reference {
                place.fixed = true;
            }
        }
    }
}

/// Imports footprint-level and pad-level local clearances from one `KiCad`
/// footprint into the board's per-pin clearance floors.
fn apply_footprint_local_clearances(board: &mut Board, parts: &[Sexp], units_per_micrometer: f64) {
    let mut reference = None;
    let mut footprint_clearance = None;
    let mut pads: Vec<(String, i64)> = Vec::new();
    for child in parts.iter().skip(1) {
        let Some(fields) = child.list() else {
            continue;
        };
        match child.head() {
            Some("property") => {
                if reference.is_none() && fields.get(1).and_then(Sexp::atom) == Some("Reference") {
                    reference = fields.get(2).and_then(Sexp::atom).map(str::to_string);
                }
            }
            Some("fp_text") => {
                if reference.is_none() && fields.get(1).and_then(Sexp::atom) == Some("reference") {
                    reference = fields.get(2).and_then(Sexp::atom).map(str::to_string);
                }
            }
            Some("clearance") => {
                footprint_clearance = fields
                    .get(1)
                    .and_then(Sexp::atom)
                    .and_then(|value| value.parse::<f64>().ok())
                    .map(|value| round_i64(value * 1000.0 * units_per_micrometer).max(0));
            }
            Some("pad") => {
                let pin = fields
                    .get(1)
                    .and_then(Sexp::atom)
                    .unwrap_or_default()
                    .to_string();
                let pad_clearance = fields.iter().skip(2).find_map(|field| {
                    (field.head() == Some("clearance"))
                        .then(|| field.atom_at(1))
                        .flatten()
                        .and_then(|value| value.parse::<f64>().ok())
                        .map(|value| round_i64(value * 1000.0 * units_per_micrometer).max(0))
                });
                pads.push((pin, pad_clearance.unwrap_or(0)));
            }
            _ => {}
        }
    }
    let Some(reference) = reference else {
        return;
    };
    let fallback = footprint_clearance.unwrap_or(0);
    for (pin, pad_clearance) in pads {
        let clearance = if pad_clearance > 0 {
            pad_clearance
        } else {
            fallback
        };
        if clearance > 0 {
            board.pad_local_clearances.insert(
                PinKey {
                    component: reference.clone(),
                    pin,
                },
                clearance,
            );
        }
    }
}

fn copper_text_keepout(
    board: &Board,
    parts: &[Sexp],
    units_per_micrometer: f64,
) -> Option<Keepout> {
    if parts.iter().any(|part| part.head() == Some("hide")) {
        return None;
    }
    let text = parts.get(1)?.atom()?;
    let layer_name = sexp_child(parts, "layer")?.atom_at(1)?;
    if !layer_name.ends_with(".Cu") {
        return None;
    }
    let layer = kicad_layer_index(board, layer_name)?;
    let at = sexp_child(parts, "at")?;
    let x_mm = at.atom_at(1)?.parse::<f64>().ok()?;
    let y_mm = at.atom_at(2)?.parse::<f64>().ok()?;
    let angle = at
        .atom_at(3)
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(0.0);
    let font = sexp_child(parts, "effects").and_then(|effects| sexp_child(effects.list()?, "font"));
    let size = font.and_then(|font| sexp_child(font.list()?, "size"));
    let size_x = size
        .and_then(|size| size.atom_at(1))
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(1.0);
    let size_y = size
        .and_then(|size| size.atom_at(2))
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(size_x);
    let thickness = font
        .and_then(|font| sexp_child(font.list()?, "thickness"))
        .and_then(|thickness| thickness.atom_at(1))
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(0.15);
    let mut max_characters = 0_usize;
    let mut line_count = 0_usize;
    for line in text.split('\n') {
        line_count += 1;
        max_characters = max_characters.max(line.trim_end_matches('\r').chars().count());
    }
    let mut characters = text.chars().count().max(1);
    if line_count > 1 {
        // A line break is not one more character on the same line: bound the
        // widest rendered line instead of the concatenation of all lines.
        characters = max_characters.max(1);
    }
    let characters = f64::from(u32::try_from(characters.max(1)).unwrap_or(1));
    let half_width_mm = (characters * size_x + thickness).max(0.0) / 2.0;
    let half_height_mm = (size_y + thickness).max(0.0) / 2.0;
    let half_width = round_i64(half_width_mm * 1000.0 * units_per_micrometer);
    let half_height = round_i64(half_height_mm * 1000.0 * units_per_micrometer);
    let center = Point::new(
        round_i64(x_mm * 1000.0 * units_per_micrometer),
        -round_i64(y_mm * 1000.0 * units_per_micrometer),
    );
    let corners = [
        Point::new(-half_width, -half_height),
        Point::new(half_width, -half_height),
        Point::new(half_width, half_height),
        Point::new(-half_width, half_height),
    ];
    let points = corners
        .into_iter()
        .map(|corner| {
            let rotated = rotate_point(Point::new(corner.x, -corner.y), -angle);
            Point::new(
                center.x.saturating_add(rotated.x),
                center.y.saturating_add(rotated.y),
            )
        })
        .collect();
    Some(Keepout {
        name: String::new(),
        layers: vec![layer],
        shape: Shape::Polygon { points },
    })
}

fn sexp_child<'a>(parts: &'a [Sexp], name: &str) -> Option<&'a Sexp> {
    parts.iter().skip(1).find(|part| part.head() == Some(name))
}

fn kicad_layer_index(board: &Board, name: &str) -> Option<usize> {
    if let Some(index) = board.layers.iter().position(|entry| entry.name == name) {
        return Some(index);
    }
    if name == "F.Cu" {
        return Some(0);
    }
    if name == "B.Cu" {
        return board.layers.len().checked_sub(1);
    }
    name.strip_prefix("In")
        .and_then(|rest| rest.strip_suffix(".Cu"))
        .and_then(|index| index.parse::<usize>().ok())
        .filter(|index| *index > 0 && *index + 1 < board.layers.len())
}

fn apply_width_floor(board: &mut Board, min_width: i64) {
    board.default_width = board.default_width.max(min_width);
    for class in &mut board.classes {
        class.width = class.width.max(min_width);
    }
}

fn strip_comments(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut in_quote = false;
    let mut in_comment = false;
    for character in text.chars() {
        if in_comment {
            if character == '\n' {
                in_comment = false;
                result.push(character);
            }
            continue;
        }
        if character == '"' {
            in_quote = !in_quote;
            result.push(character);
        } else if character == '#' && !in_quote {
            in_comment = true;
        } else {
            result.push(character);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::{apply_kicad_dru, apply_kicad_pcb, apply_kicad_pro, parse_kicad_json};
    use crate::model::{Board, ClearanceItem, Layer, Net, NetClass, PinKey, Resolution, Unit};

    fn board_with_net(name: &str) -> Board {
        Board {
            name: "kicad".to_string(),
            resolution: Resolution {
                unit: Unit::Um,
                value: 10,
            },
            layers: vec![Layer {
                name: "F.Cu".to_string(),
                signal: true,
            }],
            outlines: Vec::new(),
            pads: Vec::new(),
            nets: vec![Net {
                name: name.to_string(),
                class: 0,
                pins: Vec::new(),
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

    #[test]
    fn parses_kicad_json_board() -> Result<(), String> {
        let text = r#"{
          "designName": "json_demo",
          "unit": "MM",
          "resolution": 10000,
          "layers": [{"index": 0, "name": "F.Cu", "type": "signal"}],
          "netClasses": [{"name": "default", "clearance": 0.2, "traceWidth": 0.25, "netNames": ["SIG"]}],
          "nets": [{"id": 1, "name": "SIG", "className": "default"}],
          "components": [{
            "reference": "U1", "footprint": "PAD",
            "position": {"x": 3.0, "y": 5.0}, "rotation": 0, "layer": "F.Cu",
            "pads": [{"name": "1", "netName": "SIG", "shape": "circle", "size": {"x": 0.8, "y": 0.8}, "position": {"x": 3.0, "y": 5.0}, "layers": ["F.Cu"]},
                      {"name": "2", "netName": "SIG", "shape": "circle", "size": {"x": 0.8, "y": 0.8}, "position": {"x": 17.0, "y": 5.0}, "layers": ["F.Cu"]}]
          }],
          "outline": {"corners": [{"x": 0, "y": 20}, {"x": 20, "y": 20}, {"x": 20, "y": 0}, {"x": 0, "y": 0}], "clearance": 0.25}
        }"#;
        let board = parse_kicad_json(text, "fallback")?;
        assert_eq!(board.name, "json_demo");
        assert_eq!(board.pads.len(), 2);
        assert_eq!(board.nets.len(), 1);
        assert_eq!(
            board.clearance_matrix.value(
                board.clearance_matrix.id("default").unwrap_or(0),
                board.clearance_matrix.id("default").unwrap_or(0)
            ),
            2000
        );
        Ok(())
    }

    #[test]
    fn applies_dru_project_and_pcb_constraints() -> Result<(), String> {
        let mut board = board_with_net("HV_A");
        let dru = "(version 1)\n(rule \"clear\" (constraint clearance (min 0.3mm)) (condition \"A.NetName == 'HV_A' || B.NetName == 'HV_A'\"))";
        apply_kicad_dru(&mut board, dru)?;
        assert!(board.clearance(0, 0) >= 3000);
        let mut board2 = board_with_net("HV_A");
        apply_kicad_dru(
            &mut board2,
            "(version 1)\n(rule \"clear\" (constraint clearance (min 0.3mm)) (condition \"A.NetName == 'OTHER'\"))",
        )?;
        assert_eq!(board2.clearance(0, 0), 200);
        let pro = r#"{"board":{"design_settings":{"rules":{"min_track_width":0.3,"min_connection":0.2,"min_copper_edge_clearance":0.5}}}}"#;
        let overrides = apply_kicad_pro(&mut board, pro)?;
        assert_eq!(board.classes[0].width, 3000);
        assert_eq!(overrides.copper_to_edge_um, Some(500.0));
        let zero_edge =
            r#"{"board":{"design_settings":{"rules":{"min_copper_edge_clearance":0.0}}}}"#;
        let overrides = apply_kicad_pro(&mut board, zero_edge)?;
        assert_eq!(overrides.copper_to_edge_um, Some(0.0));
        let net_settings = r#"{"net_settings":{"classes":[{"name":"Default","via_drill":0.254}]}}"#;
        apply_kicad_pro(&mut board, net_settings)?;
        assert_eq!(board.classes[0].via_drill, Some(2_540));
        apply_kicad_pcb(
            &mut board,
            "(kicad_pcb (setup (trace_min 0.4) (trace_clearance 0.35)) (zone (net_name \"HV_A\") (clearance 0.5)) (gr_text \"D5\" (at 5 6 0) (layer \"F.Cu\") (effects (font (size 1.5 1.5) (thickness 0.3)))))",
        )?;
        assert_eq!(board.classes[0].width, 4000);
        assert!(board.clearance(0, 0) >= 5000);
        assert_eq!(board.keepouts.len(), 1);
        assert_eq!(board.keepouts[0].layers, vec![0]);
        let _ = ClearanceItem::Trace(0);
        Ok(())
    }

    #[test]
    fn imports_footprint_and_pad_local_clearances() -> Result<(), String> {
        let mut board = board_with_net("+BATT");
        apply_kicad_pcb(
            &mut board,
            r#"(kicad_pcb
                (footprint "Wire_Pads:SolderWirePad_single_2mmDrill"
                    (layer "F.Cu")
                    (property "Reference" "P1" (at 0 0 0))
                    (clearance 0.5)
                    (pad "1" thru_hole rect (at 0 0) (size 4.5 4.5) (drill 2)
                        (layers "*.Cu") (net 1 "+BATT") (clearance 0.7))
                    (pad "2" thru_hole circle (at 5 0) (size 1 1) (drill 0.5)
                        (layers "*.Cu"))
                )
                (footprint "Other:Part"
                    (layer "F.Cu")
                    (fp_text reference "P2" (at 0 0))
                    (clearance 0.4)
                    (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu"))
                )
                (footprint "Other:Override"
                    (layer "F.Cu")
                    (property "Reference" "U1" (at 0 0 0))
                    (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu") (clearance 0.3))
                )
            )"#,
        )?;
        let key = |component: &str, pin: &str| PinKey {
            component: component.to_string(),
            pin: pin.to_string(),
        };
        assert_eq!(
            board.pad_local_clearances.get(&key("P1", "1")),
            Some(&7_000)
        );
        assert_eq!(
            board.pad_local_clearances.get(&key("P1", "2")),
            Some(&5_000)
        );
        assert_eq!(
            board.pad_local_clearances.get(&key("P2", "1")),
            Some(&4_000)
        );
        assert_eq!(
            board.pad_local_clearances.get(&key("U1", "1")),
            Some(&3_000)
        );
        Ok(())
    }

    #[test]
    fn copper_text_keepout_uses_longest_line_and_line_count() -> Result<(), String> {
        let mut board = board_with_net("SIG");
        apply_kicad_pcb(
            &mut board,
            "(kicad_pcb (gr_text \"High voltage LED\\npower supply v1.0\" (at 199 112 0) (layer \"F.Cu\") (effects (font (size 1.5 1.5) (thickness 0.3)))))",
        )?;
        let keepout = board
            .keepouts
            .first()
            .ok_or_else(|| "missing copper text keepout".to_string())?;
        let bbox = keepout.shape.bbox();
        let width = bbox.max.x.saturating_sub(bbox.min.x);
        let height = bbox.max.y.saturating_sub(bbox.min.y);
        // Longest line is 17 characters, not 34 (the count including the
        // newline), so the approximation must stop short of pads at x = 218.18
        // mm.
        assert_eq!(width, 258_000);
        assert_eq!(height, 18_000);
        assert!(bbox.max.x < 2_181_800);
        Ok(())
    }

    #[test]
    fn parses_kicad_json_via_drill() -> Result<(), String> {
        let text = r#"{
          "designName": "json_via",
          "unit": "MM",
          "resolution": 10000,
          "layers": [
            {"index": 0, "name": "F.Cu", "type": "signal"},
            {"index": 1, "name": "B.Cu", "type": "signal"}
          ],
          "netClasses": [{"name": "default", "clearance": 0.2, "traceWidth": 0.25}],
          "nets": [{"id": 1, "name": "SIG", "className": "default"}],
          "components": [],
          "vias": [{
            "netName": "SIG",
            "position": {"x": 1.0, "y": 2.0},
            "diameter": 0.8,
            "drill": 0.4,
            "startLayerIndex": 0,
            "endLayerIndex": 1
          }],
          "outline": {"corners": [{"x": 0, "y": 20}, {"x": 20, "y": 20}, {"x": 20, "y": 0}, {"x": 0, "y": 0}], "clearance": 0.25}
        }"#;
        let board = parse_kicad_json(text, "fallback")?;
        assert_eq!(board.vias.len(), 1);
        assert_eq!(board.vias[0].drill, Some(4_000));
        Ok(())
    }
}
