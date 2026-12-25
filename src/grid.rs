//! Routing grid and clearance-aware obstacle maps.
//!
//! One map is built per net class because the obstacle inflation depends on
//! the trace width and on the pairwise clearance of the two classes. Cells
//! store `0` for free space, `1 + net` for copper of a known net and
//! `HARD_BLOCK` for board edges, keepouts and unconnected copper.

use crate::geom::{BBox, Point, Shape, polygon_edges};
use crate::model::{Board, ClearanceItem, Trace, Via};

/// Marker for a cell that no net may enter.
pub const HARD_BLOCK: u32 = u32::MAX;
/// Marker for a board-edge clearance cell that a pad may override.
pub const EDGE_BLOCK: u32 = u32::MAX - 1;

const MAX_CELLS_PER_LAYER: usize = 4_000_000;
const DEFAULT_PITCH_MICROMETERS: f64 = 100.0;

/// Options that influence grid construction.
#[derive(Debug, Clone, Copy)]
pub struct MapOptions {
    /// Explicit grid pitch in board units, or `None` for the default.
    pub pitch: Option<i64>,
    /// Copper-to-board-edge clearance in board units.
    pub copper_to_edge: i64,
    /// Treat planes as obstacles for foreign nets.
    pub plane_as_obstacle: bool,
}

/// A regular grid covering the board.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Grid {
    /// Lower-left corner of cell `(0, 0)`.
    pub origin: Point,
    /// Cell size in board units.
    pub pitch: i64,
    /// Number of columns.
    pub width: usize,
    /// Number of rows.
    pub height: usize,
}

impl Grid {
    /// Returns the number of cells on one layer.
    #[must_use]
    pub const fn cells(&self) -> usize {
        self.width.saturating_mul(self.height)
    }

    /// Maps a board point to a cell index.
    #[must_use]
    pub fn cell_of(&self, point: Point) -> Option<usize> {
        let dx = point.x - self.origin.x;
        let dy = point.y - self.origin.y;
        if dx < 0 || dy < 0 {
            return None;
        }
        let x = usize::try_from(dx / self.pitch).ok()?;
        let y = usize::try_from(dy / self.pitch).ok()?;
        if x >= self.width || y >= self.height {
            return None;
        }
        Some(y * self.width + x)
    }

    /// Returns the center of a cell.
    #[must_use]
    pub fn center(&self, cell: usize) -> Point {
        let x = cell % self.width;
        let y = cell / self.width;
        let x = i64::try_from(x).unwrap_or(0);
        let y = i64::try_from(y).unwrap_or(0);
        Point::new(
            self.origin.x + x * self.pitch + self.pitch / 2,
            self.origin.y + y * self.pitch + self.pitch / 2,
        )
    }

    /// Returns the `(x, y)` cell coordinates of a cell index.
    #[must_use]
    pub const fn cell_xy(&self, cell: usize) -> (usize, usize) {
        (cell % self.width, cell / self.width)
    }

    /// Returns the inclusive cell range intersecting a bounding box.
    /// Returns the inclusive cell range intersecting a bounding box.
    pub fn bbox_cells(&self, bbox: BBox) -> Option<(usize, usize, usize, usize)> {
        let left = (bbox.min.x - self.origin.x).div_euclid(self.pitch);
        let top = (bbox.min.y - self.origin.y).div_euclid(self.pitch);
        let right = (bbox.max.x - self.origin.x).div_euclid(self.pitch);
        let bottom = (bbox.max.y - self.origin.y).div_euclid(self.pitch);
        let width = i64::try_from(self.width).unwrap_or(i64::MAX);
        let height = i64::try_from(self.height).unwrap_or(i64::MAX);
        if right < 0 || bottom < 0 || left >= width || top >= height {
            return None;
        }
        Some((
            clamp_cell(left, self.width),
            clamp_cell(right, self.width),
            clamp_cell(top, self.height),
            clamp_cell(bottom, self.height),
        ))
    }
}

fn clamp_cell(value: i64, limit: usize) -> usize {
    let last = limit.saturating_sub(1);
    usize::try_from(value.max(0)).map_or(last, |value| value.min(last))
}

/// Clears a rectangle of cells around the board outline.
struct GridBuilder;

