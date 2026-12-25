//! Optional `wgpu` compute rasterizer for obstacle maps.
//!
//! The CPU builds exact integer shape jobs and tiles, uploads them to a
//! Vulkan or DX12 device, and the WGSL kernels produce per-class blocked and
//! via-blocked maps. Results match the CPU rasterizer byte for byte; when no
//! suitable adapter is available, or limits/coordinates are outside the GPU
//! contract, the caller falls back to the CPU path.

use std::sync::{Mutex, OnceLock};

use crate::geom::{BBox, Shape, polygon_edges};
use crate::grid::{EDGE_BLOCK, Grid, HARD_BLOCK, MapOptions, ObstacleMap, net_value};
use crate::model::{Board, ClearanceItem};

const KIND_CIRCLE: i64 = 0;
const KIND_POLYGON: i64 = 1;
const KIND_SEGMENT: i64 = 2;
const MODE_STAMP: i64 = 0;
const MODE_NET: i64 = 1;
const JOB_WORDS: usize = 8;
const TILE_WORDS: usize = 5;
const WORKGROUP_SIZE: u32 = 64;
const MAX_GPU_ELEMENTS: u32 = 40_000_000;
const MAX_TILES: usize = 4_000_000;
const MIN_ELEMENT_CLASSES_COLD: u64 = 48_000_000;
const MIN_ELEMENT_CLASSES_WARM: u64 = 8_000_000;
/// Coordinates and inflation radii stay far inside this range so all signed
/// 64-bit differences, squares and dot products fit comfortably in `i64`.
const GPU_RANGE: i64 = 1 << 29;

static GPU: OnceLock<Result<GpuContext, String>> = OnceLock::new();
static GPU_BUILD_LOCK: Mutex<()> = Mutex::new(());

struct Pipelines {
    init: wgpu::ComputePipeline,
    mark: wgpu::ComputePipeline,
    finalize_pad: wgpu::ComputePipeline,
    finalize_copper: wgpu::ComputePipeline,
}

struct GpuContext {
    device: wgpu::Device,
    queue: wgpu::Queue,
    bind_group_layout: wgpu::BindGroupLayout,
    pipelines: Pipelines,
    dummy: wgpu::Buffer,
    limits: wgpu::Limits,
}

