//! Specctra SES writer and reader.
//!
//! The writer serialises the board placement, via padstacks and all existing
//! and routed copper. The reader parses that same grammar (including quoted
//! names and `(type protect)` markers) so an independent verification pass can
//! reload the emitted session and compare it with the original design and the
//! in-memory route.

use std::fmt::Write;

use crate::geom::Shape;
use crate::model::{Board, Place, Resolution, Trace, Unit, Via};
use crate::sexpr::{Sexp, parse_with_quote};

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

/// One raw coordinate pair in SES user units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SesPoint {
    /// X coordinate.
    pub x: f64,
    /// Y coordinate.
    pub y: f64,
}

impl SesPoint {
    /// Creates a point from raw SES coordinates.
    #[must_use]
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// One raw (place ...) entry in SES user units.
#[derive(Debug, Clone, PartialEq)]
pub struct SesPlace {
    /// Component reference.
    pub reference: String,
    /// X coordinate.
    pub x: f64,
    /// Y coordinate.
    pub y: f64,
    /// True when placed on the front side.
    pub front: bool,
    /// Rotation in degrees.
    pub rotation: f64,
    /// True when the placement carries (`lock_type` position).
    pub fixed: bool,
}

/// One raw (component ...) placement group.
#[derive(Debug, Clone, PartialEq)]
pub struct SesComponent {
    /// Library image name.
    pub image: String,
    /// Placements using this image.
    pub places: Vec<SesPlace>,
}

/// A raw padstack shape in SES user units.
#[derive(Debug, Clone, PartialEq)]
pub enum SesShapeKind {
    /// A filled circle.
    Circle {
        /// Circle center.
        center: SesPoint,
        /// Circle radius.
        radius: f64,
    },
    /// A filled polygon.
    Polygon {
        /// Polygon vertices in order.
        points: Vec<SesPoint>,
    },
    /// A stroked polyline with a round radius.
    Path {
        /// Polyline centerline.
        points: Vec<SesPoint>,
        /// Stroke radius.
        radius: f64,
    },
}

/// One padstack shape on one layer.
#[derive(Debug, Clone, PartialEq)]
pub struct SesShape {
    /// Layer name.
    pub layer: String,
    /// Shape geometry in SES user units.
    pub shape: SesShapeKind,
}

/// One `library_out` via padstack definition.
#[derive(Debug, Clone, PartialEq)]
pub struct SesPadstack {
    /// Padstack name.
    pub name: String,
    /// Per-layer copper shapes.
    pub shapes: Vec<SesShape>,
}

/// One `network_out` wire entry.
#[derive(Debug, Clone, PartialEq)]
pub struct SesWire {
    /// Layer name.
    pub layer: String,
    /// Trace width in SES user units.
    pub width: f64,
    /// Centerline points.
    pub points: Vec<SesPoint>,
    /// True when the wire carries (type protect).
    pub protected: bool,
}

/// One `network_out` via entry.
#[derive(Debug, Clone, PartialEq)]
pub struct SesVia {
    /// Via padstack name.
    pub padstack: String,
    /// Via center.
    pub center: SesPoint,
    /// True when the via carries (type protect).
    pub protected: bool,
}

/// One net and its copper entries.
#[derive(Debug, Clone, PartialEq)]
pub struct SesNet {
    /// Net name.
    pub name: String,
    /// Wires on the net.
    pub wires: Vec<SesWire>,
    /// Vias on the net.
    pub vias: Vec<SesVia>,
}

/// Parsed Specctra session geometry in SES user units.
#[derive(Debug, Clone, PartialEq)]
pub struct SesSession {
    /// Session name.
    pub name: String,
    /// (`base_design` ...) name, when present.
    pub base_design: Option<String>,
    /// (placement (resolution ...)), when present.
    pub placement_resolution: Option<Resolution>,
    /// (routes (resolution ...)), when present.
    pub routes_resolution: Option<Resolution>,
    /// (parser (`host_cad` ...)), when present.
    pub host_cad: Option<String>,
    /// (parser (`host_version` ...)), when present.
    pub host_version: Option<String>,
    /// Placement groups, in file order.
    pub components: Vec<SesComponent>,
    /// `library_out` padstacks, in file order.
    pub padstacks: Vec<SesPadstack>,
    /// `network_out` nets, in file order.
    pub nets: Vec<SesNet>,
}

impl SesSession {
    /// Returns the number of parsed wire entries.
    #[must_use]
    pub fn wire_count(&self) -> usize {
        self.nets.iter().map(|net| net.wires.len()).sum()
    }