impl GridBuilder {
    fn build(board: &Board, options: &MapOptions) -> Grid {
        let bbox = board_bbox(board);
        let mut pitch = options.pitch.unwrap_or_else(|| default_pitch(board)).max(1);
        loop {
            let grid = grid_from_bbox(bbox, pitch);
            let cells = grid.width.saturating_mul(grid.height);
            if cells <= MAX_CELLS_PER_LAYER {
                return grid;
            }
            let factor = (f64_from_usize(cells) / f64_from_usize(MAX_CELLS_PER_LAYER))
                .sqrt()
                .ceil()
                .max(2.0);
            let next = round_to_i64(f64_from_i64(pitch) * factor).max(pitch + 1);
            pitch = next;
        }
    }
}

fn grid_from_bbox(bbox: BBox, pitch: i64) -> Grid {
    let margin = pitch * 2;
    let origin = Point::new(bbox.min.x - margin, bbox.min.y - margin);
    let width = span_cells(bbox.max.x - origin.x, pitch);
    let height = span_cells(bbox.max.y - origin.y, pitch);
    Grid {
        origin,
        pitch,
        width,
        height,
    }
}

fn span_cells(span: i64, pitch: i64) -> usize {
    if span <= 0 {
        return 1;
    }
    usize::try_from(span.div_euclid(pitch) + 1).unwrap_or(1)
}

fn default_pitch(board: &Board) -> i64 {
    let units_per_micrometer = board.resolution.units_per_micrometer();
    let minimum_clearance = board
        .classes
        .iter()
        .map(|class| class.clearance)
        .chain(std::iter::once(board.default_clearance))
        .filter(|clearance| *clearance > 0)
        .min();
    let pitch_micrometers = minimum_clearance.map_or(DEFAULT_PITCH_MICROMETERS, |clearance| {
        (f64_from_i64(clearance) / units_per_micrometer / 4.0).clamp(25.0, 100.0)
    });
    round_to_i64(pitch_micrometers * units_per_micrometer).max(1)
}

fn board_bbox(board: &Board) -> BBox {
    let mut bbox: Option<BBox> = None;
    for outline in &board.outlines {
        for point in outline {
            extend(&mut bbox, BBox::new(*point, *point));
        }
    }
    for pad in &board.pads {
        extend(&mut bbox, pad.shape.bbox());
    }
    for keepout in &board.keepouts {
        extend(&mut bbox, keepout.shape.bbox());
    }
    for plane in &board.planes {
        extend(&mut bbox, plane.shape.bbox());
    }
    for trace in &board.traces {
        for point in &trace.points {
            extend(
                &mut bbox,
                BBox::new(*point, *point).expanded(trace.width / 2),
            );
        }
    }
    for via in &board.placed_vias {
        if let Some(definition) = board.vias.get(via.def) {
            extend(
                &mut bbox,
                BBox::new(via.center, via.center).expanded(definition.radius),
            );
        }
    }
    bbox.unwrap_or_else(|| BBox::new(Point::new(0, 0), Point::new(1, 1)))
}

fn extend(target: &mut Option<BBox>, value: BBox) {
    *target = Some(match target {
        Some(current) => current.union(value),
        None => value,
    });
}

/// One clearance-aware obstacle map.
#[derive(Debug, Clone)]
pub struct ObstacleMap {
    /// Grid geometry.
    pub grid: Grid,
    /// Trace-center obstacle map, indexed by `layer * cells + cell`.
    pub blocked: Vec<u32>,
    /// Via-center obstacle map, indexed the same way.
    pub via_blocked: Vec<u32>,
}

impl ObstacleMap {
    fn new(grid: Grid, layers: usize) -> Self {
        let size = grid.cells().saturating_mul(layers);
        Self {
            grid,
            blocked: vec![0; size],
            via_blocked: vec![0; size],
        }
    }

    /// Returns the raw trace-map value of a cell.
    #[must_use]
    pub fn value(&self, layer: usize, cell: usize) -> u32 {
        let index = layer.saturating_mul(self.grid.cells()).saturating_add(cell);
        self.blocked.get(index).copied().unwrap_or(HARD_BLOCK)
    }

    /// Returns true when a trace of `net` may use the cell.
    #[must_use]
    pub fn trace_passable(&self, layer: usize, cell: usize, net: usize) -> bool {
        let value = self.value(layer, cell);
        value == 0 || value == net_value(net)
    }