impl GpuContext {
    #[expect(
        clippy::too_many_lines,
        reason = "adapter selection and pipeline creation are one initialization sequence"
    )]
    fn init() -> Result<Self, String> {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::VULKAN | wgpu::Backends::DX12;
        let backends = descriptor.backends;
        let instance = wgpu::Instance::new(descriptor);
        let adapters = pollster::block_on(instance.enumerate_adapters(backends));
        let mut selected: Option<(u8, u8, wgpu::Adapter)> = None;
        for adapter in adapters {
            let info = adapter.get_info();
            let type_rank = match info.device_type {
                wgpu::DeviceType::DiscreteGpu => Some(0_u8),
                wgpu::DeviceType::IntegratedGpu => Some(1_u8),
                wgpu::DeviceType::VirtualGpu => Some(2_u8),
                wgpu::DeviceType::Other => Some(3_u8),
                wgpu::DeviceType::Cpu => None,
            };
            let Some(type_rank) = type_rank else {
                continue;
            };
            if !adapter.features().contains(wgpu::Features::SHADER_INT64) {
                continue;
            }
            let candidate_limits = adapter.limits();
            if candidate_limits.max_storage_buffers_per_shader_stage < 7
                || candidate_limits.max_compute_invocations_per_workgroup < WORKGROUP_SIZE
                || candidate_limits.max_compute_workgroups_per_dimension == 0
            {
                continue;
            }
            let backend_rank = u8::from(info.backend != wgpu::Backend::Vulkan);
            if selected
                .as_ref()
                .is_none_or(|(best_type, best_backend, _)| {
                    (type_rank, backend_rank) < (*best_type, *best_backend)
                })
            {
                selected = Some((type_rank, backend_rank, adapter));
            }
        }
        let adapter = selected
            .map(|(_, _, adapter)| adapter)
            .ok_or_else(|| "no hardware GPU adapter with SHADER_INT64".to_string())?;
        let limits = adapter.limits();
        let descriptor = wgpu::DeviceDescriptor {
            label: Some("rurouting-gpu"),
            required_features: wgpu::Features::SHADER_INT64,
            required_limits: limits.clone(),
            ..Default::default()
        };
        let (device, queue) = pollster::block_on(adapter.request_device(&descriptor))
            .map_err(|error| format!("cannot create GPU device: {error}"))?;

        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("rurouting obstacle rasterizer"),
            source: wgpu::ShaderSource::Wgsl(include_str!("gpu.wgsl").into()),
        });
        let entries: Vec<wgpu::BindGroupLayoutEntry> = (0..7)
            .map(|binding| wgpu::BindGroupLayoutEntry {
                binding,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage {
                        read_only: binding <= 4,
                    },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            })
            .collect();
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rurouting GPU map layout"),
            entries: &entries,
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("rurouting GPU map pipeline layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });
        let make_pipeline = |label: &'static str, entry_point: &'static str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(label),
                layout: Some(&pipeline_layout),
                module: &shader,
                entry_point: Some(entry_point),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: None,
            })
        };
        let pipelines = Pipelines {
            init: make_pipeline("rurouting GPU init", "init_state"),
            mark: make_pipeline("rurouting GPU mark", "mark_jobs"),
            finalize_pad: make_pipeline("rurouting GPU finalize pad", "finalize_pad"),
            finalize_copper: make_pipeline("rurouting GPU finalize copper", "finalize_copper"),
        };
        if pollster::block_on(scope.pop()).is_some() {
            return Err("GPU shader validation failed".to_string());
        }
        let dummy = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rurouting GPU dummy"),
            size: 64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&dummy, 0, &[0_u8; 64]);
        Ok(Self {
            device,
            queue,
            bind_group_layout,
            pipelines,
            dummy,
            limits,
        })
    }

    fn bind_group(&self, label: &'static str, buffers: &[&wgpu::Buffer; 7]) -> wgpu::BindGroup {
        let entries = [
            wgpu::BindGroupEntry {
                binding: 0,
                resource: buffers[0].as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: buffers[1].as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: buffers[2].as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: buffers[3].as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: buffers[4].as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: buffers[5].as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 6,
                resource: buffers[6].as_entire_binding(),
            },
        ];
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout: &self.bind_group_layout,
            entries: &entries,
        })
    }
}

#[derive(Debug, Clone, Copy)]
enum Phase {
    Stamp,
    Pad,
    Copper,
}

#[derive(Default)]
struct PhaseWork {
    jobs: Vec<i64>,
    tiles: Vec<u32>,
}

impl PhaseWork {
    fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }
}

#[derive(Default)]
struct TargetWork {
    vertices: Vec<i64>,
    stamp: PhaseWork,
    pad: PhaseWork,
    copper: PhaseWork,
}

struct ClassWork {
    trace: TargetWork,
    via: TargetWork,
}

struct SharedBuffers {
    params: wgpu::Buffer,
    state: wgpu::Buffer,
    scratch: wgpu::Buffer,
    staging: wgpu::Buffer,
    init_bind_group: wgpu::BindGroup,
    finalize_bind_group: wgpu::BindGroup,
    elements: u32,
    state_bytes: u64,
}

