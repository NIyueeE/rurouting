//! Supplemental Specctra `.rules` file support.

use crate::dsn::parse_document;
use crate::geom::{Point, Shape};
use crate::model::{Board, NetClass, ViaDef};
use crate::sexpr::Sexp;

/// Applies a Specctra `.rules` document to an existing board.
///
/// Updates widths, clearance rules (including typed class pairs), net classes
/// and via padstacks. Unsupported scopes such as `autoroute_settings` are
/// ignored.
///
/// # Errors
///
/// Returns an error when the rules file is malformed.
pub fn apply_rules(board: &mut Board, text: &str) -> Result<(), String> {
    let root = parse_document(text)?;
    let items = root
        .list()
        .ok_or_else(|| "rules root must be a list".to_string())?;
    if items.first().and_then(Sexp::atom) != Some("rules") {
        return Err("rules root must start with (rules ...)".to_string());
    }
    let scale = i64::from(board.resolution.value.max(1));
    for scope in items.iter().skip(1) {
        let Some(parts) = scope.list() else {
            continue;
        };
        match scope.head() {
            Some("rule") => apply_rule(board, parts, scale, None)?,
            Some("class") => apply_class(board, parts, scale)?,
            Some("padstack") => apply_padstack(board, parts, scale),
            _ => {}
        }
    }
    rebuild_class_nets(board);
    Ok(())
}

fn apply_class(board: &mut Board, parts: &[Sexp], scale: i64) -> Result<(), String> {
    let Some(name) = parts.get(1).and_then(Sexp::atom) else {
        return Ok(());
    };
    let mut net_names = Vec::new();
    for item in parts.iter().skip(2) {
        if let Some(net_name) = item.atom() {
            net_names.push(net_name.to_string());
        }
    }
    let class_index = if let Some(index) = board.net_class_index(name) {
        index
    } else {
        let index = board.classes.len();
        board.classes.push(NetClass {
            name: name.to_string(),
            width: board.default_width,
            clearance: board.default_clearance,
            nets: Vec::new(),
            explicit_clearance: false,
            use_via: None,
            via_drill: None,
        });
        index
    };
    for net in &mut board.nets {
        if net_names.iter().any(|name| name == &net.name) {
            net.class = class_index;
        }
    }
    for item in parts.iter().skip(2) {
        if let Some(sub) = item.list() {
            apply_rule(board, sub, scale, Some(class_index))?;
        }
    }
    Ok(())
}

