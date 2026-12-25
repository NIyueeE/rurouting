//! Deterministic grid maze router.
//!
//! Nets are decomposed into two-pin connections (explicit `fromto` pairs or a
//! minimum spanning tree). Each connection is routed with an A* search on the
//! clearance-aware grid. A failed search may fall back to a soft search that
//! crosses foreign nets at a high cost; the crossed nets are then ripped up
//! and rerouted in later passes.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet};

use crate::connectivity::analyze_net;
use crate::geom::{Point, Shape};
use crate::grid::{
    EDGE_BLOCK, HARD_BLOCK, MapOptions, MapSet, ObstacleMap, build_mapset, net_value, value_net,
};
use crate::model::{Board, PinKey, Trace, Via};

const VIA_COST: u32 = 80;
const FOREIGN_PENALTY: u32 = 200;
const MAX_RIPUPS: u32 = 200;
const DIRECTIONS: [(i64, i64, u32); 8] = [
    (1, 0, 10),
    (-1, 0, 10),
    (0, 1, 10),
    (0, -1, 10),
    (1, 1, 14),
    (1, -1, 14),
    (-1, 1, 14),
    (-1, -1, 14),
];

/// Options for the autorouter.
#[derive(Debug, Clone)]
pub struct RouterOptions {
    /// Maximum number of routing passes.
    pub max_passes: u32,
    /// Grid construction options.
    pub map: MapOptions,
    /// Whether to straighten routed paths.
    pub optimizer: bool,
    /// Net class names that should not be routed.
    pub ignore_net_classes: Vec<String>,
}

impl Default for RouterOptions {
    fn default() -> Self {
        Self {
            max_passes: 10,
            map: MapOptions {
                pitch: None,
                copper_to_edge: 0,
                plane_as_obstacle: false,
            },
            optimizer: true,
            ignore_net_classes: Vec::new(),
        }
    }
}

/// Counters and grid information from one routing run.
#[derive(Debug, Clone)]
pub struct RouteStats {
    /// Number of two-pin connections.
    pub connections: usize,
    /// Number of connections with a route.
    pub routed: usize,
    /// Number of connections without a route.
    pub unrouted: usize,
    /// A* node expansions.
    pub nodes: u64,
    /// Routing passes performed.
    pub passes: u32,
    /// Grid pitch in board units.
    pub grid_pitch: i64,
    /// Grid width in cells.
    pub grid_width: usize,
    /// Grid height in cells.
    pub grid_height: usize,
}

/// A connection that could not be routed.
#[derive(Debug, Clone)]
pub struct Unrouted {
    /// Net name.
    pub net: String,
    /// Source pin.
    pub from: PinKey,
    /// Target pin reference or `plane`.
    pub to: String,
}

/// Result of one autorouter run.
#[derive(Debug, Clone)]
pub struct RoutingResult {
    /// Newly routed traces.
    pub traces: Vec<Trace>,
    /// Newly routed vias.
    pub vias: Vec<Via>,
    /// Routing statistics.
    pub stats: RouteStats,
    /// Connections left unrouted.
    pub unrouted: Vec<Unrouted>,
}

