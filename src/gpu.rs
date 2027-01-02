//! Optional `wgpu` compute rasterizer for obstacle maps.
//!
//! The CPU builds exact integer shape jobs and tiles, uploads them to a
//! Vulkan or DX12 device, and the WGSL kernels produce per-class blocked and
//! via-blocked maps. Results match the CPU rasterizer byte for byte; when no
//! suitable adapter is available, or limits/coordinates are outside the GPU
//! contract, the caller falls back to the CPU path.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use crate::geom::{BBox, Shape, polygon_edges};
use crate::grid::{
    EDGE_BLOCK, GpuBackend, GpuStatus, Grid, HARD_BLOCK, MapOptions, ObstacleMap, class_via_radius,
    net_value, pad_trace_margins, pad_via_geometry_margin,
};
use crate::model::{Board, ClearanceItem};

const KIND_CIRCLE: i64 = 0;
const KIND_POLYGON: i64 = 1;
const KIND_SEGMENT: i64 = 2;
const MODE_STAMP: i64 = 0;
const MODE_NET: i64 = 1;
const JOB_WORDS: usize = 8;
const TILE_WORDS: usize = 5;
const WORKGROUP_SIZE: u32 = 64;
/// Coordinates and inflation radii stay far inside this range so all signed
/// 64-bit differences, squares and dot products fit comfortably in `i64`.
const GPU_RANGE: i64 = 1 << 29;

type GpuContextCache = OnceLock<Mutex<HashMap<GpuSelection, Result<Arc<GpuContext>, String>>>>;

static GPU_CONTEXTS: GpuContextCache = OnceLock::new();
static GPU_BUILD_LOCK: Mutex<()> = Mutex::new(());
static LAST_STATUS: Mutex<Option<GpuStatus>> = Mutex::new(None);

thread_local! {
    static GPU_FAILURE: RefCell<Option<String>> = const { RefCell::new(None) };
}

fn record_failure(reason: impl Into<String>) {
    GPU_FAILURE.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = Some(reason.into());
        }
    });
}

fn take_failure() -> Option<String> {
    GPU_FAILURE.with(|slot| slot.borrow_mut().take())
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct GpuSelection {
    backend: GpuBackend,
    adapter: Option<String>,
}

impl GpuSelection {
    fn from_options(options: &MapOptions) -> Self {
        Self {
            backend: options.gpu_backend,
            adapter: options.gpu_adapter.clone(),
        }
    }

    fn backend_label(&self) -> &'static str {
        match self.backend {
            GpuBackend::Auto => "Vulkan/DX12",
            other => other.as_str(),
        }
    }
}

#[derive(Clone)]
struct GpuAdapterDetails {
    name: String,
    backend: String,
    device_type: String,
    driver: String,
}

impl GpuAdapterDetails {
    fn from_info(info: &wgpu::AdapterInfo) -> Self {
        Self {
            name: info.name.clone(),
            backend: backend_name(info.backend).to_string(),
            device_type: device_type_name(info.device_type).to_string(),
            driver: if info.driver.is_empty() {
                info.driver_info.clone()
            } else {
                info.driver.clone()
            },
        }
    }
}

fn backend_name(backend: wgpu::Backend) -> &'static str {
    match backend {
        wgpu::Backend::Vulkan => "vulkan",
        wgpu::Backend::Dx12 => "dx12",
        wgpu::Backend::Gl => "gl",
        wgpu::Backend::Metal => "metal",
        wgpu::Backend::BrowserWebGpu => "webgpu",
        wgpu::Backend::Noop => "noop",
    }
}

fn device_type_name(device_type: wgpu::DeviceType) -> &'static str {
    match device_type {
        wgpu::DeviceType::DiscreteGpu => "discrete",
        wgpu::DeviceType::IntegratedGpu => "integrated",
        wgpu::DeviceType::VirtualGpu => "virtual",
        wgpu::DeviceType::Cpu => "cpu",
        wgpu::DeviceType::Other => "other",
    }
}

