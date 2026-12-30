//! Board, net, rule and copper model produced by the DSN reader.

use std::collections::{BTreeMap, HashMap};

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
    /// True for a single-layer SMD pad, false for a through-hole pin.
    pub is_smd: bool,
    /// Absolute copper shape.
    pub shape: Shape,
}

/// One side of a clearance query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClearanceItem {
    /// A trace belonging to a net class index.
    Trace(usize),
    /// A single-layer SMD pad.
    Smd,
    /// A through-hole pin pad.
    Pin,
    /// A via.
    Via,
    /// A copper area or keepout.
    Area,
    /// The board boundary.
    Boundary,
}

/// A pairwise clearance matrix over named clearance classes.
#[derive(Debug, Clone, Default)]
pub struct ClearanceMatrix {
    names: Vec<String>,
    index: HashMap<String, usize>,
    values: Vec<i64>,
    bases: Vec<i64>,
    default_value: i64,
    class_typed: BTreeMap<(String, String, String), i64>,
}

impl ClearanceMatrix {
    /// Creates an empty matrix with a fallback clearance.
    #[must_use]
    pub fn new(default_value: i64) -> Self {
        Self {
            default_value,
            ..Self::default()
        }
    }

    /// Returns true when no clearance class has been registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// Registers a clearance class name and returns its index.
    pub fn ensure_class(&mut self, name: &str) -> usize {
        if let Some(&id) = self.index.get(name) {
            return id;
        }
        let id = self.names.len();
        self.names.push(name.to_string());
        self.index.insert(name.to_string(), id);
        let size = self.names.len();
        let old_size = size - 1;
        let mut values = vec![0_i64; size * size];
        for row in 0..old_size {
            for column in 0..old_size {
                values[row * size + column] = self.values[row * old_size + column];
            }
        }
        self.values = values;
        self.bases.push(0);
        id
    }

    /// Returns the index of a clearance class name.
    #[must_use]
    pub fn id(&self, name: &str) -> Option<usize> {
        self.index.get(name).copied()
    }

    /// Sets the base clearance of a class (used for fallback resolution).
    pub fn set_base(&mut self, class: usize, value: i64) {
        if let Some(slot) = self.bases.get_mut(class) {
            *slot = value;
        }
    }

    /// Sets a symmetric matrix entry.
    pub fn set(&mut self, first: usize, second: usize, value: i64) {
        let size = self.names.len();
        if first >= size || second >= size {
            return;
        }
        self.values[first * size + second] = value;
        self.values[second * size + first] = value;
    }

    /// Sets a symmetric entry by class name, creating missing classes.
    pub fn set_by_name(&mut self, first: &str, second: &str, value: i64) {
        let first_id = self.ensure_class(first);
        let second_id = self.ensure_class(second);
        self.set(first_id, second_id, value);
    }

    /// Stores a typed clearance rule scoped to one net class.
    ///
    /// Class-local typed rules are resolved by
    /// [`Board::pad_pair_clearance`] for same-class pad pairs; they do not
    /// widen or narrow cross-class pairs.
    pub fn set_class_typed(&mut self, class: &str, first: &str, second: &str, value: i64) {
        let (first, second) = ordered_clearance_names(first, second);
        self.class_typed.insert(
            (class.to_string(), first.to_string(), second.to_string()),
            value,
        );
    }

    /// Returns an explicit typed rule scoped to one net class, if present.
    #[must_use]
    pub fn class_typed_value(&self, class: &str, first: &str, second: &str) -> Option<i64> {
        let (first, second) = ordered_clearance_names(first, second);
        let key = (class.to_string(), first.to_string(), second.to_string());
        self.class_typed.get(&key).copied()
    }

    /// Raises every class-local typed rule for one class to at least `value`.
    pub fn raise_class_typed(&mut self, class: &str, value: i64) {
        for ((entry_class, _, _), entry) in &mut self.class_typed {
            if entry_class == class {
                *entry = (*entry).max(value);
            }
        }
    }

