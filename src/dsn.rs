//! Specctra DSN reader.
//!
//! The reader understands the subset of the DSN grammar needed for headless
//! routing: structure, placement, library, network and wiring. Unsupported
//! scopes are skipped instead of rejecting the whole file.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::geom::{Point, Shape, rotate_point};
use crate::model::{
    Board, ClearanceMatrix, ComponentPlacement, Diagnostic, FixedCopperSummary, Keepout, Layer,
    Net, NetClass, Pad, PinKey, Place, Plane, Resolution, Trace, Unit, Via, ViaDef,
};
use crate::sexpr::{Sexp, parse_with_quote};

const DEFAULT_RESOLUTION: u32 = 100;

/// Parses a DSN document into a board model.
///
/// # Errors
///
/// Returns an error when the S-expression is malformed or the board has no
/// usable outline, layers or library data.
#[cfg(test)]
pub fn parse_dsn(text: &str, fallback_name: &str) -> Result<Board, String> {
    parse_dsn_with_diagnostics(text, fallback_name).map(|(board, _)| board)
}

/// Parses a DSN document and also returns non-fatal input diagnostics.
///
/// # Errors
///
/// Returns an error when the S-expression is malformed or the board has no
/// usable outline, layers or library data.
#[cfg(test)]
pub fn parse_dsn_with_diagnostics(
    text: &str,
    fallback_name: &str,
) -> Result<(Board, Vec<Diagnostic>), String> {
    parse_dsn_with_fixed_copper_map(text, fallback_name, &BTreeMap::new())
        .map(|(board, diagnostics, _)| (board, diagnostics))
}

/// Parses a DSN document, applies an optional fixed-copper net map and returns
/// non-fatal input diagnostics plus conversion counts.
///
/// # Errors
///
/// Returns an error when the S-expression is malformed or the board has no
/// usable outline, layers or library data.
pub fn parse_dsn_with_fixed_copper_map(
    text: &str,
    fallback_name: &str,
    fixed_copper_nets: &BTreeMap<String, String>,
) -> Result<(Board, Vec<Diagnostic>, FixedCopperSummary), String> {
    let root = parse_document(text)?;
    let items = root
        .list()
        .ok_or_else(|| "DSN root must be a list".to_string())?;
    let Some("pcb") = items.first().and_then(Sexp::atom) else {
        return Err("DSN root must start with (pcb ...)".to_string());
    };
    let name = items
        .get(1)
        .and_then(Sexp::atom)
        .unwrap_or(fallback_name)
        .to_string();
    let (resolution, resolution_defaulted) = find_resolution(items);
    let scale = i64::from(resolution.value.max(1));
    let mut raw = RawDsn::default();
    if resolution_defaulted {
        raw.diagnostics.push(Diagnostic::warning(
            "default_resolution_used",
            format!(
                "DSN has no explicit resolution value; using the default 100 units per {}",
                resolution.unit.as_str()
            ),
        ));
    }
    for scope in items.iter().skip(2) {
        match scope.head() {
            Some("structure") => parse_structure(scope, scale, &mut raw)?,
            Some("placement") => parse_placement(scope, scale, &mut raw)?,
            Some("library") => parse_library(scope, scale, &mut raw)?,
            Some("network") => parse_network(scope, scale, &mut raw)?,
            Some("wiring") => parse_wiring(scope, scale, &mut raw)?,
            _ => {}
        }
    }
    build_board(name, resolution, raw, fixed_copper_nets)
}

/// Parses a Specctra S-expression document, honoring its `string_quote` setting.
///
/// # Errors
///
/// Returns a parse error when the document is malformed.
pub fn parse_document(text: &str) -> Result<Sexp, String> {
    let quote = detect_quote_character(text).unwrap_or(b'"');
    let sanitized = sanitize_quote_setting(text);
    parse_with_quote(&sanitized, quote).map_err(|error| error.to_string())
}

fn detect_quote_character(text: &str) -> Option<u8> {
    let index = text.find("string_quote")?;
    let rest = &text[index + "string_quote".len()..];
    let trimmed = rest.trim_start();
    trimmed.as_bytes().first().copied()
}

fn sanitize_quote_setting(text: &str) -> String {
    let Some(index) = text.find("string_quote") else {
        return text.to_string();
    };
    let value_start = index
        + "string_quote".len()
        + (text[index + "string_quote".len()..].len()
            - text[index + "string_quote".len()..].trim_start().len());
    let mut result = text.to_string();
    if let Some(character) = result.get(value_start..=value_start)
        && (character == "\"" || character == "'")
    {
        result.replace_range(value_start..=value_start, "_");
    }
    result
}

#[derive(Default)]
struct RawDsn {
    layers: Vec<Layer>,
    outlines: Vec<Vec<Point>>,
    via_names: Vec<String>,
    keepouts: Vec<Keepout>,
    planes: Vec<RawPlane>,
    default_width: i64,
    default_clearance: i64,
    images: HashMap<String, Image>,
    padstacks: HashMap<String, Padstack>,
    places: Vec<RawPlace>,
    raw_nets: Vec<RawNet>,
    raw_classes: Vec<RawClass>,
    raw_traces: Vec<RawTrace>,
    raw_vias: Vec<RawVia>,
    clearance_rules: Vec<RawClearanceRule>,
    class_pair_rules: Vec<RawClassPair>,
    flip_style_rotate_first: bool,
    plane_windows_skipped: usize,
    diagnostics: Vec<Diagnostic>,
}

struct RawPlane {
    net_name: String,
    layer: usize,
    shape: Shape,
}

struct RawPlace {
    image: String,
    place: Place,
}

struct RawNet {
    name: String,
    pin_refs: Vec<String>,
    fromto: Vec<(String, String)>,
}

struct RawClass {
    name: String,
    net_names: Vec<String>,
    width: Option<i64>,
    clearance: Option<i64>,
    use_via: Option<String>,
}

struct RawTrace {
    name: Option<String>,
    net_name: String,
    layer: usize,
    width: i64,
    points: Vec<Point>,
    protected: bool,
}

struct RawVia {
    name: Option<String>,
    padstack: String,
    center: Point,
    net_name: Option<String>,
    protected: bool,
}

struct RawClearanceRule {
    value: i64,
    names: Vec<String>,
    class: Option<String>,
}

struct RawClassPair {
    classes: Vec<String>,
    clearances: Vec<(i64, Vec<String>)>,
}

#[derive(Default)]
struct Image {
    pins: Vec<ImagePin>,
    keepouts: Vec<ImageKeepout>,
}

struct ImageKeepout {
    layer: String,
    shape: Shape,
}

struct ImagePin {
    padstack: String,
    name: String,
    x: i64,
    y: i64,
    rotation: f64,
}

#[derive(Default)]
struct Padstack {
    shapes: Vec<PadstackShape>,
}

struct PadstackShape {
    layer: String,
    shape: Shape,
}

struct ShapeInfo {
    layer: String,
    shape: Shape,
}

fn find_resolution(items: &[Sexp]) -> (Resolution, bool) {
    let mut unit = Unit::Um;
    let mut value = DEFAULT_RESOLUTION;
    let mut explicit = false;
    for item in items {
        match item.head() {
            Some("unit") => {
                if let Some(parsed) = item.atom_at(1).and_then(Unit::parse) {
                    unit = parsed;
                }
            }
            Some("resolution") => {
                if let Some(parsed) = item.atom_at(1).and_then(Unit::parse) {
                    unit = parsed;
                }
                if let Some(parsed) = item.atom_at(2).and_then(parse_u32) {
                    value = parsed;
                    explicit = true;
                }
            }
            _ => {}
        }
    }
    (Resolution { unit, value }, !explicit)
}

fn parse_u32(text: &str) -> Option<u32> {
    text.parse::<u32>()
        .ok()
        .or_else(|| text.parse::<f64>().ok().map(round_to_u32))
}

fn parse_structure(scope: &Sexp, scale: i64, raw: &mut RawDsn) -> Result<(), String> {
    let Some(items) = scope.list() else {
        return Ok(());
    };
    for item in items.iter().skip(1) {
        let Some(parts) = item.list() else {
            continue;
        };
        match item.head() {
            Some("layer") => {
                let name = parts
                    .get(1)
                    .and_then(Sexp::atom)
                    .ok_or_else(|| "layer scope without a name".to_string())?;
                let signal = parts
                    .iter()
                    .skip(2)
                    .find(|part| part.head() == Some("type"))
                    .and_then(|part| part.atom_at(1))
                    .is_none_or(|kind| !kind.eq_ignore_ascii_case("power"));
                raw.layers.push(Layer {
                    name: name.to_string(),
                    signal,
                });
            }
            Some("boundary") => {
                for shape_scope in parts.iter().skip(1) {
                    if shape_scope.list().is_none() {
                        continue;
                    }
                    let info = parse_shape_scope(shape_scope, scale)?;
                    let points = shape_points(&info.shape);
                    if points.len() >= 3 {
                        raw.outlines.push(points);
                    }
                }
            }
            Some("via") => {
                for part in parts.iter().skip(1) {
                    if let Some(name) = part.atom() {
                        raw.via_names.push(name.to_string());
                    }
                }
            }
            Some("rule") => parse_rule(parts, scale, raw)?,
            Some("keepout" | "wire_keepout") => parse_keepout(parts, scale, raw)?,
            Some("plane") => parse_plane(parts, scale, raw)?,
            Some("place_control") => parse_place_control(parts, raw),
            // `(grid via|wire|place ...)` scopes carry no copper geometry and
            // have no effect on routing; EasyEDA exports emit them routinely.
            Some("grid") | None => {}
            Some(other) => raw.diagnostics.push(Diagnostic::warning(
                "ignored_structure_construct",
                format!("ignored unsupported structure construct '{other}'"),
            )),
        }
    }
    Ok(())
}