    /// Returns true when a via of `net` may be centered in the cell.
    #[must_use]
    pub fn via_passable(&self, layer: usize, cell: usize, net: usize) -> bool {
        let index = layer.saturating_mul(self.grid.cells()).saturating_add(cell);
        let value = self.via_blocked.get(index).copied().unwrap_or(HARD_BLOCK);
        value == 0 || value == net_value(net)
    }

    fn mark_trace(&mut self, layer: usize, shape: &Shape, inflate: i64, value: u32, force: bool) {
        // A trace segment connects two cell centers. The midpoint of a
        // diagonal step can be half a cell closer to an obstacle than either
        // endpoint, so inflate by one pitch to stay conservative.
        let inflate = inflate.saturating_add(self.grid.pitch);
        mark_buffer(
            &mut self.blocked,
            &self.grid,
            layer,
            shape,
            inflate,
            value,
            force,
        );
    }

    fn mark_via(&mut self, layer: usize, shape: &Shape, inflate: i64, value: u32, force: bool) {
        mark_buffer(
            &mut self.via_blocked,
            &self.grid,
            layer,
            shape,
            inflate,
            value,
            force,
        );
    }

    fn mark_trace_preserve(&mut self, layer: usize, shape: &Shape, inflate: i64, value: u32) {
        let inflate = inflate.saturating_add(self.grid.pitch);
        mark_buffer_preserve(&mut self.blocked, &self.grid, layer, shape, inflate, value);
    }

    fn mark_via_preserve(&mut self, layer: usize, shape: &Shape, inflate: i64, value: u32) {
        mark_buffer_preserve(
            &mut self.via_blocked,
            &self.grid,
            layer,
            shape,
            inflate,
            value,
        );
    }
}

/// The obstacle maps for every net class.
#[derive(Debug, Clone)]
pub struct MapSet {
    /// Shared grid.
    pub grid: Grid,
    /// Maps indexed by net class.
    pub maps: Vec<ObstacleMap>,
    /// Largest via radius in the board.
    pub via_radius: i64,
}

impl MapSet {
    /// Returns the map for a net class, falling back to the default class.
    #[must_use]
    pub fn for_class(&self, class: usize) -> &ObstacleMap {
        let index = class.min(self.maps.len().saturating_sub(1));
        self.maps.get(index).unwrap_or(&self.maps[0])
    }

    /// Adds a routed trace to every class map.
    pub fn add_trace(&mut self, board: &Board, trace: &Trace) {
        let Some(net) = board.nets.get(trace.net) else {
            return;
        };
        let shape = Shape::Path {
            points: trace.points.clone(),
            radius: trace.width / 2,
        };
        for (class, map) in self.maps.iter_mut().enumerate() {
            let trace_clearance = board.clearance(class, net.class);
            let via_clearance = board.clearance_between(
                board.via_clearance_for_class(class),
                ClearanceItem::Trace(net.class),
            );
            let width = board.class_width(class);
            map.mark_trace(
                trace.layer,
                &shape,
                trace_clearance + width / 2,
                net_value(trace.net),
                false,
            );
            map.mark_via(
                trace.layer,
                &shape,
                via_clearance + self.via_radius,
                net_value(trace.net),
                false,
            );
        }
    }

    /// Adds a routed via to every class map.
    pub fn add_via(&mut self, board: &Board, via: &Via) {
        let Some(definition) = board.vias.get(via.def) else {
            return;
        };
        if board.nets.get(via.net).is_none() {
            return;
        }
        let shape = Shape::Circle {
            center: via.center,
            radius: definition.radius,
        };
        for (class, map) in self.maps.iter_mut().enumerate() {
            let obstacle_via = board.via_clearance_item(via.net);
            let trace_clearance = board.clearance_to_item(class, obstacle_via);
            let via_clearance =
                board.clearance_between(board.via_clearance_for_class(class), obstacle_via);
            let width = board.class_width(class);
            for (layer, _) in &definition.shapes {
                map.mark_trace(
                    *layer,
                    &shape,
                    trace_clearance + width / 2,
                    net_value(via.net),
                    false,
                );
                map.mark_via(
                    *layer,
                    &shape,
                    via_clearance + self.via_radius,
                    net_value(via.net),
                    false,
                );
            }
        }
    }

    /// Adds routed traces and vias to every class map.
    pub fn add_copper(&mut self, board: &Board, traces: &[Trace], vias: &[Via]) {
        for trace in traces {
            self.add_trace(board, trace);
        }
        for via in vias {
            self.add_via(board, via);
        }
    }
}