    /// Resolves the clearance between two classes.
    #[must_use]
    pub fn value(&self, first: usize, second: usize) -> i64 {
        let size = self.names.len();
        if first >= size || second >= size {
            return self.default_value;
        }
        let explicit = self.values[first * size + second];
        if explicit > 0 {
            return explicit;
        }
        let first_base = self.bases[first];
        let second_base = self.bases[second];
        if first_base > 0 && second_base > 0 {
            return first_base.max(second_base);
        }
        if first_base > 0 || second_base > 0 {
            let (net_class, item_class) = if first_base > 0 {
                (first, second)
            } else {
                (second, first)
            };
            let net_clearance = self.bases[net_class];
            let default_id = self.index.get("default").copied();
            let fallback = if default_id == Some(net_class) {
                self.default_value
            } else {
                default_id.map_or(self.default_value, |id| self.value(id, item_class))
            };
            return net_clearance.max(fallback);
        }
        self.default_value
    }

    /// Returns the largest value known to the matrix.
    #[must_use]
    pub fn max_value(&self) -> i64 {
        let mut maximum = self.default_value;
        for value in self.values.iter().chain(self.bases.iter()) {
            maximum = maximum.max(*value);
        }
        maximum
    }

    /// Raises every class base and explicit matrix entry to at least `value`.
    pub fn raise_all(&mut self, value: i64) {
        self.default_value = self.default_value.max(value);
        for base in &mut self.bases {
            if *base > 0 {
                *base = (*base).max(value);
            }
        }
        for entry in &mut self.values {
            if *entry > 0 {
                *entry = (*entry).max(value);
            }
        }
        for entry in self.class_typed.values_mut() {
            *entry = (*entry).max(value);
        }
    }

    /// Raises a symmetric named entry to at least `value`.
    pub fn raise_by_name(&mut self, first: &str, second: &str, value: i64) {
        let first_id = self.ensure_class(first);
        let second_id = self.ensure_class(second);
        let size = self.names.len();
        let current = self.value(first_id, second_id).max(value);
        self.values[first_id * size + second_id] = current;
        self.values[second_id * size + first_id] = current;
    }
}

fn ordered_clearance_names<'a>(first: &'a str, second: &'a str) -> (&'a str, &'a str) {
    if first <= second {
        (first, second)
    } else {
        (second, first)
    }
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
    /// True when the DSN class declared its own clearance rule.
    pub explicit_clearance: bool,
    /// Via definition selected by `(circuit (use_via ...))`, if any.
    pub use_via: Option<usize>,
    /// Via drill diameter from supplemental `KiCad` project settings, if any.
    pub via_drill: Option<i64>,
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
    /// Drill diameter when the input carried it; DSN padstacks usually do not.
    pub drill: Option<i64>,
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
    /// Structure name from the DSN (`(keepout <name> ...)`), when present.
    pub name: String,
    /// Layers blocked by the keepout.
    pub layers: Vec<usize>,
    /// Area shape.
    pub shape: Shape,
}

/// Result of applying a fixed-copper net map to a parsed design.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FixedCopperSummary {
    /// Number of mapping entries requested.
    pub mapping_entries: usize,
    /// Width-bearing keepout paths converted to protected traces.
    pub converted_keepout_paths: usize,
    /// Named net-less wires assigned to a mapped net.
    pub converted_wires: usize,
    /// Named net-less vias assigned to a mapped net.
    pub converted_vias: usize,
    /// Converted copper-item counts keyed by target net name.
    pub converted_by_net: BTreeMap<String, usize>,
    /// Mapping keys that matched no structure item.
    pub unknown_keys: Vec<String>,
    /// Mapping keys that matched items that could not be converted.
    pub unconverted_keys: Vec<String>,
    /// Mapping keys that matched more than one structure item.
    pub multiple_matches: Vec<String>,
    /// Width-bearing keepout paths left after conversion.
    pub remaining_width_keepout_paths: usize,
}

impl FixedCopperSummary {
    /// Returns the number of copper items converted from keepouts, wires and vias.
    #[must_use]
    pub const fn total_converted(&self) -> usize {
        self.converted_keepout_paths + self.converted_wires + self.converted_vias
    }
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
    /// True when the DSN marked the copper as protected.
    pub protected: bool,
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
    /// True when the DSN marked the via as protected.
    pub protected: bool,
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
    /// True when the placement is locked at its position.
    pub fixed: bool,
}

/// A library image and its placements, retained for SES output.
#[derive(Debug, Clone, PartialEq)]
pub struct ComponentPlacement {
    /// Library image name.
    pub image: String,
    /// Component placements using this image.
    pub places: Vec<Place>,
}

/// Non-fatal input or execution deviation reported to MCP clients.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// Stable machine-readable code.
    pub code: String,
    /// Severity such as `warning` or `info`.
    pub severity: String,
    /// Human-readable explanation.
    pub message: String,
}