/// Routes a board with the grid maze router.
#[must_use]
#[expect(
    clippy::too_many_lines,
    reason = "the pass loop keeps the rip-up state machine in one place"
)]
pub fn route_board(board: &Board, options: &RouterOptions) -> RoutingResult {
    let pin_pads = board.pin_pads();
    let connections = build_connections(board, &pin_pads, &options.ignore_net_classes);
    let mut maps = build_mapset(board, &options.map);
    let grid = maps.grid;
    let via_links = build_via_links(board);
    let planes_by_net = plane_indices_by_net(board);
    let mut searcher = Searcher::new(grid, board.layers.len().max(1));
    let mut pin_states: HashMap<PinKey, Vec<usize>> = HashMap::new();
    for connection in &connections {
        pin_states
            .entry(connection.from.clone())
            .or_insert_with(|| pin_cells(board, &pin_pads, grid, &connection.from));
        if let ConnectionTarget::Pin(pin) = &connection.to {
            pin_states
                .entry(pin.clone())
                .or_insert_with(|| pin_cells(board, &pin_pads, grid, pin));
        }
    }
    let mut routes: Vec<Option<RouteCopper>> = vec![None; connections.len()];
    let mut pending: Vec<usize> = (0..connections.len()).collect();
    let mut passes = 0;
    let mut ripups = 0;
    while !pending.is_empty() && passes < options.max_passes.max(1) {
        passes += 1;
        let mut next_pending = Vec::new();
        let mut progress = false;
        for connection_index in pending {
            if let Some(copper) = route_connection(
                &RouteEnv {
                    board,
                    maps: &maps,
                    via_links: &via_links,
                    pin_states: &pin_states,
                    planes_by_net: &planes_by_net,
                },
                &mut searcher,
                &connections[connection_index],
                options.optimizer,
            ) {
                maps.add_copper(board, &copper.traces, &copper.vias);
                routes[connection_index] = Some(copper);
                progress = true;
                continue;
            }
            if options.max_passes > 1
                && ripups < MAX_RIPUPS
                && let Some(foreign) = soft_foreign_nets(
                    &RouteEnv {
                        board,
                        maps: &maps,
                        via_links: &via_links,
                        pin_states: &pin_states,
                        planes_by_net: &planes_by_net,
                    },
                    &mut searcher,
                    &connections[connection_index],
                )
            {
                let mut ripped_any = false;
                for (index, connection) in connections.iter().enumerate() {
                    if foreign.contains(&connection.net) && routes[index].is_some() {
                        routes[index] = None;
                        ripped_any = true;
                    }
                }
                if ripped_any {
                    ripups += 1;
                    maps = rebuild_maps(board, &options.map, &routes);
                    for (index, connection) in connections.iter().enumerate() {
                        if foreign.contains(&connection.net) && routes[index].is_none() {
                            next_pending.push(index);
                        }
                    }
                    if let Some(copper) = route_connection(
                        &RouteEnv {
                            board,
                            maps: &maps,
                            via_links: &via_links,
                            pin_states: &pin_states,
                            planes_by_net: &planes_by_net,
                        },
                        &mut searcher,
                        &connections[connection_index],
                        options.optimizer,
                    ) {
                        maps.add_copper(board, &copper.traces, &copper.vias);
                        routes[connection_index] = Some(copper);
                        progress = true;
                    } else {
                        next_pending.push(connection_index);
                    }
                    continue;
                }
            }
            next_pending.push(connection_index);
        }
        next_pending.sort_unstable();
        next_pending.dedup();
        if next_pending.is_empty() {
            break;
        }
        if !progress {
            break;
        }
        pending = next_pending;
    }
    let mut traces = Vec::new();
    let mut vias = Vec::new();
    let mut unrouted = Vec::new();
    let mut routed_count = 0_usize;
    for (index, connection) in connections.iter().enumerate() {
        if let Some(route) = &routes[index] {
            routed_count += 1;
            traces.extend(route.traces.clone());
            vias.extend(route.vias.clone());
        } else {
            unrouted.push(Unrouted {
                net: board
                    .nets
                    .get(connection.net)
                    .map_or_else(String::new, |net| net.name.clone()),
                from: connection.from.clone(),
                to: match &connection.to {
                    ConnectionTarget::Pin(pin) => {
                        format!("{}-{}", pin.component, pin.pin)
                    }
                    ConnectionTarget::Plane => "plane".to_string(),
                },
            });
        }
    }
    let stats = RouteStats {
        connections: connections.len(),
        routed: routed_count,
        unrouted: unrouted.len(),
        nodes: searcher.nodes,
        passes,
        grid_pitch: grid.pitch,
        grid_width: grid.width,
        grid_height: grid.height,
    };
    RoutingResult {
        traces,
        vias,
        stats,
        unrouted,
    }
}

struct Connection {
    net: usize,
    from: PinKey,
    to: ConnectionTarget,
}

#[derive(Debug, Clone)]
enum ConnectionTarget {
    Pin(PinKey),
    Plane,
}

struct RouteEnv<'a> {
    board: &'a Board,
    maps: &'a MapSet,
    via_links: &'a [Vec<(usize, usize)>],
    pin_states: &'a HashMap<PinKey, Vec<usize>>,
    planes_by_net: &'a HashMap<usize, Vec<usize>>,
}

#[derive(Clone)]
struct RouteCopper {
    traces: Vec<Trace>,
    vias: Vec<Via>,
}