/// Builds the routing grid without rasterizing obstacles.
#[must_use]
pub fn build_grid(board: &Board, options: &MapOptions) -> Grid {
    GridBuilder::build(board, options)
}

/// Builds the obstacle maps for a board.
#[must_use]
pub fn build_mapset(board: &Board, options: &MapOptions) -> MapSet {
    let grid = GridBuilder::build(board, options);
    let layers = board.layers.len().max(1);
    let classes = board.classes.len().max(1);
    let inside = inside_mask(&grid, &board.outlines);
    let via_radius = board.vias.iter().map(|via| via.radius).max().unwrap_or(0);
    let mut maps = Vec::with_capacity(classes);
    for class in 0..classes {
        let mut map = ObstacleMap::new(grid, layers);
        initialize_outline(&mut map, &inside);
        add_outline_clearance(&mut map, board, class, options, via_radius);
        add_keepouts(&mut map, board, class, via_radius);
        add_pads(&mut map, board, class, via_radius);
        add_existing_copper(&mut map, board, class, via_radius);
        if options.plane_as_obstacle {
            add_planes(&mut map, board, class, via_radius);
        }
        maps.push(map);
    }
    MapSet {
        grid,
        maps,
        via_radius,
    }
}

fn initialize_outline(map: &mut ObstacleMap, inside: &[bool]) {
    let layers = map.blocked.len() / map.grid.cells().max(1);
    let cells = map.grid.cells();
    for layer in 0..layers {
        let base = layer * cells;
        for cell in 0..cells {
            let value = if inside.get(cell).copied().unwrap_or(false) {
                0
            } else {
                HARD_BLOCK
            };
            if let Some(slot) = map.blocked.get_mut(base + cell) {
                *slot = value;
            }
            if let Some(slot) = map.via_blocked.get_mut(base + cell) {
                *slot = value;
            }
        }
    }
}

fn inside_mask(grid: &Grid, outlines: &[Vec<Point>]) -> Vec<bool> {
    let mut inside = vec![false; grid.cells()];
    for row in 0..grid.height {
        let y = grid.origin.y + i64::try_from(row).unwrap_or(0) * grid.pitch + grid.pitch / 2;
        let mut crossings = Vec::new();
        for outline in outlines {
            for (start, end) in polygon_edges(outline) {
                if (start.y > y) != (end.y > y) {
                    let x = f64_from_i64(start.x)
                        + (f64_from_i64(y - start.y) * f64_from_i64(end.x - start.x))
                            / f64_from_i64(end.y - start.y);
                    crossings.push(x);
                }
            }
        }
        crossings.sort_by(f64::total_cmp);
        let mut crossing_index = 0;
        for column in 0..grid.width {
            let center_x =
                grid.origin.x + i64::try_from(column).unwrap_or(0) * grid.pitch + grid.pitch / 2;
            let center_x = f64_from_i64(center_x);
            while crossing_index < crossings.len() && crossings[crossing_index] < center_x {
                crossing_index += 1;
            }
            if crossing_index % 2 == 1 {
                inside[row * grid.width + column] = true;
            }
        }
    }
    inside
}

fn add_outline_clearance(
    map: &mut ObstacleMap,
    board: &Board,
    class: usize,
    options: &MapOptions,
    via_radius: i64,
) {
    let width = board.class_width(class);
    let trace_edge = options
        .copper_to_edge
        .max(board.clearance_to_item(class, ClearanceItem::Boundary));
    let via_edge = options.copper_to_edge.max(board.clearance_between(
        board.via_clearance_for_class(class),
        ClearanceItem::Boundary,
    ));
    for outline in &board.outlines {
        for (start, end) in polygon_edges(outline) {
            let shape = Shape::Path {
                points: vec![start, end],
                radius: 0,
            };
            for layer in 0..map.blocked.len() / map.grid.cells().max(1) {
                map.mark_trace(layer, &shape, trace_edge + width / 2, EDGE_BLOCK, true);
                map.mark_via(layer, &shape, via_edge + via_radius, EDGE_BLOCK, true);
            }
        }
    }
}