fn bytes_from_i64(values: &[i64]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(values.len() * 8);
    for value in values {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

fn bytes_from_u32(values: &[u32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(values.len() * 4);
    for value in values {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

fn fits_limits(size: u64, limits: &wgpu::Limits) -> bool {
    size <= limits.max_buffer_size && size <= limits.max_storage_buffer_binding_size
}

fn create_storage_buffer(
    context: &GpuContext,
    label: &'static str,
    bytes: u64,
    readback: bool,
) -> Option<wgpu::Buffer> {
    let mut usage = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST;
    if readback {
        usage |= wgpu::BufferUsages::COPY_SRC;
    }
    if !fits_limits(bytes, &context.limits) {
        return None;
    }
    Some(context.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: bytes,
        usage,
        mapped_at_creation: false,
    }))
}

fn upload_buffer(context: &GpuContext, label: &'static str, bytes: &[u8]) -> Option<wgpu::Buffer> {
    if bytes.is_empty() {
        return None;
    }
    let buffer = create_storage_buffer(context, label, bytes.len() as u64, false)?;
    context.queue.write_buffer(&buffer, 0, bytes);
    Some(buffer)
}

fn dispatch_linear(pass: &mut wgpu::ComputePass<'_>, items: u32, max_dim: u32) -> bool {
    let workgroups = items.div_ceil(WORKGROUP_SIZE);
    if workgroups == 0 {
        return true;
    }
    let x = workgroups.min(max_dim);
    let y = workgroups.div_ceil(x);
    if y > max_dim {
        return false;
    }
    pass.dispatch_workgroups(x, y, 1);
    true
}

struct PhaseResources {
    phase: Phase,
    _jobs: wgpu::Buffer,
    _tiles: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    dispatch: (u32, u32),
}

fn create_phase_resources(
    context: &GpuContext,
    shared: &SharedBuffers,
    vertices: &wgpu::Buffer,
    phase: Phase,
    work: &PhaseWork,
) -> Result<Option<PhaseResources>, ()> {
    if work.is_empty() {
        return Ok(None);
    }
    let max_dim = context.limits.max_compute_workgroups_per_dimension;
    let tile_count = u32::try_from(work.tiles.len() / TILE_WORDS).map_err(|_| ())?;
    let dispatch_x = tile_count.min(max_dim);
    let dispatch_y = tile_count.div_ceil(dispatch_x);
    if dispatch_y > max_dim {
        return Err(());
    }
    let padded = usize::try_from(dispatch_x * dispatch_y)
        .map_err(|_| ())?
        .saturating_mul(TILE_WORDS);
    let mut tiles_data = work.tiles.clone();
    tiles_data.resize(padded, u32::MAX);
    let job_bytes = bytes_from_i64(&work.jobs);
    let tile_bytes = bytes_from_u32(&tiles_data);
    let jobs = upload_buffer(context, "rurouting GPU jobs", &job_bytes).ok_or(())?;
    let tiles = upload_buffer(context, "rurouting GPU tiles", &tile_bytes).ok_or(())?;
    let bind_group = context.bind_group(
        "rurouting GPU mark",
        &[
            &shared.params,
            &context.dummy,
            &jobs,
            vertices,
            &tiles,
            &shared.state,
            &shared.scratch,
        ],
    );
    Ok(Some(PhaseResources {
        phase,
        _jobs: jobs,
        _tiles: tiles,
        bind_group,
        dispatch: (dispatch_x, dispatch_y),
    }))
}

fn read_state(context: &GpuContext, shared: &SharedBuffers, elements: usize) -> Option<Vec<u32>> {
    let slice = shared.staging.slice(..);
    let (sender, receiver) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        let _ = sender.send(result);
    });
    context
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .ok()?;
    receiver.recv().ok()?.ok()?;
    let view = slice.get_mapped_range().ok()?;
    let mut values = Vec::with_capacity(elements);
    let bytes: &[u8] = &view;
    for chunk in bytes.as_chunks::<4>().0 {
        values.push(u32::from_le_bytes(*chunk));
    }
    drop(view);
    shared.staging.unmap();
    Some(values)
}

fn run_target(context: &GpuContext, shared: &SharedBuffers, work: &TargetWork) -> Option<Vec<u32>> {
    let max_dim = context.limits.max_compute_workgroups_per_dimension;
    let vertices = if work.vertices.is_empty() {
        None
    } else {
        Some(upload_buffer(
            context,
            "rurouting GPU vertices",
            &bytes_from_i64(&work.vertices),
        )?)
    };
    let vertices = vertices.as_ref().unwrap_or(&context.dummy);
    let phases = [
        (Phase::Stamp, &work.stamp),
        (Phase::Pad, &work.pad),
        (Phase::Copper, &work.copper),
    ];
    let mut resources = Vec::new();
    for (phase, phase_work) in phases {
        let Some(resource) =
            create_phase_resources(context, shared, vertices, phase, phase_work).ok()?
        else {
            continue;
        };
        resources.push(resource);
    }
    let mut encoder = context
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("rurouting GPU rasterize"),
        });
    {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("rurouting GPU rasterize pass"),
            timestamp_writes: None,
        });
        pass.set_pipeline(&context.pipelines.init);
        pass.set_bind_group(0, &shared.init_bind_group, &[]);
        if !dispatch_linear(&mut pass, shared.elements, max_dim) {
            return None;
        }
        for resource in &resources {
            pass.set_pipeline(&context.pipelines.mark);
            pass.set_bind_group(0, &resource.bind_group, &[]);
            pass.dispatch_workgroups(resource.dispatch.0, resource.dispatch.1, 1);
            match resource.phase {
                Phase::Stamp => {}
                Phase::Pad => {
                    pass.set_pipeline(&context.pipelines.finalize_pad);
                    pass.set_bind_group(0, &shared.finalize_bind_group, &[]);
                    if !dispatch_linear(&mut pass, shared.elements, max_dim) {
                        return None;
                    }
                }
                Phase::Copper => {
                    pass.set_pipeline(&context.pipelines.finalize_copper);
                    pass.set_bind_group(0, &shared.finalize_bind_group, &[]);
                    if !dispatch_linear(&mut pass, shared.elements, max_dim) {
                        return None;
                    }
                }
            }
        }
    }
    encoder.copy_buffer_to_buffer(&shared.state, 0, &shared.staging, 0, shared.state_bytes);
    context.queue.submit(Some(encoder.finish()));
    let values = read_state(context, shared, shared.elements as usize)?;
    // Keep the per-phase upload buffers alive until after the readback.
    drop(resources);
    Some(values)
}

