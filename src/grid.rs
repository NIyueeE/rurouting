//! Routing grid and clearance-aware obstacle maps.
//!
//! One map is built per net class because the obstacle inflation depends on
//! the trace width and on the pairwise clearance of the two classes. Cells
//! store `0` for free space, `1 + net` for copper of a known net and
//! `EDGE_BLOCK` for board-edge clearance and `HARD_BLOCK` for keepouts,
//! unconnected copper and impossible overlaps.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};

use rayon::ThreadPool;
use rayon::prelude::*;

use crate::dfm::DfmOptions;
use crate::geom::{BBox, Point, Shape, point_segment_within, polygon_edges};
use crate::model::{Board, ClearanceItem, Trace, Via};

/// Marker for a cell that no net may enter.
pub const HARD_BLOCK: u32 = u32::MAX;
/// Marker for a board-edge clearance cell that no net may enter.
///
/// A pad clearance halo that reaches the edge-clearance band promotes those
/// cells to `HARD_BLOCK`; no pad may make them passable.
pub const EDGE_BLOCK: u32 = u32::MAX - 1;

/// Default maximum number of grid cells on one layer before coarsening.
pub const DEFAULT_MAX_CELLS_PER_LAYER: usize = 4_000_000;
/// Default adaptive-pitch divisor applied to the minimum clearance.
pub const DEFAULT_ADAPTIVE_PITCH_DIVISOR: f64 = 4.0;
/// Default lower bound for the adaptive pitch in micrometres.
pub const DEFAULT_ADAPTIVE_PITCH_MIN_UM: f64 = 25.0;
/// Default upper bound for the adaptive pitch in micrometres.
pub const DEFAULT_ADAPTIVE_PITCH_MAX_UM: f64 = 100.0;
/// Default element cap for GPU rasterization.
pub const DEFAULT_GPU_MAX_ELEMENTS: u32 = 40_000_000;
/// Default tile cap for GPU rasterization.
pub const DEFAULT_GPU_MAX_TILES: usize = 4_000_000;
/// Default number of map builds a route performs on the CPU before the auto
/// policy may attempt the GPU.
pub const DEFAULT_GPU_MIN_BUILDS: u32 = 8;
/// Default lower bound of the auto-policy element window in layer-cells.
pub const DEFAULT_GPU_AUTO_MIN_ELEMENTS: u32 = 1_000_000;
/// Default upper bound of the auto-policy element window in layer-cells.
pub const DEFAULT_GPU_AUTO_MAX_ELEMENTS: u32 = 20_000_000;

/// When obstacle-map rasterization may use the GPU.
///
/// The default `auto` policy keeps the first map builds on the CPU so a route
/// that builds only one map never pays the per-process GPU initialization
/// cost, then attempts the GPU only for rebuilds whose grid size lies in the
/// measured-favorable window. `always` restores the unconditional attempt for
/// A/B comparison and `off` disables the GPU path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GpuPolicy {
    /// CPU for early builds, then GPU only for rebuilds inside the window.
    #[default]
    Auto,
    /// Attempt the GPU on every eligible map build, including the first.
    Always,
    /// Never attempt GPU rasterization.
    Off,
}

impl GpuPolicy {
    /// Parses a policy string.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error for an unsupported policy.
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "always" => Ok(Self::Always),
            "off" => Ok(Self::Off),
            other => Err(format!(
                "gpu_policy must be auto, always or off (got '{other}')"
            )),
        }
    }

    /// Stable lower-case name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Always => "always",
            Self::Off => "off",
        }
    }
}

/// GPU backend selection for obstacle-map rasterization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GpuBackend {
    /// Try Vulkan and DX12 in the implementation's ranking order.
    #[default]
    Auto,
    /// Use Vulkan only.
    Vulkan,
    /// Use DX12 only.
    Dx12,
}

impl GpuBackend {
    /// Parses a backend selection string.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error for an unsupported backend.
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "vulkan" => Ok(Self::Vulkan),
            "dx12" => Ok(Self::Dx12),
            other => Err(format!(
                "gpu_backend must be auto, vulkan or dx12 (got '{other}')"
            )),
        }
    }

    /// Stable lower-case name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Vulkan => "vulkan",
            Self::Dx12 => "dx12",
        }
    }
}

/// Outcome and fallback reason of one GPU rasterization attempt.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GpuStatus {
    /// GPU rasterization was requested.
    pub attempted: bool,
    /// At least one obstacle map was rasterized on the GPU.
    pub used: bool,
    /// Selected adapter name.
    pub adapter: Option<String>,
    /// Selected backend.
    pub backend: Option<String>,
    /// Selected device type.
    pub device_type: Option<String>,
    /// Selected driver name or description.
    pub driver: Option<String>,
    /// Why the GPU path was not used.
    pub failure: Option<String>,
    /// Effective GPU map policy for this map build or route.
    pub policy: GpuPolicy,
    /// Map builds the auto policy kept on the CPU in this route.
    pub policy_skips: u32,
    /// Most recent reason the auto policy kept a map build on the CPU.
    pub policy_reason: Option<String>,
}

/// Result of evaluating the GPU policy for one map build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuPolicyDecision {
    /// Attempt GPU rasterization for this build.
    Attempt,
    /// Keep this build on the CPU under the auto policy, with the reason.
    AutoSkip(String),
    /// GPU rasterization is disabled by configuration.
    Disabled,
}

#[derive(Default)]
struct GpuRouteState {
    policy: GpuPolicy,
    builds: u32,
    attempted: bool,
    used: bool,
    adapter: Option<String>,
    backend: Option<String>,
    device_type: Option<String>,
    driver: Option<String>,
    failure: Option<String>,
    policy_skips: u32,
    policy_reason: Option<String>,
}

thread_local! {
    static GPU_ROUTE_STATE: RefCell<GpuRouteState> = RefCell::new(GpuRouteState::default());
}

/// Resets the per-thread GPU map policy state for a new top-level route.
pub fn reset_gpu_route_state(policy: GpuPolicy) {
    GPU_ROUTE_STATE.with(|state| {
        *state.borrow_mut() = GpuRouteState {
            policy,
            ..GpuRouteState::default()
        };
    });
}

/// Returns the GPU status aggregated over every map build of the current
/// route on this thread, falling back to the supplied status when the route
/// stopped before any map was built.
#[must_use]
pub fn route_gpu_status(fallback: &GpuStatus) -> GpuStatus {
    GPU_ROUTE_STATE.with(|state| {
        let state = state.borrow();
        if state.builds == 0 {
            let mut status = fallback.clone();
            status.policy = state.policy;
            return status;
        }
        GpuStatus {
            attempted: state.attempted,
            used: state.used,
            adapter: state.adapter.clone(),
            backend: state.backend.clone(),
            device_type: state.device_type.clone(),
            driver: state.driver.clone(),
            failure: state.failure.clone(),
            policy: state.policy,
            policy_skips: state.policy_skips,
            policy_reason: state.policy_reason.clone(),
        }
    })
}

fn note_gpu_map_build(policy: GpuPolicy) -> u32 {
    GPU_ROUTE_STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.policy = policy;
        state.builds = state.builds.saturating_add(1);
        state.builds
    })
}

fn record_gpu_policy_skip(reason: &str) {
    GPU_ROUTE_STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.policy_skips = state.policy_skips.saturating_add(1);
        state.policy_reason = Some(reason.to_string());
    });
}

fn record_gpu_attempt(status: &GpuStatus) {
    if !status.attempted {
        return;
    }
    GPU_ROUTE_STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.attempted = true;
        state.adapter.clone_from(&status.adapter);
        state.backend.clone_from(&status.backend);
        state.device_type.clone_from(&status.device_type);
        state.driver.clone_from(&status.driver);
        state.used |= status.used;
        if status.used {
            state.failure = None;
        } else if status.failure.is_some() {
            state.failure.clone_from(&status.failure);
        }
    });
}

/// Evaluates the configured GPU policy for one map build.
///
/// `build_index` is one-based within the current route; `elements` is the map
/// size in layer-cells (`layers * grid.cells()`).
#[must_use]
pub fn evaluate_gpu_policy(
    options: &MapOptions,
    build_index: u32,
    elements: usize,
) -> GpuPolicyDecision {
    match options.effective_gpu_policy() {
        GpuPolicy::Off => GpuPolicyDecision::Disabled,
        GpuPolicy::Always => GpuPolicyDecision::Attempt,
        GpuPolicy::Auto => {
            if build_index < options.gpu_min_builds {
                return GpuPolicyDecision::AutoSkip(format!(
                    "auto GPU policy kept map build {build_index} of this route on the CPU because gpu_min_builds is {} (early builds stay on CPU)",
                    options.gpu_min_builds
                ));
            }
            let max_elements =
                usize::try_from(options.gpu_auto_max_elements.min(options.gpu_max_elements))
                    .unwrap_or(usize::MAX);
            let min_elements = options.gpu_auto_min_elements as usize;
            if elements < min_elements || elements > max_elements {
                return GpuPolicyDecision::AutoSkip(format!(
                    "auto GPU policy kept map build {build_index} on the CPU because {elements} layer-cells is outside the GPU-favorable window {min_elements}..={max_elements}"
                ));
            }
            GpuPolicyDecision::Attempt
        }
    }
}

/// Why the adaptive pitch or a coarsened pitch was chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridPitchReason {
    /// An explicit `grid_pitch_um` was requested.
    Explicit,
    /// The adaptive clearance-based pitch was used unchanged.
    Adaptive,
    /// The requested or adaptive pitch exceeded the per-layer cell cap.
    Coarsened,
    /// No positive clearance existed, so the adaptive upper bound was used.
    Fallback,
    /// The grid is an automatic finer-grid refinement attempt.
    Refinement,
}

