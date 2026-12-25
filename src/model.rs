//! Board, net, rule and copper model produced by the DSN reader.

use std::collections::HashMap;

use crate::geom::{Point, Shape};

/// User units supported by Specctra files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    /// Thousandths of an inch.
    Mil,
    /// Inches.
    Inch,
    /// Millimetres.
    Mm,
    /// Micrometres.
    Um,
}

impl Unit {
    /// Parses a DSN unit name.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.to_ascii_lowercase().as_str() {
            "mil" => Some(Self::Mil),
            "inch" => Some(Self::Inch),
            "mm" => Some(Self::Mm),
            "um" => Some(Self::Um),
            _ => None,
        }
    }

    /// Returns the lowercase DSN spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mil => "mil",
            Self::Inch => "inch",
            Self::Mm => "mm",
            Self::Um => "um",
        }
    }

    /// Returns how many micrometres one user unit contains.
    #[must_use]
    pub const fn micrometers(self) -> f64 {
        match self {
            Self::Mil => 25.4,
            Self::Inch => 25_400.0,
            Self::Mm => 1_000.0,
            Self::Um => 1.0,
        }
    }
}

/// The `(resolution <unit> <value>)` declaration of a DSN file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resolution {
    /// User unit of the file.
    pub unit: Unit,
    /// Board units per user unit.
    pub value: u32,
}

impl Resolution {
    /// Returns the number of board units per micrometre.
    #[must_use]
    pub fn units_per_micrometer(self) -> f64 {
        f64::from(self.value) / self.unit.micrometers()
    }
}

/// A board layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layer {
    /// Layer name, for example `F.Cu`.
    pub name: String,
    /// True when the layer may carry routed traces.
    pub signal: bool,
}

/// Identifies one component pin across placements.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PinKey {
    /// Component reference, for example `U1`.
    pub component: String,
    /// Pin number or name, for example `1`.
    pub pin: String,
}

/// A placed pad of one component pin on one layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pad {
    /// Net index, or `None` for an unconnected pad.
    pub net: Option<usize>,
    /// Component pin this pad belongs to.
    pub pin: PinKey,
    /// Board layer index.
    pub layer: usize,
    /// Absolute copper shape.
    pub shape: Shape,
}

/// A net and its pins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Net {
    /// Net name.
    pub name: String,
    /// Net class index.
    pub class: usize,
    /// Pins of the net.
    pub pins: Vec<PinKey>,
    /// Explicit `fromto` pin pairs, when present.
    pub fromto: Vec<(PinKey, PinKey)>,
}

/// A Specctra net class.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetClass {
    /// Class name.
    pub name: String,
    /// Trace width in board units.
    pub width: i64,
    /// Minimum clearance in board units.
    pub clearance: i64,
    /// Nets assigned to this class.
    pub nets: Vec<usize>,
}

/// A via padstack definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViaDef {
    /// Padstack name.
    pub name: String,
    /// Per-layer copper shapes.
    pub shapes: Vec<(usize, Shape)>,
    /// Largest via radius, used by the router.
    pub radius: i64,
}

impl ViaDef {
    /// Returns true when this via reaches both layers.
    #[must_use]
    pub fn spans(&self, first: usize, second: usize) -> bool {
        self.shapes.iter().any(|(layer, _)| *layer == first)
            && self.shapes.iter().any(|(layer, _)| *layer == second)
    }
}

/// A keepout area on one or more layers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keepout {
    /// Layers blocked by the keepout.
    pub layers: Vec<usize>,
    /// Area shape.
    pub shape: Shape,
}

/// A copper plane declared by a `(plane ...)` scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plane {
    /// Net index.
    pub net: usize,
    /// Board layer index.
    pub layer: usize,
    /// Plane outline.
    pub shape: Shape,
}

/// An existing or routed trace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trace {
    /// Net index.
    pub net: usize,
    /// Board layer index.
    pub layer: usize,
    /// Trace width in board units.
    pub width: i64,
    /// Centerline points.
    pub points: Vec<Point>,
}

/// An existing or routed via.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Via {
    /// Net index.
    pub net: usize,
    /// Via definition index.
    pub def: usize,
    /// Via center.
    pub center: Point,
}

/// One `(place ...)` entry of a component.
#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    /// Component reference.
    pub reference: String,
    /// X coordinate in board units.
    pub x: i64,
    /// Y coordinate in board units.
    pub y: i64,
    /// True when placed on the front side.
    pub front: bool,
    /// Rotation in degrees.
    pub rotation: f64,
}

/// A library image and its placements, retained for SES output.
#[derive(Debug, Clone, PartialEq)]
pub struct ComponentPlacement {
    /// Library image name.
    pub image: String,
    /// Component placements using this image.
    pub places: Vec<Place>,
}

/// The complete board model.
#[derive(Debug, Clone)]
pub struct Board {
    /// Design name.
    pub name: String,
    /// Coordinate resolution.
    pub resolution: Resolution,
    /// Board layers.
    pub layers: Vec<Layer>,
    /// Board outline loops (outer boundary plus any holes).
    pub outlines: Vec<Vec<Point>>,
    /// Placed pads.
    pub pads: Vec<Pad>,
    /// Nets.
    pub nets: Vec<Net>,
    /// Net classes.
    pub classes: Vec<NetClass>,
    /// Via definitions.
    pub vias: Vec<ViaDef>,
    /// Keepout areas.
    pub keepouts: Vec<Keepout>,
    /// Copper planes.
    pub planes: Vec<Plane>,
    /// Existing traces.
    pub traces: Vec<Trace>,
    /// Existing vias.
    pub placed_vias: Vec<Via>,
    /// Component placements for SES output.
    pub components: Vec<ComponentPlacement>,
    /// Default trace width.
    pub default_width: i64,
    /// Default clearance.
    pub default_clearance: i64,
}

impl Board {
    /// Returns the clearance between two net classes.
    ///
    /// Like `KiCad` and `Freerouting`, the larger of the two class clearances
    /// applies to a pair of classes.
    #[must_use]
    pub fn clearance(&self, first: usize, second: usize) -> i64 {
        let first_clearance = self
            .classes
            .get(first)
            .map_or(self.default_clearance, |class| class.clearance);
        let second_clearance = self
            .classes
            .get(second)
            .map_or(self.default_clearance, |class| class.clearance);
        first_clearance.max(second_clearance)
    }

    /// Returns the trace width of a net class.
    #[must_use]
    pub fn class_width(&self, class: usize) -> i64 {
        self.classes
            .get(class)
            .map_or(self.default_width, |entry| entry.width)
    }

    /// Builds a pin-to-pad index.
    #[must_use]
    pub fn pin_pads(&self) -> HashMap<PinKey, Vec<usize>> {
        let mut result: HashMap<PinKey, Vec<usize>> = HashMap::new();
        for (index, pad) in self.pads.iter().enumerate() {
            result.entry(pad.pin.clone()).or_default().push(index);
        }
        result
    }

    /// Returns the via definitions that reach both layers.
    #[must_use]
    pub fn vias_between(&self, first: usize, second: usize) -> Vec<usize> {
        self.vias
            .iter()
            .enumerate()
            .filter_map(|(index, via)| via.spans(first, second).then_some(index))
            .collect()
    }
}