struct WorkBuilder<'a> {
    board: &'a Board,
    options: &'a MapOptions,
    grid: Grid,
    class: usize,
    layers: usize,
    via_radius: i64,
    pitch: i64,
    trace: TargetWork,
    via: TargetWork,
}

impl WorkBuilder<'_> {
    fn add_shape(
        &mut self,
        layer: usize,
        shape: &Shape,
        trace_inflate: i64,
        via_inflate: i64,
        phase: Phase,
        value: u32,
    ) -> Option<()> {
        if layer >= self.layers {
            return Some(());
        }
        let cells = self.grid.cells();
        let layer_base = u32::try_from(layer.checked_mul(cells)?).ok()?;
        add_shape_jobs(
            &mut self.trace,
            phase,
            shape,
            trace_inflate,
            layer_base,
            value,
            self.grid,
        )?;
        add_shape_jobs(
            &mut self.via,
            phase,
            shape,
            via_inflate,
            layer_base,
            value,
            self.grid,
        )?;
        Some(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "the phase order mirrors the CPU obstacle-map builder"
    )]
    fn build(mut self) -> Option<ClassWork> {
        let width = self.board.class_width(self.class);
        let outline_trace = self.options.copper_to_edge.max(
            self.board
                .clearance_to_item(self.class, ClearanceItem::Boundary),
        );
        let outline_via = self
            .options
            .copper_to_edge
            .max(self.board.clearance_between(
                self.board.via_clearance_for_class(self.class),
                ClearanceItem::Boundary,
            ));
        let trace_edge_inflate = outline_trace
            .saturating_add(width / 2)
            .saturating_add(self.pitch);
        let via_edge_inflate = outline_via.saturating_add(self.via_radius);
        for outline in &self.board.outlines {
            for (start, end) in polygon_edges(outline) {
                let shape = Shape::Path {
                    points: vec![start, end],
                    radius: 0,
                };
                for layer in 0..self.layers {
                    self.add_shape(
                        layer,
                        &shape,
                        trace_edge_inflate,
                        via_edge_inflate,
                        Phase::Stamp,
                        EDGE_BLOCK,
                    )?;
                }
            }
        }

        let keepout_trace = self
            .board
            .clearance_to_item(self.class, ClearanceItem::Area);
        let keepout_via = self.board.clearance_between(
            self.board.via_clearance_for_class(self.class),
            ClearanceItem::Area,
        );
        let keepout_trace_inflate = keepout_trace
            .saturating_add(width / 2)
            .saturating_add(self.pitch);
        let keepout_via_inflate = keepout_via.saturating_add(self.via_radius);
        for keepout in &self.board.keepouts {
            for &layer in &keepout.layers {
                self.add_shape(
                    layer,
                    &keepout.shape,
                    keepout_trace_inflate,
                    keepout_via_inflate,
                    Phase::Stamp,
                    HARD_BLOCK,
                )?;
            }
        }

        for pad in &self.board.pads {
            let item = self.board.pad_clearance_item(pad);
            let trace_clearance = self.board.clearance_to_item(self.class, item);
            let via_clearance = self
                .board
                .clearance_between(self.board.via_clearance_for_class(self.class), item);
            let trace_inflate = trace_clearance
                .saturating_add(width / 2)
                .saturating_add(self.pitch);
            let via_inflate = via_clearance.saturating_add(self.via_radius);
            let (phase, value) = match pad.net {
                Some(net) => (Phase::Pad, net_value(net)),
                None => (Phase::Stamp, HARD_BLOCK),
            };
            self.add_shape(
                pad.layer,
                &pad.shape,
                trace_inflate,
                via_inflate,
                phase,
                value,
            )?;
        }

        for trace in &self.board.traces {
            let Some(net) = self.board.nets.get(trace.net) else {
                continue;
            };
            let trace_clearance = self.board.clearance(self.class, net.class);
            let via_clearance = self.board.clearance_between(
                self.board.via_clearance_for_class(self.class),
                ClearanceItem::Trace(net.class),
            );
            let shape = Shape::Path {
                points: trace.points.clone(),
                radius: trace.width / 2,
            };
            self.add_shape(
                trace.layer,
                &shape,
                trace_clearance
                    .saturating_add(width / 2)
                    .saturating_add(self.pitch),
                via_clearance.saturating_add(self.via_radius),
                Phase::Copper,
                net_value(trace.net),
            )?;
        }
        for via in &self.board.placed_vias {
            let Some(definition) = self.board.vias.get(via.def) else {
                continue;
            };
            if self.board.nets.get(via.net).is_none() {
                continue;
            }
            let obstacle_via = self.board.via_clearance_item(via.net);
            let trace_clearance = self.board.clearance_to_item(self.class, obstacle_via);
            let via_clearance = self
                .board
                .clearance_between(self.board.via_clearance_for_class(self.class), obstacle_via);
            let shape = Shape::Circle {
                center: via.center,
                radius: definition.radius,
            };
            for (layer, _) in &definition.shapes {
                self.add_shape(
                    *layer,
                    &shape,
                    trace_clearance
                        .saturating_add(width / 2)
                        .saturating_add(self.pitch),
                    via_clearance.saturating_add(self.via_radius),
                    Phase::Copper,
                    net_value(via.net),
                )?;
            }
        }
        Some(ClassWork {
            trace: self.trace,
            via: self.via,
        })
    }
}