#[derive(Default)]
struct AdapterSearch {
    adapter_count: usize,
    name_matched: usize,
    hardware_adapters: usize,
    missing_feature: usize,
    insufficient_limits: usize,
}

fn adapter_failure_reason(
    backend_label: &str,
    wanted: Option<&str>,
    search: &AdapterSearch,
) -> String {
    if search.adapter_count == 0 {
        format!("no {backend_label} GPU adapter was enumerated")
    } else if wanted.is_some() && search.name_matched == 0 {
        format!(
            "no {backend_label} GPU adapter matched gpu_adapter '{}'",
            wanted.unwrap_or_default()
        )
    } else if search.hardware_adapters == 0 {
        format!("no hardware {backend_label} GPU adapter was found")
    } else if search.missing_feature > 0 && search.insufficient_limits > 0 {
        format!(
            "{backend_label} GPU adapters lack SHADER_INT64 and the required storage-buffer/workgroup limits"
        )
    } else if search.missing_feature > 0 {
        format!("no {backend_label} GPU adapter has the required SHADER_INT64 feature")
    } else if search.insufficient_limits > 0 {
        format!("no {backend_label} GPU adapter meets the required storage-buffer/workgroup limits")
    } else {
        format!("no usable {backend_label} GPU adapter was found")
    }
}

struct Pipelines {
    init: wgpu::ComputePipeline,
    mark: wgpu::ComputePipeline,
    finalize_pad: wgpu::ComputePipeline,
    finalize_copper: wgpu::ComputePipeline,
}

pub(crate) struct GpuContext {
    device: wgpu::Device,
    queue: wgpu::Queue,
    bind_group_layout: wgpu::BindGroupLayout,
    pipelines: Pipelines,
    dummy: wgpu::Buffer,
    limits: wgpu::Limits,
    details: GpuAdapterDetails,
}