fn apply_rule(
    board: &mut Board,
    parts: &[Sexp],
    scale: i64,
    class: Option<usize>,
) -> Result<(), String> {
    for item in parts.iter().skip(1) {
        let Some(parts) = item.list() else {
            continue;
        };
        match item.head() {
            Some("width") => {
                let Some(value) = parts.get(1).and_then(Sexp::atom) else {
                    continue;
                };
                let width = scale_number(value, scale)?;
                if let Some(class_index) = class {
                    if let Some(entry) = board.classes.get_mut(class_index) {
                        entry.width = width;
                    }
                } else {
                    board.default_width = width;
                    if let Some(entry) = board.classes.first_mut() {
                        entry.width = width;
                    }
                }
            }
            Some("clear" | "clearance") => {
                let Some(value) = parts.get(1).and_then(Sexp::atom) else {
                    continue;
                };
                let clearance = scale_number(value, scale)?;
                let names = parts
                    .get(2)
                    .filter(|scope| scope.head() == Some("type"))
                    .map_or_else(Vec::new, type_names);
                if let Some((first, second)) = split_rule_pair(&names) {
                    board
                        .clearance_matrix
                        .set_by_name(&first, &second, clearance);
                } else if let Some(class_index) = class {
                    if let Some(entry) = board.classes.get_mut(class_index) {
                        entry.clearance = entry.clearance.max(clearance);
                        entry.explicit_clearance = true;
                        board
                            .clearance_matrix
                            .set_by_name(&entry.name, &entry.name, clearance);
                    }
                } else {
                    board.raise_global_clearance(clearance);
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn apply_padstack(board: &mut Board, parts: &[Sexp], scale: i64) {
    let Some(name) = parts.get(1).and_then(Sexp::atom) else {
        return;
    };
    if board.vias.iter().any(|via| via.name == name) {
        return;
    }
    let mut shapes = Vec::new();
    let mut radius = 0_i64;
    for item in parts.iter().skip(2) {
        let Some(shape_wrapper) = item.list() else {
            continue;
        };
        if item.head() != Some("shape") {
            continue;
        }
        let Some(shape_scope) = shape_wrapper.get(1).and_then(Sexp::list) else {
            continue;
        };
        if shape_scope.first().and_then(Sexp::atom) != Some("circle") {
            continue;
        }
        let Some(layer_name) = shape_scope.get(1).and_then(Sexp::atom) else {
            continue;
        };
        let Some(layer_index) = board
            .layers
            .iter()
            .position(|layer| layer.name == layer_name)
        else {
            continue;
        };
        let Some(diameter) = shape_scope.get(2).and_then(Sexp::atom) else {
            continue;
        };
        let Ok(diameter) = parse_f64(diameter) else {
            continue;
        };
        let center_x = shape_scope
            .get(3)
            .and_then(Sexp::atom)
            .and_then(|value| parse_f64(value).ok())
            .unwrap_or(0.0);
        let center_y = shape_scope
            .get(4)
            .and_then(Sexp::atom)
            .and_then(|value| parse_f64(value).ok())
            .unwrap_or(0.0);
        let shape_radius = scale_signed(diameter / 2.0, scale).max(0);
        let shape = Shape::Circle {
            center: Point::new(scale_signed(center_x, scale), scale_signed(center_y, scale)),
            radius: shape_radius,
        };
        radius = radius.max(shape_radius);
        shapes.push((layer_index, shape));
    }
    if !shapes.is_empty() {
        board.vias.push(ViaDef {
            name: name.to_string(),
            shapes,
            radius,
            drill: None,
        });
    }
}

fn rebuild_class_nets(board: &mut Board) {
    let class_count = board.classes.len();
    let mut nets_by_class = vec![Vec::new(); class_count];
    for (index, net) in board.nets.iter().enumerate() {
        if let Some(entry) = nets_by_class.get_mut(net.class) {
            entry.push(index);
        }
    }
    for (class, nets) in board.classes.iter_mut().zip(nets_by_class) {
        class.nets = nets;
    }
}

fn type_names(scope: &Sexp) -> Vec<String> {
    let Some(items) = scope.list() else {
        return Vec::new();
    };
    let atoms: Vec<&str> = items.iter().skip(1).filter_map(Sexp::atom).collect();
    if atoms.is_empty() {
        return Vec::new();
    }
    let joined = atoms.join(" ").replace('"', "");
    joined.split_once('_').map_or_else(
        || vec![joined.trim().to_string()],
        |(first, second)| vec![first.trim().to_string(), second.trim().to_string()],
    )
}

fn split_rule_pair(names: &[String]) -> Option<(String, String)> {
    match names {
        [first, second] => Some((map_name(first), map_name(second))),
        [only] => {
            if only.eq_ignore_ascii_case("smd_to_turn_gap") {
                None
            } else {
                Some((map_name(only), map_name(only)))
            }
        }
        _ => None,
    }
}

fn map_name(name: &str) -> String {
    if name.eq_ignore_ascii_case("wire")
        || name.eq_ignore_ascii_case("kicad_default")
        || name.eq_ignore_ascii_case("default")
    {
        "default".to_string()
    } else {
        name.to_string()
    }
}

fn parse_f64(text: &str) -> Result<f64, String> {
    text.parse::<f64>()
        .map_err(|_| format!("invalid number '{text}'"))
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "rules coordinates are small enough to fit in board units"
)]
fn scale_number(text: &str, scale: i64) -> Result<i64, String> {
    Ok((parse_f64(text)? * scale as f64).round() as i64)
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "rules coordinates are small enough to fit in board units"
)]
fn scale_signed(value: f64, scale: i64) -> i64 {
    (value * scale as f64).round() as i64
}

#[cfg(test)]
mod tests {
    use crate::model::{Board, Layer, Net, NetClass, Resolution, Unit};

    use super::apply_rules;

    fn empty_board() -> Board {
        Board {
            name: "rules".to_string(),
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
            outlines: Vec::new(),
            pads: Vec::new(),
            nets: vec![Net {
                name: "A".to_string(),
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
    fn applies_width_clearance_and_padstack() -> Result<(), String> {
        let rules = r#"(rules PCB rules
  (rule
    (width 400.0)
    (clear 152.6)
    (clear 38.2 (type smd_smd))
  )
  (padstack "Via_test"
    (shape (circle F.Cu 600.0 0.0 0.0))
    (shape (circle B.Cu 600.0 0.0 0.0))
    (attach off)
  )
)"#;
        let mut board = empty_board();
        apply_rules(&mut board, rules)?;
        assert_eq!(board.default_width, 4000);
        assert_eq!(board.default_clearance, 1526);
        assert_eq!(board.classes[0].width, 4000);
        assert_eq!(
            board.clearance_between(
                crate::model::ClearanceItem::Smd,
                crate::model::ClearanceItem::Smd
            ),
            382
        );
        assert!(board.vias.iter().any(|via| via.name == "Via_test"));
        Ok(())
    }
}