    /// Returns the number of parsed via entries.
    #[must_use]
    pub fn via_count(&self) -> usize {
        self.nets.iter().map(|net| net.vias.len()).sum()
    }
}

/// Parses a Specctra SES session emitted by [`write_ses`].
///
/// # Errors
///
/// Returns a human-readable error when the session is malformed or does not
/// start with (session ...) and contain a (routes ...) scope.
pub fn parse_ses(text: &str) -> Result<SesSession, String> {
    let root =
        parse_with_quote(text, b'"').map_err(|error| format!("cannot parse SES: {error}"))?;
    let items = root
        .list()
        .ok_or_else(|| "SES root must be a list".to_string())?;
    if items.first().and_then(Sexp::atom) != Some("session") {
        return Err("SES root must start with (session ...)".to_string());
    }
    let name = items
        .get(1)
        .and_then(Sexp::atom)
        .ok_or_else(|| "SES session name is missing".to_string())?
        .to_string();
    let mut session = SesSession {
        name,
        base_design: None,
        placement_resolution: None,
        routes_resolution: None,
        host_cad: None,
        host_version: None,
        components: Vec::new(),
        padstacks: Vec::new(),
        nets: Vec::new(),
    };
    let mut saw_routes = false;
    for scope in items.iter().skip(2) {
        match scope.head() {
            Some("base_design") => {
                session.base_design = scope.atom_at(1).map(str::to_string);
            }
            Some("placement") => {
                let (resolution, components) = parse_placement_scope(scope)?;
                session.placement_resolution = resolution;
                session.components = components;
            }
            Some("routes") => {
                saw_routes = true;
                parse_routes_scope(scope, &mut session)?;
            }
            _ => {}
        }
    }
    if !saw_routes {
        return Err("SES has no (routes ...) section".to_string());
    }
    Ok(session)
}

/// Converts SES user-unit coordinates to the design's board units.
///
/// Both resolutions are physical scales: an SES coordinate is scaled by
/// (ses unit in um / ses value) * (board units per um). When the session
/// declares the same resolution as the design this factor is exactly one, so
/// writer output round-trips without rounding.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SesScale {
    factor: f64,
}

impl SesScale {
    /// Creates a scale from an SES resolution to the given design.
    ///
    /// A non-positive or non-finite result falls back to an identity scale.
    #[must_use]
    pub fn new(ses: Resolution, board: &Board) -> Self {
        let ses_unit_um = ses.unit.micrometers();
        let board_unit_um = board.resolution.unit.micrometers();
        let ses_units_per_um = f64::from(ses.value.max(1));
        let board_units_per_um = f64::from(board.resolution.value.max(1)) / board_unit_um;
        let factor = (ses_unit_um / ses_units_per_um) * board_units_per_um;
        Self {
            factor: if factor.is_finite() && factor > 0.0 {
                factor
            } else {
                1.0
            },
        }
    }

    /// Returns the multiplicative factor from one SES unit to one board unit.
    #[must_use]
    pub const fn factor(self) -> f64 {
        self.factor
    }

    /// Converts a raw SES coordinate pair to board units.
    #[must_use]
    pub fn point(self, point: SesPoint) -> crate::geom::Point {
        crate::geom::Point::new(self.length(point.x), self.length(point.y))
    }

    /// Converts a raw SES length to board units.
    #[must_use]
    pub fn length(self, value: f64) -> i64 {
        round_to_i64(value * self.factor)
    }