impl GpuContext {
    fn adapter_status(&self) -> GpuStatus {
        GpuStatus {
            attempted: true,
            used: false,
            adapter: Some(self.details.name.clone()),
            backend: Some(self.details.backend.clone()),
            device_type: Some(self.details.device_type.clone()),
            driver: Some(self.details.driver.clone()),
            failure: None,
            ..GpuStatus::default()
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "adapter selection and pipeline creation are one initialization sequence"
    )]
    fn init(selection: &GpuSelection) -> Result<Self, String> {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = match selection.backend {
            GpuBackend::Auto => wgpu::Backends::VULKAN | wgpu::Backends::DX12,
            GpuBackend::Vulkan => wgpu::Backends::VULKAN,
            GpuBackend::Dx12 => wgpu::Backends::DX12,
        };
        let backends = descriptor.backends;
        let instance = wgpu::Instance::new(descriptor);
        let adapters = pollster::block_on(instance.enumerate_adapters(backends));
        let mut search = AdapterSearch {
            adapter_count: adapters.len(),
            ..AdapterSearch::default()
        };
        let mut selected: Option<(u8, u8, wgpu::Adapter)> = None;
        for adapter in adapters {
            let info = adapter.get_info();
            if let Some(wanted) = &selection.adapter
                && !info
                    .name
                    .to_ascii_lowercase()
                    .contains(&wanted.to_ascii_lowercase())
            {
                continue;
            }
            search.name_matched += 1;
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
            search.hardware_adapters += 1;
            if !adapter.features().contains(wgpu::Features::SHADER_INT64) {
                search.missing_feature += 1;
                continue;
            }
            let candidate_limits = adapter.limits();
            if candidate_limits.max_storage_buffers_per_shader_stage < 7
                || candidate_limits.max_compute_invocations_per_workgroup < WORKGROUP_SIZE
                || candidate_limits.max_compute_workgroups_per_dimension == 0
            {
                search.insufficient_limits += 1;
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
        let backend_label = selection.backend_label();
        let reason = adapter_failure_reason(backend_label, selection.adapter.as_deref(), &search);
        let adapter = selected.map(|(_, _, adapter)| adapter).ok_or(reason)?;
        let details = GpuAdapterDetails::from_info(&adapter.get_info());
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
            details,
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

fn buffer_limit_failure(
    state_bytes: u64,
    scratch_bytes: u64,
    params_bytes: u64,
    inside_bytes: u64,
    limits: &wgpu::Limits,
) -> Option<String> {
    if fits_limits(state_bytes, limits)
        && fits_limits(scratch_bytes, limits)
        && fits_limits(params_bytes, limits)
        && fits_limits(inside_bytes, limits)
    {
        return None;
    }
    Some(format!(
        "GPU buffers exceed device limits (state {state_bytes} B, scratch {scratch_bytes} B, inside {inside_bytes} B)"
    ))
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
        record_failure(format!(
            "GPU buffer '{label}' ({bytes} bytes) exceeds device buffer limits"
        ));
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
    max_tiles: usize,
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
            self.max_tiles,
        )?;
        add_shape_jobs(
            &mut self.via,
            phase,
            shape,
            via_inflate,
            layer_base,
            value,
            self.grid,
            self.max_tiles,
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

        let pad_margins = pad_trace_margins(self.board, self.class, self.pitch);
        for (index, pad) in self.board.pads.iter().enumerate() {
            let item = self.board.pad_clearance_item(pad);
            let local_clearance = self.board.pad_local_clearance(pad);
            let trace_clearance = self
                .board
                .clearance_to_item(self.class, item)
                .max(local_clearance);
            let via_clearance = self
                .board
                .clearance_between(self.board.via_clearance_for_class(self.class), item)
                .max(local_clearance);
            // Pad halos already include the routed half-width; add the same
            // per-pad safety margin as the CPU pad rasterizer.
            let trace_inflate = trace_clearance
                .saturating_add(width / 2)
                .saturating_add(pad_margins.get(index).copied().unwrap_or(0));
            let via_inflate = via_clearance
                .saturating_add(self.via_radius)
                .saturating_add(pad_via_geometry_margin(self.board, &pad.shape));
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
#[expect(
    clippy::too_many_arguments,
    reason = "shape jobs need geometry, inflation, phase, layer, value, grid and tile limits"
)]
fn add_shape_jobs(
    target: &mut TargetWork,
    phase: Phase,
    shape: &Shape,
    inflate: i64,
    layer_base: u32,
    value: u32,
    grid: Grid,
    max_tiles: usize,
) -> Option<()> {
    if inflate < 0 || !in_range(inflate) {
        record_failure("shape inflation exceeds the GPU coordinate range");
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
                record_failure("circle radius or inflation exceeds the GPU coordinate range");
                return None;
            }
            if !in_range(center.x) || !in_range(center.y) {
                record_failure("circle center lies outside the GPU coordinate range");
                return None;
            }
            let reach = *radius + inflate;
            if !(0..=GPU_RANGE).contains(&reach) {
                record_failure("circle reach exceeds the GPU coordinate range");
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
                max_tiles,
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
                record_failure("polygon point lies outside the GPU coordinate range");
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
                max_tiles,
            )?;
        }
        Shape::Path { points, radius } => {
            if *radius < 0 || !in_range(*radius) || *radius > GPU_RANGE - inflate {
                record_failure("trace radius or inflation exceeds the GPU coordinate range");
                return None;
            }
            if points
                .iter()
                .any(|point| !in_range(point.x) || !in_range(point.y))
            {
                record_failure("trace point lies outside the GPU coordinate range");
                return None;
            }
            let reach = *radius + inflate;
            if reach < 0 {
                return Some(());
            }
            if reach > GPU_RANGE {
                record_failure("trace reach exceeds the GPU coordinate range");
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
                    max_tiles,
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

fn push_job(phase: &mut PhaseWork, job: JobSpec, max_tiles: usize) -> Option<()> {
    let job_index = u32::try_from(phase.jobs.len() / JOB_WORDS).ok()?;
    let (x0, x1, y0, y1) = job.bounds;
    let x0 = u32::try_from(x0).ok()?;
    let x1 = u32::try_from(x1).ok()?;
    let y0 = u32::try_from(y0).ok()?;
    let y1 = u32::try_from(y1).ok()?;
    let tile_count = (usize::try_from(x1 - x0).ok()? / 8 + 1)
        .checked_mul(usize::try_from(y1 - y0).ok()? / 8 + 1)?;
    if phase.tiles.len() / TILE_WORDS + tile_count > max_tiles {
        record_failure(format!(
            "GPU work needs {} tile(s), above gpu_max_tiles {max_tiles}",
            phase.tiles.len() / TILE_WORDS + tile_count
        ));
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
    if let Some(reason) = buffer_limit_failure(
        state_bytes,
        scratch_bytes,
        params_bytes,
        inside_bytes,
        &context.limits,
    ) {
        record_failure(reason);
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
    let context = context_for(&GpuSelection::from_options(options)).ok()?;
    build_maps_inner(
        &context, board, options, grid, layers, classes, inside, via_radius,
    )
}

/// Returns the shared GPU context for obstacle-map rasterization or for the
/// opt-in GPU search path. The context is created on first use and reused for
/// the lifetime of the process.
pub(crate) fn search_context(options: &MapOptions) -> Result<Arc<GpuContext>, String> {
    context_for(&GpuSelection::from_options(options))
}

/// Stable cache key for the shared GPU search engine selection.
pub(crate) fn search_context_key(options: &MapOptions) -> String {
    let selection = GpuSelection::from_options(options);
    format!(
        "{:?}|{}",
        selection.backend,
        selection.adapter.as_deref().unwrap_or("auto")
    )
}

fn context_for(selection: &GpuSelection) -> Result<Arc<GpuContext>, String> {
    let cache = GPU_CONTEXTS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut cache = match cache.lock() {
        Ok(cache) => cache,
        Err(poisoned) => poisoned.into_inner(),
    };
    if let Some(result) = cache.get(selection) {
        return result.clone();
    }
    let result = GpuContext::init(selection).map(Arc::new);
    cache.insert(selection.clone(), result.clone());
    result
}

impl GpuContext {
    /// Device used by the opt-in GPU search kernels.
    pub(crate) fn search_device(&self) -> &wgpu::Device {
        &self.device
    }

    /// Queue used by the opt-in GPU search kernels.
    pub(crate) fn search_queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    /// Adapter limits that constrain GPU search buffers.
    pub(crate) fn search_limits(&self) -> &wgpu::Limits {
        &self.limits
    }
}

fn store_last_status(status: &GpuStatus) {
    if let Ok(mut slot) = LAST_STATUS.lock() {
        *slot = Some(status.clone());
    }
}

/// Returns the status of the most recent GPU rasterization attempt.
#[must_use]
pub(crate) fn last_status() -> GpuStatus {
    LAST_STATUS
        .lock()
        .ok()
        .and_then(|slot| slot.clone())
        .unwrap_or_default()
}

/// Builds per-class obstacle maps on the GPU, or reports why it fell back to
/// the CPU path.
pub(crate) fn build_maps(
    board: &Board,
    options: &MapOptions,
    grid: Grid,
    layers: usize,
    classes: usize,
    inside: &[bool],
    via_radius: i64,
) -> (Option<Vec<ObstacleMap>>, GpuStatus) {
    let mut status = GpuStatus {
        attempted: true,
        ..GpuStatus::default()
    };
    let Some(cells) = layers.checked_mul(grid.cells()) else {
        status.failure = Some("GPU grid dimensions overflow element count".to_string());
        store_last_status(&status);
        return (None, status);
    };
    let Ok(elements) = u32::try_from(cells) else {
        status.failure = Some(format!(
            "grid has {cells} layer-cells, above the GPU element limit"
        ));
        store_last_status(&status);
        return (None, status);
    };
    if elements == 0 {
        status.failure = Some("GPU grid has no layer-cells".to_string());
        store_last_status(&status);
        return (None, status);
    }
    if elements > options.gpu_max_elements {
        status.failure = Some(format!(
            "grid has {elements} layer-cells, above gpu_max_elements {}",
            options.gpu_max_elements
        ));
        store_last_status(&status);
        return (None, status);
    }
    let selection = GpuSelection::from_options(options);
    let context = match context_for(&selection) {
        Ok(context) => context,
        Err(reason) => {
            status.failure = Some(reason);
            store_last_status(&status);
            return (None, status);
        }
    };
    let adapter_status = context.adapter_status();
    status.adapter = adapter_status.adapter;
    status.backend = adapter_status.backend;
    status.device_type = adapter_status.device_type;
    status.driver = adapter_status.driver;
    let _ = take_failure();
    let maps = build_maps_inner(
        &context, board, options, grid, layers, classes, inside, via_radius,
    );
    if maps.is_some() {
        status.used = true;
    } else {
        status.failure =
            Some(take_failure().unwrap_or_else(|| "GPU rasterization failed".to_string()));
    }
    store_last_status(&status);
    (maps, status)
}

#[expect(
    clippy::too_many_arguments,
    reason = "GPU map construction needs the context, board, options, grid geometry and masks"
)]
fn build_maps_inner(
    context: &GpuContext,
    board: &Board,
    options: &MapOptions,
    grid: Grid,
    layers: usize,
    classes: usize,
    inside: &[bool],
    via_radius: i64,
) -> Option<Vec<ObstacleMap>> {
    let Ok(_guard) = GPU_BUILD_LOCK.lock() else {
        record_failure("GPU build lock is poisoned");
        return None;
    };
    let cells = grid.cells();
    let Some(elements) = layers
        .checked_mul(cells)
        .and_then(|elements| u32::try_from(elements).ok())
    else {
        record_failure("GPU grid dimensions exceed the element range");
        return None;
    };
    let Some(params_values) = grid_params(grid, elements) else {
        record_failure("grid coordinates exceed the GPU coordinate range");
        return None;
    };
    if inside.len() != cells {
        record_failure("GPU inside-mask size does not match the grid");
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
            via_radius: class_via_radius(board, class, via_radius),
            pitch: grid.pitch,
            max_tiles: options.gpu_max_tiles,
            trace: TargetWork::default(),
            via: TargetWork::default(),
        };
        let Some(work) = builder.build() else {
            record_failure("GPU work construction exceeded the coordinate, element or tile limit");
            return None;
        };
        let Some(blocked) = run_target(context, &shared, &work.trace) else {
            record_failure("GPU rasterization execution failed for trace obstacles");
            return None;
        };
        let Some(via_blocked) = run_target(context, &shared, &work.via) else {
            record_failure("GPU rasterization execution failed for via obstacles");
            return None;
        };
        maps.push(ObstacleMap {
            grid,
            blocked,
            via_blocked,
            present: Vec::new(),
        });
    }
    Some(maps)
}

#[cfg(test)]
mod tests {
    use crate::geom::{Point, Shape};
    use crate::grid::{Grid, MapOptions, build_grid};

    use super::{
        AdapterSearch, GPU_RANGE, JobSpec, Phase, PhaseWork, TargetWork, adapter_failure_reason,
        add_shape_jobs, buffer_limit_failure, build_maps, in_range, push_job, take_failure,
    };

    #[test]
    fn coordinate_range_is_inclusive() {
        assert!(in_range(-GPU_RANGE));
        assert!(in_range(GPU_RANGE));
        assert!(!in_range(GPU_RANGE + 1));
    }

    #[test]
    fn compiled_target_has_a_wgpu_backend() {
        assert!(
            !wgpu::Instance::enabled_backend_features().is_empty(),
            "the gpu feature must compile a wgpu backend for this target"
        );
    }

    #[test]
    fn element_limit_reports_a_specific_fallback_reason() -> Result<(), String> {
        let board =
            crate::dsn::parse_dsn(include_str!("../tests/fixtures/two_pin.dsn"), "two_pin")?;
        let options = MapOptions {
            gpu_max_elements: 1,
            ..MapOptions::default()
        };
        let grid = build_grid(&board, &options);
        let inside = vec![true; grid.cells()];
        let (maps, status) = build_maps(
            &board,
            &options,
            grid,
            board.layers.len().max(1),
            board.classes.len().max(1),
            &inside,
            0,
        );
        assert!(maps.is_none());
        assert!(status.attempted);
        assert!(
            status
                .failure
                .as_deref()
                .is_some_and(|reason| reason.contains("gpu_max_elements 1"))
        );
        Ok(())
    }

    #[test]
    fn adapter_selection_failures_report_the_limiting_condition() {
        let mut search = AdapterSearch {
            adapter_count: 1,
            name_matched: 0,
            hardware_adapters: 1,
            ..AdapterSearch::default()
        };
        assert!(
            adapter_failure_reason("Vulkan/DX12", Some("bogus"), &search)
                .contains("matched gpu_adapter 'bogus'")
        );
        search.name_matched = 1;
        search.missing_feature = 1;
        assert!(adapter_failure_reason("Vulkan/DX12", None, &search).contains("SHADER_INT64"));
        let empty = AdapterSearch::default();
        assert!(adapter_failure_reason("Vulkan/DX12", None, &empty).contains("enumerated"));
    }

    #[test]
    fn tile_limit_reports_a_specific_fallback_reason() {
        let mut phase = PhaseWork::default();
        let _ = take_failure();
        assert!(
            push_job(
                &mut phase,
                JobSpec {
                    kind: 0,
                    mode: 0,
                    value: 0,
                    base: 0,
                    count: 1,
                    radius: 0,
                    inflate: 0,
                    layer_base: 0,
                    bounds: (0, 8, 0, 8),
                },
                1,
            )
            .is_none()
        );
        let reason = take_failure().unwrap_or_default();
        assert!(reason.contains("gpu_max_tiles 1"), "{reason}");
    }

    #[test]
    fn coordinate_range_reports_a_specific_fallback_reason() {
        let grid = Grid {
            origin: Point::new(0, 0),
            pitch: 100,
            width: 10,
            height: 10,
        };
        let mut target = TargetWork::default();
        let _ = take_failure();
        let shape = Shape::Circle {
            center: Point::new(GPU_RANGE + 1, 0),
            radius: 1,
        };
        assert!(add_shape_jobs(&mut target, Phase::Stamp, &shape, 0, 0, 0, grid, 1_000,).is_none());
        let reason = take_failure().unwrap_or_default();
        assert!(reason.contains("coordinate range"), "{reason}");
    }

    #[test]
    fn buffer_limit_reports_a_specific_fallback_reason() -> Result<(), String> {
        let limits = wgpu::Limits {
            max_buffer_size: 1_024,
            max_storage_buffer_binding_size: 1_024,
            ..wgpu::Limits::default()
        };
        let reason = buffer_limit_failure(2_048, 4_096, 64, 64, &limits)
            .ok_or_else(|| "expected a buffer-limit reason".to_string())?;
        assert!(
            reason.contains("GPU buffers exceed device limits"),
            "{reason}"
        );
        assert!(buffer_limit_failure(512, 512, 64, 64, &limits).is_none());
        Ok(())
    }
}