fn build_connections(
    board: &Board,
    pin_pads: &HashMap<PinKey, Vec<usize>>,
    ignore_classes: &[String],
) -> Vec<Connection> {
    let mut result = Vec::new();
    for (net_index, net) in board.nets.iter().enumerate() {
        let class_name = board
            .classes
            .get(net.class)
            .map_or("", |class| class.name.as_str());
        if ignore_classes
            .iter()
            .any(|name| name.eq_ignore_ascii_case(class_name))
        {
            continue;
        }
        let mut pins: Vec<PinKey> = net
            .pins
            .iter()
            .filter(|pin| has_pads(pin_pads, pin))
            .cloned()
            .collect();
        for (from, to) in &net.fromto {
            pins.push(from.clone());
            pins.push(to.clone());
        }
        pins.retain(|pin| has_pads(pin_pads, pin));
        pins.sort();
        pins.dedup();
        if pins.is_empty() {
            continue;
        }
        let analysis = analyze_net(board, net_index);
        if analysis.has_planes() {
            result.extend(plane_connections(net_index, &analysis, pins));
            continue;
        }
        if pins.len() < 2 {
            continue;
        }
        if !net.fromto.is_empty() {
            result.extend(fromto_connections(net_index, net, pin_pads, &analysis));
            continue;
        }
        result.extend(mst_connections(board, net_index, pin_pads, &analysis, pins));
    }
    result
}

fn plane_connections(
    net_index: usize,
    analysis: &crate::connectivity::NetAnalysis,
    pins: Vec<PinKey>,
) -> Vec<Connection> {
    let mut groups: BTreeMap<usize, Vec<PinKey>> = BTreeMap::new();
    for pin in pins {
        if let Some(root) = analysis.root(&pin) {
            groups.entry(root).or_default().push(pin);
        }
    }
    let mut result = Vec::new();
    for (root, group) in groups {
        if analysis.is_plane_root(root) {
            continue;
        }
        if let Some(from) = group.into_iter().next() {
            result.push(Connection {
                net: net_index,
                from,
                to: ConnectionTarget::Plane,
            });
        }
    }
    result
}

fn fromto_connections(
    net_index: usize,
    net: &crate::model::Net,
    pin_pads: &HashMap<PinKey, Vec<usize>>,
    analysis: &crate::connectivity::NetAnalysis,
) -> Vec<Connection> {
    let mut result = Vec::new();
    for (from, to) in &net.fromto {
        if !has_pads(pin_pads, from) || !has_pads(pin_pads, to) {
            continue;
        }
        let already_connected = match (analysis.root(from), analysis.root(to)) {
            (Some(first), Some(second)) => first == second,
            _ => false,
        };
        if !already_connected {
            result.push(Connection {
                net: net_index,
                from: from.clone(),
                to: ConnectionTarget::Pin(to.clone()),
            });
        }
    }
    result
}

fn mst_connections(
    board: &Board,
    net_index: usize,
    pin_pads: &HashMap<PinKey, Vec<usize>>,
    analysis: &crate::connectivity::NetAnalysis,
    pins: Vec<PinKey>,
) -> Vec<Connection> {
    let mut groups: BTreeMap<usize, Vec<PinKey>> = BTreeMap::new();
    for pin in pins {
        if let Some(root) = analysis.root(&pin) {
            groups.entry(root).or_default().push(pin);
        }
    }
    let representatives: Vec<PinKey> = groups
        .into_values()
        .filter_map(|group| group.into_iter().next())
        .collect();
    if representatives.len() < 2 {
        return Vec::new();
    }
    let centers: Vec<Option<Point>> = representatives
        .iter()
        .map(|pin| pin_center(board, pin_pads, pin))
        .collect();
    let mut result = Vec::new();
    let mut in_tree = vec![false; representatives.len()];
    in_tree[0] = true;
    for _ in 1..representatives.len() {
        let mut best: Option<(usize, usize, i128)> = None;
        for (from_index, from_center) in centers.iter().enumerate() {
            if in_tree[from_index] {
                continue;
            }
            let Some(from_center) = from_center else {
                continue;
            };
            for (to_index, to_center) in centers.iter().enumerate() {
                if !in_tree[to_index] {
                    continue;
                }
                let Some(to_center) = to_center else {
                    continue;
                };
                let distance = from_center.distance_sq(*to_center);
                if best.is_none_or(|(_, _, current)| distance < current) {
                    best = Some((from_index, to_index, distance));
                }
            }
        }
        let Some((from_index, to_index, _)) = best else {
            break;
        };
        in_tree[from_index] = true;
        result.push(Connection {
            net: net_index,
            from: representatives[to_index].clone(),
            to: ConnectionTarget::Pin(representatives[from_index].clone()),
        });
    }
    result
}