impl Diagnostic {
    /// Creates a warning diagnostic.
    #[must_use]
    pub fn warning(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            severity: "warning".to_string(),
            message: message.into(),
        }
    }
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
    /// Pairwise clearance matrix over net and item clearance classes.
    pub clearance_matrix: ClearanceMatrix,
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
    /// Per-pin clearance floors imported from supplemental `KiCad` boards.
    /// Footprint and pad local clearances are stored by component pin and
    /// applied to every layer of a through-hole pin.
    pub pad_local_clearances: HashMap<PinKey, i64>,
    /// Component placements for SES output.
    pub components: Vec<ComponentPlacement>,
    /// Default trace width.
    pub default_width: i64,
    /// Default clearance.
    pub default_clearance: i64,
}

impl Board {
    /// Returns the clearance between two net classes.
    #[must_use]
    pub fn clearance(&self, first: usize, second: usize) -> i64 {
        self.clearance_between(ClearanceItem::Trace(first), ClearanceItem::Trace(second))
    }

    /// Returns the clearance between two clearance items.
    #[must_use]
    pub fn clearance_between(&self, first: ClearanceItem, second: ClearanceItem) -> i64 {
        if self.clearance_matrix.is_empty() {
            let first_clearance = self.fallback_clearance(first);
            let second_clearance = self.fallback_clearance(second);
            return first_clearance.max(second_clearance);
        }
        let first_id = self.clearance_item_id(first);
        let second_id = self.clearance_item_id(second);
        self.clearance_matrix.value(first_id, second_id)
    }

    fn fallback_clearance(&self, item: ClearanceItem) -> i64 {
        match item {
            ClearanceItem::Trace(class) => self
                .classes
                .get(class)
                .map_or(self.default_clearance, |entry| entry.clearance),
            _ => self.default_clearance,
        }
    }

    fn clearance_item_id(&self, item: ClearanceItem) -> usize {
        let name = match item {
            ClearanceItem::Trace(class) => self.trace_class_name(class),
            ClearanceItem::Smd => "smd",
            ClearanceItem::Pin => "pin",
            ClearanceItem::Via => "via",
            ClearanceItem::Area => "area",
            ClearanceItem::Boundary => "boundary",
        };
        self.clearance_matrix
            .id(name)
            .or_else(|| self.clearance_matrix.id("default"))
            .unwrap_or(0)
    }

    /// Returns the clearance class name of a net class's traces.
    #[must_use]
    pub fn trace_class_name(&self, class: usize) -> &str {
        match self.classes.get(class) {
            Some(entry) if self.class_uses_own_clearance(class) => entry.name.as_str(),
            _ => "default",
        }
    }

    /// Returns the clearance item class of a pad.
    #[must_use]
    pub fn pad_clearance_item(&self, pad: &Pad) -> ClearanceItem {
        if let Some(net) = pad.net.and_then(|index| self.nets.get(index))
            && self.class_uses_own_clearance(net.class)
        {
            return ClearanceItem::Trace(net.class);
        }
        if pad.is_smd {
            ClearanceItem::Smd
        } else {
            ClearanceItem::Pin
        }
    }

    /// Returns the modeled clearance between two pads.
    ///
    /// A DSN class-local typed rule such as `(clearance 0.2 (type smd_smd))`
    /// applies to same-class pads of the matching type and takes precedence
    /// over the class's untyped clearance. Different classes keep the
    /// class-to-class clearance (the larger class clearance when no
    /// `class_class` rule exists), matching the class-local typed-rule
    /// semantics used by Freerouting.
    #[must_use]
    pub fn pad_pair_clearance(&self, first: &Pad, second: &Pad) -> i64 {
        let first_class = first
            .net
            .and_then(|index| self.nets.get(index))
            .map(|net| net.class);
        let second_class = second
            .net
            .and_then(|index| self.nets.get(index))
            .map(|net| net.class);
        if first_class == second_class
            && let Some(class) = first_class.and_then(|index| self.classes.get(index))
        {
            let (first_type, second_type) = pad_type_pair(first, second);
            if let Some(value) =
                self.clearance_matrix
                    .class_typed_value(&class.name, first_type, second_type)
            {
                return value;
            }
        }
        self.clearance_between(
            self.pad_clearance_item(first),
            self.pad_clearance_item(second),
        )
    }