fn add_keepouts(map: &mut ObstacleMap, board: &Board, class: usize, via_radius: i64) {
    let width = board.class_width(class);
    let trace_clearance = board.clearance_to_item(class, ClearanceItem::Area);
    let via_clearance =
        board.clearance_between(board.via_clearance_for_class(class), ClearanceItem::Area);
    for keepout in &board.keepouts {
        for layer in &keepout.layers {
            map.mark_trace(
                *layer,
                &keepout.shape,
                trace_clearance + width / 2,
                HARD_BLOCK,
                true,
            );
            map.mark_via(
                *layer,
                &keepout.shape,
                via_clearance + via_radius,
                HARD_BLOCK,
                true,
            );
        }
    }
}

fn add_pads(map: &mut ObstacleMap, board: &Board, class: usize, via_radius: i64) {
    let width = board.class_width(class);
    for pad in &board.pads {
        let pad_item = board.pad_clearance_item(pad);
        let trace_clearance = board.clearance_to_item(class, pad_item);
        let via_clearance = board.clearance_between(board.via_clearance_for_class(class), pad_item);
        let value = pad.net.map_or(HARD_BLOCK, net_value);
        map.mark_trace(
            pad.layer,
            &pad.shape,
            trace_clearance + width / 2,
            value,
            true,
        );
        map.mark_via(
            pad.layer,
            &pad.shape,
            via_clearance + via_radius,
            value,
            true,
        );
    }
}

fn add_existing_copper(map: &mut ObstacleMap, board: &Board, class: usize, via_radius: i64) {
    let width = board.class_width(class);
    for trace in &board.traces {
        let Some(net) = board.nets.get(trace.net) else {
            continue;
        };
        let trace_clearance = board.clearance(class, net.class);
        let via_clearance = board.clearance_between(
            board.via_clearance_for_class(class),
            ClearanceItem::Trace(net.class),
        );
        let shape = Shape::Path {
            points: trace.points.clone(),
            radius: trace.width / 2,
        };
        map.mark_trace(
            trace.layer,
            &shape,
            trace_clearance + width / 2,
            net_value(trace.net),
            false,
        );
        map.mark_via(
            trace.layer,
            &shape,
            via_clearance + via_radius,
            net_value(trace.net),
            false,
        );
    }
    for via in &board.placed_vias {
        let Some(definition) = board.vias.get(via.def) else {
            continue;
        };
        if board.nets.get(via.net).is_none() {
            continue;
        }
        let obstacle_via = board.via_clearance_item(via.net);
        let trace_clearance = board.clearance_to_item(class, obstacle_via);
        let via_clearance =
            board.clearance_between(board.via_clearance_for_class(class), obstacle_via);
        let shape = Shape::Circle {
            center: via.center,
            radius: definition.radius,
        };
        for (layer, _) in &definition.shapes {
            map.mark_trace(
                *layer,
                &shape,
                trace_clearance + width / 2,
                net_value(via.net),
                false,
            );
            map.mark_via(
                *layer,
                &shape,
                via_clearance + via_radius,
                net_value(via.net),
                false,
            );
        }
    }
}

fn add_planes(map: &mut ObstacleMap, board: &Board, class: usize, via_radius: i64) {
    let width = board.class_width(class);
    for plane in &board.planes {
        let plane_item = board.plane_clearance_item(plane);
        let trace_clearance = board.clearance_to_item(class, plane_item);
        let via_clearance =
            board.clearance_between(board.via_clearance_for_class(class), plane_item);
        map.mark_trace_preserve(
            plane.layer,
            &plane.shape,
            trace_clearance + width / 2,
            net_value(plane.net),
        );
        map.mark_via_preserve(
            plane.layer,
            &plane.shape,
            via_clearance + via_radius,
            net_value(plane.net),
        );
    }
}

fn mark_buffer(
    buffer: &mut [u32],
    grid: &Grid,
    layer: usize,
    shape: &Shape,
    inflate: i64,
    value: u32,
    force: bool,
) {
    let Some((x0, x1, y0, y1)) = grid.bbox_cells(shape.bbox().expanded(inflate)) else {
        return;
    };
    let cells = grid.cells();
    let base = layer.saturating_mul(cells);
    for y in y0..=y1 {
        for x in x0..=x1 {
            let cell = y * grid.width + x;
            let center = grid.center(cell);
            if shape.contains_inflated(center, inflate) {
                let index = base.saturating_add(cell);
                if let Some(slot) = buffer.get_mut(index) {
                    *slot = next_value(*slot, value, force);
                }
            }
        }
    }
}