fn parse_rule(parts: &[Sexp], scale: i64, raw: &mut RawDsn) -> Result<(), String> {
    for part in parts.iter().skip(1) {
        match part.head() {
            Some("width") => {
                if part.get(2).is_none()
                    && let Some(value) = part.atom_at(1)
                {
                    raw.default_width = scale_value(parse_f64(value)?, scale);
                }
            }
            Some("clearance") => {
                let Some((value, names)) = parse_clearance_rule(part, scale)? else {
                    continue;
                };
                if let Some(names) = names {
                    raw.clearance_rules.push(RawClearanceRule {
                        value,
                        names,
                        class: None,
                    });
                } else {
                    raw.default_clearance = value;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

type ClearanceSpec = (i64, Option<Vec<String>>);

fn parse_clearance_rule(part: &Sexp, scale: i64) -> Result<Option<ClearanceSpec>, String> {
    let Some(raw_value) = part.atom_at(1) else {
        return Ok(None);
    };
    let value = scale_value(parse_f64(raw_value)?, scale);
    let names = match part.get(2) {
        None => None,
        Some(scope) if scope.head() == Some("type") => {
            let typed: Vec<String> = scope.list().map_or_else(Vec::new, |items| {
                items
                    .iter()
                    .skip(1)
                    .filter_map(Sexp::atom)
                    .map(str::to_string)
                    .collect()
            });
            if typed.is_empty() {
                return Ok(None);
            }
            Some(typed)
        }
        Some(_) => return Ok(None),
    };
    Ok(Some((value, names)))
}

fn parse_keepout(parts: &[Sexp], scale: i64, raw: &mut RawDsn) -> Result<(), String> {
    let name = parts
        .get(1)
        .and_then(Sexp::atom)
        .unwrap_or_default()
        .to_string();
    for shape_scope in parts.iter().skip(1) {
        if shape_scope.list().is_none() {
            continue;
        }
        let info = parse_shape_scope(shape_scope, scale)?;
        let layers = resolve_layers(&info.layer, &raw.layers);
        if !layers.is_empty() {
            raw.keepouts.push(Keepout {
                name: name.clone(),
                layers,
                shape: info.shape,
            });
        }
    }
    Ok(())
}

fn parse_plane(parts: &[Sexp], scale: i64, raw: &mut RawDsn) -> Result<(), String> {
    let Some(net_name) = parts.get(1).and_then(Sexp::atom) else {
        return Ok(());
    };
    for shape_scope in parts.iter().skip(2) {
        let Some(inner) = shape_scope.list() else {
            continue;
        };
        // Specctra plane `window` scopes describe cutouts inside a plane
        // polygon. The model represents planes as solid polygons, so the
        // cutouts are skipped and reported once per document instead of
        // failing the whole design.
        if inner.first().and_then(Sexp::atom) == Some("window") {
            raw.plane_windows_skipped = raw.plane_windows_skipped.saturating_add(1);
            continue;
        }
        let info = parse_shape_scope(shape_scope, scale)?;
        for layer in resolve_layers(&info.layer, &raw.layers) {
            raw.planes.push(RawPlane {
                net_name: net_name.to_string(),
                layer,
                shape: info.shape.clone(),
            });
        }
    }
    Ok(())
}

fn parse_place_control(parts: &[Sexp], raw: &mut RawDsn) {
    for part in parts.iter().skip(1) {
        if part.head() == Some("flip_style") {
            raw.flip_style_rotate_first = part.atom_at(1) == Some("rotate_first");
        }
    }
}

fn parse_placement(scope: &Sexp, scale: i64, raw: &mut RawDsn) -> Result<(), String> {
    let Some(items) = scope.list() else {
        return Ok(());
    };
    for item in items.iter().skip(1) {
        let Some(parts) = item.list() else {
            continue;
        };
        match item.head() {
            Some("place_control") => parse_place_control(parts, raw),
            Some("component") => {
                let Some(image) = parts.get(1).and_then(Sexp::atom) else {
                    continue;
                };
                for place_scope in parts.iter().skip(2) {
                    let Some(place_parts) = place_scope.list() else {
                        continue;
                    };
                    if place_scope.head() != Some("place") {
                        continue;
                    }
                    if let Some(place) = parse_place(place_parts, scale)? {
                        raw.places.push(RawPlace {
                            image: image.to_string(),
                            place,
                        });
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn parse_place(parts: &[Sexp], scale: i64) -> Result<Option<Place>, String> {
    let Some(reference) = parts.get(1).and_then(Sexp::atom) else {
        return Ok(None);
    };
    let Some(x) = parts.get(2).and_then(Sexp::atom) else {
        return Ok(None);
    };
    let Some(y) = parts.get(3).and_then(Sexp::atom) else {
        return Ok(None);
    };
    let side = parts.get(4).and_then(Sexp::atom).unwrap_or("front");
    let rotation = parts
        .get(5)
        .and_then(Sexp::atom)
        .and_then(|value| parse_f64(value).ok())
        .unwrap_or(0.0);
    let fixed = parts.iter().skip(6).any(|part| {
        part.head() == Some("lock_type")
            && part
                .list()
                .is_some_and(|items| items.iter().any(|item| item.atom() == Some("position")))
    });
    Ok(Some(Place {
        reference: reference.to_string(),
        x: scale_value(parse_f64(x)?, scale),
        y: scale_value(parse_f64(y)?, scale),
        front: side.eq_ignore_ascii_case("front"),
        rotation,
        fixed,
    }))
}

fn parse_library(scope: &Sexp, scale: i64, raw: &mut RawDsn) -> Result<(), String> {
    let Some(items) = scope.list() else {
        return Ok(());
    };
    for item in items.iter().skip(1) {
        let Some(parts) = item.list() else {
            continue;
        };
        match item.head() {
            Some("image") => parse_image(parts, scale, raw)?,
            Some("padstack") => parse_padstack(parts, scale, raw)?,
            _ => {}
        }
    }
    Ok(())
}

fn parse_image(parts: &[Sexp], scale: i64, raw: &mut RawDsn) -> Result<(), String> {
    let Some(name) = parts.get(1).and_then(Sexp::atom) else {
        return Ok(());
    };
    let mut image = Image::default();
    for item in parts.iter().skip(2) {
        let Some(pin_parts) = item.list() else {
            continue;
        };
        if item.head() == Some("keepout") {
            for node in pin_parts.iter().skip(1) {
                if node.list().is_some() {
                    let info = parse_shape_scope(node, scale)?;
                    image.keepouts.push(ImageKeepout {
                        layer: info.layer,
                        shape: info.shape,
                    });
                }
            }
            continue;
        }
        if item.head() != Some("pin") {
            continue;
        }
        let Some(padstack) = pin_parts.get(1).and_then(Sexp::atom) else {
            continue;
        };
        let mut atoms = Vec::new();
        let mut rotation = 0.0;
        for part in pin_parts.iter().skip(2) {
            if part.head() == Some("rotate") {
                rotation = part
                    .atom_at(1)
                    .and_then(|value| parse_f64(value).ok())
                    .unwrap_or(0.0);
            } else if let Some(atom) = part.atom() {
                atoms.push(atom);
            }
        }
        let [pin_name, x, y, ..] = atoms.as_slice() else {
            continue;
        };
        image.pins.push(ImagePin {
            padstack: padstack.to_string(),
            name: (*pin_name).to_string(),
            x: scale_value(parse_f64(x)?, scale),
            y: scale_value(parse_f64(y)?, scale),
            rotation,
        });
    }
    raw.images.insert(name.to_string(), image);
    Ok(())
}

fn parse_padstack(parts: &[Sexp], scale: i64, raw: &mut RawDsn) -> Result<(), String> {
    let Some(name) = parts.get(1).and_then(Sexp::atom) else {
        return Ok(());
    };
    let mut padstack = Padstack::default();
    for item in parts.iter().skip(2) {
        let Some(shape_parts) = item.list() else {
            continue;
        };
        if item.head() != Some("shape") {
            continue;
        }
        let Some(shape_scope) = shape_parts.get(1) else {
            continue;
        };
        let info = parse_shape_scope(shape_scope, scale)?;
        padstack.shapes.push(PadstackShape {
            layer: info.layer,
            shape: info.shape,
        });
    }
    raw.padstacks.insert(name.to_string(), padstack);
    Ok(())
}

fn parse_network(scope: &Sexp, scale: i64, raw: &mut RawDsn) -> Result<(), String> {
    let Some(items) = scope.list() else {
        return Ok(());
    };
    for item in items.iter().skip(1) {
        let Some(parts) = item.list() else {
            continue;
        };
        match item.head() {
            Some("net") => parse_net(parts, raw),
            Some("class") => parse_class(parts, scale, raw)?,
            Some("class_class") => parse_class_pair(parts, scale, raw)?,
            _ => {}
        }
    }
    Ok(())
}

fn parse_net(parts: &[Sexp], raw: &mut RawDsn) {
    let Some(name) = parts.get(1).and_then(Sexp::atom) else {
        return;
    };
    let mut pin_refs = Vec::new();
    let mut fromto = Vec::new();
    for item in parts.iter().skip(2) {
        let Some(sub) = item.list() else {
            continue;
        };
        match item.head() {
            Some("pins") => {
                pin_refs.extend(
                    sub.iter()
                        .skip(1)
                        .filter_map(Sexp::atom)
                        .map(str::to_string),
                );
            }
            Some("fromto") => {
                let refs: Vec<&str> = sub.iter().skip(1).filter_map(Sexp::atom).collect();
                if refs.len() >= 2 {
                    fromto.push((refs[0].to_string(), refs[1].to_string()));
                }
            }
            _ => {}
        }
    }
    raw.raw_nets.push(RawNet {
        name: name.to_string(),
        pin_refs,
        fromto,
    });
}

fn parse_class(parts: &[Sexp], scale: i64, raw: &mut RawDsn) -> Result<(), String> {
    let Some(name) = parts.get(1).and_then(Sexp::atom) else {
        return Ok(());
    };
    let mut net_names = Vec::new();
    let mut width = None;
    let mut clearance = None;
    let mut use_via = None;
    for item in parts.iter().skip(2) {
        if let Some(net_name) = item.atom() {
            net_names.push(net_name.to_string());
            continue;
        }
        let Some(sub) = item.list() else {
            continue;
        };
        match item.head() {
            Some("rule") => {
                for rule in sub.iter().skip(1) {
                    match rule.head() {
                        Some("width") => {
                            if rule.get(2).is_none()
                                && let Some(value) = rule.atom_at(1)
                            {
                                width = Some(scale_value(parse_f64(value)?, scale));
                            }
                        }
                        Some("clearance") => {
                            let Some((value, names)) = parse_clearance_rule(rule, scale)? else {
                                continue;
                            };
                            if let Some(names) = names {
                                raw.clearance_rules.push(RawClearanceRule {
                                    value,
                                    names,
                                    class: Some(name.to_string()),
                                });
                            } else {
                                clearance = Some(value);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Some("circuit") => {
                for entry in sub.iter().skip(1) {
                    if entry.head() == Some("use_via")
                        && let Some(via_name) = entry.atom_at(1)
                    {
                        use_via = Some(via_name.to_string());
                    }
                }
            }
            Some("use_via") => {
                if let Some(via_name) = item.atom_at(1) {
                    use_via = Some(via_name.to_string());
                }
            }
            _ => {}
        }
    }
    raw.raw_classes.push(RawClass {
        name: name.to_string(),
        net_names,
        width,
        clearance,
        use_via,
    });
    Ok(())
}

fn parse_class_pair(parts: &[Sexp], scale: i64, raw: &mut RawDsn) -> Result<(), String> {
    let mut classes = Vec::new();
    let mut clearances = Vec::new();
    for item in parts.iter().skip(1) {
        let Some(sub) = item.list() else {
            continue;
        };
        match item.head() {
            Some("classes") => {
                classes.extend(
                    sub.iter()
                        .skip(1)
                        .filter_map(Sexp::atom)
                        .map(str::to_string),
                );
            }
            Some("rule") => {
                for rule in sub.iter().skip(1) {
                    if rule.head() != Some("clearance") {
                        continue;
                    }
                    let Some((value, names)) = parse_clearance_rule(rule, scale)? else {
                        continue;
                    };
                    clearances.push((value, names.unwrap_or_default()));
                }
            }
            _ => {}
        }
    }
    if !classes.is_empty() && !clearances.is_empty() {
        raw.class_pair_rules.push(RawClassPair {
            classes,
            clearances,
        });
    }
    Ok(())
}

fn parse_wiring(scope: &Sexp, scale: i64, raw: &mut RawDsn) -> Result<(), String> {
    let Some(items) = scope.list() else {
        return Ok(());
    };
    for item in items.iter().skip(1) {
        let Some(parts) = item.list() else {
            continue;
        };
        match item.head() {
            Some("wire") => parse_wire(parts, scale, raw)?,
            Some("via") => parse_wiring_via(parts, scale, raw)?,
            _ => {}
        }
    }
    Ok(())
}

fn parse_wire(parts: &[Sexp], scale: i64, raw: &mut RawDsn) -> Result<(), String> {
    let name = wiring_entry_name(parts, true);
    let mut net_name = None;
    for item in parts.iter().skip(1) {
        if item.head() == Some("net") {
            net_name = item.atom_at(1).map(str::to_string);
        }
    }
    for item in parts.iter().skip(1) {
        let Some(sub) = item.list() else {
            continue;
        };
        if item.head() != Some("path") {
            continue;
        }
        let Some(layer_name) = sub.get(1).and_then(Sexp::atom) else {
            continue;
        };
        let Some(width) = sub.get(2).and_then(Sexp::atom) else {
            continue;
        };
        let Some(layer) = raw.layers.iter().position(|entry| entry.name == layer_name) else {
            continue;
        };
        let points = parse_points(sub, 3, scale)?;
        if points.len() < 2 {
            continue;
        }
        raw.raw_traces.push(RawTrace {
            name: name.clone(),
            net_name: net_name.clone().unwrap_or_default(),
            layer,
            width: scale_value(parse_f64(width)?, scale),
            points,
            protected: is_protected(parts),
        });
    }
    Ok(())
}

fn parse_wiring_via(parts: &[Sexp], scale: i64, raw: &mut RawDsn) -> Result<(), String> {
    let name = wiring_entry_name(parts, false);
    let Some(padstack) = parts.get(1).and_then(Sexp::atom) else {
        return Ok(());
    };
    let Some(x) = parts.get(2).and_then(Sexp::atom) else {
        return Ok(());
    };
    let Some(y) = parts.get(3).and_then(Sexp::atom) else {
        return Ok(());
    };
    let mut net_name = None;
    for item in parts.iter().skip(4) {
        if item.head() == Some("net") {
            net_name = item.atom_at(1).map(str::to_string);
        }
    }
    raw.raw_vias.push(RawVia {
        name,
        padstack: padstack.to_string(),
        center: Point::new(
            scale_value(parse_f64(x)?, scale),
            scale_value(parse_f64(y)?, scale),
        ),
        net_name,
        protected: is_protected(parts),
    });
    Ok(())
}

fn wiring_entry_name(parts: &[Sexp], allow_leading_atom: bool) -> Option<String> {
    for item in parts.iter().skip(1) {
        if item.head() == Some("name")
            && let Some(name) = item.atom_at(1)
        {
            return Some(name.to_string());
        }
    }
    if allow_leading_atom
        && let Some(atom) = parts.get(1).and_then(Sexp::atom)
        && !matches!(atom, "type" | "net" | "path" | "width" | "clearance")
    {
        return Some(atom.to_string());
    }
    None
}

fn is_protected(parts: &[Sexp]) -> bool {
    parts.iter().skip(1).any(|item| {
        item.head() == Some("type")
            && item.list().is_some_and(|values| {
                values
                    .iter()
                    .skip(1)
                    .filter_map(Sexp::atom)
                    .any(|kind| kind.eq_ignore_ascii_case("protect"))
            })
    })
}

fn parse_shape_scope(scope: &Sexp, scale: i64) -> Result<ShapeInfo, String> {
    let Some(parts) = scope.list() else {
        return Err("shape must be a list".to_string());
    };
    let Some(kind) = parts.first().and_then(Sexp::atom) else {
        return Err("shape scope without a kind".to_string());
    };
    let layer = parts
        .get(1)
        .and_then(Sexp::atom)
        .ok_or_else(|| format!("{kind} shape without a layer"))?
        .to_string();
    let shape = match kind {
        "circle" => parse_circle(parts, scale)?,
        "rect" => parse_rect(parts, scale)?,
        "polygon" => Shape::Polygon {
            points: parse_points(parts, 3, scale)?,
        },
        "path" | "line" => {
            let width = parts
                .get(2)
                .and_then(Sexp::atom)
                .ok_or_else(|| "path shape without a width".to_string())?;
            let radius = scale_value(parse_f64(width)?, scale) / 2;
            let points = parse_points(parts, 3, scale)?;
            if radius == 0 {
                Shape::Polygon { points }
            } else {
                Shape::Path { points, radius }
            }
        }
        other => return Err(format!("unsupported shape kind '{other}'")),
    };
    Ok(ShapeInfo { layer, shape })
}

fn parse_circle(parts: &[Sexp], scale: i64) -> Result<Shape, String> {
    let diameter = parts
        .get(2)
        .and_then(Sexp::atom)
        .ok_or_else(|| "circle shape without a diameter".to_string())?;
    let radius = scale_value(parse_f64(diameter)?, scale) / 2;
    let center = if parts.len() >= 5 {
        let x = parts
            .get(3)
            .and_then(Sexp::atom)
            .ok_or_else(|| "circle center x missing".to_string())?;
        let y = parts
            .get(4)
            .and_then(Sexp::atom)
            .ok_or_else(|| "circle center y missing".to_string())?;
        Point::new(
            scale_value(parse_f64(x)?, scale),
            scale_value(parse_f64(y)?, scale),
        )
    } else {
        Point::new(0, 0)
    };
    Ok(Shape::Circle { center, radius })
}

fn parse_rect(parts: &[Sexp], scale: i64) -> Result<Shape, String> {
    let mut coordinates = Vec::with_capacity(4);
    for index in 2..6 {
        let value = parts
            .get(index)
            .and_then(Sexp::atom)
            .ok_or_else(|| "rect shape needs four coordinates".to_string())?;
        coordinates.push(scale_value(parse_f64(value)?, scale));
    }
    let (Some(&x1), Some(&y1), Some(&x2), Some(&y2)) = (
        coordinates.first(),
        coordinates.get(1),
        coordinates.get(2),
        coordinates.get(3),
    ) else {
        return Err("rect shape needs four coordinates".to_string());
    };
    Ok(Shape::Polygon {
        points: vec![
            Point::new(x1, y1),
            Point::new(x2, y1),
            Point::new(x2, y2),
            Point::new(x1, y2),
        ],
    })
}

fn parse_points(parts: &[Sexp], start: usize, scale: i64) -> Result<Vec<Point>, String> {
    let mut points = Vec::new();
    let mut index = start;
    while index + 1 < parts.len() {
        let Some(x) = parts.get(index).and_then(Sexp::atom) else {
            break;
        };
        let Some(y) = parts.get(index + 1).and_then(Sexp::atom) else {
            break;
        };
        points.push(Point::new(
            scale_value(parse_f64(x)?, scale),
            scale_value(parse_f64(y)?, scale),
        ));
        index += 2;
    }
    Ok(points)
}

fn shape_points(shape: &Shape) -> Vec<Point> {
    match shape {
        Shape::Polygon { points } | Shape::Path { points, .. } => points.clone(),
        Shape::Circle { center, radius } => {
            let mut points = Vec::with_capacity(64);
            for step in 0..64 {
                let angle = std::f64::consts::TAU * f64_from_usize(step) / 64.0;
                let (sin, cos) = angle.sin_cos();
                points.push(Point::new(
                    center.x + round_to_i64(f64_from_i64(*radius) * cos),
                    center.y + round_to_i64(f64_from_i64(*radius) * sin),
                ));
            }
            points
        }
    }
}

fn normalize_outlines(outlines: Vec<Vec<Point>>) -> (Vec<Vec<Point>>, usize, usize) {
    let mut result = Vec::new();
    let mut duplicates = 0_usize;
    let mut invalid = 0_usize;
    for points in outlines {
        let Some(normalized) = canonical_outline(&points) else {
            invalid += 1;
            continue;
        };
        if result.iter().any(|existing| existing == &normalized) {
            duplicates += 1;
        } else {
            result.push(normalized);
        }
    }
    (result, duplicates, invalid)
}

fn canonical_outline(points: &[Point]) -> Option<Vec<Point>> {
    let mut points = points.to_vec();
    points.dedup();
    if points.len() > 1 && points.first() == points.last() {
        points.pop();
    }
    if points.len() < 3 {
        return None;
    }
    let twice_area: i128 = (0..points.len())
        .map(|index| {
            let first = points[index];
            let second = points[(index + 1) % points.len()];
            i128::from(first.x) * i128::from(second.y) - i128::from(second.x) * i128::from(first.y)
        })
        .sum();
    if twice_area == 0 {
        return None;
    }
    if twice_area < 0 {
        points.reverse();
    }
    let start = points
        .iter()
        .enumerate()
        .min_by_key(|(_, point)| **point)
        .map_or(0, |(index, _)| index);
    points.rotate_left(start);
    Some(points)
}

fn resolve_layers(name: &str, layers: &[Layer]) -> Vec<usize> {
    if name.eq_ignore_ascii_case("signal") {
        return layers
            .iter()
            .enumerate()
            .filter_map(|(index, layer)| layer.signal.then_some(index))
            .collect();
    }
    if name.eq_ignore_ascii_case("pcb") {
        return (0..layers.len()).collect();
    }
    if let Some(index) = layers.iter().position(|layer| layer.name == name) {
        vec![index]
    } else {
        Vec::new()
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "building the board is one linear resolution of the parsed scopes"
)]
fn build_board(
    name: String,
    resolution: Resolution,
    mut raw: RawDsn,
    fixed_copper_nets: &BTreeMap<String, String>,
) -> Result<(Board, Vec<Diagnostic>, FixedCopperSummary), String> {
    if raw.layers.is_empty() {
        return Err("DSN has no layers".to_string());
    }
    if raw.outlines.is_empty() {
        return Err("DSN has no boundary".to_string());
    }
    let mut diagnostics = std::mem::take(&mut raw.diagnostics);
    for via_name in &raw.via_names {
        if !raw.padstacks.contains_key(via_name) {
            diagnostics.push(Diagnostic::warning(
                "missing_via_padstack",
                format!("via '{via_name}' has no matching padstack and is ignored"),
            ));
        }
    }
    for class in &raw.raw_classes {
        if let Some(name) = class.use_via.as_deref()
            && !raw.padstacks.contains_key(name)
        {
            diagnostics.push(Diagnostic::warning(
                "missing_class_via_padstack",
                format!(
                    "net class '{}' selects missing via padstack '{name}'",
                    class.name
                ),
            ));
        }
    }
    let mut nets = Vec::with_capacity(raw.raw_nets.len());
    for raw_net in &raw.raw_nets {
        let mut pins: Vec<PinKey> = raw_net
            .pin_refs
            .iter()
            .map(|reference| resolve_pin_ref(reference, &raw.places))
            .collect();
        let fromto: Vec<(PinKey, PinKey)> = raw_net
            .fromto
            .iter()
            .map(|(first, second)| {
                (
                    resolve_pin_ref(first, &raw.places),
                    resolve_pin_ref(second, &raw.places),
                )
            })
            .collect();
        for (from, to) in &fromto {
            pins.push(from.clone());
            pins.push(to.clone());
        }
        pins.sort();
        pins.dedup();
        nets.push(Net {
            name: raw_net.name.clone(),
            class: 0,
            pins,
            fromto,
        });
    }
    let via_defs = build_via_defs(&raw);
    let mut classes = build_classes(&raw, &mut nets, &via_defs);
    let clearance_matrix = build_clearance_matrix(&raw, &classes);
    for (index, net) in nets.iter().enumerate() {
        if let Some(class) = classes.get_mut(net.class) {
            class.nets.push(index);
        }
    }
    let net_by_name: HashMap<&str, usize> = nets
        .iter()
        .enumerate()
        .map(|(index, net)| (net.name.as_str(), index))
        .collect();
    let fixed_copper =
        apply_fixed_copper_map(&mut raw, &net_by_name, fixed_copper_nets, &mut diagnostics);
    let net_by_pin = build_net_pin_map(&nets);
    let pads = build_pads(&raw, &net_by_pin);
    let via_by_name: HashMap<&str, usize> = via_defs
        .iter()
        .enumerate()
        .map(|(index, via)| (via.name.as_str(), index))
        .collect();
    let traces: Vec<Trace> = raw
        .raw_traces
        .iter()
        .filter_map(|trace| {
            let net = *net_by_name.get(trace.net_name.as_str())?;
            Some(Trace {
                net,
                layer: trace.layer,
                width: trace.width,
                points: trace.points.clone(),
                protected: trace.protected,
            })
        })
        .collect();
    let placed_vias = raw
        .raw_vias
        .iter()
        .filter_map(|via| {
            let def = *via_by_name.get(via.padstack.as_str())?;
            let net = via
                .net_name
                .as_deref()
                .and_then(|name| net_by_name.get(name).copied())?;
            Some(Via {
                net,
                def,
                center: via.center,
                protected: via.protected,
            })
        })
        .collect();
    let width_keepout_paths = raw
        .keepouts
        .iter()
        .filter(|keepout| {
            matches!(
                keepout.shape,
                Shape::Path { radius, .. } if radius > 0
            )
        })
        .count();
    if width_keepout_paths >= 8 && width_keepout_paths > traces.len().saturating_mul(4) {
        diagnostics.push(Diagnostic::warning(
            "fixed_copper_exported_as_keepout",
            format!(
                "found {width_keepout_paths} width-bearing keepout path(s) but only {} existing \
                 trace(s); raw EasyEDA Pro-style exports can emit fixed footprint copper as \
                 net-less keepouts, which this router treats as forbidden areas instead of \
                 net-owned copper. Normalize fixed copper to protected wiring entries before \
                 routing, or supply a fixed_copper_nets map keyed by keepout name.",
                traces.len()
            ),
        ));
    }
    let planes = raw
        .planes
        .iter()
        .filter_map(|plane| {
            let net = *net_by_name.get(plane.net_name.as_str())?;
            Some(Plane {
                net,
                layer: plane.layer,
                shape: plane.shape.clone(),
            })
        })
        .collect();
    let components = build_components(&raw.places);
    let mut keepouts = build_image_keepouts(&raw);
    keepouts.extend(raw.keepouts);
    let (outlines, duplicate_outlines, invalid_outlines) = normalize_outlines(raw.outlines);
    if duplicate_outlines > 0 {
        diagnostics.push(Diagnostic::warning(
            "duplicate_outline_normalized",
            format!("removed {duplicate_outlines} duplicate board outline representation(s)"),
        ));
    }
    if invalid_outlines > 0 {
        diagnostics.push(Diagnostic::warning(
            "invalid_outline_dropped",
            format!("dropped {invalid_outlines} degenerate board outline(s)"),
        ));
    }
    if raw.plane_windows_skipped > 0 {
        diagnostics.push(Diagnostic::warning(
            "plane_window_skipped",
            format!(
                "skipped {} plane window cutout scope(s); planes are treated as solid polygons",
                raw.plane_windows_skipped
            ),
        ));
    }
    Ok((
        Board {
            name,
            resolution,
            layers: raw.layers,
            outlines,
            pads,
            nets,
            classes,
            clearance_matrix,
            vias: via_defs,
            keepouts,
            planes,
            traces,
            placed_vias,
            components,
            default_width: raw.default_width,
            default_clearance: raw.default_clearance,
            pad_local_clearances: std::collections::HashMap::new(),
        },
        diagnostics,
        fixed_copper,
    ))
}

struct FixedCopperMapper<'a, 'b> {
    net_by_name: &'a HashMap<&'b str, usize>,
    map: &'a BTreeMap<String, String>,
    diagnostics: &'a mut Vec<Diagnostic>,
    summary: FixedCopperSummary,
    matches: BTreeMap<String, usize>,
    unconverted: BTreeSet<String>,
    unknown_nets: BTreeSet<String>,
}

impl<'a, 'b> FixedCopperMapper<'a, 'b> {
    fn new(
        net_by_name: &'a HashMap<&'b str, usize>,
        map: &'a BTreeMap<String, String>,
        diagnostics: &'a mut Vec<Diagnostic>,
    ) -> Self {
        Self {
            net_by_name,
            map,
            diagnostics,
            summary: FixedCopperSummary {
                mapping_entries: map.len(),
                ..FixedCopperSummary::default()
            },
            matches: BTreeMap::new(),
            unconverted: BTreeSet::new(),
            unknown_nets: BTreeSet::new(),
        }
    }

    fn net_known(&self, target: &str) -> bool {
        self.net_by_name.contains_key(target)
    }

    fn record_net_unknown(&mut self, key: &str, target: &str) {
        self.unconverted.insert(key.to_string());
        if self.unknown_nets.insert(target.to_string()) {
            self.diagnostics.push(Diagnostic::warning(
                "fixed_copper_map_net_unknown",
                format!(
                    "fixed copper mapping target net '{target}' is not defined in the design (key '{key}')"
                ),
            ));
        }
    }

    fn record_unconverted(&mut self, key: &str, message: String) {
        self.unconverted.insert(key.to_string());
        self.diagnostics
            .push(Diagnostic::warning("fixed_copper_map_unconverted", message));
    }

    fn apply_keepouts(&mut self, raw: &mut RawDsn) {
        let mut keepouts = std::mem::take(&mut raw.keepouts);
        let mut remaining = Vec::with_capacity(keepouts.len());
        let mut converted_traces = Vec::new();
        for keepout in keepouts.drain(..) {
            let Some(target) = self.map.get(&keepout.name).cloned() else {
                remaining.push(keepout);
                continue;
            };
            *self.matches.entry(keepout.name.clone()).or_default() += 1;
            if !self.net_known(&target) {
                self.record_net_unknown(&keepout.name, &target);
                remaining.push(keepout);
                continue;
            }
            let Shape::Path { points, radius } = &keepout.shape else {
                self.record_unconverted(
                    &keepout.name,
                    format!(
                        "mapped keepout '{}' is not a width-bearing path and remains a keepout",
                        keepout.name
                    ),
                );
                remaining.push(keepout);
                continue;
            };
            if *radius <= 0 || points.len() < 2 {
                self.record_unconverted(
                    &keepout.name,
                    format!(
                        "mapped keepout '{}' has no usable path geometry and remains a keepout",
                        keepout.name
                    ),
                );
                remaining.push(keepout);
                continue;
            }
            for layer in &keepout.layers {
                converted_traces.push(RawTrace {
                    name: None,
                    net_name: target.clone(),
                    layer: *layer,
                    width: radius.saturating_mul(2),
                    points: points.clone(),
                    protected: true,
                });
                self.summary.converted_keepout_paths += 1;
                *self
                    .summary
                    .converted_by_net
                    .entry(target.clone())
                    .or_default() += 1;
            }
        }
        raw.keepouts = remaining;
        raw.raw_traces.extend(converted_traces);
    }

    fn apply_wires(&mut self, raw: &mut RawDsn) {
        for trace in &mut raw.raw_traces {
            let Some(key) = trace.name.clone() else {
                continue;
            };
            let Some(target) = self.map.get(&key).cloned() else {
                continue;
            };
            *self.matches.entry(key.clone()).or_default() += 1;
            if trace.net_name.is_empty() {
                if !self.net_known(&target) {
                    self.record_net_unknown(&key, &target);
                    continue;
                }
                trace.net_name.clone_from(&target);
                trace.protected = true;
                self.summary.converted_wires += 1;
                *self.summary.converted_by_net.entry(target).or_default() += 1;
            } else if trace.net_name != target {
                let message = format!(
                    "named wire '{key}' already belongs to net '{}' and was not remapped to '{target}'",
                    trace.net_name
                );
                self.record_unconverted(&key, message);
            }
        }
    }

    fn apply_vias(&mut self, raw: &mut RawDsn) {
        for via in &mut raw.raw_vias {
            let Some(key) = via.name.clone() else {
                continue;
            };
            let Some(target) = self.map.get(&key).cloned() else {
                continue;
            };
            *self.matches.entry(key.clone()).or_default() += 1;
            match via.net_name.as_deref() {
                None | Some("") => {
                    if !self.net_known(&target) {
                        self.record_net_unknown(&key, &target);
                        continue;
                    }
                    via.net_name = Some(target.clone());
                    via.protected = true;
                    self.summary.converted_vias += 1;
                    *self.summary.converted_by_net.entry(target).or_default() += 1;
                }
                Some(net) if net == target => {}
                Some(net) => {
                    let message = format!(
                        "named via '{key}' already belongs to net '{net}' and was not remapped to '{target}'"
                    );
                    self.record_unconverted(&key, message);
                }
            }
        }
    }

    fn finish(mut self, raw: &RawDsn) -> FixedCopperSummary {
        self.summary.remaining_width_keepout_paths = raw
            .keepouts
            .iter()
            .filter(|keepout| matches!(keepout.shape, Shape::Path { radius, .. } if radius > 0))
            .count();
        for key in self.map.keys() {
            if !self.matches.contains_key(key) {
                self.summary.unknown_keys.push(key.clone());
            }
        }
        if !self.summary.unknown_keys.is_empty() {
            self.diagnostics.push(Diagnostic::warning(
                "fixed_copper_map_unknown_key",
                format!(
                    "fixed copper mapping key(s) match no named keepout, wire or via in the design and were ignored: {}",
                    self.summary.unknown_keys.join(", ")
                ),
            ));
        }
        self.summary.unconverted_keys = std::mem::take(&mut self.unconverted).into_iter().collect();
        for (key, count) in &self.matches {
            if *count > 1 {
                self.summary.multiple_matches.push(key.clone());
            }
        }
        if !self.summary.multiple_matches.is_empty() {
            self.diagnostics.push(Diagnostic::warning(
                "fixed_copper_map_multiple_matches",
                format!(
                    "fixed copper mapping key(s) matched more than one structure item: {}; all convertible matches were applied",
                    self.summary.multiple_matches.join(", ")
                ),
            ));
        }
        if self.summary.total_converted() > 0 || !self.summary.unconverted_keys.is_empty() {
            let per_net = self
                .summary
                .converted_by_net
                .iter()
                .map(|(net, count)| format!("{net}={count}"))
                .collect::<Vec<_>>()
                .join(", ");
            let per_net = if per_net.is_empty() { "none" } else { &per_net };
            self.diagnostics.push(Diagnostic {
                code: "fixed_copper_map_applied".to_string(),
                severity: "info".to_string(),
                message: format!(
                    "fixed copper net map converted {} keepout path(s), {} wire(s) and {} via(s) to protected net-owned copper (by net: {per_net}); {} width-bearing keepout path(s) remain",
                    self.summary.converted_keepout_paths,
                    self.summary.converted_wires,
                    self.summary.converted_vias,
                    self.summary.remaining_width_keepout_paths
                ),
            });
        }
        self.summary
    }
}

fn apply_fixed_copper_map(
    raw: &mut RawDsn,
    net_by_name: &HashMap<&str, usize>,
    fixed_copper_nets: &BTreeMap<String, String>,
    diagnostics: &mut Vec<Diagnostic>,
) -> FixedCopperSummary {
    let mut mapper = FixedCopperMapper::new(net_by_name, fixed_copper_nets, diagnostics);
    mapper.apply_keepouts(raw);
    mapper.apply_wires(raw);
    mapper.apply_vias(raw);
    mapper.finish(raw)
}

fn build_image_keepouts(raw: &RawDsn) -> Vec<Keepout> {
    let layer_count = raw.layers.len();
    let origin = ImagePin {
        padstack: String::new(),
        name: String::new(),
        x: 0,
        y: 0,
        rotation: 0.0,
    };
    let mut result = Vec::new();
    for raw_place in &raw.places {
        let Some(image) = raw.images.get(&raw_place.image) else {
            continue;
        };
        for keepout in &image.keepouts {
            let Some(original_layer) = raw
                .layers
                .iter()
                .position(|layer| layer.name == keepout.layer)
            else {
                continue;
            };
            let layer = if raw_place.place.front {
                original_layer
            } else {
                layer_count - 1 - original_layer
            };
            let shape = transform_shape(
                &keepout.shape,
                &origin,
                &raw_place.place,
                raw.flip_style_rotate_first,
            );
            result.push(Keepout {
                name: String::new(),
                layers: vec![layer],
                shape,
            });
        }
    }
    result
}

fn build_classes(raw: &RawDsn, nets: &mut [Net], via_defs: &[ViaDef]) -> Vec<NetClass> {
    let default_raw = raw.raw_classes.iter().find(|class| {
        class.name.eq_ignore_ascii_case("default")
            || class.name.eq_ignore_ascii_case("kicad_default")
    });
    let default_width = default_raw
        .and_then(|class| class.width)
        .unwrap_or(raw.default_width);
    let default_clearance = default_raw
        .and_then(|class| class.clearance)
        .unwrap_or(raw.default_clearance);
    let default_via = default_raw
        .and_then(|class| class.use_via.as_deref())
        .and_then(|name| via_defs.iter().position(|via| via.name == name));
    let mut classes = vec![NetClass {
        name: "default".to_string(),
        width: default_width,
        clearance: default_clearance,
        nets: Vec::new(),
        explicit_clearance: false,
        use_via: default_via,
        via_drill: None,
    }];
    let mut index_by_name: HashMap<String, usize> = HashMap::new();
    index_by_name.insert("default".to_string(), 0);
    index_by_name.insert("kicad_default".to_string(), 0);
    for class in &raw.raw_classes {
        let is_default = class.name.eq_ignore_ascii_case("default")
            || class.name.eq_ignore_ascii_case("kicad_default");
        if is_default {
            continue;
        }
        let index = classes.len();
        classes.push(NetClass {
            name: class.name.clone(),
            width: class.width.unwrap_or(raw.default_width),
            clearance: class.clearance.unwrap_or(default_clearance),
            nets: Vec::new(),
            explicit_clearance: class.clearance.is_some(),
            use_via: class
                .use_via
                .as_deref()
                .and_then(|name| via_defs.iter().position(|via| via.name == name)),
            via_drill: None,
        });
        index_by_name.insert(class.name.clone(), index);
    }
    for class in &raw.raw_classes {
        let Some(&class_index) = index_by_name.get(&class.name) else {
            continue;
        };
        for net_name in &class.net_names {
            if let Some(net) = nets.iter_mut().find(|net| &net.name == net_name) {
                net.class = class_index;
            }
        }
    }
    classes
}

fn build_clearance_matrix(raw: &RawDsn, classes: &[NetClass]) -> ClearanceMatrix {
    let mut matrix = ClearanceMatrix::new(raw.default_clearance);
    for name in ["default", "smd", "pin", "via", "area", "boundary"] {
        matrix.ensure_class(name);
    }
    let default_id = matrix.id("default").unwrap_or(0);
    let default_class_clearance = classes
        .first()
        .map_or(raw.default_clearance, |class| class.clearance);
    matrix.set_base(default_id, default_class_clearance);
    matrix.set(default_id, default_id, default_class_clearance);
    let mut trace_classes = Vec::with_capacity(classes.len());
    for (index, class) in classes.iter().enumerate() {
        if index == 0 || !class.explicit_clearance {
            trace_classes.push(default_id);
            continue;
        }
        let id = matrix.ensure_class(&class.name);
        matrix.set_base(id, class.clearance);
        matrix.set(id, id, class.clearance);
        trace_classes.push(id);
    }
    for (first_index, &first_id) in trace_classes.iter().enumerate() {
        for (&second_id, second_class) in trace_classes
            .iter()
            .zip(classes.iter())
            .skip(first_index + 1)
        {
            let first_class = &classes[first_index];
            let value = first_class.clearance.max(second_class.clearance);
            matrix.set(first_id, second_id, value);
        }
    }
    for rule in &raw.clearance_rules {
        if let Some(class) = &rule.class {
            for name in &rule.names {
                for (first, second) in clearance_pairs(std::slice::from_ref(name)) {
                    matrix.set_class_typed(class, &first, &second, rule.value);
                }
            }
        } else {
            for (first, second) in clearance_pairs(&rule.names) {
                matrix.set_by_name(&first, &second, rule.value);
            }
        }
    }
    for pair in &raw.class_pair_rules {
        let classes: Vec<String> = pair
            .classes
            .iter()
            .map(|name| map_clearance_name(name))
            .collect();
        for (value, names) in &pair.clearances {
            if names.is_empty() {
                for (first_index, first) in classes.iter().enumerate() {
                    for second in classes.iter().skip(first_index) {
                        matrix.set_by_name(first, second, *value);
                    }
                }
            } else {
                for (first, second) in clearance_pairs(names) {
                    matrix.set_by_name(&first, &second, *value);
                }
            }
        }
    }
    matrix
}

fn clearance_pairs(names: &[String]) -> Vec<(String, String)> {
    let mut result = Vec::new();
    if names.len() >= 2 {
        result.push((map_clearance_name(&names[0]), map_clearance_name(&names[1])));
        return result;
    }
    let Some(name) = names.first() else {
        return result;
    };
    if name.eq_ignore_ascii_case("smd_to_turn_gap") {
        return result;
    }
    if let Some((first, second)) = name.split_once('_') {
        result.push((map_clearance_name(first), map_clearance_name(second)));
    } else {
        let mapped = map_clearance_name(name);
        result.push((mapped.clone(), mapped));
    }
    result
}

fn map_clearance_name(name: &str) -> String {
    if name.eq_ignore_ascii_case("wire")
        || name.eq_ignore_ascii_case("kicad_default")
        || name.eq_ignore_ascii_case("default")
    {
        "default".to_string()
    } else {
        name.to_string()
    }
}

fn build_net_pin_map(nets: &[Net]) -> HashMap<PinKey, usize> {
    let mut result = HashMap::new();
    for (index, net) in nets.iter().enumerate() {
        for pin in &net.pins {
            result.entry(pin.clone()).or_insert(index);
        }
    }
    result
}

fn build_pads(raw: &RawDsn, net_by_pin: &HashMap<PinKey, usize>) -> Vec<Pad> {
    let layer_count = raw.layers.len();
    let mut pads = Vec::new();
    for raw_place in &raw.places {
        let Some(image) = raw.images.get(&raw_place.image) else {
            continue;
        };
        for pin in &image.pins {
            let Some(padstack) = raw.padstacks.get(&pin.padstack) else {
                continue;
            };
            let pin_key = PinKey {
                component: raw_place.place.reference.clone(),
                pin: pin.name.clone(),
            };
            let net = net_by_pin.get(&pin_key).copied();
            let distinct_layers: HashSet<usize> = padstack
                .shapes
                .iter()
                .filter_map(|shape| {
                    raw.layers
                        .iter()
                        .position(|layer| layer.name == shape.layer)
                })
                .collect();
            let is_smd = distinct_layers.len() <= 1;
            for shape_entry in &padstack.shapes {
                let Some(original_layer) = raw
                    .layers
                    .iter()
                    .position(|layer| layer.name == shape_entry.layer)
                else {
                    continue;
                };
                let layer = if raw_place.place.front {
                    original_layer
                } else {
                    layer_count - 1 - original_layer
                };
                let shape = transform_shape(
                    &shape_entry.shape,
                    pin,
                    &raw_place.place,
                    raw.flip_style_rotate_first,
                );
                pads.push(Pad {
                    net,
                    pin: pin_key.clone(),
                    layer,
                    is_smd,
                    shape,
                });
            }
        }
    }
    pads
}

fn build_via_defs(raw: &RawDsn) -> Vec<ViaDef> {
    let mut names: Vec<String> = raw.via_names.clone();
    for class in &raw.raw_classes {
        if let Some(name) = class.use_via.as_deref()
            && raw.padstacks.contains_key(name)
            && !names.iter().any(|existing| existing == name)
        {
            names.push(name.to_string());
        }
    }
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    for name in &names {
        if !seen.insert(name.clone()) {
            continue;
        }
        let Some(padstack) = raw.padstacks.get(name) else {
            continue;
        };
        let mut shapes = Vec::new();
        let mut radius = 0_i64;
        for shape_entry in &padstack.shapes {
            let Some(layer) = raw
                .layers
                .iter()
                .position(|layer| layer.name == shape_entry.layer)
            else {
                continue;
            };
            if let Shape::Circle {
                radius: shape_radius,
                ..
            } = &shape_entry.shape
            {
                radius = radius.max(*shape_radius);
            }
            shapes.push((layer, shape_entry.shape.clone()));
        }
        if radius == 0 {
            for (_, shape) in &shapes {
                let bbox = shape.bbox();
                radius = radius.max((bbox.max.x - bbox.min.x) / 2);
                radius = radius.max((bbox.max.y - bbox.min.y) / 2);
            }
        }
        result.push(ViaDef {
            name: name.clone(),
            shapes,
            radius,
            drill: None,
        });
    }
    result
}

fn build_components(places: &[RawPlace]) -> Vec<ComponentPlacement> {
    let mut result: Vec<ComponentPlacement> = Vec::new();
    for raw_place in places {
        if let Some(component) = result
            .iter_mut()
            .find(|component| component.image == raw_place.image)
        {
            component.places.push(raw_place.place.clone());
        } else {
            result.push(ComponentPlacement {
                image: raw_place.image.clone(),
                places: vec![raw_place.place.clone()],
            });
        }
    }
    result
}

fn resolve_pin_ref(reference: &str, places: &[RawPlace]) -> PinKey {
    let mut best: Option<&str> = None;
    for place in places {
        let component = place.place.reference.as_str();
        let matches = reference
            .strip_prefix(component)
            .is_some_and(|rest| rest.starts_with('-'));
        if matches && best.is_none_or(|current| component.len() > current.len()) {
            best = Some(component);
        }
    }
    if let Some(component) = best {
        return PinKey {
            component: component.to_string(),
            pin: reference[component.len() + 1..].to_string(),
        };
    }
    match reference.split_once('-') {
        Some((component, pin)) => PinKey {
            component: component.to_string(),
            pin: pin.to_string(),
        },
        None => PinKey {
            component: reference.to_string(),
            pin: String::new(),
        },
    }
}

fn transform_shape(shape: &Shape, pin: &ImagePin, place: &Place, rotate_first: bool) -> Shape {
    match shape {
        Shape::Circle { center, radius } => Shape::Circle {
            center: transform_point(*center, pin, place, rotate_first),
            radius: *radius,
        },
        Shape::Polygon { points } => Shape::Polygon {
            points: points
                .iter()
                .map(|point| transform_point(*point, pin, place, rotate_first))
                .collect(),
        },
        Shape::Path { points, radius } => Shape::Path {
            points: points
                .iter()
                .map(|point| transform_point(*point, pin, place, rotate_first))
                .collect(),
            radius: *radius,
        },
    }
}

fn transform_point(point: Point, pin: &ImagePin, place: &Place, rotate_first: bool) -> Point {
    let rotated = rotate_point(point, pin.rotation);
    let local = Point::new(pin.x + rotated.x, pin.y + rotated.y);
    let direction = placement_direction(local, place, rotate_first);
    Point::new(place.x + direction.x, place.y + direction.y)
}

fn placement_direction(point: Point, place: &Place, rotate_first: bool) -> Point {
    let mut result = point;
    if !place.front && !rotate_first {
        result.x = -result.x;
    }
    result = rotate_point(result, place.rotation);
    if !place.front && rotate_first {
        result.x = -result.x;
    }
    result
}

fn parse_f64(text: &str) -> Result<f64, String> {
    text.parse::<f64>()
        .map_err(|_| format!("invalid number '{text}'"))
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "DSN coordinates are small enough to fit exactly in f64 before rounding to board units"
)]
fn scale_value(value: f64, scale: i64) -> i64 {
    (value * scale as f64).round() as i64
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "resolution values are positive and bounded by the parser"
)]
fn round_to_u32(value: f64) -> u32 {
    value.round() as u32
}

#[expect(
    clippy::cast_precision_loss,
    reason = "board coordinates are bounded well below 2^53"
)]
fn f64_from_i64(value: i64) -> f64 {
    value as f64
}

#[expect(
    clippy::cast_precision_loss,
    reason = "circle approximation steps are small integers"
)]
fn f64_from_usize(value: usize) -> f64 {
    value as f64
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "approximated circle coordinates are rounded to board units"
)]
fn round_to_i64(value: f64) -> i64 {
    value.round() as i64
}

#[cfg(test)]
mod tests {
    use crate::model::ClearanceItem;

    use std::collections::BTreeMap;

    use super::{parse_dsn, parse_dsn_with_diagnostics, parse_dsn_with_fixed_copper_map};

    #[test]
    fn builds_typed_and_class_pair_clearances() -> Result<(), String> {
        let dsn = r"(pcb clearance_test
  (resolution um 10)
  (unit um)
  (structure
    (layer F.Cu (type signal) (property (index 0)))
    (boundary (path pcb 0 0 0 10000 0 10000 10000 0 10000 0 0))
    (rule
      (width 200)
      (clearance 300)
      (clearance 50 (type smd_smd))
    )
  )
  (network
    (net A (pins U1-1))
    (net B (pins U2-1))
    (class default A (rule (width 200) (clearance 300)))
    (class fast B (rule (width 150) (clearance 150)))
    (class_class (classes default fast) (rule (clearance 120)))
  )
)";
        let board = parse_dsn(dsn, "clearance_test")?;
        assert_eq!(
            board.clearance_between(ClearanceItem::Trace(0), ClearanceItem::Trace(1)),
            1200
        );
        assert_eq!(
            board.clearance_between(ClearanceItem::Smd, ClearanceItem::Smd),
            500
        );
        assert_eq!(
            board.clearance_between(ClearanceItem::Trace(0), ClearanceItem::Smd),
            3000
        );
        assert_eq!(board.trace_class_name(1), "fast");
        assert!(board.class_uses_own_clearance(1));
        Ok(())
    }

    #[test]
    fn parses_locked_component_placement() -> Result<(), String> {
        let dsn = r"(pcb lock_test
  (resolution um 10)
  (unit um)
  (structure
    (layer F.Cu (type signal) (property (index 0)))
    (boundary (path pcb 0 0 0 10000 0 10000 10000 0 10000 0 0))
  )
  (placement
    (component Pkg
      (place U1 1000 2000 front 0 (lock_type position))
      (place U2 3000 4000 back 90)
    )
  )
  (library
    (image Pkg (pin 1 0 0))
  )
)";
        let board = parse_dsn(dsn, "lock_test")?;
        let places = &board.components[0].places;
        assert_eq!(places.len(), 2);
        assert!(places[0].fixed);
        assert!(!places[1].fixed);
        assert_eq!(places[0].x, 10_000);
        assert_eq!(places[0].y, 20_000);
        assert_eq!(places[1].rotation, 90.0);
        Ok(())
    }

    #[test]
    fn parses_rotated_image_pins_before_pin_name() -> Result<(), String> {
        let dsn = r#"(pcb rotated_pins
  (resolution um 10)
  (unit um)
  (structure
    (layer F.Cu (type signal) (property (index 0)))
    (boundary (path pcb 0 0 0 10000 0 10000 10000 0 10000 0 0))
  )
  (placement
    (component Pkg (place U1 5000 5000 front 0))
  )
  (library
    (image Pkg
      (pin Pad (rotate 90) 1 -100 0)
      (pin Pad 2 100 0)
      (keepout "" (circle F.Cu 0 0 50))
    )
    (padstack Pad (shape (rect F.Cu -50 -25 50 25)))
  )
  (network
    (net N (pins U1-1 U1-2))
    (class default N (rule (width 10) (clearance 10)))
  )
)"#;
        let board = parse_dsn(dsn, "rotated_pins")?;
        assert_eq!(board.pads.len(), 2);
        assert!(board.pads.iter().all(|pad| pad.net == Some(0)));
        assert!(board.pads.iter().any(|pad| pad.pin.pin == "1"));
        assert!(board.pads.iter().any(|pad| pad.pin.pin == "2"));
        assert_eq!(board.keepouts.len(), 1);
        assert_eq!(board.keepouts[0].layers, vec![0]);
        Ok(())
    }

    #[test]
    fn parses_easyeda_compatibility_constructs() -> Result<(), String> {
        let dsn = r"(pcb easyeda_compat
  (resolution um 10)
  (unit um)
  (structure
    (layer TopLayer (type signal) (property (index 0)))
    (layer BottomLayer (type signal) (property (index 1)))
    (boundary (rect pcb 0 0 1000 1000))
    (boundary (path pcb 0  0 0  0 1000  1000 1000  1000 0  0 0))
    (wire_keepout wko1
      (polygon TopLayer 0 100 100 100 200 200 200 200 100))
    (wire_keepout wko2
      (polygon BottomLayer 0 100 100 100 200 200 200 200 100))
    (via via_sig)
    (via via_pwr)
  )
  (library
    (padstack via_sig
      (shape (circle TopLayer 40))
      (shape (circle BottomLayer 40)))
    (padstack via_pwr
      (shape (circle TopLayer 40))
      (shape (circle BottomLayer 40)))
  )
  (network
    (net SIG (pins U1-1 U2-1))
    (net PWR (pins U1-2 U2-2))
    (class SIG SIG (circuit (use_via via_sig))
      (rule (width 100) (clearance 100)))
    (class PWR PWR (circuit (use_via via_pwr))
      (rule (width 100) (clearance 100)))
  )
  (wiring
    (wire (path TopLayer 4 200 200 300 200) (net SIG) (type protect))
    (via via_sig 400 400 (net SIG) (type protect))
    (wire (path BottomLayer 4 500 500 600 500) (net SIG))
  )
)";
        let board = parse_dsn(dsn, "easyeda_compat")?;
        assert_eq!(board.outlines.len(), 1);
        assert_eq!(board.keepouts.len(), 2);
        assert_eq!(board.keepouts[0].layers, vec![0]);
        assert_eq!(board.keepouts[1].layers, vec![1]);
        assert_eq!(board.traces.len(), 2);
        assert!(board.traces[0].protected);
        assert!(!board.traces[1].protected);
        assert_eq!(board.placed_vias.len(), 1);
        assert!(board.placed_vias[0].protected);
        let sig = board
            .classes
            .iter()
            .find(|class| class.name == "SIG")
            .ok_or_else(|| "SIG class missing".to_string())?;
        assert_eq!(
            sig.use_via,
            board.vias.iter().position(|via| via.name == "via_sig")
        );
        let pwr = board
            .classes
            .iter()
            .find(|class| class.name == "PWR")
            .ok_or_else(|| "PWR class missing".to_string())?;
        assert_eq!(
            pwr.use_via,
            board.vias.iter().position(|via| via.name == "via_pwr")
        );

        let options = crate::grid::MapOptions {
            pitch: Some(100),
            copper_to_edge: 0,
            plane_as_obstacle: false,
            max_cells_per_layer: crate::grid::DEFAULT_MAX_CELLS_PER_LAYER,
            adaptive_pitch_divisor: crate::grid::DEFAULT_ADAPTIVE_PITCH_DIVISOR,
            adaptive_pitch_min_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MIN_UM,
            adaptive_pitch_max_um: crate::grid::DEFAULT_ADAPTIVE_PITCH_MAX_UM,
            gpu_adapter: None,
            gpu_backend: crate::grid::GpuBackend::Auto,
            gpu_max_elements: crate::grid::DEFAULT_GPU_MAX_ELEMENTS,
            gpu_max_tiles: crate::grid::DEFAULT_GPU_MAX_TILES,
            gpu: false,
            gpu_policy: crate::grid::GpuPolicy::Auto,
            gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
            gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
            gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
            present_congestion: false,
        };
        let maps = crate::grid::build_mapset(&board, &options);
        let cell = maps
            .grid
            .cell_of(crate::geom::Point::new(7_000, 7_000))
            .ok_or_else(|| "board center is outside the grid".to_string())?;
        assert_eq!(maps.for_class(0).value(0, cell), 0);
        Ok(())
    }

    #[test]
    fn warns_when_width_keepouts_look_like_fixed_copper() -> Result<(), String> {
        let dsn = r"(pcb raw_easyeda
  (resolution um 10)
  (unit um)
  (structure
    (layer TopLayer (type signal) (property (index 0)))
    (layer BottomLayer (type signal) (property (index 1)))
    (boundary (path pcb 0 0 0 10000 0 10000 10000 0 10000 0 0))
    (keepout k1 (path TopLayer 15.75 709 900 800 900))
    (keepout k2 (path TopLayer 15.75 900 1000 1000 1000))
    (keepout k3 (path TopLayer 15.75 1000 1100 1100 1100))
    (keepout k4 (path TopLayer 15.75 1100 1200 1200 1200))
    (keepout k5 (path TopLayer 5.91 431 1000 434 1000))
    (keepout k6 (path TopLayer 5.91 534 1000 537 1000))
    (keepout k7 (path TopLayer 5.91 637 1000 640 1000))
    (keepout k8 (path TopLayer 5.91 740 1000 743 1000))
  )
)";
        let (board, diagnostics) = parse_dsn_with_diagnostics(dsn, "raw_easyeda")?;
        assert_eq!(board.traces.len(), 0);
        assert!(
            diagnostics
                .iter()
                .any(|entry| entry.code == "fixed_copper_exported_as_keepout"),
            "diagnostics: {diagnostics:?}"
        );
        Ok(())
    }

    #[test]
    fn warns_when_resolution_defaults_to_100() -> Result<(), String> {
        let dsn = r"(pcb default_resolution
  (unit um)
  (structure
    (layer F.Cu (type signal) (property (index 0)))
    (boundary (rect pcb 0 0 1000 1000))
  )
)";
        let (board, diagnostics) = parse_dsn_with_diagnostics(dsn, "default_resolution")?;
        assert_eq!(board.resolution.value, 100);
        assert!(
            diagnostics
                .iter()
                .any(|entry| entry.code == "default_resolution_used"),
            "diagnostics: {diagnostics:?}"
        );
        Ok(())
    }

    #[test]
    fn converts_mapped_fixed_copper_and_reports_counts() -> Result<(), String> {
        let dsn = include_str!("../tests/fixtures/fixed_copper_map.dsn");
        let map = BTreeMap::from([
            ("kodb_pwr".to_string(), "PWR".to_string()),
            ("kodb_gnd".to_string(), "GND".to_string()),
            ("w_fixed".to_string(), "GND".to_string()),
            ("v_fixed".to_string(), "PWR".to_string()),
            ("k_poly".to_string(), "GND".to_string()),
            ("missing_key".to_string(), "PWR".to_string()),
        ]);
        let (board, diagnostics, summary) =
            parse_dsn_with_fixed_copper_map(dsn, "fixed_copper_map", &map)?;
        assert_eq!(summary.mapping_entries, 6);
        assert_eq!(summary.converted_keepout_paths, 2);
        assert_eq!(summary.converted_wires, 1);
        assert_eq!(summary.converted_vias, 1);
        assert_eq!(summary.converted_by_net.get("PWR"), Some(&2));
        assert_eq!(summary.converted_by_net.get("GND"), Some(&2));
        assert_eq!(summary.remaining_width_keepout_paths, 1);
        assert_eq!(summary.unknown_keys, vec!["missing_key".to_string()]);
        assert_eq!(summary.unconverted_keys, vec!["k_poly".to_string()]);
        assert!(
            board
                .keepouts
                .iter()
                .any(|keepout| keepout.name == "k_unmapped")
        );
        assert!(
            board
                .keepouts
                .iter()
                .any(|keepout| keepout.name == "k_poly")
        );
        let pwr = board
            .nets
            .iter()
            .position(|net| net.name == "PWR")
            .ok_or_else(|| "PWR net missing".to_string())?;
        let gnd = board
            .nets
            .iter()
            .position(|net| net.name == "GND")
            .ok_or_else(|| "GND net missing".to_string())?;
        assert!(
            board
                .traces
                .iter()
                .any(|trace| trace.net == pwr && trace.protected && trace.width == 4_000)
        );
        assert!(
            board
                .traces
                .iter()
                .any(|trace| trace.net == gnd && trace.protected && trace.width == 4_000)
        );
        assert!(
            board
                .placed_vias
                .iter()
                .any(|via| via.net == pwr && via.protected)
        );
        let codes: Vec<&str> = diagnostics
            .iter()
            .map(|entry| entry.code.as_str())
            .collect();
        assert!(codes.contains(&"fixed_copper_map_applied"), "{codes:?}");
        assert!(codes.contains(&"fixed_copper_map_unknown_key"), "{codes:?}");
        assert!(codes.contains(&"fixed_copper_map_unconverted"), "{codes:?}");
        assert!(!codes.contains(&"ignored_structure_construct"), "{codes:?}");
        assert!(
            !codes.contains(&"fixed_copper_exported_as_keepout"),
            "{codes:?}"
        );
        Ok(())
    }

    #[test]
    fn warns_on_multiple_matches_for_one_fixed_copper_key() -> Result<(), String> {
        let dsn = r"(pcb duplicate_fixed_copper
  (resolution um 10)
  (unit um)
  (structure
    (layer TopLayer (type signal) (property (index 0)))
    (layer BottomLayer (type signal) (property (index 1)))
    (boundary (rect pcb 0 0 20000 20000))
    (rule (width 250) (clearance 200))
    (keepout dup (path TopLayer 400 2000 2000 8000 2000))
    (keepout dup (path TopLayer 400 2000 8000 8000 8000))
  )
  (placement (component PadF (place U1 2000 2000 front 0)) (component PadF (place U2 8000 2000 front 0)))
  (library
    (image PadF (pin PadF 1 0 0))
    (padstack PadF (shape (circle TopLayer 800)) (attach off)))
  (network
    (net PWR (pins U1-1 U2-1))
    (class default PWR (rule (width 250) (clearance 200))))
  (wiring)
)";
        let map = BTreeMap::from([("dup".to_string(), "PWR".to_string())]);
        let (board, diagnostics, summary) =
            parse_dsn_with_fixed_copper_map(dsn, "duplicate_fixed_copper", &map)?;
        assert_eq!(summary.converted_keepout_paths, 2);
        assert_eq!(summary.multiple_matches, vec!["dup".to_string()]);
        assert_eq!(board.keepouts.len(), 0);
        assert!(
            diagnostics
                .iter()
                .any(|entry| entry.code == "fixed_copper_map_multiple_matches")
        );
        Ok(())
    }

    #[test]
    fn leaves_unknown_and_non_width_keys_as_keepouts() -> Result<(), String> {
        let dsn = r"(pcb fixed_copper_errors
  (resolution um 10)
  (unit um)
  (structure
    (layer TopLayer (type signal) (property (index 0)))
    (layer BottomLayer (type signal) (property (index 1)))
    (boundary (rect pcb 0 0 20000 20000))
    (rule (width 250) (clearance 200))
    (keepout area (polygon TopLayer 0 2000 2000 8000 2000 8000 8000 2000 8000))
  )
  (placement (component PadF (place U1 1000 1000 front 0)))
  (library
    (image PadF (pin PadF 1 0 0))
    (padstack PadF (shape (circle TopLayer 800)) (attach off)))
  (network
    (net PWR (pins U1-1))
    (class default PWR (rule (width 250) (clearance 200))))
  (wiring)
)";
        let map = BTreeMap::from([
            ("area".to_string(), "PWR".to_string()),
            ("missing".to_string(), "PWR".to_string()),
            ("area2".to_string(), "NOPE".to_string()),
        ]);
        let (board, diagnostics, summary) =
            parse_dsn_with_fixed_copper_map(dsn, "fixed_copper_errors", &map)?;
        assert_eq!(summary.converted_keepout_paths, 0);
        assert_eq!(summary.unconverted_keys, vec!["area".to_string()]);
        assert_eq!(
            summary.unknown_keys,
            vec!["area2".to_string(), "missing".to_string()]
        );
        assert_eq!(board.keepouts.len(), 1);
        let codes: Vec<&str> = diagnostics
            .iter()
            .map(|entry| entry.code.as_str())
            .collect();
        assert!(codes.contains(&"fixed_copper_map_unconverted"), "{codes:?}");
        assert!(codes.contains(&"fixed_copper_map_unknown_key"), "{codes:?}");
        Ok(())
    }

    #[test]
    fn skips_plane_window_cutouts_with_a_warning() -> Result<(), String> {
        let dsn = r"(pcb plane_window
  (resolution um 10)
  (unit um)
  (structure
    (layer TopLayer (type signal) (property (index 0)))
    (layer BottomLayer (type power) (property (index 1)))
    (boundary (path pcb 0 0 0 100000 0 100000 100000 0 100000 0 0))
    (plane GND
      (polygon BottomLayer 0 0 0 100000 0 100000 100000 0 100000 0 0)
      (window (polygon BottomLayer 0 10000 10000 20000 10000 20000 20000 10000 20000 10000 10000)))
  )
  (network
    (net GND (pins))
    (class default GND (rule (width 250) (clearance 200))))
  (wiring)
)";
        let (board, diagnostics) = parse_dsn_with_diagnostics(dsn, "plane_window")?;
        assert_eq!(board.planes.len(), 1, "solid plane polygon is kept");
        let codes: Vec<&str> = diagnostics
            .iter()
            .map(|entry| entry.code.as_str())
            .collect();
        assert!(codes.contains(&"plane_window_skipped"), "{codes:?}");
        Ok(())
    }
}