fn in_range(value: i64) -> bool {
    (-GPU_RANGE..=GPU_RANGE).contains(&value)
}

#[expect(
    clippy::too_many_lines,
    reason = "each shape kind has its own exact integer job encoding"
)]
fn add_shape_jobs(
    target: &mut TargetWork,
    phase: Phase,
    shape: &Shape,
    inflate: i64,
    layer_base: u32,
    value: u32,
    grid: Grid,
) -> Option<()> {
    if inflate < 0 || !in_range(inflate) {
        return None;
    }
    let mode = match phase {
        Phase::Stamp => MODE_STAMP,
        Phase::Pad | Phase::Copper => MODE_NET,
    };
    let value_i64 = i64::from(value);
    let layer_base_i64 = i64::from(layer_base);
    let (vertices, target_phase) = match phase {
        Phase::Stamp => (&mut target.vertices, &mut target.stamp),
        Phase::Pad => (&mut target.vertices, &mut target.pad),
        Phase::Copper => (&mut target.vertices, &mut target.copper),
    };
    match shape {
        Shape::Circle { center, radius } => {
            if *radius < 0 || !in_range(*radius) || *radius > GPU_RANGE - inflate {
                return None;
            }
            if !in_range(center.x) || !in_range(center.y) {
                return None;
            }
            let reach = *radius + inflate;
            if !(0..=GPU_RANGE).contains(&reach) {
                return None;
            }
            let (x0, x1, y0, y1) = grid.bbox_cells(shape.bbox().expanded(inflate))?;
            let base = u32::try_from(vertices.len()).ok()?;
            vertices.push(center.x);
            vertices.push(center.y);
            push_job(
                target_phase,
                JobSpec {
                    kind: KIND_CIRCLE,
                    mode,
                    value: value_i64,
                    base,
                    count: 1,
                    radius: *radius,
                    inflate,
                    layer_base: layer_base_i64,
                    bounds: (x0, x1, y0, y1),
                },
            )?;
        }
        Shape::Polygon { points } => {
            if points.is_empty() {
                return Some(());
            }
            if points
                .iter()
                .any(|point| !in_range(point.x) || !in_range(point.y))
            {
                return None;
            }
            let count = u32::try_from(points.len()).ok()?;
            let (x0, x1, y0, y1) = grid.bbox_cells(shape.bbox().expanded(inflate))?;
            let base = u32::try_from(vertices.len()).ok()?;
            for point in points {
                vertices.push(point.x);
                vertices.push(point.y);
            }
            push_job(
                target_phase,
                JobSpec {
                    kind: KIND_POLYGON,
                    mode,
                    value: value_i64,
                    base,
                    count,
                    radius: 0,
                    inflate,
                    layer_base: layer_base_i64,
                    bounds: (x0, x1, y0, y1),
                },
            )?;
        }
        Shape::Path { points, radius } => {
            if *radius < 0 || !in_range(*radius) || *radius > GPU_RANGE - inflate {
                return None;
            }
            if points
                .iter()
                .any(|point| !in_range(point.x) || !in_range(point.y))
            {
                return None;
            }
            let reach = *radius + inflate;
            if reach < 0 {
                return Some(());
            }
            if reach > GPU_RANGE {
                return None;
            }
            for pair in points.windows(2) {
                let (Some(&start), Some(&end)) = (pair.first(), pair.get(1)) else {
                    continue;
                };
                let Some((x0, x1, y0, y1)) = grid.bbox_cells(BBox::new(start, end).expanded(reach))
                else {
                    continue;
                };
                let base = u32::try_from(vertices.len()).ok()?;
                vertices.push(start.x);
                vertices.push(start.y);
                vertices.push(end.x);
                vertices.push(end.y);
                push_job(
                    target_phase,
                    JobSpec {
                        kind: KIND_SEGMENT,
                        mode,
                        value: value_i64,
                        base,
                        count: 2,
                        radius: reach,
                        inflate: 0,
                        layer_base: layer_base_i64,
                        bounds: (x0, x1, y0, y1),
                    },
                )?;
            }
        }
    }
    Some(())
}