fn has_pads(pin_pads: &HashMap<PinKey, Vec<usize>>, pin: &PinKey) -> bool {
    pin_pads.get(pin).is_some_and(|pads| !pads.is_empty())
}

fn pin_center(
    board: &Board,
    pin_pads: &HashMap<PinKey, Vec<usize>>,
    pin: &PinKey,
) -> Option<Point> {
    let pad_index = pin_pads.get(pin)?.first()?;
    Some(board.pads.get(*pad_index)?.shape.report_center())
}

fn pin_cells(
    board: &Board,
    pin_pads: &HashMap<PinKey, Vec<usize>>,
    grid: crate::grid::Grid,
    pin: &PinKey,
) -> Vec<usize> {
    let Some(pad_indices) = pin_pads.get(pin) else {
        return Vec::new();
    };
    let cells = grid.cells();
    let mut states = Vec::new();
    for &pad_index in pad_indices {
        let Some(pad) = board.pads.get(pad_index) else {
            continue;
        };
        let mut found = false;
        if let Some((x0, x1, y0, y1)) = grid.bbox_cells(pad.shape.bbox()) {
            for y in y0..=y1 {
                for x in x0..=x1 {
                    let cell = y * grid.width + x;
                    if pad.shape.contains_point(grid.center(cell)) {
                        states.push(pad.layer * cells + cell);
                        found = true;
                    }
                }
            }
        }
        if !found && let Some(cell) = grid.cell_of(pad.shape.report_center()) {
            states.push(pad.layer * cells + cell);
        }
    }
    states.sort_unstable();
    states.dedup();
    states
}

fn build_via_links(board: &Board) -> Vec<Vec<(usize, usize)>> {
    let layers = board.layers.len();
    let mut links = vec![Vec::new(); layers];
    for (first, links_for_layer) in links.iter_mut().enumerate() {
        for second in 0..layers {
            if first == second {
                continue;
            }
            if let Some(definition) = board.vias_between(first, second).first() {
                links_for_layer.push((second, *definition));
            }
        }
    }
    links
}

fn plane_indices_by_net(board: &Board) -> HashMap<usize, Vec<usize>> {
    let mut result: HashMap<usize, Vec<usize>> = HashMap::new();
    for (index, plane) in board.planes.iter().enumerate() {
        result.entry(plane.net).or_default().push(index);
    }
    result
}

fn route_connection(
    env: &RouteEnv<'_>,
    searcher: &mut Searcher,
    connection: &Connection,
    optimizer: bool,
) -> Option<RouteCopper> {
    let board = env.board;
    let net = board.nets.get(connection.net)?;
    let map = env.maps.for_class(net.class);
    let sources = env.pin_states.get(&connection.from)?;
    let empty: [usize; 0] = [];
    let (target_cells, target_planes): (&[usize], &[usize]) = match &connection.to {
        ConnectionTarget::Pin(pin) => (env.pin_states.get(pin)?, &empty),
        ConnectionTarget::Plane => (
            &empty,
            env.planes_by_net
                .get(&connection.net)
                .map_or(&empty, Vec::as_slice),
        ),
    };
    let path = searcher.find_path(
        map,
        board,
        connection.net,
        sources,
        target_cells,
        target_planes,
        false,
        env.via_links,
    )?;
    path_to_copper(board, &env.maps.grid, &path, connection.net, map, optimizer)
}

fn soft_foreign_nets(
    env: &RouteEnv<'_>,
    searcher: &mut Searcher,
    connection: &Connection,
) -> Option<HashSet<usize>> {
    let board = env.board;
    let net = board.nets.get(connection.net)?;
    let map = env.maps.for_class(net.class);
    let sources = env.pin_states.get(&connection.from)?;
    let empty: [usize; 0] = [];
    let (target_cells, target_planes): (&[usize], &[usize]) = match &connection.to {
        ConnectionTarget::Pin(pin) => (env.pin_states.get(pin)?, &empty),
        ConnectionTarget::Plane => (
            &empty,
            env.planes_by_net
                .get(&connection.net)
                .map_or(&empty, Vec::as_slice),
        ),
    };
    let path = searcher.find_path(
        map,
        board,
        connection.net,
        sources,
        target_cells,
        target_planes,
        true,
        env.via_links,
    )?;
    let cells = env.maps.grid.cells();
    let mut foreign = HashSet::new();
    for state in path {
        let layer = state / cells;
        let cell = state % cells;
        if let Some(other) = value_net(map.value(layer, cell))
            && other != connection.net
        {
            foreign.insert(other);
        }
    }
    Some(foreign)
}