fn mark_buffer_preserve(
    buffer: &mut [u32],
    grid: &Grid,
    layer: usize,
    shape: &Shape,
    inflate: i64,
    value: u32,
) {
    let Some((x0, x1, y0, y1)) = grid.bbox_cells(shape.bbox().expanded(inflate)) else {
        return;
    };
    let cells = grid.cells();
    let base = layer.saturating_mul(cells);
    for y in y0..=y1 {
        for x in x0..=x1 {
            let cell = y * grid.width + x;
            let center = grid.center(cell);
            if shape.contains_inflated(center, inflate) {
                let index = base.saturating_add(cell);
                if let Some(slot) = buffer.get_mut(index)
                    && (*slot == 0 || *slot == value)
                {
                    *slot = value;
                }
            }
        }
    }
}

fn next_value(current: u32, value: u32, force: bool) -> u32 {
    if force {
        if current == 0 || current == value || current == EDGE_BLOCK {
            value
        } else {
            HARD_BLOCK
        }
    } else if current == 0 || current == value {
        value
    } else {
        HARD_BLOCK
    }
}

/// Encodes a net index as a cell value.
#[must_use]
pub fn net_value(net: usize) -> u32 {
    u32::try_from(net)
        .ok()
        .and_then(|value| value.checked_add(1))
        .unwrap_or(EDGE_BLOCK - 1)
}

/// Decodes a cell value back to a net index.
#[must_use]
pub fn value_net(value: u32) -> Option<usize> {
    if value == 0 || value >= EDGE_BLOCK {
        return None;
    }
    usize::try_from(value - 1).ok()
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
    reason = "grid sizes are bounded by MAX_CELLS_PER_LAYER"
)]
fn f64_from_usize(value: usize) -> f64 {
    value as f64
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "grid pitch is a positive board-unit length"
)]
fn round_to_i64(value: f64) -> i64 {
    value.round() as i64
}

#[cfg(test)]
mod tests {
    use crate::geom::{Point, Shape};
    use crate::model::{Board, Layer, Resolution, Unit};

    use super::{HARD_BLOCK, MapOptions, build_mapset, net_value};

    fn empty_board() -> Board {
        Board {
            name: "test".to_string(),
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
                Point::new(10_000, 0),
                Point::new(10_000, 10_000),
                Point::new(0, 10_000),
            ]],
            pads: Vec::new(),
            nets: Vec::new(),
            classes: Vec::new(),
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
    fn outside_outline_is_blocked() -> Result<(), String> {
        let board = empty_board();
        let maps = build_mapset(
            &board,
            &MapOptions {
                pitch: Some(100),
                copper_to_edge: 0,
                plane_as_obstacle: false,
            },
        );
        let grid = maps.grid;
        let outside = grid
            .cell_of(Point::new(-100, 5_000))
            .ok_or("outside cell missing")?;
        assert_eq!(maps.maps[0].value(0, outside), HARD_BLOCK);
        let inside = grid
            .cell_of(Point::new(5_000, 5_000))
            .ok_or("inside cell missing")?;
        assert_eq!(maps.maps[0].value(0, inside), 0);
        Ok(())
    }

    #[test]
    fn pad_marks_its_net() -> Result<(), String> {
        let mut board = empty_board();
        board.classes.push(crate::model::NetClass {
            name: "default".to_string(),
            width: 100,
            clearance: 100,
            nets: Vec::new(),
            explicit_clearance: false,
        });
        board.nets.push(crate::model::Net {
            name: "A".to_string(),
            class: 0,
            pins: Vec::new(),
            fromto: Vec::new(),
        });
        board.pads.push(crate::model::Pad {
            net: Some(0),
            pin: crate::model::PinKey {
                component: "U1".to_string(),
                pin: "1".to_string(),
            },
            layer: 0,
            is_smd: true,
            shape: Shape::Circle {
                center: Point::new(5_000, 5_000),
                radius: 500,
            },
        });
        let maps = build_mapset(
            &board,
            &MapOptions {
                pitch: Some(100),
                copper_to_edge: 0,
                plane_as_obstacle: false,
            },
        );
        let cell = maps
            .grid
            .cell_of(Point::new(5_000, 5_000))
            .ok_or("pad cell missing")?;
        assert_eq!(maps.maps[0].value(0, cell), net_value(0));
        let nearby = maps
            .grid
            .cell_of(Point::new(5_500, 5_000))
            .ok_or("nearby cell missing")?;
        assert_ne!(maps.maps[0].value(0, nearby), 0);
        Ok(())
    }
}