#[derive(Clone, Copy)]
struct JobSpec {
    kind: i64,
    mode: i64,
    value: i64,
    base: u32,
    count: u32,
    radius: i64,
    inflate: i64,
    layer_base: i64,
    bounds: (usize, usize, usize, usize),
}

fn push_job(phase: &mut PhaseWork, job: JobSpec) -> Option<()> {
    let job_index = u32::try_from(phase.jobs.len() / JOB_WORDS).ok()?;
    let (x0, x1, y0, y1) = job.bounds;
    let x0 = u32::try_from(x0).ok()?;
    let x1 = u32::try_from(x1).ok()?;
    let y0 = u32::try_from(y0).ok()?;
    let y1 = u32::try_from(y1).ok()?;
    let tile_count = (usize::try_from(x1 - x0).ok()? / 8 + 1)
        .checked_mul(usize::try_from(y1 - y0).ok()? / 8 + 1)?;
    if phase.tiles.len() / TILE_WORDS + tile_count > MAX_TILES {
        return None;
    }
    phase.jobs.extend_from_slice(&[
        job.kind,
        job.mode,
        job.value,
        i64::from(job.base),
        i64::from(job.count),
        job.radius,
        job.inflate,
        job.layer_base,
    ]);
    let mut y = y0;
    while y <= y1 {
        let bottom = (y + 7).min(y1);
        let mut x = x0;
        while x <= x1 {
            let right = (x + 7).min(x1);
            phase
                .tiles
                .extend_from_slice(&[job_index, x, y, right, bottom]);
            if right == x1 {
                break;
            }
            x = right + 1;
        }
        if bottom == y1 {
            break;
        }
        y = bottom + 1;
    }
    Some(())
}