    /// Converts a raw SES polygon, path or circle shape to board units.
    #[must_use]
    pub fn shape(self, kind: &SesShapeKind) -> Shape {
        match kind {
            SesShapeKind::Circle { center, radius } => Shape::Circle {
                center: self.point(*center),
                radius: self.length(*radius),
            },
            SesShapeKind::Polygon { points } => Shape::Polygon {
                points: points.iter().map(|point| self.point(*point)).collect(),
            },
            SesShapeKind::Path { points, radius } => Shape::Path {
                points: points.iter().map(|point| self.point(*point)).collect(),
                radius: self.length(*radius),
            },
        }
    }
}

fn parse_resolution(scope: &Sexp, context: &str) -> Result<Resolution, String> {
    let unit_text = atom_at(scope, 1, context)?;
    let unit = Unit::parse(unit_text)
        .ok_or_else(|| format!("{context}: unknown resolution unit '{unit_text}'"))?;
    let value_text = atom_at(scope, 2, context)?;
    let value = parse_f64(value_text, context)?;
    if !value.is_finite() || value <= 0.0 || value > f64::from(u32::MAX) {
        return Err(format!(
            "{context}: resolution value must be a positive integer"
        ));
    }
    Ok(Resolution {
        unit,
        value: round_to_u32(value),
    })
}

fn parse_placement_scope(scope: &Sexp) -> Result<(Option<Resolution>, Vec<SesComponent>), String> {
    let Some(items) = scope.list() else {
        return Ok((None, Vec::new()));
    };
    let mut resolution = None;
    let mut components = Vec::new();
    for item in items.iter().skip(1) {
        match item.head() {
            Some("resolution") => {
                resolution = Some(parse_resolution(item, "placement resolution")?);
            }
            Some("component") => {
                let image = atom_at(item, 1, "placement component")?.to_string();
                let mut places = Vec::new();
                for child in item.list().map_or(&[][..], |values| &values[2..]) {
                    if child.head() == Some("place") {
                        places.push(parse_place(child)?);
                    }
                }
                components.push(SesComponent { image, places });
            }
            _ => {}
        }
    }
    Ok((resolution, components))
}

fn parse_place(scope: &Sexp) -> Result<SesPlace, String> {
    let reference = atom_at(scope, 1, "place")?.to_string();
    let x = parse_f64(atom_at(scope, 2, "place")?, "place x")?;
    let y = parse_f64(atom_at(scope, 3, "place")?, "place y")?;
    let side = scope.atom_at(4).unwrap_or("front");
    let rotation = scope
        .atom_at(5)
        .map(|text| parse_f64(text, "place rotation"))
        .transpose()?
        .unwrap_or(0.0);
    let fixed = is_locked_position(scope);
    Ok(SesPlace {
        reference,
        x,
        y,
        front: side.eq_ignore_ascii_case("front"),
        rotation,
        fixed,
    })
}

fn is_locked_position(scope: &Sexp) -> bool {
    scope.list().is_some_and(|items| {
        items.iter().skip(1).any(|item| {
            item.head() == Some("lock_type")
                && item.list().is_some_and(|values| {
                    values.iter().any(|value| value.atom() == Some("position"))
                })
        })
    })
}

fn parse_routes_scope(scope: &Sexp, session: &mut SesSession) -> Result<(), String> {
    let Some(items) = scope.list() else {
        return Ok(());
    };
    for item in items.iter().skip(1) {
        match item.head() {
            Some("resolution") => {
                session.routes_resolution = Some(parse_resolution(item, "routes resolution")?);
            }
            Some("parser") => parse_parser(item, session),
            Some("library_out") => session.padstacks = parse_library_out(item)?,
            Some("network_out") => session.nets = parse_network_out(item)?,
            _ => {}
        }
    }
    Ok(())
}