    /// Returns the local clearance floor for a pad's component pin, or zero
    /// when no footprint or pad override was imported.
    #[must_use]
    pub fn pad_local_clearance(&self, pad: &Pad) -> i64 {
        self.pad_local_clearances
            .get(&pad.pin)
            .copied()
            .unwrap_or(0)
    }

    /// Returns the clearance item class of a via in a net class.
    #[must_use]
    pub fn via_clearance_for_class(&self, class: usize) -> ClearanceItem {
        if self.class_uses_own_clearance(class) {
            ClearanceItem::Trace(class)
        } else {
            ClearanceItem::Via
        }
    }

    /// Returns the clearance item class of a via on a net.
    #[must_use]
    pub fn via_clearance_item(&self, net: usize) -> ClearanceItem {
        let class = self.nets.get(net).map_or(0, |entry| entry.class);
        self.via_clearance_for_class(class)
    }

    /// Returns the clearance item class of a copper area in a net class.
    #[must_use]
    pub fn area_clearance_for_class(&self, class: usize) -> ClearanceItem {
        if self.class_uses_own_clearance(class) {
            ClearanceItem::Trace(class)
        } else {
            ClearanceItem::Area
        }
    }

    /// Returns the clearance item class of a plane.
    #[must_use]
    pub fn plane_clearance_item(&self, plane: &Plane) -> ClearanceItem {
        let class = self.nets.get(plane.net).map_or(0, |entry| entry.class);
        self.area_clearance_for_class(class)
    }

    /// Returns true when a non-default net class owns its clearance class.
    #[must_use]
    pub fn class_uses_own_clearance(&self, class: usize) -> bool {
        class != 0
            && self
                .classes
                .get(class)
                .is_some_and(|entry| entry.explicit_clearance)
    }

    /// Finds a net class by name, mapping `KiCad`'s default name to index 0.
    #[must_use]
    pub fn net_class_index(&self, name: &str) -> Option<usize> {
        if name.eq_ignore_ascii_case("default") || name.eq_ignore_ascii_case("kicad_default") {
            return Some(0);
        }
        self.classes
            .iter()
            .position(|class| class.name == name)
            .or_else(|| {
                self.classes
                    .iter()
                    .position(|class| class.name.eq_ignore_ascii_case(name))
            })
    }

    /// Raises the global clearance on the board and clearances of all classes.
    pub fn raise_global_clearance(&mut self, value: i64) {
        self.default_clearance = self.default_clearance.max(value);
        for class in &mut self.classes {
            class.clearance = class.clearance.max(value);
        }
        self.clearance_matrix.raise_all(value);
    }

    /// Raises the clearance between two net classes.
    pub fn raise_clearance(&mut self, first: usize, second: usize, value: i64) {
        let first_name = self.trace_class_name(first).to_string();
        let second_name = self.trace_class_name(second).to_string();
        self.clearance_matrix.raise_class_typed(&first_name, value);
        self.clearance_matrix.raise_class_typed(&second_name, value);
        self.clearance_matrix
            .raise_by_name(&first_name, &second_name, value);
        let item_classes = ["smd", "pin", "via", "area", "boundary"];
        for item in item_classes {
            self.clearance_matrix
                .raise_by_name(&first_name, item, value);
            self.clearance_matrix
                .raise_by_name(&second_name, item, value);
        }
        if first == 0 || second == 0 || !self.class_uses_own_clearance(first) {
            for first_item in item_classes {
                for second_item in item_classes {
                    self.clearance_matrix
                        .raise_by_name(first_item, second_item, value);
                }
            }
        }
        if let Some(class) = self.classes.get_mut(first) {
            class.clearance = class.clearance.max(value);
        }
        if let Some(class) = self.classes.get_mut(second) {
            class.clearance = class.clearance.max(value);
        }
    }

    /// Returns the clearance between a trace class and another clearance item.
    #[must_use]
    pub fn clearance_to_item(&self, class: usize, second: ClearanceItem) -> i64 {
        self.clearance_between(ClearanceItem::Trace(class), second)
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

const fn pad_type_pair(first: &Pad, second: &Pad) -> (&'static str, &'static str) {
    match (first.is_smd, second.is_smd) {
        (true, true) => ("smd", "smd"),
        (false, false) => ("pin", "pin"),
        (true, false) => ("smd", "pin"),
        (false, true) => ("pin", "smd"),
    }
}
