//! Specctra SES writer.

use std::fmt::Write;

use crate::geom::Shape;
use crate::model::{Board, Place, Trace, Via};

/// Writes a Specctra session containing the board's placement and routes.
#[must_use]
pub fn write_ses(board: &Board, traces: &[Trace], vias: &[Via], session_name: &str) -> String {
    let mut output = String::new();
    let _ = writeln!(output, "(session {}", write_name(session_name));
    let _ = writeln!(output, "  (base_design {})", write_name(&board.name));
    write_placement(&mut output, board);
    let _ = writeln!(output, "  (was_is)");
    let _ = writeln!(output, "  (routes");
    let _ = writeln!(
        output,
        "    (resolution {} {})",
        board.resolution.unit.as_str(),
        board.resolution.value
    );
    let _ = writeln!(
        output,
        "    (parser (host_cad \"rurouting\") (host_version \"{}\"))",
        env!("CARGO_PKG_VERSION")
    );
    write_library_out(&mut output, board);
    write_network_out(&mut output, board, traces, vias);
    let _ = writeln!(output, "  )");
    let _ = writeln!(output, ")");
    output
}

fn write_placement(output: &mut String, board: &Board) {
    let _ = writeln!(output, "  (placement");
    let _ = writeln!(
        output,
        "    (resolution {} {})",
        board.resolution.unit.as_str(),
        board.resolution.value
    );
    for component in &board.components {
        let _ = writeln!(output, "    (component {}", write_name(&component.image));
        for place in &component.places {
            write_place(output, place);
        }
        let _ = writeln!(output, "    )");
    }
    let _ = writeln!(output, "  )");
}

fn write_place(output: &mut String, place: &Place) {
    let _ = writeln!(
        output,
        "      (place {} {} {} {} {}{})",
        write_name(&place.reference),
        place.x,
        place.y,
        if place.front { "front" } else { "back" },
        format_number(place.rotation),
        if place.fixed {
            " (lock_type position)"
        } else {
            ""
        }
    );
}

fn write_library_out(output: &mut String, board: &Board) {
    let _ = writeln!(output, "    (library_out");
    for definition in &board.vias {
        let _ = writeln!(output, "      (padstack {}", write_name(&definition.name));
        for (layer, shape) in &definition.shapes {
            let Some(layer) = board.layers.get(*layer) else {
                continue;
            };
            write_shape(output, shape, &layer.name, 8);
        }
        let _ = writeln!(output, "        (attach off)");
        let _ = writeln!(output, "      )");
    }
    let _ = writeln!(output, "    )");
}

fn write_shape(output: &mut String, shape: &Shape, layer: &str, indent: usize) {
    let padding = " ".repeat(indent);
    match shape {
        Shape::Circle { center, radius } => {
            let _ = writeln!(
                output,
                "{padding}(shape (circle {} {} {} {}))",
                write_name(layer),
                radius.saturating_mul(2),
                center.x,
                center.y
            );
        }
        Shape::Polygon { points } => {
            let coordinates = format_points(points);
            let _ = writeln!(
                output,
                "{padding}(shape (polygon {} 0{coordinates}))",
                write_name(layer)
            );
        }
        Shape::Path { points, radius } => {
            let coordinates = format_points(points);
            let _ = writeln!(
                output,
                "{padding}(shape (path {} {}{coordinates}))",
                write_name(layer),
                radius.saturating_mul(2)
            );
        }
    }
}

fn write_network_out(output: &mut String, board: &Board, traces: &[Trace], vias: &[Via]) {
    let mut traces_by_net: Vec<Vec<&Trace>> = vec![Vec::new(); board.nets.len()];
    let mut vias_by_net: Vec<Vec<&Via>> = vec![Vec::new(); board.nets.len()];
    for trace in board.traces.iter().chain(traces.iter()) {
        if let Some(entries) = traces_by_net.get_mut(trace.net) {
            entries.push(trace);
        }
    }
    for via in board.placed_vias.iter().chain(vias.iter()) {
        if let Some(entries) = vias_by_net.get_mut(via.net) {
            entries.push(via);
        }
    }
    let _ = writeln!(output, "    (network_out");
    for (net_index, net) in board.nets.iter().enumerate() {
        let net_traces = traces_by_net.get(net_index).map_or(&[][..], Vec::as_slice);
        let net_vias = vias_by_net.get(net_index).map_or(&[][..], Vec::as_slice);
        if net_traces.is_empty() && net_vias.is_empty() {
            continue;
        }
        let _ = writeln!(output, "      (net {}", write_name(&net.name));
        for trace in net_traces {
            let Some(layer) = board.layers.get(trace.layer) else {
                continue;
            };
            let _ = write!(
                output,
                "        (wire (path {} {}{})",
                write_name(&layer.name),
                trace.width,
                format_points(&trace.points)
            );
            if trace.protected {
                let _ = write!(output, " (type protect)");
            }
            let _ = writeln!(output, ")");
        }
        for via in net_vias {
            let Some(definition) = board.vias.get(via.def) else {
                continue;
            };
            let _ = write!(
                output,
                "        (via {} {} {}",
                write_name(&definition.name),
                via.center.x,
                via.center.y
            );
            if via.protected {
                let _ = write!(output, " (type protect)");
            }
            let _ = writeln!(output, ")");
        }
        let _ = writeln!(output, "      )");
    }
    let _ = writeln!(output, "    )");
}