fn rebuild_maps(board: &Board, options: &MapOptions, routes: &[Option<RouteCopper>]) -> MapSet {
    let mut maps = build_mapset(board, options);
    for route in routes.iter().flatten() {
        maps.add_copper(board, &route.traces, &route.vias);
    }
    maps
}

fn path_to_copper(
    board: &Board,
    grid: &crate::grid::Grid,
    path: &[usize],
    net: usize,
    map: &ObstacleMap,
    optimizer: bool,
) -> Option<RouteCopper> {
    let cells = grid.cells();
    let mut runs: Vec<(usize, Vec<Point>)> = Vec::new();
    let mut vias = Vec::new();
    for (index, &state) in path.iter().enumerate() {
        let layer = state / cells;
        let cell = state % cells;
        let point = grid.center(cell);
        if index > 0 {
            let previous_layer = path[index - 1] / cells;
            if previous_layer != layer {
                let definition = board
                    .vias_between(previous_layer, layer)
                    .into_iter()
                    .next()?;
                vias.push(Via {
                    net,
                    def: definition,
                    center: point,
                });
                runs.push((layer, vec![point]));
                continue;
            }
        }
        if let Some((run_layer, points)) = runs.last_mut() {
            if *run_layer == layer {
                points.push(point);
            } else {
                runs.push((layer, vec![point]));
            }
        } else {
            runs.push((layer, vec![point]));
        }
    }
    let width = board
        .class_width(board.nets.get(net)?.class)
        .max(board.default_width)
        .max(1);
    let mut traces = Vec::new();
    for (layer, points) in runs {
        let points = if optimizer {
            simplify_path(points, grid, map, layer, net)
        } else {
            deduplicate_points(points)
        };
        if points.len() >= 2 {
            traces.push(Trace {
                net,
                layer,
                width,
                points,
            });
        }
    }
    Some(RouteCopper { traces, vias })
}

fn deduplicate_points(points: Vec<Point>) -> Vec<Point> {
    let mut result: Vec<Point> = Vec::with_capacity(points.len());
    for point in points {
        if result.last().copied() != Some(point) {
            result.push(point);
        }
    }
    result
}

fn simplify_path(
    points: Vec<Point>,
    grid: &crate::grid::Grid,
    map: &ObstacleMap,
    layer: usize,
    net: usize,
) -> Vec<Point> {
    let points = deduplicate_points(points);
    if points.len() <= 2 {
        return remove_collinear(points);
    }
    let mut result = vec![points[0]];
    let mut index = 0;
    while index + 1 < points.len() {
        let mut candidate = points.len() - 1;
        while candidate > index + 1
            && !line_clear(grid, map, layer, net, points[index], points[candidate])
        {
            candidate -= 1;
        }
        result.push(points[candidate]);
        index = candidate;
    }
    remove_collinear(result)
}

fn remove_collinear(points: Vec<Point>) -> Vec<Point> {
    let mut result: Vec<Point> = Vec::with_capacity(points.len());
    for point in points {
        if result.len() >= 2 {
            let first = result[result.len() - 2];
            let second = result[result.len() - 1];
            let cross = i128::from(second.x - first.x) * i128::from(point.y - first.y)
                - i128::from(second.y - first.y) * i128::from(point.x - first.x);
            if cross == 0 {
                result.pop();
            }
        }
        result.push(point);
    }
    result
}