fn grid_params(grid: Grid, elements: u32) -> Option<[i64; 8]> {
    let first_x = grid.origin.x.checked_add(grid.pitch / 2)?;
    let first_y = grid.origin.y.checked_add(grid.pitch / 2)?;
    let last_offset_x = i64::try_from(grid.width.checked_sub(1)?)
        .ok()?
        .checked_mul(grid.pitch)?;
    let last_offset_y = i64::try_from(grid.height.checked_sub(1)?)
        .ok()?
        .checked_mul(grid.pitch)?;
    let last_x = first_x.checked_add(last_offset_x)?;
    let last_y = first_y.checked_add(last_offset_y)?;
    if !in_range(first_x)
        || !in_range(first_y)
        || !in_range(last_x)
        || !in_range(last_y)
        || grid.pitch <= 0
        || grid.width > u32::MAX as usize
        || grid.height > u32::MAX as usize
    {
        return None;
    }
    let pitch = grid.pitch;
    Some([
        first_x,
        first_y,
        pitch,
        i64::try_from(grid.width).ok()?,
        i64::try_from(grid.height).ok()?,
        i64::try_from(grid.cells()).ok()?,
        i64::from(elements),
        0,
    ])
}

fn create_shared_buffers(
    context: &GpuContext,
    params_values: [i64; 8],
    inside: &[u32],
    elements: u32,
) -> Option<SharedBuffers> {
    let state_bytes = u64::from(elements) * 4;
    let scratch_bytes = state_bytes.checked_mul(2)?;
    let params_bytes = 8_u64 * 8;
    let inside_bytes = u64::try_from(inside.len()).ok()?.checked_mul(4)?;
    if !fits_limits(state_bytes, &context.limits)
        || !fits_limits(scratch_bytes, &context.limits)
        || !fits_limits(params_bytes, &context.limits)
        || !fits_limits(inside_bytes, &context.limits)
    {
        return None;
    }
    let params = create_storage_buffer(context, "rurouting GPU params", params_bytes, false)?;
    let inside_buf = create_storage_buffer(context, "rurouting GPU inside", inside_bytes, false)?;
    let state = create_storage_buffer(context, "rurouting GPU state", state_bytes, true)?;
    let scratch = create_storage_buffer(context, "rurouting GPU scratch", scratch_bytes, false)?;
    let staging = context.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("rurouting GPU readback"),
        size: state_bytes,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    context
        .queue
        .write_buffer(&params, 0, &bytes_from_i64(&params_values));
    context
        .queue
        .write_buffer(&inside_buf, 0, &bytes_from_u32(inside));
    let init_bind_group = context.bind_group(
        "rurouting GPU init",
        &[
            &params,
            &inside_buf,
            &context.dummy,
            &context.dummy,
            &context.dummy,
            &state,
            &scratch,
        ],
    );
    let finalize_bind_group = context.bind_group(
        "rurouting GPU finalize",
        &[
            &params,
            &context.dummy,
            &context.dummy,
            &context.dummy,
            &context.dummy,
            &state,
            &scratch,
        ],
    );
    Some(SharedBuffers {
        params,
        state,
        scratch,
        staging,
        init_bind_group,
        finalize_bind_group,
        elements,
        state_bytes,
    })
}

#[cfg(test)]
pub(crate) fn build_maps_for_test(
    board: &Board,
    options: &MapOptions,
    grid: Grid,
    layers: usize,
    classes: usize,
    inside: &[bool],
    via_radius: i64,
) -> Option<Vec<ObstacleMap>> {
    build_maps_inner(board, options, grid, layers, classes, inside, via_radius)
}