fn format_points(points: &[crate::geom::Point]) -> String {
    let mut result = String::new();
    for point in points {
        let _ = write!(result, " {} {}", point.x, point.y);
    }
    result
}

fn format_number(value: f64) -> String {
    if value.fract().abs() < 1e-9 {
        format!("{value:.0}")
    } else {
        format!("{value}")
    }
}

fn write_name(name: &str) -> String {
    let needs_quote = name.is_empty()
        || name
            .chars()
            .any(|character| character.is_whitespace() || matches!(character, '(' | ')' | '"'));
    if !needs_quote {
        return name.to_string();
    }
    let mut result = String::from("\"");
    for character in name.chars() {
        if character == '"' || character == '\\' {
            result.push('\\');
        }
        result.push(character);
    }
    result.push('"');
    result
}

#[cfg(test)]
mod tests {
    use crate::geom::{Point, Shape};
    use crate::model::{
        Board, ComponentPlacement, Layer, Net, NetClass, Pad, PinKey, Place, Resolution, Trace,
        Unit, Via, ViaDef,
    };

    use super::write_ses;

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one fixture exercises protected and routed SES output"
    )]
    fn writes_net_route_and_via() {
        let board = Board {
            name: "demo".to_string(),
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
                Point::new(1_000, 0),
                Point::new(1_000, 1_000),
                Point::new(0, 1_000),
            ]],
            pads: vec![Pad {
                net: Some(0),
                pin: PinKey {
                    component: "U1".to_string(),
                    pin: "1".to_string(),
                },
                layer: 0,
                is_smd: true,
                shape: Shape::Circle {
                    center: Point::new(100, 100),
                    radius: 10,
                },
            }],
            nets: vec![Net {
                name: "SIG".to_string(),
                class: 0,
                pins: Vec::new(),
                fromto: Vec::new(),
            }],
            classes: vec![NetClass {
                name: "default".to_string(),
                width: 20,
                clearance: 10,
                nets: vec![0],
                explicit_clearance: false,
                use_via: None,
                via_drill: None,
            }],
            clearance_matrix: crate::model::ClearanceMatrix::default(),
            vias: vec![ViaDef {
                name: "Via".to_string(),
                shapes: vec![(
                    0,
                    Shape::Circle {
                        center: Point::new(0, 0),
                        radius: 10,
                    },
                )],
                radius: 10,
                drill: None,
            }],
            keepouts: Vec::new(),
            planes: Vec::new(),
            traces: vec![Trace {
                net: 0,
                layer: 0,
                width: 20,
                points: vec![Point::new(100, 100), Point::new(200, 100)],
                protected: true,
            }],
            placed_vias: vec![Via {
                net: 0,
                def: 0,
                center: Point::new(500, 500),
                protected: true,
            }],
            components: vec![ComponentPlacement {
                image: "Pkg".to_string(),
                places: vec![Place {
                    reference: "U1".to_string(),
                    x: 100,
                    y: 200,
                    front: true,
                    rotation: 0.0,
                    fixed: true,
                }],
            }],
            default_width: 20,
            default_clearance: 10,
            pad_local_clearances: std::collections::HashMap::new(),
        };
        let traces = vec![Trace {
            net: 0,
            layer: 0,
            width: 20,
            points: vec![Point::new(100, 100), Point::new(900, 100)],
            protected: false,
        }];
        let vias = vec![Via {
            net: 0,
            def: 0,
            center: Point::new(700, 500),
            protected: false,
        }];
        let text = write_ses(&board, &traces, &vias, "demo");
        assert!(text.contains("(session demo"));
        assert!(text.contains("(net SIG"));
        assert!(text.contains("(wire (path F.Cu 20 100 100 900 100))"));
        assert!(text.contains("(wire (path F.Cu 20 100 100 200 100) (type protect))"));
        assert!(text.contains("(via Via 500 500 (type protect))"));
        assert!(text.contains("(via Via 700 500)"));
        assert!(!text.contains("(via Via 700 500 (type protect))"));
        assert_eq!(text.matches("(type protect)").count(), 2);
        assert!(text.contains("(place U1 100 200 front 0 (lock_type position))"));
    }
}