fn line_clear(
    grid: &crate::grid::Grid,
    map: &ObstacleMap,
    layer: usize,
    net: usize,
    start: Point,
    end: Point,
) -> bool {
    let Some(start_cell) = grid.cell_of(start) else {
        return false;
    };
    let Some(end_cell) = grid.cell_of(end) else {
        return false;
    };
    let (start_x, start_y) = grid.cell_xy(start_cell);
    let (end_x, end_y) = grid.cell_xy(end_cell);
    let mut x = i64::try_from(start_x).unwrap_or(0);
    let mut y = i64::try_from(start_y).unwrap_or(0);
    let target_x = i64::try_from(end_x).unwrap_or(0);
    let target_y = i64::try_from(end_y).unwrap_or(0);
    let dx = (target_x - x).abs();
    let dy = (target_y - y).abs();
    let step_x = if target_x >= x { 1 } else { -1 };
    let step_y = if target_y >= y { 1 } else { -1 };
    let mut error = dx - dy;
    loop {
        let Some(cell) = cell_at(grid, x, y) else {
            return false;
        };
        if !map.trace_passable(layer, cell, net) {
            return false;
        }
        if x == target_x && y == target_y {
            return true;
        }
        let twice = error * 2;
        let mut next_x = x;
        let mut next_y = y;
        if twice > -dy {
            error -= dy;
            next_x += step_x;
        }
        if twice < dx {
            error += dx;
            next_y += step_y;
        }
        if next_x != x && next_y != y {
            let Some(side_x) = cell_at(grid, next_x, y) else {
                return false;
            };
            let Some(side_y) = cell_at(grid, x, next_y) else {
                return false;
            };
            if !map.trace_passable(layer, side_x, net) || !map.trace_passable(layer, side_y, net) {
                return false;
            }
        }
        x = next_x;
        y = next_y;
    }
}

fn cell_at(grid: &crate::grid::Grid, x: i64, y: i64) -> Option<usize> {
    let x = usize::try_from(x).ok()?;
    let y = usize::try_from(y).ok()?;
    if x >= grid.width || y >= grid.height {
        return None;
    }
    Some(y * grid.width + x)
}

struct Searcher {
    grid: crate::grid::Grid,
    cells: usize,
    g: Vec<u32>,
    parent: Vec<usize>,
    stamp: Vec<u32>,
    generation: u32,
    nodes: u64,
}

impl Searcher {
    fn new(grid: crate::grid::Grid, layers: usize) -> Self {
        let size = grid.cells().saturating_mul(layers.max(1));
        Self {
            grid,
            cells: grid.cells(),
            g: vec![0; size],
            parent: vec![usize::MAX; size],
            stamp: vec![0; size],
            generation: 0,
            nodes: 0,
        }
    }

    fn begin(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.stamp.fill(0);
            self.generation = 1;
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the search needs the board, maps, pins and via topology"
    )]
    fn find_path(
        &mut self,
        map: &ObstacleMap,
        board: &Board,
        net: usize,
        sources: &[usize],
        targets: &[usize],
        target_planes: &[usize],
        soft: bool,
        via_links: &[Vec<(usize, usize)>],
    ) -> Option<Vec<usize>> {
        if sources.is_empty() || (targets.is_empty() && target_planes.is_empty()) {
            return None;
        }
        let target_set: HashSet<usize> = targets.iter().copied().collect();
        let plane_targets: Vec<(usize, &Shape)> = target_planes
            .iter()
            .filter_map(|index| {
                board
                    .planes
                    .get(*index)
                    .map(|plane| (plane.layer, &plane.shape))
            })
            .collect();
        let mut target_boxes =
            target_boxes(&self.grid, self.cells, targets, board.layers.len().max(1));
        target_boxes.extend(plane_target_boxes(&self.grid, board, target_planes));
        self.begin();
        let mut heap: BinaryHeap<Reverse<(u32, u32, usize)>> = BinaryHeap::new();
        for &source in sources {
            let cell = source % self.cells;
            let (x, y) = self.grid.cell_xy(cell);
            let heuristic = heuristic(x, y, &target_boxes);
            self.stamp[source] = self.generation;
            self.g[source] = 0;
            self.parent[source] = usize::MAX;
            heap.push(Reverse((heuristic, 0, source)));
        }
        while let Some(Reverse((_, g_cost, state))) = heap.pop() {
            if self.stamp[state] != self.generation || self.g[state] < g_cost {
                continue;
            }
            self.nodes += 1;
            let layer = state / self.cells;
            let cell = state % self.cells;
            if target_set.contains(&state)
                || plane_target_hit(&self.grid, &plane_targets, layer, cell)
            {
                return Some(self.reconstruct(state));
            }
            let (cell_x, cell_y) = self.grid.cell_xy(cell);
            let routable_layer = board.layers.get(layer).is_none_or(|entry| entry.signal);
            if routable_layer {
                for &(step_x, step_y, step_cost) in &DIRECTIONS {
                    let Some(next_x) = add_step(cell_x, step_x) else {
                        continue;
                    };
                    let Some(next_y) = add_step(cell_y, step_y) else {
                        continue;
                    };
                    if next_x >= self.grid.width || next_y >= self.grid.height {
                        continue;
                    }
                    let next_cell = next_y * self.grid.width + next_x;
                    let value = map.value(layer, next_cell);
                    if !passable(value, net, soft) {
                        continue;
                    }
                    if step_x != 0 && step_y != 0 {
                        let side_x = cell_y * self.grid.width + next_x;
                        let side_y = next_y * self.grid.width + cell_x;
                        if !passable(map.value(layer, side_x), net, soft)
                            || !passable(map.value(layer, side_y), net, soft)
                        {
                            continue;
                        }
                    }
                    let extra = foreign_penalty(value, net, soft);
                    let next_g = g_cost.saturating_add(step_cost).saturating_add(extra);
                    let next_state = layer * self.cells + next_cell;
                    let heuristic = heuristic(next_x, next_y, &target_boxes);
                    self.relax(&mut heap, next_state, next_g, heuristic, state);
                }
            }
            for &(other_layer, definition) in &via_links[layer] {
                let Some(definition) = board.vias.get(definition) else {
                    continue;
                };
                if !definition
                    .shapes
                    .iter()
                    .all(|(via_layer, _)| map.via_passable(*via_layer, cell, net))
                {
                    continue;
                }
                let next_g = g_cost.saturating_add(VIA_COST);
                let next_state = other_layer * self.cells + cell;
                let heuristic = heuristic(cell_x, cell_y, &target_boxes);
                self.relax(&mut heap, next_state, next_g, heuristic, state);
            }
        }
        None
    }

    fn relax(
        &mut self,
        heap: &mut BinaryHeap<Reverse<(u32, u32, usize)>>,
        state: usize,
        cost: u32,
        heuristic: u32,
        parent: usize,
    ) {
        let known = self.stamp[state] == self.generation;
        if !known || cost < self.g[state] {
            self.stamp[state] = self.generation;
            self.g[state] = cost;
            self.parent[state] = parent;
            heap.push(Reverse((cost.saturating_add(heuristic), cost, state)));
        }
    }

    fn reconstruct(&self, state: usize) -> Vec<usize> {
        let mut path = Vec::new();
        let mut current = state;
        while current != usize::MAX {
            path.push(current);
            current = self.parent[current];
        }
        path.reverse();
        path
    }
}