fn parse_parser(scope: &Sexp, session: &mut SesSession) {
    let Some(items) = scope.list() else {
        return;
    };
    for item in items.iter().skip(1) {
        match item.head() {
            Some("host_cad") => session.host_cad = item.atom_at(1).map(str::to_string),
            Some("host_version") => session.host_version = item.atom_at(1).map(str::to_string),
            _ => {}
        }
    }
}

fn parse_library_out(scope: &Sexp) -> Result<Vec<SesPadstack>, String> {
    let Some(items) = scope.list() else {
        return Ok(Vec::new());
    };
    let mut padstacks = Vec::new();
    for item in items.iter().skip(1) {
        if item.head() == Some("padstack") {
            padstacks.push(parse_padstack(item)?);
        }
    }
    Ok(padstacks)
}

fn parse_padstack(scope: &Sexp) -> Result<SesPadstack, String> {
    let name = atom_at(scope, 1, "padstack")?.to_string();
    let Some(items) = scope.list() else {
        return Ok(SesPadstack {
            name,
            shapes: Vec::new(),
        });
    };
    let mut shapes = Vec::new();
    for item in items.iter().skip(2) {
        if item.head() == Some("shape") {
            shapes.push(parse_shape(item)?);
        }
    }
    Ok(SesPadstack { name, shapes })
}

fn parse_shape(scope: &Sexp) -> Result<SesShape, String> {
    let kind_node = scope
        .list()
        .and_then(|items| items.get(1))
        .and_then(Sexp::list)
        .ok_or_else(|| "padstack shape is missing its kind".to_string())?;
    let kind = kind_node
        .first()
        .and_then(Sexp::atom)
        .ok_or_else(|| "padstack shape kind is missing".to_string())?;
    let layer = atom_in(kind_node, 1, "padstack shape")?.to_string();
    let shape = match kind {
        "circle" => {
            let diameter = parse_f64(atom_in(kind_node, 2, "circle shape")?, "circle diameter")?;
            let center = if kind_node.len() >= 5 {
                SesPoint::new(
                    parse_f64(atom_in(kind_node, 3, "circle shape")?, "circle center x")?,
                    parse_f64(atom_in(kind_node, 4, "circle shape")?, "circle center y")?,
                )
            } else {
                SesPoint::new(0.0, 0.0)
            };
            SesShapeKind::Circle {
                center,
                radius: diameter / 2.0,
            }
        }
        "polygon" => SesShapeKind::Polygon {
            points: parse_ses_points(kind_node, 3, "polygon shape")?,
        },
        "path" | "line" => {
            let width = parse_f64(atom_in(kind_node, 2, "path shape")?, "path width")?;
            SesShapeKind::Path {
                points: parse_ses_points(kind_node, 3, "path shape")?,
                radius: width / 2.0,
            }
        }
        "rect" => {
            let coordinates: Vec<f64> = (2..6)
                .map(|index| {
                    atom_in(kind_node, index, "rect shape")
                        .and_then(|text| parse_f64(text, "rect coordinate"))
                })
                .collect::<Result<_, _>>()?;
            let (Some(&x1), Some(&y1), Some(&x2), Some(&y2)) = (
                coordinates.first(),
                coordinates.get(1),
                coordinates.get(2),
                coordinates.get(3),
            ) else {
                return Err("rect shape needs four coordinates".to_string());
            };
            SesShapeKind::Polygon {
                points: vec![
                    SesPoint::new(x1, y1),
                    SesPoint::new(x2, y1),
                    SesPoint::new(x2, y2),
                    SesPoint::new(x1, y2),
                ],
            }
        }
        other => return Err(format!("unsupported padstack shape kind '{other}'")),
    };
    Ok(SesShape { layer, shape })
}

fn parse_network_out(scope: &Sexp) -> Result<Vec<SesNet>, String> {
    let Some(items) = scope.list() else {
        return Ok(Vec::new());
    };
    let mut nets = Vec::new();
    for item in items.iter().skip(1) {
        if item.head() != Some("net") {
            continue;
        }
        let name = atom_at(item, 1, "network_out net")?.to_string();
        let mut wires = Vec::new();
        let mut vias = Vec::new();
        for child in item.list().map_or(&[][..], |values| &values[2..]) {
            match child.head() {
                Some("wire") => parse_net_wire(child, &mut wires)?,
                Some("via") => vias.push(parse_net_via(child)?),
                _ => {}
            }
        }
        nets.push(SesNet { name, wires, vias });
    }
    Ok(nets)
}