impl GridPitchReason {
    /// Stable lower-case name used in structured results.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Explicit => "explicit",
            Self::Adaptive => "adaptive",
            Self::Coarsened => "coarsened",
            Self::Fallback => "fallback",
            Self::Refinement => "refinement",
        }
    }
}

/// Options that influence grid construction.
#[derive(Debug, Clone)]
pub struct MapOptions {
    /// Explicit grid pitch in board units, or `None` for the default.
    pub pitch: Option<i64>,
    /// Copper-to-board-edge clearance in board units.
    pub copper_to_edge: i64,
    /// Treat planes as obstacles for foreign nets.
    pub plane_as_obstacle: bool,
    /// Try GPU obstacle-map rasterization when the `gpu` feature is enabled.
    pub gpu: bool,
    /// Maximum cells on one layer before the grid pitch is coarsened.
    pub max_cells_per_layer: usize,
    /// Divisor applied to the minimum clearance for the adaptive pitch.
    pub adaptive_pitch_divisor: f64,
    /// Lower bound for the adaptive pitch in micrometres.
    pub adaptive_pitch_min_um: f64,
    /// Upper bound for the adaptive pitch and the no-clearance fallback in
    /// micrometres.
    pub adaptive_pitch_max_um: f64,
    /// GPU adapter name substring, or `None` for automatic selection.
    pub gpu_adapter: Option<String>,
    /// GPU backend selection.
    pub gpu_backend: GpuBackend,
    /// Maximum layer-cells allowed on the GPU.
    pub gpu_max_elements: u32,
    /// Maximum GPU work tiles per rasterization.
    pub gpu_max_tiles: usize,
    /// GPU rasterization policy when `gpu` is true: `auto`, `always` or `off`.
    pub gpu_policy: GpuPolicy,
    /// Map builds kept on the CPU before the auto policy may attempt the GPU
    /// (0 attempts from the first build).
    pub gpu_min_builds: u32,
    /// Lower bound of the auto-policy element window in layer-cells.
    pub gpu_auto_min_elements: u32,
    /// Upper bound of the auto-policy element window in layer-cells.
    pub gpu_auto_max_elements: u32,
    /// Maintain per-cell routed-copper occupancy counts so detailed searches
    /// can charge a present-congestion cost. Off by default; when off the
    /// obstacle maps allocate no occupancy surface and routing is unchanged.
    pub present_congestion: bool,
}

impl Default for MapOptions {
    fn default() -> Self {
        Self {
            pitch: None,
            copper_to_edge: 0,
            plane_as_obstacle: false,
            gpu: cfg!(feature = "gpu"),
            max_cells_per_layer: DEFAULT_MAX_CELLS_PER_LAYER,
            adaptive_pitch_divisor: DEFAULT_ADAPTIVE_PITCH_DIVISOR,
            adaptive_pitch_min_um: DEFAULT_ADAPTIVE_PITCH_MIN_UM,
            adaptive_pitch_max_um: DEFAULT_ADAPTIVE_PITCH_MAX_UM,
            gpu_adapter: None,
            gpu_backend: GpuBackend::Auto,
            gpu_max_elements: DEFAULT_GPU_MAX_ELEMENTS,
            gpu_max_tiles: DEFAULT_GPU_MAX_TILES,
            gpu_policy: GpuPolicy::Auto,
            gpu_min_builds: DEFAULT_GPU_MIN_BUILDS,
            gpu_auto_min_elements: DEFAULT_GPU_AUTO_MIN_ELEMENTS,
            gpu_auto_max_elements: DEFAULT_GPU_AUTO_MAX_ELEMENTS,
            present_congestion: false,
        }
    }
}