fn passable(value: u32, net: usize, soft: bool) -> bool {
    if value == HARD_BLOCK || value == EDGE_BLOCK {
        false
    } else if value == 0 || value == net_value(net) {
        true
    } else {
        soft
    }
}

fn foreign_penalty(value: u32, net: usize, soft: bool) -> u32 {
    if soft && value != 0 && value != net_value(net) && value != HARD_BLOCK {
        FOREIGN_PENALTY
    } else {
        0
    }
}

fn target_boxes(
    grid: &crate::grid::Grid,
    cells: usize,
    targets: &[usize],
    layers: usize,
) -> Vec<(usize, usize, usize, usize)> {
    let mut boxes: Vec<Option<(usize, usize, usize, usize)>> = vec![None; layers.max(1)];
    let mut result = Vec::new();
    for &target in targets {
        let layer = target / cells;
        let cell = target % cells;
        let (x, y) = grid.cell_xy(cell);
        let box_count = boxes.len();
        let entry = boxes.get_mut(layer % box_count);
        if let Some(entry) = entry {
            *entry = Some(match *entry {
                Some((min_x, min_y, max_x, max_y)) => {
                    (min_x.min(x), min_y.min(y), max_x.max(x), max_y.max(y))
                }
                None => (x, y, x, y),
            });
        }
    }
    for entry in boxes.into_iter().flatten() {
        result.push(entry);
    }
    result
}

fn plane_target_boxes(
    grid: &crate::grid::Grid,
    board: &Board,
    target_planes: &[usize],
) -> Vec<(usize, usize, usize, usize)> {
    let mut result = Vec::new();
    for &index in target_planes {
        let Some(plane) = board.planes.get(index) else {
            continue;
        };
        if let Some((x0, x1, y0, y1)) = grid.bbox_cells(plane.shape.bbox()) {
            result.push((x0, y0, x1, y1));
        }
    }
    result
}

fn plane_target_hit(
    grid: &crate::grid::Grid,
    target_planes: &[(usize, &Shape)],
    layer: usize,
    cell: usize,
) -> bool {
    if target_planes.is_empty() {
        return false;
    }
    let center = grid.center(cell);
    target_planes
        .iter()
        .any(|&(plane_layer, shape)| plane_layer == layer && shape.contains_point(center))
}