fn parse_net_wire(scope: &Sexp, wires: &mut Vec<SesWire>) -> Result<(), String> {
    let protected = is_protected(scope);
    let mut found = false;
    let Some(items) = scope.list() else {
        return Err("wire scope must be a list".to_string());
    };
    for item in items.iter().skip(1) {
        if item.head() != Some("path") {
            continue;
        }
        found = true;
        let Some(path_items) = item.list() else {
            return Err("wire path must be a list".to_string());
        };
        let layer = atom_in(path_items, 1, "wire path")?.to_string();
        let width = parse_f64(atom_in(path_items, 2, "wire path")?, "wire width")?;
        let points = parse_ses_points(path_items, 3, "wire path")?;
        if points.len() < 2 {
            return Err("wire path needs at least two points".to_string());
        }
        wires.push(SesWire {
            layer,
            width,
            points,
            protected,
        });
    }
    if !found {
        return Err("wire scope is missing a (path ...) entry".to_string());
    }
    Ok(())
}

fn parse_net_via(scope: &Sexp) -> Result<SesVia, String> {
    let padstack = atom_at(scope, 1, "via")?.to_string();
    let x = parse_f64(atom_at(scope, 2, "via")?, "via x")?;
    let y = parse_f64(atom_at(scope, 3, "via")?, "via y")?;
    Ok(SesVia {
        padstack,
        center: SesPoint::new(x, y),
        protected: is_protected(scope),
    })
}

fn is_protected(scope: &Sexp) -> bool {
    scope.list().is_some_and(|items| {
        items.iter().skip(1).any(|item| {
            item.head() == Some("type")
                && item.list().is_some_and(|values| {
                    values
                        .iter()
                        .skip(1)
                        .filter_map(Sexp::atom)
                        .any(|kind| kind.eq_ignore_ascii_case("protect"))
                })
        })
    })
}

fn parse_ses_points(items: &[Sexp], start: usize, context: &str) -> Result<Vec<SesPoint>, String> {
    let mut points = Vec::new();
    let mut index = start;
    while index < items.len() {
        if index + 1 >= items.len() {
            return Err(format!("{context}: odd coordinate count"));
        }
        let x = parse_f64(atom_in(items, index, context)?, "point x")?;
        let y = parse_f64(atom_in(items, index + 1, context)?, "point y")?;
        points.push(SesPoint::new(x, y));
        index += 2;
    }
    Ok(points)
}

fn atom_at<'a>(scope: &'a Sexp, index: usize, context: &str) -> Result<&'a str, String> {
    scope
        .atom_at(index)
        .ok_or_else(|| format!("{context}: missing atom at position {index}"))
}

fn atom_in<'a>(items: &'a [Sexp], index: usize, context: &str) -> Result<&'a str, String> {
    items
        .get(index)
        .and_then(Sexp::atom)
        .ok_or_else(|| format!("{context}: missing atom at position {index}"))
}