/// Builds per-class obstacle maps on the GPU, or returns `None` when the GPU
/// path is unavailable or the board is outside its resource/coordinate bounds.
#[expect(
    clippy::too_many_arguments,
    reason = "the GPU entry point mirrors the grid builder inputs"
)]
pub(crate) fn build_maps(
    board: &Board,
    options: &MapOptions,
    grid: Grid,
    layers: usize,
    classes: usize,
    inside: &[bool],
    via_radius: i64,
    cpu_workers: usize,
) -> Option<Vec<ObstacleMap>> {
    let elements = u32::try_from(layers.checked_mul(grid.cells())?).ok()?;
    let warm = GPU.get().is_some_and(Result::is_ok);
    if elements == 0
        || elements > MAX_GPU_ELEMENTS
        || !work_threshold_met(elements, classes, cpu_workers, warm)
    {
        return None;
    }
    build_maps_inner(board, options, grid, layers, classes, inside, via_radius)
}

fn work_threshold_met(elements: u32, classes: usize, cpu_workers: usize, warm: bool) -> bool {
    let effective = classes.max(1).min(cpu_workers.max(1));
    let mut parallel_factor = 1_u64;
    while parallel_factor.saturating_mul(parallel_factor)
        < u64::try_from(effective).unwrap_or(u64::MAX)
    {
        parallel_factor += 1;
    }
    let score = u64::from(elements).saturating_mul(u64::try_from(classes).unwrap_or(u64::MAX));
    let base = if warm {
        MIN_ELEMENT_CLASSES_WARM
    } else {
        MIN_ELEMENT_CLASSES_COLD
    };
    score >= base.saturating_mul(parallel_factor)
}

fn build_maps_inner(
    board: &Board,
    options: &MapOptions,
    grid: Grid,
    layers: usize,
    classes: usize,
    inside: &[bool],
    via_radius: i64,
) -> Option<Vec<ObstacleMap>> {
    let Ok(_guard) = GPU_BUILD_LOCK.lock() else {
        return None;
    };
    let context = GPU.get_or_init(GpuContext::init).as_ref().ok()?;
    let cells = grid.cells();
    let elements = u32::try_from(layers.checked_mul(cells)?).ok()?;
    let params_values = grid_params(grid, elements)?;
    if inside.len() != cells {
        return None;
    }
    let inside_u32: Vec<u32> = inside.iter().map(|value| u32::from(*value)).collect();
    let shared = create_shared_buffers(context, params_values, &inside_u32, elements)?;
    let mut maps = Vec::with_capacity(classes);
    for class in 0..classes {
        let builder = WorkBuilder {
            board,
            options,
            grid,
            class,
            layers,
            via_radius,
            pitch: grid.pitch,
            trace: TargetWork::default(),
            via: TargetWork::default(),
        };
        let work = builder.build()?;
        let blocked = run_target(context, &shared, &work.trace)?;
        let via_blocked = run_target(context, &shared, &work.via)?;
        maps.push(ObstacleMap {
            grid,
            blocked,
            via_blocked,
        });
    }
    Some(maps)
}

#[cfg(test)]
mod tests {
    use super::{GPU_RANGE, in_range, work_threshold_met};

    #[test]
    fn coordinate_range_is_inclusive() {
        assert!(in_range(-GPU_RANGE));
        assert!(in_range(GPU_RANGE));
        assert!(!in_range(GPU_RANGE + 1));
    }

    #[test]
    fn thresholds_avoid_parallel_cpu_regressions() {
        // Issue027-shaped workload: 6.59M elements across 10 classes.
        assert!(work_threshold_met(6_591_768, 10, 1, false));
        assert!(!work_threshold_met(6_591_768, 10, 10, false));
        assert!(work_threshold_met(6_591_768, 10, 10, true));
        // Single-class bm09-shaped workload and small PCBench-shaped workload.
        assert!(!work_threshold_met(31_278_400, 1, 1, false));
        assert!(work_threshold_met(31_278_400, 1, 1, true));
        assert!(!work_threshold_met(922_074, 1, 1, true));
    }
}