impl MapOptions {
    /// Effective GPU rasterization policy after applying the `gpu` switch.
    #[must_use]
    pub const fn effective_gpu_policy(&self) -> GpuPolicy {
        if self.gpu {
            self.gpu_policy
        } else {
            GpuPolicy::Off
        }
    }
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
        Self::build_with_reason(board, options).0
    }

    fn build_with_reason(board: &Board, options: &MapOptions) -> (Grid, GridPitchReason) {
        let bbox = board_bbox(board);
        let max_cells = options.max_cells_per_layer.max(1);
        let (mut pitch, mut reason) = if let Some(pitch) = options.pitch {
            (pitch.max(1), GridPitchReason::Explicit)
        } else {
            default_pitch(board, options)
        };
        let mut coarsened = false;
        loop {
            let grid = grid_from_bbox(bbox, pitch);
            let cells = grid.width.saturating_mul(grid.height);
            if cells <= max_cells {
                if coarsened {
                    reason = GridPitchReason::Coarsened;
                }
                return (grid, reason);
            }
            coarsened = true;
            let factor = (f64_from_usize(cells) / f64_from_usize(max_cells))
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

fn default_pitch(board: &Board, options: &MapOptions) -> (i64, GridPitchReason) {
    let units_per_micrometer = board.resolution.units_per_micrometer();
    let minimum_clearance = board
        .classes
        .iter()
        .map(|class| class.clearance)
        .chain(std::iter::once(board.default_clearance))
        .filter(|clearance| *clearance > 0)
        .min();
    let minimum = options.adaptive_pitch_min_um.max(f64::MIN_POSITIVE);
    let maximum = options.adaptive_pitch_max_um.max(minimum);
    let divisor =
        if options.adaptive_pitch_divisor.is_finite() && options.adaptive_pitch_divisor > 0.0 {
            options.adaptive_pitch_divisor
        } else {
            DEFAULT_ADAPTIVE_PITCH_DIVISOR
        };
    let (pitch_micrometers, reason) =
        minimum_clearance.map_or((maximum, GridPitchReason::Fallback), |clearance| {
            (
                (f64_from_i64(clearance) / units_per_micrometer / divisor).clamp(minimum, maximum),
                GridPitchReason::Adaptive,
            )
        });
    (
        round_to_i64(pitch_micrometers * units_per_micrometer).max(1),
        reason,
    )
}

pub(crate) fn board_bbox(board: &Board) -> BBox {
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
    /// Present-congestion load of routed copper, indexed by
    /// `layer * cells + cell`. Counts routed traces and vias whose trace-side
    /// clearance footprint (clearance + half the class width + the same
    /// one-pitch conservative margin used for the blocked trace map) covers the
    /// cell; routed vias use the same trace-side footprint. Static board copper
    /// is not counted, and the vector is empty unless
    /// `MapOptions::present_congestion` is enabled.
    pub present: Vec<u16>,
}

impl ObstacleMap {
    fn new(grid: Grid, layers: usize) -> Self {
        let size = grid.cells().saturating_mul(layers);
        Self {
            grid,
            blocked: vec![0; size],
            via_blocked: vec![0; size],
            present: Vec::new(),
        }
    }

    /// Allocates the present-congestion load surface.
    fn enable_present(&mut self) {
        self.present = vec![0; self.blocked.len()];
    }

    /// Returns the present-congestion load of a cell.
    #[must_use]
    pub fn present_load(&self, layer: usize, cell: usize) -> u32 {
        let index = layer.saturating_mul(self.grid.cells()).saturating_add(cell);
        u32::from(self.present.get(index).copied().unwrap_or(0))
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

    fn mark_pad_trace(
        &mut self,
        layer: usize,
        shape: &Shape,
        inflate: i64,
        value: u32,
        force: bool,
    ) {
        // The caller supplies the full pad inflation, including the per-pad
        // safety margin chosen by `pad_trace_margins`.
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

    fn mark_present(&mut self, layer: usize, shape: &Shape, inflate: i64) {
        let base = layer.saturating_mul(self.grid.cells());
        let grid = &self.grid;
        let present = &mut self.present;
        let mut visit = |cell: usize| {
            let index = base.saturating_add(cell);
            if let Some(slot) = present.get_mut(index) {
                *slot = slot.saturating_add(1);
            }
        };
        visit_shape_cells(grid, shape, inflate, &mut visit);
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
#[derive(Debug)]
pub struct MapSet {
    /// Shared grid.
    pub grid: Grid,
    /// Maps indexed by net class.
    pub maps: Vec<ObstacleMap>,
    /// Largest via radius in the board.
    pub via_radius: i64,
    /// Via radius selected for each net class.
    pub class_via_radii: Vec<i64>,
    /// Number of net-class maps rasterized on the GPU.
    pub gpu_maps: usize,
    /// GPU adapter and fallback details.
    pub gpu_status: GpuStatus,
    /// Via DFM policy active for this map set.
    dfm: DfmOptions,
    /// Unique identity of this map snapshot, used to invalidate device caches.
    pub(crate) snapshot_id: u64,
    /// Monotonic mutation counter, bumped by every map mutation.
    pub(crate) snapshot_version: u64,
}

/// Allocates a process-unique map-set snapshot identity.
fn next_snapshot_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl Clone for MapSet {
    fn clone(&self) -> Self {
        // Clones are mutated independently, so they must never share a cache
        // identity with the map they were cloned from.
        Self {
            grid: self.grid,
            maps: self.maps.clone(),
            via_radius: self.via_radius,
            class_via_radii: self.class_via_radii.clone(),
            gpu_maps: self.gpu_maps,
            gpu_status: self.gpu_status.clone(),
            dfm: self.dfm.clone(),
            snapshot_id: next_snapshot_id(),
            snapshot_version: self.snapshot_version,
        }
    }
}

impl MapSet {
    /// Active via DFM policy.
    #[must_use]
    pub fn dfm(&self) -> &DfmOptions {
        &self.dfm
    }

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
        self.snapshot_version = self.snapshot_version.wrapping_add(1);
        let shape = Shape::Path {
            points: trace.points.clone(),
            radius: trace.width / 2,
        };
        for (class, map) in self.maps.iter_mut().enumerate() {
            let via_radius = self
                .class_via_radii
                .get(class)
                .copied()
                .unwrap_or(self.via_radius);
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
                via_clearance + via_radius,
                net_value(trace.net),
                false,
            );
            if !map.present.is_empty() {
                let present_inflate = trace_clearance
                    .saturating_add(width / 2)
                    .saturating_add(self.grid.pitch);
                map.mark_present(trace.layer, &shape, present_inflate);
            }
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
        self.snapshot_version = self.snapshot_version.wrapping_add(1);
        let shape = Shape::Circle {
            center: via.center,
            radius: definition.radius,
        };
        for (class, map) in self.maps.iter_mut().enumerate() {
            let via_radius = self
                .class_via_radii
                .get(class)
                .copied()
                .unwrap_or(self.via_radius);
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
                    via_clearance + via_radius,
                    net_value(via.net),
                    false,
                );
                if !map.present.is_empty() {
                    let present_inflate = trace_clearance
                        .saturating_add(width / 2)
                        .saturating_add(self.grid.pitch);
                    map.mark_present(*layer, &shape, present_inflate);
                }
            }
        }
        self.mark_via_hole(board, via);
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

    /// Marks routed traces and vias as hard obstacles on every class map.
    /// The dense-bus recovery uses this on the protected bus routes so a soft
    /// detour for a displaced foreign connection searches around them instead
    /// of treating their copper as ordinary foreign copper.
    pub fn add_blocked_copper(&mut self, board: &Board, traces: &[Trace], vias: &[Via]) {
        self.snapshot_version = self.snapshot_version.wrapping_add(1);
        for trace in traces {
            let Some(net) = board.nets.get(trace.net) else {
                continue;
            };
            let shape = Shape::Path {
                points: trace.points.clone(),
                radius: trace.width / 2,
            };
            for (class, map) in self.maps.iter_mut().enumerate() {
                let via_radius = self
                    .class_via_radii
                    .get(class)
                    .copied()
                    .unwrap_or(self.via_radius);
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
                    HARD_BLOCK,
                    true,
                );
                map.mark_via(
                    trace.layer,
                    &shape,
                    via_clearance + via_radius,
                    HARD_BLOCK,
                    true,
                );
            }
        }
        for via in vias {
            let Some(definition) = board.vias.get(via.def) else {
                continue;
            };
            if board.nets.get(via.net).is_none() {
                continue;
            }
            let shape = Shape::Circle {
                center: via.center,
                radius: definition.radius,
            };
            for (class, map) in self.maps.iter_mut().enumerate() {
                let via_radius = self
                    .class_via_radii
                    .get(class)
                    .copied()
                    .unwrap_or(self.via_radius);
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
                        HARD_BLOCK,
                        true,
                    );
                    map.mark_via(*layer, &shape, via_clearance + via_radius, HARD_BLOCK, true);
                }
            }
            self.mark_via_hole(board, via);
        }
    }

    /// Applies via-in-pad, pad-touching and hole-spacing constraints to every
    /// class map. Existing placed vias get their drill keepout rasterized so
    /// later via transitions cannot overlap their holes.
    pub fn apply_dfm(&mut self, board: &Board, dfm: &DfmOptions) {
        self.snapshot_version = self.snapshot_version.wrapping_add(1);
        self.dfm = dfm.clone();
        if !dfm.via_touching_pad || !dfm.via_in_pad {
            let grid = self.grid;
            for (class, map) in self.maps.iter_mut().enumerate() {
                let via_radius = self
                    .class_via_radii
                    .get(class)
                    .copied()
                    .unwrap_or(self.via_radius)
                    .saturating_add(1);
                for pad in &board.pads {
                    if !pad.is_smd {
                        continue;
                    }
                    if !dfm.via_touching_pad {
                        map.mark_via(pad.layer, &pad.shape, via_radius, HARD_BLOCK, true);
                    } else if !dfm.via_in_pad
                        && let Some((x0, x1, y0, y1)) = grid.bbox_cells(pad.shape.bbox())
                    {
                        let base = pad.layer.saturating_mul(grid.cells());
                        for y in y0..=y1 {
                            for x in x0..=x1 {
                                let cell = y * grid.width + x;
                                if pad.shape.contains_point(grid.center(cell))
                                    && let Some(slot) =
                                        map.via_blocked.get_mut(base.saturating_add(cell))
                                {
                                    *slot = HARD_BLOCK;
                                }
                            }
                        }
                    }
                }
            }
        }
        let placed_vias = board.placed_vias.clone();
        for via in &placed_vias {
            self.mark_via_hole(board, via);
        }
    }

    fn mark_via_hole(&mut self, board: &Board, via: &Via) {
        let Some(definition) = board.vias.get(via.def) else {
            return;
        };
        let Some(hole_radius) = self.dfm.hole_radius_for(board, via.def) else {
            return;
        };
        let Some(max_hole_radius) = self.dfm.max_hole_radius(board) else {
            return;
        };
        let reach = hole_radius
            .saturating_add(self.dfm.hole_to_hole_clearance.max(0))
            .saturating_add(max_hole_radius);
        if reach <= 0 {
            return;
        }
        let shape = Shape::Circle {
            center: via.center,
            radius: reach,
        };
        for (layer, _) in &definition.shapes {
            for map in &mut self.maps {
                map.mark_via(*layer, &shape, 0, HARD_BLOCK, true);
            }
        }
    }
}

/// Builds the routing grid without rasterizing obstacles.
#[must_use]
pub fn build_grid(board: &Board, options: &MapOptions) -> Grid {
    GridBuilder::build(board, options)
}

/// Builds the routing grid and reports why its pitch was chosen.
#[must_use]
pub fn build_grid_with_reason(board: &Board, options: &MapOptions) -> (Grid, GridPitchReason) {
    GridBuilder::build_with_reason(board, options)
}

/// Returns whether a grid at `pitch` fits within the per-layer cell limit
/// without coarsening.
#[must_use]
pub fn pitch_fits_cell_limit(board: &Board, pitch: i64, max_cells_per_layer: usize) -> bool {
    let grid = grid_from_bbox(board_bbox(board), pitch.max(1));
    grid.cells() <= max_cells_per_layer.max(1)
}

/// Builds the obstacle maps for a board.
#[must_use]
pub fn build_mapset(board: &Board, options: &MapOptions) -> MapSet {
    build_mapset_inner(board, options, None)
}

/// Builds the obstacle maps for a board, rasterizing classes on a rayon pool.
#[must_use]
pub fn build_mapset_parallel(board: &Board, options: &MapOptions, pool: &ThreadPool) -> MapSet {
    build_mapset_inner(board, options, Some(pool))
}

fn build_mapset_inner(board: &Board, options: &MapOptions, pool: Option<&ThreadPool>) -> MapSet {
    let grid = GridBuilder::build(board, options);
    let layers = board.layers.len().max(1);
    let classes = board.classes.len().max(1);
    let inside = inside_mask(&grid, &board.outlines);
    let via_radius = board.vias.iter().map(|via| via.radius).max().unwrap_or(0);
    let class_via_radii: Vec<i64> = (0..classes)
        .map(|class| class_via_radius(board, class, via_radius))
        .collect();
    let effective_policy = options.effective_gpu_policy();
    let build_index = note_gpu_map_build(effective_policy);
    let elements = layers.saturating_mul(grid.cells());
    let decision = evaluate_gpu_policy(options, build_index, elements);
    let mut gpu_status = GpuStatus {
        policy: effective_policy,
        ..GpuStatus::default()
    };
    if let GpuPolicyDecision::AutoSkip(reason) = &decision {
        gpu_status.policy_skips = 1;
        gpu_status.policy_reason = Some(reason.clone());
        record_gpu_policy_skip(reason);
    }
    #[cfg(feature = "gpu")]
    if matches!(&decision, GpuPolicyDecision::Attempt) {
        let (maps, status) =
            crate::gpu::build_maps(board, options, grid, layers, classes, &inside, via_radius);
        gpu_status = status;
        gpu_status.policy = effective_policy;
        record_gpu_attempt(&gpu_status);
        if let Some(mut maps) = maps {
            if options.present_congestion {
                for map in &mut maps {
                    map.enable_present();
                }
            }
            if options.plane_as_obstacle {
                for (class, map) in maps.iter_mut().enumerate() {
                    let class_via = class_via_radii.get(class).copied().unwrap_or(via_radius);
                    add_planes(map, board, class, class_via);
                }
            }
            return MapSet {
                grid,
                maps,
                via_radius,
                class_via_radii,
                gpu_maps: classes,
                gpu_status,
                dfm: DfmOptions::default(),
                snapshot_id: next_snapshot_id(),
                snapshot_version: 0,
            };
        }
    }
    #[cfg(not(feature = "gpu"))]
    if matches!(&decision, GpuPolicyDecision::Attempt) {
        gpu_status = gpu_feature_missing_status(options);
        gpu_status.policy = effective_policy;
        record_gpu_attempt(&gpu_status);
    }
    let build = |class: usize| {
        let class_via = class_via_radius(board, class, via_radius);
        let mut map = ObstacleMap::new(grid, layers);
        if options.present_congestion {
            map.enable_present();
        }
        initialize_outline(&mut map, &inside);
        add_outline_clearance(&mut map, board, class, options, class_via);
        add_keepouts(&mut map, board, class, class_via);
        add_pads(&mut map, board, class, class_via);
        add_existing_copper(&mut map, board, class, class_via);
        if options.plane_as_obstacle {
            add_planes(&mut map, board, class, class_via);
        }
        map
    };
    let maps = if let Some(pool) = pool.filter(|_| classes > 1) {
        pool.install(|| (0..classes).into_par_iter().map(build).collect())
    } else {
        (0..classes).map(build).collect()
    };
    MapSet {
        grid,
        maps,
        via_radius,
        class_via_radii,
        gpu_maps: 0,
        gpu_status,
        dfm: DfmOptions::default(),
        snapshot_id: next_snapshot_id(),
        snapshot_version: 0,
    }
}

/// Returns the via radius used for via-clearance obstacles in one class map.
/// A class with a selected via that spans every signal layer can use that
/// smaller radius; otherwise the board-wide largest radius is kept as a safe
/// fallback for layer transitions that may choose another definition.
pub(crate) fn class_via_radius(board: &Board, class: usize, fallback: i64) -> i64 {
    let Some(index) = board.classes.get(class).and_then(|entry| entry.use_via) else {
        return fallback;
    };
    let Some(via) = board.vias.get(index) else {
        return fallback;
    };
    let signal_layers: Vec<usize> = board
        .layers
        .iter()
        .enumerate()
        .filter_map(|(index, layer)| layer.signal.then_some(index))
        .collect();
    if signal_layers.len() <= 1
        || signal_layers
            .iter()
            .all(|layer| via.shapes.iter().any(|(entry, _)| entry == layer))
    {
        via.radius
    } else {
        fallback
    }
}

#[cfg(any(not(feature = "gpu"), test))]
fn gpu_feature_missing_status(options: &MapOptions) -> GpuStatus {
    GpuStatus {
        attempted: true,
        policy: options.effective_gpu_policy(),
        failure: Some(format!(
            "this binary was built without the gpu feature (requested gpu_adapter={:?}, gpu_backend={}, gpu_max_elements={}, gpu_max_tiles={})",
            options.gpu_adapter,
            options.gpu_backend.as_str(),
            options.gpu_max_elements,
            options.gpu_max_tiles
        )),
        ..GpuStatus::default()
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

/// Chooses the pad-halo safety margin for every pad of one routing class.
///
/// Most pads keep a full grid pitch to cover the midpoint of an axis-aligned
/// step between cell centers. A pad whose center is already covered by a
/// foreign pad's full-pitch halo is in a dense pad row: keeping the full pitch
/// there can seal the only legal escape corridor along the row and turn the
/// pad's own cells into `HARD_BLOCK`. Those pads (and the foreign pads that
/// cover them) use half a pitch instead. Pads that are not crowded keep the
/// full margin, so ordinary boards keep their previous map.
pub(crate) fn pad_trace_margins(board: &Board, class: usize, pitch: i64) -> Vec<i64> {
    let width = board.class_width(class);
    let count = board.pads.len();
    let mut full = Vec::with_capacity(count);
    for pad in &board.pads {
        let item = board.pad_clearance_item(pad);
        let local = board.pad_local_clearance(pad);
        let clearance = board.clearance_to_item(class, item).max(local);
        full.push(clearance.saturating_add(width / 2).saturating_add(pitch));
    }
    let mut reduced = vec![false; count];
    for first in 0..count {
        let Some(a) = board.pads.get(first) else {
            continue;
        };
        let a_center = a.shape.report_center();
        let a_point = BBox::new(a_center, a_center);
        for second in (first + 1)..count {
            let Some(b) = board.pads.get(second) else {
                continue;
            };
            if a.layer != b.layer {
                continue;
            }
            if a.net.is_some() && a.net == b.net {
                continue;
            }
            if a.net.is_none() && b.net.is_none() {
                continue;
            }
            let b_center = b.shape.report_center();
            let b_point = BBox::new(b_center, b_center);
            let b_covers_a = b.shape.bbox().expanded(full[second]).intersects(a_point)
                && b.shape.contains_inflated(a_center, full[second]);
            let a_covers_b = a.shape.bbox().expanded(full[first]).intersects(b_point)
                && a.shape.contains_inflated(b_center, full[first]);
            if b_covers_a || a_covers_b {
                reduced[first] = true;
                reduced[second] = true;
            }
        }
    }
    let half = pitch / 2;
    reduced
        .into_iter()
        .map(|crowded| if crowded { half } else { pitch })
        .collect()
}

fn add_pads(map: &mut ObstacleMap, board: &Board, class: usize, via_radius: i64) {
    let width = board.class_width(class);
    let margins = pad_trace_margins(board, class, map.grid.pitch);
    for (index, pad) in board.pads.iter().enumerate() {
        let pad_item = board.pad_clearance_item(pad);
        let local_clearance = board.pad_local_clearance(pad);
        let trace_clearance = board
            .clearance_to_item(class, pad_item)
            .max(local_clearance);
        let via_clearance = board
            .clearance_between(board.via_clearance_for_class(class), pad_item)
            .max(local_clearance);
        let via_geometry_margin = pad_via_geometry_margin(board, &pad.shape);
        let value = pad.net.map_or(HARD_BLOCK, net_value);
        map.mark_pad_trace(
            pad.layer,
            &pad.shape,
            trace_clearance + width / 2 + margins.get(index).copied().unwrap_or(0),
            value,
            true,
        );
        map.mark_via(
            pad.layer,
            &pad.shape,
            via_clearance + via_radius + via_geometry_margin,
            value,
            true,
        );
    }
}

/// Extra via-centre margin for pad shapes that Specctra stores as chord
/// approximations of rounded arcs. The trace map already has a grid-pitch
/// buffer; the via map does not, so a small fixed margin keeps vias out of the
/// exact `KiCad` round-rectangle corner.
pub(crate) fn pad_via_geometry_margin(board: &Board, shape: &Shape) -> i64 {
    match shape {
        Shape::Polygon { points } if points.len() > 4 => {
            round_to_i64(10.0 * board.resolution.units_per_micrometer())
        }
        _ => 0,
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
    let base = layer.saturating_mul(grid.cells());
    let mut visit = |cell: usize| {
        let index = base.saturating_add(cell);
        if let Some(slot) = buffer.get_mut(index) {
            *slot = next_value(*slot, value, force);
        }
    };
    visit_shape_cells(grid, shape, inflate, &mut visit);
}

fn mark_buffer_preserve(
    buffer: &mut [u32],
    grid: &Grid,
    layer: usize,
    shape: &Shape,
    inflate: i64,
    value: u32,
) {
    let base = layer.saturating_mul(grid.cells());
    let mut visit = |cell: usize| {
        let index = base.saturating_add(cell);
        if let Some(slot) = buffer.get_mut(index)
            && (*slot == 0 || *slot == value)
        {
            *slot = value;
        }
    };
    visit_shape_cells(grid, shape, inflate, &mut visit);
}

fn visit_shape_cells<F: FnMut(usize)>(grid: &Grid, shape: &Shape, inflate: i64, visit: &mut F) {
    if let Shape::Path { points, radius } = shape {
        let reach = radius.saturating_add(inflate);
        if reach < 0 {
            return;
        }
        for pair in points.windows(2) {
            let (Some(&start), Some(&end)) = (pair.first(), pair.get(1)) else {
                continue;
            };
            visit_segment_cells(grid, start, end, reach, visit);
        }
    } else {
        let Some((x0, x1, y0, y1)) = grid.bbox_cells(shape.bbox().expanded(inflate)) else {
            return;
        };
        visit_bbox_cells(grid, x0, x1, y0, y1, |cell, center| {
            if shape.contains_inflated(center, inflate) {
                visit(cell);
            }
        });
    }
}

fn visit_bbox_cells<F: FnMut(usize, Point)>(
    grid: &Grid,
    x0: usize,
    x1: usize,
    y0: usize,
    y1: usize,
    mut visit: F,
) {
    let pitch = grid.pitch;
    let half = pitch / 2;
    let mut center_y = grid
        .origin
        .y
        .saturating_add(i64::try_from(y0).unwrap_or(0).saturating_mul(pitch))
        .saturating_add(half);
    let start_x = grid
        .origin
        .x
        .saturating_add(i64::try_from(x0).unwrap_or(0).saturating_mul(pitch))
        .saturating_add(half);
    for y in y0..=y1 {
        let row_base = y.saturating_mul(grid.width);
        let mut center_x = start_x;
        for x in x0..=x1 {
            visit(row_base + x, Point::new(center_x, center_y));
            center_x = center_x.saturating_add(pitch);
        }
        center_y = center_y.saturating_add(pitch);
    }
}

fn visit_segment_cells<F: FnMut(usize)>(
    grid: &Grid,
    start: Point,
    end: Point,
    reach: i64,
    visit: &mut F,
) {
    if reach < 0 {
        return;
    }
    let Some((_, _, y0, y1)) = grid.bbox_cells(BBox::new(start, end).expanded(reach)) else {
        return;
    };
    let mut sx = i128::from(start.x);
    let mut sy = i128::from(start.y);
    let mut ex = i128::from(end.x);
    let mut ey = i128::from(end.y);
    if sy > ey {
        std::mem::swap(&mut sx, &mut ex);
        std::mem::swap(&mut sy, &mut ey);
    }
    let pitch = grid.pitch;
    let pitch_i = i128::from(pitch);
    let half = i128::from(pitch / 2);
    let origin_x = i128::from(grid.origin.x);
    let reach_i = i128::from(reach);
    let width_i = i128::try_from(grid.width).unwrap_or(i128::MAX);
    let mut center_y = grid
        .origin
        .y
        .saturating_add(i64::try_from(y0).unwrap_or(0).saturating_mul(pitch))
        .saturating_add(pitch / 2);
    for y in y0..=y1 {
        let cy = i128::from(center_y);
        let (min_x, max_x) = if sy == ey {
            if (cy - sy).abs() > reach_i {
                center_y = center_y.saturating_add(pitch);
                continue;
            }
            (sx.min(ex), sx.max(ex))
        } else {
            if cy + reach_i < sy || cy - reach_i > ey {
                center_y = center_y.saturating_add(pitch);
                continue;
            }
            let low = (cy - reach_i).max(sy);
            let high = (cy + reach_i).min(ey);
            let dy = ey - sy;
            let dx = ex - sx;
            let low_num = sx * dy + dx * (low - sy);
            let high_num = sx * dy + dx * (high - sy);
            let low_floor = low_num.div_euclid(dy);
            let high_floor = high_num.div_euclid(dy);
            let low_ceil = -((-low_num).div_euclid(dy));
            let high_ceil = -((-high_num).div_euclid(dy));
            (low_floor.min(high_floor), low_ceil.max(high_ceil))
        };
        let lower_world = min_x - reach_i - origin_x - half - pitch_i;
        let upper_world = max_x + reach_i - origin_x - half + pitch_i;
        let left_i = lower_world.div_euclid(pitch_i);
        let right_i = upper_world.div_euclid(pitch_i);
        if right_i >= 0 && left_i < width_i {
            let left = clamp_cell_i128(left_i, grid.width);
            let right = clamp_cell_i128(right_i, grid.width);
            let row_base = y.saturating_mul(grid.width);
            let mut center_x = grid
                .origin
                .x
                .saturating_add(i64::try_from(left).unwrap_or(0).saturating_mul(pitch))
                .saturating_add(pitch / 2);
            for x in left..=right {
                if point_segment_within(Point::new(center_x, center_y), start, end, reach) {
                    visit(row_base + x);
                }
                center_x = center_x.saturating_add(pitch);
            }
        }
        center_y = center_y.saturating_add(pitch);
    }
}

fn clamp_cell_i128(value: i128, width: usize) -> usize {
    let width_i = i128::try_from(width).unwrap_or(i128::MAX);
    if width_i <= 0 {
        return 0;
    }
    let clamped = value.max(0).min(width_i - 1);
    usize::try_from(clamped).unwrap_or(0)
}

fn next_value(current: u32, value: u32, force: bool) -> u32 {
    // `force` marks a hard obstacle (edge, keepout or pad) rather than
    // existing copper. Neither kind may unblock the board edge: a pad halo
    // that reaches the edge-clearance band is promoted to `HARD_BLOCK` instead
    // of claiming those cells for the pad's net, so no trace can route through
    // the band.
    if force {
        if current == 0 || current == value {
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
    reason = "grid sizes are bounded by DEFAULT_MAX_CELLS_PER_LAYER"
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
    use crate::model::{Board, Layer, Net, NetClass, Pad, PinKey, Resolution, Trace, Unit, ViaDef};

    use super::{
        DEFAULT_ADAPTIVE_PITCH_DIVISOR, DEFAULT_ADAPTIVE_PITCH_MAX_UM,
        DEFAULT_ADAPTIVE_PITCH_MIN_UM, DEFAULT_GPU_AUTO_MAX_ELEMENTS,
        DEFAULT_GPU_AUTO_MIN_ELEMENTS, DEFAULT_GPU_MAX_ELEMENTS, DEFAULT_GPU_MAX_TILES,
        DEFAULT_GPU_MIN_BUILDS, DEFAULT_MAX_CELLS_PER_LAYER, EDGE_BLOCK, GpuBackend, GpuPolicy,
        GpuPolicyDecision, GpuStatus, HARD_BLOCK, MapOptions, build_grid_with_reason, build_mapset,
        evaluate_gpu_policy, net_value, reset_gpu_route_state, route_gpu_status,
    };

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
            pad_local_clearances: std::collections::HashMap::new(),
        }
    }

    #[test]
    fn adaptive_pitch_options_control_pitch_and_report_reason() {
        let mut board = empty_board();
        let options = MapOptions::default();
        let (grid, reason) = build_grid_with_reason(&board, &options);
        assert_eq!(reason, super::GridPitchReason::Adaptive);
        assert_eq!(grid.pitch, 250);

        let explicit = MapOptions {
            pitch: Some(200),
            ..options.clone()
        };
        let (grid, reason) = build_grid_with_reason(&board, &explicit);
        assert_eq!(reason, super::GridPitchReason::Explicit);
        assert_eq!(grid.pitch, 200);

        let bounded = MapOptions {
            adaptive_pitch_min_um: 50.0,
            adaptive_pitch_max_um: 60.0,
            ..options.clone()
        };
        let (grid, reason) = build_grid_with_reason(&board, &bounded);
        assert_eq!(reason, super::GridPitchReason::Adaptive);
        assert_eq!(grid.pitch, 500);

        board.default_clearance = 0;
        let (grid, reason) = build_grid_with_reason(&board, &options);
        assert_eq!(reason, super::GridPitchReason::Fallback);
        assert_eq!(grid.pitch, 1000);

        let coarsened = MapOptions {
            pitch: Some(1),
            max_cells_per_layer: 16,
            ..options.clone()
        };
        let (_, reason) = build_grid_with_reason(&board, &coarsened);
        assert_eq!(reason, super::GridPitchReason::Coarsened);
    }

    #[test]
    fn missing_gpu_feature_reports_a_specific_reason() {
        let status = super::gpu_feature_missing_status(&MapOptions::default());
        assert!(status.attempted);
        assert!(
            status
                .failure
                .as_deref()
                .is_some_and(|reason| reason.contains("built without the gpu feature"))
        );
    }

    #[test]
    fn gpu_policy_defaults_and_parsing() {
        assert_eq!(GpuPolicy::parse("auto"), Ok(GpuPolicy::Auto));
        assert_eq!(GpuPolicy::parse("ALWAYS"), Ok(GpuPolicy::Always));
        assert_eq!(GpuPolicy::parse("off"), Ok(GpuPolicy::Off));
        assert!(GpuPolicy::parse("sometimes").is_err());
        let defaults = MapOptions::default();
        assert_eq!(defaults.gpu_policy, GpuPolicy::Auto);
        assert_eq!(defaults.gpu_min_builds, DEFAULT_GPU_MIN_BUILDS);
        assert_eq!(
            defaults.gpu_auto_min_elements,
            DEFAULT_GPU_AUTO_MIN_ELEMENTS
        );
        assert_eq!(
            defaults.gpu_auto_max_elements,
            DEFAULT_GPU_AUTO_MAX_ELEMENTS
        );
        assert_eq!(
            defaults.effective_gpu_policy(),
            if cfg!(feature = "gpu") {
                GpuPolicy::Auto
            } else {
                GpuPolicy::Off
            }
        );
    }

    #[test]
    fn gpu_auto_policy_is_lazy_and_uses_the_element_window() {
        let options = MapOptions {
            gpu: true,
            gpu_policy: GpuPolicy::Auto,
            gpu_min_builds: 8,
            gpu_auto_min_elements: 1_000_000,
            gpu_auto_max_elements: 20_000_000,
            ..MapOptions::default()
        };
        assert!(matches!(
            evaluate_gpu_policy(&options, 1, 5_000_000),
            GpuPolicyDecision::AutoSkip(reason) if reason.contains("gpu_min_builds")
        ));
        assert!(matches!(
            evaluate_gpu_policy(&options, 7, 5_000_000),
            GpuPolicyDecision::AutoSkip(_)
        ));
        assert_eq!(
            evaluate_gpu_policy(&options, 8, 5_000_000),
            GpuPolicyDecision::Attempt
        );
        assert!(matches!(
            evaluate_gpu_policy(&options, 8, 999_999),
            GpuPolicyDecision::AutoSkip(reason) if reason.contains("outside")
        ));
        assert!(matches!(
            evaluate_gpu_policy(&options, 8, 20_000_001),
            GpuPolicyDecision::AutoSkip(reason) if reason.contains("outside")
        ));
        let capped = MapOptions {
            gpu_max_elements: 5_000_000,
            ..options.clone()
        };
        assert!(matches!(
            evaluate_gpu_policy(&capped, 8, 6_000_000),
            GpuPolicyDecision::AutoSkip(_)
        ));
        let off = MapOptions {
            gpu_policy: GpuPolicy::Off,
            ..options.clone()
        };
        assert_eq!(
            evaluate_gpu_policy(&off, 8, 5_000_000),
            GpuPolicyDecision::Disabled
        );
        let disabled = MapOptions {
            gpu: false,
            gpu_policy: GpuPolicy::Always,
            ..options.clone()
        };
        assert_eq!(
            evaluate_gpu_policy(&disabled, 1, 5_000_000),
            GpuPolicyDecision::Disabled
        );
        let always = MapOptions {
            gpu_policy: GpuPolicy::Always,
            ..options.clone()
        };
        assert_eq!(
            evaluate_gpu_policy(&always, 1, 5_000_000),
            GpuPolicyDecision::Attempt
        );
        let zero_min = MapOptions {
            gpu_min_builds: 0,
            ..options.clone()
        };
        assert_eq!(
            evaluate_gpu_policy(&zero_min, 1, 5_000_000),
            GpuPolicyDecision::Attempt
        );
    }

    #[test]
    fn gpu_auto_policy_keeps_the_first_map_build_on_cpu() {
        let board = empty_board();
        let options = MapOptions {
            gpu: true,
            gpu_policy: GpuPolicy::Auto,
            gpu_min_builds: 8,
            ..MapOptions::default()
        };
        reset_gpu_route_state(options.effective_gpu_policy());
        let maps = build_mapset(&board, &options);
        assert_eq!(maps.gpu_maps, 0);
        assert!(!maps.gpu_status.attempted);
        assert!(!maps.gpu_status.used);
        assert_eq!(maps.gpu_status.policy, GpuPolicy::Auto);
        assert_eq!(maps.gpu_status.policy_skips, 1);
        assert!(
            maps.gpu_status
                .policy_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("gpu_min_builds"))
        );
        let aggregate = route_gpu_status(&GpuStatus::default());
        assert!(!aggregate.attempted);
        assert!(!aggregate.used);
        assert_eq!(aggregate.policy, GpuPolicy::Auto);
        assert_eq!(aggregate.policy_skips, 1);
        assert!(aggregate.policy_reason.is_some());
    }

    #[test]
    fn gpu_off_policy_does_not_count_policy_skips() {
        let board = empty_board();
        let options = MapOptions {
            gpu: false,
            ..MapOptions::default()
        };
        reset_gpu_route_state(options.effective_gpu_policy());
        let maps = build_mapset(&board, &options);
        assert_eq!(maps.gpu_maps, 0);
        assert_eq!(maps.gpu_status.policy, GpuPolicy::Off);
        assert_eq!(maps.gpu_status.policy_skips, 0);
        assert!(maps.gpu_status.policy_reason.is_none());
        assert!(!maps.gpu_status.attempted);
        let aggregate = route_gpu_status(&GpuStatus::default());
        assert_eq!(aggregate.policy, GpuPolicy::Off);
        assert_eq!(aggregate.policy_skips, 0);
    }

    #[test]
    fn board_edge_block_is_never_overridden() {
        // A pad halo is a forced net mark, but it must not turn a board-edge
        // clearance cell into passable copper for the pad's net.
        assert_eq!(
            super::next_value(EDGE_BLOCK, net_value(7), true),
            HARD_BLOCK
        );
        assert_eq!(super::next_value(EDGE_BLOCK, HARD_BLOCK, true), HARD_BLOCK);
        // Re-marking the edge keeps the edge marker.
        assert_eq!(super::next_value(EDGE_BLOCK, EDGE_BLOCK, true), EDGE_BLOCK);
        // Free and same-net cells still take the marked value, and a foreign
        // net still becomes a hard block.
        assert_eq!(super::next_value(0, net_value(7), true), net_value(7));
        assert_eq!(
            super::next_value(net_value(7), net_value(7), true),
            net_value(7)
        );
        assert_eq!(
            super::next_value(net_value(3), net_value(7), true),
            HARD_BLOCK
        );
    }

    #[test]
    fn edge_near_same_net_pad_halo_does_not_unblock_board_edge() -> Result<(), String> {
        let mut board = empty_board();
        board.classes.push(NetClass {
            name: "default".to_string(),
            width: 100,
            clearance: 100,
            nets: vec![0],
            explicit_clearance: false,
            use_via: None,
            via_drill: None,
        });
        board.nets.push(Net {
            name: "GND".to_string(),
            class: 0,
            pins: Vec::new(),
            fromto: Vec::new(),
        });
        board.pads.push(Pad {
            net: Some(0),
            pin: PinKey {
                component: "J1".to_string(),
                pin: "5".to_string(),
            },
            layer: 0,
            is_smd: true,
            shape: Shape::Circle {
                center: Point::new(450, 5_000),
                radius: 200,
            },
        });
        let options = MapOptions {
            pitch: Some(100),
            copper_to_edge: 200,
            gpu: false,
            ..MapOptions::default()
        };
        let maps = build_mapset(&board, &options);
        let grid = maps.grid;
        let map = maps.for_class(0);
        // The pad halo reaches the left board-edge clearance band while the
        // cell is outside the actual pad copper. The pad's own net must not
        // be able to route through the edge band there.
        let edge_cell = grid
            .cell_of(Point::new(250, 5_050))
            .ok_or("edge cell missing")?;
        assert_eq!(map.value(0, edge_cell), HARD_BLOCK);
        assert!(
            !map.trace_passable(0, edge_cell, 0),
            "pad halo must not make board-edge cells trace-passable for its net"
        );
        // The same halo outside the edge band still belongs to the pad's net.
        let halo_cell = grid
            .cell_of(Point::new(750, 5_050))
            .ok_or("halo cell missing")?;
        assert_eq!(map.value(0, halo_cell), net_value(0));
        assert!(map.trace_passable(0, halo_cell, 0));
        Ok(())
    }

    #[test]
    fn fine_pitch_pad_row_keeps_escape_corridor_passable() -> Result<(), String> {
        let mut board = empty_board();
        board.outlines = vec![vec![
            Point::new(0, 0),
            Point::new(40_000, 0),
            Point::new(40_000, 30_000),
            Point::new(0, 30_000),
        ]];
        board.default_width = 2_540;
        board.default_clearance = 2_540;
        board.classes.push(NetClass {
            name: "default".to_string(),
            width: 2_540,
            clearance: 2_540,
            nets: vec![0, 1, 2],
            explicit_clearance: false,
            use_via: None,
            via_drill: None,
        });
        // 0.54 mm pitch (5400 units at 10 units/um) with 0.3 mm pads and a
        // 10 um grid. The middle pad centre must align with a grid cell so
        // the full-pitch and half-pitch margins differ at that cell.
        for (index, (offset, name)) in [(0_i64, "A"), (5_400, "B"), (10_800, "C")]
            .into_iter()
            .enumerate()
        {
            board.nets.push(Net {
                name: name.to_string(),
                class: 0,
                pins: Vec::new(),
                fromto: Vec::new(),
            });
            board.pads.push(Pad {
                net: Some(index),
                pin: PinKey {
                    component: format!("P{index}"),
                    pin: "1".to_string(),
                },
                layer: 0,
                is_smd: true,
                shape: Shape::Polygon {
                    points: vec![
                        Point::new(9_950 + offset - 1_500, 15_000),
                        Point::new(9_950 + offset + 1_500, 15_000),
                        Point::new(9_950 + offset + 1_500, 25_000),
                        Point::new(9_950 + offset - 1_500, 25_000),
                    ],
                },
            });
        }
        let options = MapOptions {
            pitch: Some(100),
            copper_to_edge: 0,
            gpu: false,
            ..MapOptions::default()
        };
        let maps = build_mapset(&board, &options);
        let grid = maps.grid;
        let map = maps.for_class(0);
        // Full-pitch margin: 0.15 pad half + 0.254 clearance + 0.127 trace
        // half + 0.01 grid = 0.541 mm > 0.54 mm, so the neighbouring halo
        // covers the middle pad centre. Half-pitch margin is 0.536 mm, which
        // leaves the centre cell passable. The old code did not reduce the
        // margin here and made the middle pad's cells HARD_BLOCK.
        let middle = grid
            .cell_of(Point::new(15_350, 20_000))
            .ok_or("middle pad cell missing")?;
        assert_eq!(
            map.value(0, middle),
            net_value(1),
            "middle pad must stay passable for its own net"
        );
        assert!(map.trace_passable(0, middle, 1));
        // The gap between two pads is still blocked for foreign nets.
        let gap = grid
            .cell_of(Point::new(12_650, 20_000))
            .ok_or("gap cell missing")?;
        assert!(
            !map.trace_passable(0, gap, 1),
            "the inter-pad gap must remain blocked for a foreign net"
        );
        Ok(())
    }

    #[test]
    fn local_pad_clearance_blocks_foreign_copper_cells() {
        let mut board = empty_board();
        board.nets.push(Net {
            name: "A".to_string(),
            class: 0,
            pins: Vec::new(),
            fromto: Vec::new(),
        });
        board.nets.push(Net {
            name: "B".to_string(),
            class: 0,
            pins: Vec::new(),
            fromto: Vec::new(),
        });
        board.classes.push(NetClass {
            name: "default".to_string(),
            width: 100,
            clearance: 100,
            nets: vec![0, 1],
            explicit_clearance: false,
            use_via: None,
            via_drill: None,
        });
        let pin = PinKey {
            component: "P1".to_string(),
            pin: "1".to_string(),
        };
        board.pads.push(Pad {
            net: Some(0),
            pin: pin.clone(),
            layer: 0,
            is_smd: true,
            shape: Shape::Circle {
                center: Point::new(5_000, 5_000),
                radius: 500,
            },
        });
        let options = MapOptions {
            pitch: Some(100),
            gpu: false,
            ..MapOptions::default()
        };
        let base = build_mapset(&board, &options);
        let Some(cell) = base.grid.cell_of(Point::new(5_750, 4_950)) else {
            panic!("test cell must be inside grid");
        };
        assert!(
            base.for_class(0).trace_passable(0, cell, 1),
            "base clearance should leave the cell free"
        );
        board.pad_local_clearances.insert(pin, 300);
        let local = build_mapset(&board, &options);
        assert!(
            !local.for_class(0).trace_passable(0, cell, 1),
            "the local clearance floor must block the foreign cell"
        );
    }

    #[test]
    fn class_via_radius_uses_selected_spanning_via() {
        let mut board = empty_board();
        board.layers.push(Layer {
            name: "B.Cu".to_string(),
            signal: true,
        });
        let via_shape = |radius| Shape::Circle {
            center: Point::new(0, 0),
            radius,
        };
        board.vias.push(ViaDef {
            name: "small".to_string(),
            shapes: vec![(0, via_shape(2_300)), (1, via_shape(2_300))],
            radius: 2_300,
            drill: Some(3_000),
        });
        board.vias.push(ViaDef {
            name: "large".to_string(),
            shapes: vec![(0, via_shape(4_000)), (1, via_shape(4_000))],
            radius: 4_000,
            drill: Some(4_000),
        });
        board.classes.push(NetClass {
            name: "small_class".to_string(),
            width: 100,
            clearance: 100,
            nets: Vec::new(),
            explicit_clearance: false,
            use_via: Some(0),
            via_drill: None,
        });
        board.classes.push(NetClass {
            name: "fallback_class".to_string(),
            width: 100,
            clearance: 100,
            nets: Vec::new(),
            explicit_clearance: false,
            use_via: None,
            via_drill: None,
        });
        let fallback = 4_000;
        assert_eq!(super::class_via_radius(&board, 0, fallback), 2_300);
        assert_eq!(super::class_via_radius(&board, 1, fallback), 4_000);
        // A selected via that does not span every signal layer keeps the
        // conservative board-wide fallback.
        board.vias[0].shapes.pop();
        assert_eq!(super::class_via_radius(&board, 0, fallback), 4_000);
    }

    #[test]
    fn parallel_map_build_matches_sequential() -> Result<(), String> {
        let mut board = empty_board();
        for index in 0..2 {
            board.classes.push(crate::model::NetClass {
                name: format!("C{index}"),
                width: 100,
                clearance: 100,
                nets: Vec::new(),
                explicit_clearance: false,
                use_via: None,
                via_drill: None,
            });
        }
        let options = MapOptions {
            pitch: Some(200),
            copper_to_edge: 0,
            plane_as_obstacle: false,
            max_cells_per_layer: DEFAULT_MAX_CELLS_PER_LAYER,
            adaptive_pitch_divisor: DEFAULT_ADAPTIVE_PITCH_DIVISOR,
            adaptive_pitch_min_um: DEFAULT_ADAPTIVE_PITCH_MIN_UM,
            adaptive_pitch_max_um: DEFAULT_ADAPTIVE_PITCH_MAX_UM,
            gpu_adapter: None,
            gpu_backend: GpuBackend::Auto,
            gpu_max_elements: DEFAULT_GPU_MAX_ELEMENTS,
            gpu_max_tiles: DEFAULT_GPU_MAX_TILES,
            gpu: false,
            gpu_policy: crate::grid::GpuPolicy::Auto,
            gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
            gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
            gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
            present_congestion: false,
        };
        let sequential = build_mapset(&board, &options);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .map_err(|error| error.to_string())?;
        let parallel = super::build_mapset_parallel(&board, &options, &pool);
        assert_eq!(sequential.grid, parallel.grid);
        assert_eq!(sequential.via_radius, parallel.via_radius);
        assert_eq!(sequential.maps.len(), parallel.maps.len());
        for (left, right) in sequential.maps.iter().zip(&parallel.maps) {
            assert_eq!(left.blocked, right.blocked);
            assert_eq!(left.via_blocked, right.via_blocked);
        }
        Ok(())
    }

    #[test]
    fn corridor_marking_matches_bbox_marking() {
        let grid = super::Grid {
            origin: Point::new(-200, -150),
            pitch: 50,
            width: 80,
            height: 60,
        };
        let shapes = [
            Shape::Path {
                points: vec![Point::new(0, 0), Point::new(3_000, 0)],
                radius: 80,
            },
            Shape::Path {
                points: vec![Point::new(0, 0), Point::new(0, 2_500)],
                radius: 60,
            },
            Shape::Path {
                points: vec![Point::new(0, 0), Point::new(3_200, 2_100)],
                radius: 70,
            },
            Shape::Path {
                points: vec![Point::new(0, 2_500), Point::new(3_000, 100)],
                radius: 90,
            },
            Shape::Path {
                points: vec![
                    Point::new(100, 100),
                    Point::new(1_500, 100),
                    Point::new(2_100, 2_000),
                    Point::new(3_500, 2_000),
                ],
                radius: 50,
            },
        ];
        let cells = grid.cells();
        for shape in shapes {
            for inflate in [0_i64, 40, 120] {
                for force in [false, true] {
                    let mut expected = vec![0_u32; cells];
                    let mut actual = vec![0_u32; cells];
                    if let Some((x0, x1, y0, y1)) = grid.bbox_cells(shape.bbox().expanded(inflate))
                    {
                        for y in y0..=y1 {
                            for x in x0..=x1 {
                                let cell = y * grid.width + x;
                                let center = grid.center(cell);
                                if shape.contains_inflated(center, inflate) {
                                    expected[cell] =
                                        super::next_value(expected[cell], net_value(3), force);
                                }
                            }
                        }
                    }
                    super::mark_buffer(&mut actual, &grid, 0, &shape, inflate, net_value(3), force);
                    assert_eq!(
                        actual, expected,
                        "shape={shape:?} inflate={inflate} force={force}"
                    );
                }
            }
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
                max_cells_per_layer: DEFAULT_MAX_CELLS_PER_LAYER,
                adaptive_pitch_divisor: DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                adaptive_pitch_min_um: DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                adaptive_pitch_max_um: DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                gpu_adapter: None,
                gpu_backend: GpuBackend::Auto,
                gpu_max_elements: DEFAULT_GPU_MAX_ELEMENTS,
                gpu_max_tiles: DEFAULT_GPU_MAX_TILES,
                gpu: false,
                gpu_policy: crate::grid::GpuPolicy::Auto,
                gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                present_congestion: false,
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
            use_via: None,
            via_drill: None,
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
                max_cells_per_layer: DEFAULT_MAX_CELLS_PER_LAYER,
                adaptive_pitch_divisor: DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                adaptive_pitch_min_um: DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                adaptive_pitch_max_um: DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                gpu_adapter: None,
                gpu_backend: GpuBackend::Auto,
                gpu_max_elements: DEFAULT_GPU_MAX_ELEMENTS,
                gpu_max_tiles: DEFAULT_GPU_MAX_TILES,
                gpu: false,
                gpu_policy: crate::grid::GpuPolicy::Auto,
                gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                present_congestion: false,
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

    #[cfg(feature = "gpu")]
    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one synthetic board exercises every rasterizer shape and phase"
    )]
    fn gpu_map_build_matches_cpu_rasterizer() {
        use crate::geom::Point;
        use crate::model::{
            ClearanceMatrix, Keepout, Layer, Net, NetClass, Pad, PinKey, Plane, Trace, Via, ViaDef,
        };

        fn pin(component: &str, pin: &str) -> PinKey {
            PinKey {
                component: component.to_string(),
                pin: pin.to_string(),
            }
        }
        fn circle(x: i64, y: i64, radius: i64) -> Shape {
            Shape::Circle {
                center: Point::new(x, y),
                radius,
            }
        }
        fn rect(x: i64, y: i64, width: i64, height: i64) -> Shape {
            Shape::Polygon {
                points: vec![
                    Point::new(x, y),
                    Point::new(x + width, y),
                    Point::new(x + width, y + height),
                    Point::new(x, y + height),
                ],
            }
        }

        let mut board = empty_board();
        board.layers = vec![
            Layer {
                name: "F.Cu".to_string(),
                signal: true,
            },
            Layer {
                name: "B.Cu".to_string(),
                signal: true,
            },
        ];
        board.outlines = vec![vec![
            Point::new(0, 0),
            Point::new(48_000, 0),
            Point::new(48_000, 36_000),
            Point::new(0, 36_000),
        ]];
        board.classes = vec![
            NetClass {
                name: "default".to_string(),
                width: 200,
                clearance: 200,
                nets: vec![0, 1],
                explicit_clearance: false,
                use_via: None,
                via_drill: None,
            },
            NetClass {
                name: "power".to_string(),
                width: 600,
                clearance: 500,
                nets: vec![2],
                explicit_clearance: true,
                use_via: None,
                via_drill: None,
            },
            NetClass {
                name: "fine".to_string(),
                width: 120,
                clearance: 150,
                nets: vec![3],
                explicit_clearance: true,
                use_via: None,
                via_drill: None,
            },
        ];
        board.clearance_matrix = ClearanceMatrix::default();
        board.nets = vec![
            Net {
                name: "N0".to_string(),
                class: 0,
                pins: Vec::new(),
                fromto: Vec::new(),
            },
            Net {
                name: "N1".to_string(),
                class: 2,
                pins: Vec::new(),
                fromto: Vec::new(),
            },
            Net {
                name: "N2".to_string(),
                class: 1,
                pins: Vec::new(),
                fromto: Vec::new(),
            },
            Net {
                name: "N3".to_string(),
                class: 2,
                pins: Vec::new(),
                fromto: Vec::new(),
            },
        ];
        board.vias = vec![ViaDef {
            name: "via0".to_string(),
            shapes: vec![(0, circle(0, 0, 300)), (1, circle(0, 0, 300))],
            radius: 300,
            drill: None,
        }];
        board.pads = vec![
            Pad {
                net: Some(0),
                pin: pin("U1", "1"),
                layer: 0,
                is_smd: true,
                shape: circle(1_500, 1_500, 650),
            },
            Pad {
                net: Some(1),
                pin: pin("U1", "2"),
                layer: 0,
                is_smd: true,
                shape: rect(9_500, 6_500, 1_800, 900),
            },
            Pad {
                net: Some(0),
                pin: pin("U1", "3"),
                layer: 0,
                is_smd: true,
                shape: Shape::Polygon {
                    points: vec![
                        Point::new(18_000, 6_000),
                        Point::new(21_000, 6_200),
                        Point::new(20_400, 9_500),
                        Point::new(17_600, 8_300),
                    ],
                },
            },
            Pad {
                net: Some(2),
                pin: pin("U1", "4"),
                layer: 0,
                is_smd: true,
                shape: circle(20_500, 7_000, 900),
            },
            Pad {
                net: None,
                pin: pin("U1", "5"),
                layer: 1,
                is_smd: true,
                shape: rect(30_000, 8_000, 1_400, 1_000),
            },
            Pad {
                net: Some(3),
                pin: pin("U1", "6"),
                layer: 1,
                is_smd: true,
                shape: Shape::Path {
                    points: vec![Point::new(6_000, 25_000), Point::new(10_000, 25_000)],
                    radius: 350,
                },
            },
        ];
        board.keepouts = vec![
            Keepout {
                name: String::new(),
                layers: vec![0, 1],
                shape: rect(26_000, 17_000, 4_000, 2_500),
            },
            Keepout {
                name: String::new(),
                layers: vec![0],
                shape: Shape::Polygon {
                    points: vec![
                        Point::new(33_000, 22_000),
                        Point::new(37_500, 23_500),
                        Point::new(35_000, 27_500),
                        Point::new(32_000, 26_000),
                    ],
                },
            },
        ];
        board.traces = vec![
            Trace {
                net: 0,
                layer: 0,
                width: 400,
                points: vec![
                    Point::new(3_000, 4_500),
                    Point::new(14_000, 4_500),
                    Point::new(15_000, 7_000),
                    Point::new(15_000, 12_000),
                ],
                protected: false,
            },
            Trace {
                net: 1,
                layer: 0,
                width: 240,
                points: vec![Point::new(11_000, 7_500), Point::new(17_000, 10_500)],
                protected: false,
            },
            Trace {
                net: 3,
                layer: 1,
                width: 180,
                points: vec![Point::new(4_000, 30_000), Point::new(20_000, 30_000)],
                protected: false,
            },
        ];
        board.placed_vias = vec![
            Via {
                net: 0,
                def: 0,
                center: Point::new(24_000, 4_500),
                protected: false,
            },
            Via {
                net: 2,
                def: 0,
                center: Point::new(24_500, 4_500),
                protected: false,
            },
        ];
        board.planes = vec![Plane {
            net: 2,
            layer: 1,
            shape: Shape::Polygon {
                points: vec![
                    Point::new(2_000, 2_000),
                    Point::new(44_000, 2_000),
                    Point::new(44_000, 15_000),
                    Point::new(2_000, 15_000),
                ],
            },
        }];

        for plane_as_obstacle in [false, true] {
            let options = MapOptions {
                pitch: Some(400),
                copper_to_edge: 800,
                plane_as_obstacle,
                gpu: false,
                max_cells_per_layer: DEFAULT_MAX_CELLS_PER_LAYER,
                adaptive_pitch_divisor: DEFAULT_ADAPTIVE_PITCH_DIVISOR,
                adaptive_pitch_min_um: DEFAULT_ADAPTIVE_PITCH_MIN_UM,
                adaptive_pitch_max_um: DEFAULT_ADAPTIVE_PITCH_MAX_UM,
                gpu_adapter: None,
                gpu_backend: GpuBackend::Auto,
                gpu_max_elements: DEFAULT_GPU_MAX_ELEMENTS,
                gpu_max_tiles: DEFAULT_GPU_MAX_TILES,
                gpu_policy: crate::grid::GpuPolicy::Auto,
                gpu_min_builds: crate::grid::DEFAULT_GPU_MIN_BUILDS,
                gpu_auto_min_elements: crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS,
                gpu_auto_max_elements: crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS,
                present_congestion: false,
            };
            let grid = super::build_grid(&board, &options);
            let layers = board.layers.len().max(1);
            let classes = board.classes.len().max(1);
            let inside = super::inside_mask(&grid, &board.outlines);
            let via_radius = board.vias.iter().map(|via| via.radius).max().unwrap_or(0);
            let expected = build_mapset(&board, &options);
            let Some(mut actual) = crate::gpu::build_maps_for_test(
                &board, &options, grid, layers, classes, &inside, via_radius,
            ) else {
                eprintln!("GPU adapter unavailable; skipping equivalence check");
                return;
            };
            if plane_as_obstacle {
                for (class, map) in actual.iter_mut().enumerate() {
                    super::add_planes(map, &board, class, via_radius);
                }
            }
            assert_eq!(expected.maps.len(), actual.len());
            for (class, (cpu, gpu)) in expected.maps.iter().zip(&actual).enumerate() {
                for (layer, cell) in
                    (0..layers).flat_map(|layer| (0..grid.cells()).map(move |cell| (layer, cell)))
                {
                    let cpu_value = cpu.value(layer, cell);
                    let gpu_value = gpu.value(layer, cell);
                    assert_eq!(
                        gpu_value,
                        cpu_value,
                        "blocked mismatch class={class} layer={layer} cell={cell} at {}",
                        grid.center(cell).x
                    );
                    let cpu_via = cpu.via_passable(layer, cell, usize::MAX);
                    let gpu_via = gpu.via_passable(layer, cell, usize::MAX);
                    assert_eq!(
                        gpu_via, cpu_via,
                        "via mismatch class={class} layer={layer} cell={cell}"
                    );
                    let index = layer * grid.cells() + cell;
                    assert_eq!(
                        gpu.via_blocked[index], cpu.via_blocked[index],
                        "raw via mismatch class={class} layer={layer} cell={cell}"
                    );
                }
            }
        }
    }

    fn present_board() -> Board {
        let mut board = empty_board();
        board.classes.push(NetClass {
            name: "default".to_string(),
            width: 100,
            clearance: 100,
            nets: vec![0, 1],
            explicit_clearance: false,
            use_via: None,
            via_drill: None,
        });
        for name in ["A", "B"] {
            board.nets.push(Net {
                name: name.to_string(),
                class: 0,
                pins: Vec::new(),
                fromto: Vec::new(),
            });
        }
        board
    }

    #[test]
    fn present_congestion_tracks_routed_copper_without_changing_blocks() -> Result<(), String> {
        let mut board = present_board();
        // Static (pre-existing) copper is a hard obstacle but not a routed
        // copper load: present congestion only prices newly routed copper.
        board.traces.push(Trace {
            net: 1,
            layer: 0,
            width: 100,
            points: vec![Point::new(1_000, 8_500), Point::new(9_000, 8_500)],
            protected: false,
        });
        let off_options = MapOptions {
            pitch: Some(100),
            gpu: false,
            present_congestion: false,
            ..MapOptions::default()
        };
        let on_options = MapOptions {
            present_congestion: true,
            ..off_options.clone()
        };
        let mut off = build_mapset(&board, &off_options);
        let mut on = build_mapset(&board, &on_options);
        assert_eq!(off.for_class(0).present.len(), 0);
        assert_eq!(on.for_class(0).present.len(), on.grid.cells());
        assert!(
            on.for_class(0).present.iter().all(|&load| load == 0),
            "static board copper must not contribute present load"
        );
        assert_eq!(
            on.for_class(0).blocked,
            off.for_class(0).blocked,
            "enabling the present surface must not change blocked cells"
        );
        let static_cell = on
            .grid
            .cell_of(Point::new(5_000, 8_500))
            .ok_or("static trace cell missing")?;
        assert_eq!(on.for_class(0).value(0, static_cell), net_value(1));
        assert_eq!(on.for_class(0).present_load(0, static_cell), 0);

        // Routed copper increments the load and leaves blocked/via_blocked
        // semantics identical to a map built without the surface.
        let routed = Trace {
            net: 0,
            layer: 0,
            width: 100,
            points: vec![Point::new(2_000, 5_000), Point::new(8_000, 5_000)],
            protected: false,
        };
        off.add_trace(&board, &routed);
        on.add_trace(&board, &routed);
        assert_eq!(on.for_class(0).blocked, off.for_class(0).blocked);
        assert_eq!(on.for_class(0).via_blocked, off.for_class(0).via_blocked);
        let routed_cell = on
            .grid
            .cell_of(Point::new(5_000, 5_000))
            .ok_or("routed trace cell missing")?;
        let far_cell = on
            .grid
            .cell_of(Point::new(500, 500))
            .ok_or("far cell missing")?;
        assert!(on.for_class(0).present_load(0, routed_cell) > 0);
        assert_eq!(on.for_class(0).present_load(0, far_cell), 0);

        // A MapSet clone carries the exact load, and independent updates to
        // the clone and the original stay consistent.
        let mut clone = on.clone();
        let before = on.for_class(0).present.clone();
        assert_eq!(clone.for_class(0).present, before);
        let second = Trace {
            net: 1,
            layer: 0,
            width: 100,
            points: vec![Point::new(2_000, 6_000), Point::new(8_000, 6_000)],
            protected: false,
        };
        on.add_trace(&board, &second);
        assert_eq!(clone.for_class(0).present, before);
        clone.add_trace(&board, &second);
        assert_eq!(
            clone.for_class(0).present,
            on.for_class(0).present,
            "clone plus identical update must match the original load"
        );
        assert_eq!(clone.for_class(0).blocked, on.for_class(0).blocked);
        Ok(())
    }
}