fn heuristic(cell_x: usize, cell_y: usize, boxes: &[(usize, usize, usize, usize)]) -> u32 {
    let mut best = u32::MAX;
    for &(min_x, min_y, max_x, max_y) in boxes {
        let dx = if cell_x < min_x {
            min_x - cell_x
        } else {
            cell_x.saturating_sub(max_x)
        };
        let dy = if cell_y < min_y {
            min_y - cell_y
        } else {
            cell_y.saturating_sub(max_y)
        };
        let value = u32::try_from(dx.max(dy) * 10 + dx.min(dy) * 4).unwrap_or(u32::MAX);
        best = best.min(value);
    }
    if boxes.is_empty() { 0 } else { best }
}

fn add_step(value: usize, step: i64) -> Option<usize> {
    let value = i64::try_from(value).ok()?;
    usize::try_from(value.checked_add(step)?).ok()
}

#[cfg(test)]
mod tests {
    use crate::geom::{Point, Shape};
    use crate::model::{Board, Layer, Net, NetClass, Pad, PinKey, Plane, Resolution, Trace, Unit};

    use super::{RouterOptions, route_board};

    fn two_pin_board() -> Board {
        let first = PinKey {
            component: "U1".to_string(),
            pin: "1".to_string(),
        };
        let second = PinKey {
            component: "U2".to_string(),
            pin: "1".to_string(),
        };
        Board {
            name: "two-pin".to_string(),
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
                Point::new(20_000, 0),
                Point::new(20_000, 20_000),
                Point::new(0, 20_000),
            ]],
            pads: vec![
                Pad {
                    net: Some(0),
                    pin: first.clone(),
                    layer: 0,
                    is_smd: true,
                    shape: Shape::Circle {
                        center: Point::new(3_000, 5_000),
                        radius: 500,
                    },
                },
                Pad {
                    net: Some(0),
                    pin: second.clone(),
                    layer: 0,
                    is_smd: true,
                    shape: Shape::Circle {
                        center: Point::new(17_000, 5_000),
                        radius: 500,
                    },
                },
            ],
            nets: vec![Net {
                name: "SIG".to_string(),
                class: 0,
                pins: vec![first, second],
                fromto: Vec::new(),
            }],
            classes: vec![NetClass {
                name: "default".to_string(),
                width: 250,
                clearance: 200,
                nets: vec![0],
                explicit_clearance: false,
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
        }
    }

    #[test]
    fn routes_two_pins_on_one_layer() {
        let board = two_pin_board();
        let result = route_board(
            &board,
            &RouterOptions {
                map: crate::grid::MapOptions {
                    pitch: Some(100),
                    copper_to_edge: 0,
                    plane_as_obstacle: false,
                },
                ..RouterOptions::default()
            },
        );
        assert_eq!(result.stats.routed, 1, "unrouted: {:?}", result.unrouted);
        assert_ne!(result.traces.len(), 0);
        assert_eq!(result.vias.len(), 0);
    }

    #[test]
    fn routes_unconnected_pin_to_plane() {
        let mut board = two_pin_board();
        board.planes.push(Plane {
            net: 0,
            layer: 0,
            shape: Shape::Polygon {
                points: vec![
                    Point::new(0, 0),
                    Point::new(6_000, 0),
                    Point::new(6_000, 10_000),
                    Point::new(0, 10_000),
                ],
            },
        });
        let result = route_board(
            &board,
            &RouterOptions {
                map: crate::grid::MapOptions {
                    pitch: Some(100),
                    copper_to_edge: 0,
                    plane_as_obstacle: false,
                },
                ..RouterOptions::default()
            },
        );
        assert_eq!(result.stats.connections, 1);
        assert_eq!(result.stats.routed, 1, "unrouted: {:?}", result.unrouted);
        assert!(result.traces.iter().any(|trace| trace.net == 0));
    }

    #[test]
    fn skips_pins_already_connected_by_existing_copper() {
        let mut board = two_pin_board();
        board.traces.push(Trace {
            net: 0,
            layer: 0,
            width: 250,
            points: vec![Point::new(3_000, 5_000), Point::new(17_000, 5_000)],
        });
        let result = route_board(
            &board,
            &RouterOptions {
                map: crate::grid::MapOptions {
                    pitch: Some(100),
                    copper_to_edge: 0,
                    plane_as_obstacle: false,
                },
                ..RouterOptions::default()
            },
        );
        assert_eq!(result.stats.connections, 0);
    }
}