fn parse_f64(text: &str, context: &str) -> Result<f64, String> {
    text.parse::<f64>()
        .map_err(|_| format!("{context}: invalid number '{text}'"))
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "SES coordinates are small enough to fit exactly in f64 before rounding to board units"
)]
fn round_to_i64(value: f64) -> i64 {
    value.round() as i64
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "resolution values are checked positive and bounded by u32::MAX"
)]
fn round_to_u32(value: f64) -> u32 {
    value.round() as u32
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

#[cfg(test)]
mod reader_tests {
    use std::collections::HashMap;

    use crate::geom::{Point, Shape};
    use crate::model::{
        Board, ClearanceMatrix, ComponentPlacement, Layer, Net, NetClass, Place, Resolution, Trace,
        Unit, Via, ViaDef,
    };

    use super::{SesPoint, SesScale, parse_ses, write_ses};

    #[expect(
        clippy::too_many_lines,
        reason = "one fixture exercises quoted names, locks, protect markers and several padstack shapes"
    )]
    fn rich_board() -> Board {
        Board {
            name: "demo board".to_string(),
            resolution: Resolution {
                unit: Unit::Um,
                value: 10,
            },
            layers: vec![
                Layer {
                    name: "F Cu".to_string(),
                    signal: true,
                },
                Layer {
                    name: "B.Cu".to_string(),
                    signal: true,
                },
            ],
            outlines: vec![vec![
                Point::new(0, 0),
                Point::new(200_000, 0),
                Point::new(200_000, 200_000),
                Point::new(0, 200_000),
            ]],
            pads: Vec::new(),
            nets: vec![
                Net {
                    name: "SIG \"A\" (1)".to_string(),
                    class: 0,
                    pins: Vec::new(),
                    fromto: Vec::new(),
                },
                Net {
                    name: "GND\\B".to_string(),
                    class: 0,
                    pins: Vec::new(),
                    fromto: Vec::new(),
                },
            ],
            classes: vec![NetClass {
                name: "default".to_string(),
                width: 250,
                clearance: 200,
                nets: vec![0, 1],
                explicit_clearance: false,
                use_via: None,
                via_drill: None,
            }],
            clearance_matrix: ClearanceMatrix::default(),
            vias: vec![
                ViaDef {
                    name: "Via 1 (v)".to_string(),
                    shapes: vec![
                        (
                            0,
                            Shape::Circle {
                                center: Point::new(0, 0),
                                radius: 600,
                            },
                        ),
                        (
                            1,
                            Shape::Circle {
                                center: Point::new(0, 0),
                                radius: 600,
                            },
                        ),
                    ],
                    radius: 600,
                    drill: None,
                },
                ViaDef {
                    name: "Via Path".to_string(),
                    shapes: vec![(
                        0,
                        Shape::Path {
                            points: vec![Point::new(0, 0), Point::new(100, 0)],
                            radius: 50,
                        },
                    )],
                    radius: 50,
                    drill: None,
                },
            ],
            keepouts: Vec::new(),
            planes: Vec::new(),
            traces: vec![
                Trace {
                    net: 0,
                    layer: 0,
                    width: 250,
                    points: vec![Point::new(1_000, 1_000), Point::new(5_000, 1_000)],
                    protected: true,
                },
                Trace {
                    net: 1,
                    layer: 1,
                    width: 300,
                    points: vec![
                        Point::new(2_000, 2_000),
                        Point::new(6_000, 2_000),
                        Point::new(6_000, 4_000),
                    ],
                    protected: false,
                },
            ],
            placed_vias: vec![
                Via {
                    net: 0,
                    def: 0,
                    center: Point::new(8_000, 8_000),
                    protected: true,
                },
                Via {
                    net: 1,
                    def: 1,
                    center: Point::new(9_000, 9_000),
                    protected: false,
                },
            ],
            components: vec![ComponentPlacement {
                image: "Pad \"Big\" (1)".to_string(),
                places: vec![
                    Place {
                        reference: "U 1 (a) \"q\" \\x".to_string(),
                        x: 12_345,
                        y: -6_789,
                        front: false,
                        rotation: 90.5,
                        fixed: true,
                    },
                    Place {
                        reference: "U2".to_string(),
                        x: 54_321,
                        y: 12_345,
                        front: true,
                        rotation: 0.0,
                        fixed: false,
                    },
                ],
            }],
            default_width: 250,
            default_clearance: 200,
            pad_local_clearances: HashMap::new(),
        }
    }

    #[test]
    fn reader_round_trips_quoted_names_protect_and_padstacks() {
        let board = rich_board();
        let routed_traces = vec![Trace {
            net: 0,
            layer: 1,
            width: 250,
            points: vec![Point::new(10_000, 10_000), Point::new(12_000, 12_000)],
            protected: false,
        }];
        let routed_vias = vec![Via {
            net: 0,
            def: 0,
            center: Point::new(15_000, 15_000),
            protected: false,
        }];
        let session_name = "ses \"name\" (x)";
        let text = write_ses(&board, &routed_traces, &routed_vias, session_name);
        let session = parse_ses(&text).unwrap_or_else(|error| panic!("parse: {error}\n{text}"));
        assert_eq!(session.name, session_name);
        assert_eq!(session.base_design.as_deref(), Some("demo board"));
        assert_eq!(session.placement_resolution, Some(board.resolution));
        assert_eq!(session.routes_resolution, Some(board.resolution));
        assert_eq!(session.host_cad.as_deref(), Some("rurouting"));
        assert_eq!(
            session.host_version,
            Some(env!("CARGO_PKG_VERSION").to_string())
        );

        assert_eq!(session.components.len(), 1);
        let component = &session.components[0];
        assert_eq!(component.image, "Pad \"Big\" (1)");
        assert_eq!(component.places.len(), 2);
        let first = &component.places[0];
        assert_eq!(first.reference, "U 1 (a) \"q\" \\x");
        assert_eq!(first.x, 12_345.0);
        assert_eq!(first.y, -6_789.0);
        assert!(!first.front);
        assert!((first.rotation - 90.5).abs() < 1e-9);
        assert!(first.fixed);
        let second = &component.places[1];
        assert_eq!(second.reference, "U2");
        assert_eq!(second.x, 54_321.0);
        assert_eq!(second.y, 12_345.0);
        assert!(second.front);
        assert!(!second.fixed);

        let scale = SesScale::new(board.resolution, &board);
        assert_eq!(session.padstacks.len(), board.vias.len());
        for (parsed, expected) in session.padstacks.iter().zip(&board.vias) {
            assert_eq!(parsed.name, expected.name);
            let parsed_shapes: Vec<(String, Shape)> = parsed
                .shapes
                .iter()
                .map(|shape| (shape.layer.clone(), scale.shape(&shape.shape)))
                .collect();
            let expected_shapes: Vec<(String, Shape)> = expected
                .shapes
                .iter()
                .map(|(layer, shape)| (board.layers[*layer].name.clone(), shape.clone()))
                .collect();
            assert_eq!(parsed_shapes, expected_shapes);
        }

        assert_eq!(session.nets.len(), 2);
        assert_eq!(session.nets[0].name, "SIG \"A\" (1)");
        assert_eq!(session.nets[0].wires.len(), 2);
        assert!(session.nets[0].wires[0].protected);
        assert!(!session.nets[0].wires[1].protected);
        assert_eq!(
            scale.point(session.nets[0].wires[0].points[0]),
            Point::new(1_000, 1_000)
        );
        assert_eq!(
            scale.point(session.nets[0].wires[1].points[1]),
            Point::new(12_000, 12_000)
        );
        assert_eq!(scale.length(session.nets[0].wires[1].width), 250);
        assert_eq!(session.nets[0].vias.len(), 2);
        assert!(session.nets[0].vias[0].protected);
        assert!(!session.nets[0].vias[1].protected);
        assert_eq!(
            scale.point(session.nets[0].vias[1].center),
            Point::new(15_000, 15_000)
        );
        assert_eq!(session.nets[1].name, "GND\\B");
        assert_eq!(session.nets[1].wires.len(), 1);
        assert!(!session.nets[1].wires[0].protected);
        assert_eq!(session.nets[1].vias.len(), 1);
        assert_eq!(session.nets[1].vias[0].padstack, "Via Path");
        assert!(!session.nets[1].vias[0].protected);
        assert_eq!(session.wire_count(), 3);
        assert_eq!(session.via_count(), 3);
    }

    #[test]
    fn round_trips_non_ascii_quoted_and_unquoted_names() {
        let mut board = rich_board();
        let image = "logo-beehive:logo-beehive-7_2х6_7mm";
        assert!(
            image
                .as_bytes()
                .windows(2)
                .any(|pair| pair == [0xD1u8, 0x85].as_slice()),
            "fixture must carry the raw UTF-8 bytes"
        );
        board.components[0].image = image.to_string();
        board.components[0].places[0].reference = "G*** х".to_string();
        board.components[0].places[1].reference = "REF**_5".to_string();
        board.components.push(ComponentPlacement {
            image: "logo beehive 13_2х12_3mm".to_string(),
            places: vec![Place {
                reference: "G2".to_string(),
                x: 1_000,
                y: 2_000,
                front: true,
                rotation: 0.0,
                fixed: false,
            }],
        });
        let text = write_ses(&board, &[], &[], "non-ascii");
        // A name without whitespace is written as an atom; the spaced one is
        // quoted, and both must survive parsing as the original UTF-8 text.
        assert!(text.contains("(component logo-beehive:logo-beehive-7_2х6_7mm\n"));
        assert!(text.contains("(component \"logo beehive 13_2х12_3mm\"\n"));
        assert!(text.contains("(place \"G*** х\" "));
        assert!(!text.contains('Ã'));
        assert!(!text.contains('Â'));
        let session = parse_ses(&text).unwrap_or_else(|error| panic!("parse: {error}\n{text}"));
        assert_eq!(session.components.len(), 2);
        assert_eq!(session.components[0].image, image);
        assert_eq!(session.components[0].places[0].reference, "G*** х");
        assert_eq!(session.components[0].places[1].reference, "REF**_5");
        assert_eq!(session.components[1].image, "logo beehive 13_2х12_3mm");
        assert_eq!(session.components[1].places[0].reference, "G2");
    }

    #[test]
    fn scales_foreign_resolutions_physically() {
        let board = rich_board();
        let identity = SesScale::new(board.resolution, &board);
        assert!((identity.factor() - 1.0).abs() < 1e-12);
        assert_eq!(
            identity.point(SesPoint::new(12_345.0, -6_789.0)),
            Point::new(12_345, -6_789)
        );
        // One mil at 1000 units/mil is 25.4 um; the board stores 10 units per um.
        let foreign = SesScale::new(
            Resolution {
                unit: Unit::Mil,
                value: 1000,
            },
            &board,
        );
        assert!((foreign.factor() - 0.254).abs() < 1e-12);
        assert_eq!(foreign.length(1000.0), 254);
        assert_eq!(
            foreign.point(SesPoint::new(1000.0, -2000.0)),
            Point::new(254, -508)
        );
    }

    #[test]
    fn rejects_malformed_or_incomplete_sessions() {
        assert!(parse_ses("(pcb x)").is_err());
        assert!(parse_ses("(session x)").is_err());
        assert!(parse_ses("(session x (placement (resolution um 10)))").is_err());
        assert!(
            parse_ses("(session x (routes (network_out (net A (wire (path F.Cu 20 0 0))))))")
                .is_err()
        );
        assert!(
            parse_ses("(session x (routes (network_out (net A (wire (type protect))))))").is_err()
        );
    }

    #[test]
    fn accepts_empty_nets_and_missing_optional_scopes() {
        let text = "(session x (base_design b) (placement (resolution um 10)) (routes (resolution um 10) (network_out (net EMPTY))))";
        let session = parse_ses(text).unwrap_or_else(|error| panic!("parse: {error}"));
        assert_eq!(session.name, "x");
        assert_eq!(session.base_design.as_deref(), Some("b"));
        assert_eq!(
            session.placement_resolution.map(|value| value.value),
            Some(10)
        );
        assert_eq!(session.routes_resolution.map(|value| value.value), Some(10));
        assert_eq!(session.nets.len(), 1);
        assert_eq!(session.nets[0].name, "EMPTY");
        assert_eq!(session.wire_count(), 0);
        assert_eq!(session.via_count(), 0);
    }
}
