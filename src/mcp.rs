//! MCP server for rurouting.
//!
//! `rurouting mcp` speaks newline-delimited JSON-RPC 2.0 over stdio.
//! `rurouting mcp --http <address>` serves a stateless, JSON-only Streamable
//! HTTP endpoint at `POST /mcp` (alias `POST /v1/mcp`). The server implements
//! protocol version 2025-06-18 and exposes the `route`, `drc`, `inspect`,
//! `layout_profile` and `review` tools with JSON Schema 2020-12 input/output
//! contracts.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::agent;
use crate::checkpoint::{self, CheckpointConfig, CheckpointStatus, CheckpointWriter};
use crate::drc;
use crate::engine::{self, RouteConfig, RoutingMemoryEstimate, estimate_routing_memory_breakdown};
use crate::intent::RoutingIntent;
use crate::mcp_config::{LogLevel, ServerConfig, parse_mcp_arguments};
use crate::model::{Board, Diagnostic, FixedCopperSummary};
use crate::placement::{self, PlacementEvaluation};
use crate::profile;
use crate::router::{
    RoundStats, RouteControl, RoutePhase, RouteProgress, RouteSnapshot, RouteSnapshotSink,
    RouteStatus,
};
use crate::ses;
use crate::verify;

const PROTOCOL_VERSION: &str = "2025-06-18";
const MCP_INSTRUCTIONS: &str = "\
Headless Specctra DSN/KiCad autorouter. Use the MCP tools for routing work.

Agent workflow (DSN routing):
1. Call inspect first to confirm layers, net classes, keepouts, existing copper and the exact class names to skip or prioritize. inspect.layout contains the read-only BoardProfile.
2. Call layout_profile, or the separate hosted POST /layout-feedback endpoint, for the read-only deterministic static profile and layout_score. layout_score estimates the probability that the current router policy completes all residual connections within a finite time budget; it exposes the router policy, planned-grid A* work estimate and pressure factors. layout_score.optimization advises whether improving the input layout outside rurouting is worth considering; it is advisory triage, not a routability guarantee. rurouting routes the supplied layout and never moves parts.
3. Call review for a route decision (route_now, route_with_tuning, inspect_input or fix_layout), recommended route options and a time budget. review is DSN routing guidance only; it does not recommend placement search, schematic generation or text-to-PCB. If layout_score says completion is unlikely, the agent may rework the input layout externally and re-run layout feedback before routing.
4. Call route with the recommended options and the same design input. A route is successful only when status is completed, routing.unrouted is empty and drc.violations is empty; fixed-input via DFM findings are reported separately in drc.fixed_input_violations under via_dfm_fixed_copper and do not block success. Report partial, cancelled, unrouted or DRC results explicitly. For long-running work, prefer job_submit with the same route arguments (plus artifacts=true for artifact jobs) and poll job_status; use job_stop or job_cancel to control it.
5. Call drc when a separate confirmation is needed; drc does not route. Pass ses (path) or ses_text to verify an emitted SES independently against the design. route verifies by default (verify_ses=auto: it re-reads the serialized SES, reruns exact DRC and compares it with the in-memory route); verify_ses=false/never disables verification, verify_ses=true/always forces it even without route outputs, and ses_verification_output writes the report.
6. Call review again with route_result and/or drc_result to summarize outcomes, then retrieve SES/DRC/profile/review artifacts from the explicit output paths or, for artifact jobs, with job_artifacts and job_artifact. If route_summary.assessment is clean, report the clean outcome and do not reroute solely because high static risk keeps decision route_with_tuning (M0 keeps static-risk precedence; see issue #62 for the recorded limitation).

Agent feedback and artifacts:
- The five routing/review tools share the rurouting-agent/1 envelope: schema_version, tool, reason_codes, input identity and manifest. review returns route_plan.recommended_options plus next_actions; pass those options to route unchanged and reuse the same design input.
- job_submit, job_status, job_stop, job_cancel, job_artifacts and job_artifact wrap the route-only /jobs HTTP API and return the shared job snapshot; a finished job's result carries the route tool's rurouting-agent/1 envelope and manifest. Job state is server-process state shared with /jobs; the MCP transport remains stateless. Prefer these job tools over direct /jobs HTTP calls when using MCP.
- The five routing/review tool outputs include a deterministic manifest (run_id, input digest, options digest, artifact digests); completed job results include the route result's manifest. Explicit output/profile_output/review_output/manifest_output paths are the only paths written; never rely on implicit output locations. Hosted route artifact jobs use server-managed per-job directories; retrieve them with job_artifacts and job_artifact. Job snapshot URL fields are relative HTTP convenience paths.
- POST /layout-feedback is synchronous and separate from routing: it never enters the /jobs queue and never consumes route-job admission, worker or queue limits; MCP clients should use layout_profile instead. POST /jobs accepts route jobs only; layout/review artifact jobs are not part of /jobs; MCP clients should use job_submit with a route request.
- 0496-style high fine-pitch/escape risk must be routed with fanout/escape and repair budget, not by increasing passes or moving placement. Do not expose placement search as a product workflow; it remains an opt-in engine R&D option only. External layout improvement is an agent decision, not a rurouting capability.

Placement search (engine R&D, not an agent product workflow):
- Placement micro-adjustment is opt-in through placement_enabled=true. It refines the existing placement by small moves inside placement_radius_um, keeps DSN/KiCad-locked parts and placement_fixed_components immovable, and judges candidates by routing them. Use placement_movable_components to restrict the movable set; inspect returns component_refs and locked_components to help choose lists.
- The route result includes a placement report (selected placement, moved components, trial log with per-trial static_delta, baseline_profile, baseline/final metrics and fallback flag); placement_report_output, adjusted_dsn_output and adjusted_pcb_output optionally write the report and adjusted design copies. Placement search cannot be combined with checkpointing.

Input and paths:
- design paths are interpreted by the server OS; use paths valid on that host and join supplemental .rules/.kicad_dru/.kicad_pro/.kicad_pcb files with '+'.
- job_config paths are relative to the job file. Do not put credentials in job files; use RURUTING_MCP_TOKEN for server authentication.
- job_submit accepts the same route arguments as route plus artifacts; with artifacts=true it requires inline design_text and server artifact_dir and rejects server path and output fields, matching /jobs artifact-job isolation. Without artifacts, job outputs go to explicit server-side paths.
- DSN/.rules define design geometry and electrical rules. Route and job options control execution policy such as workers, passes, optimization, fanout and output paths.
- Raw EasyEDA Pro DSN exports can emit fixed footprint copper as net-less keepout paths or named net-less wires/vias. Inspect diagnostics report this as fixed_copper_exported_as_keepout. Supply fixed_copper_nets (name -> net) or fixed_copper_map (JSON file) to route, drc or inspect to convert mapped width-bearing keepout paths and named net-less wire/via entries into protected, net-owned copper; unknown or unconvertible keys are reported explicitly.
- Unknown or unsupported fields are rejected; do not pass CLI-only or unsupported FreeRouting fields.

Route behavior:
- route is synchronous and long-running; avoid starting overlapping routes for the same board. stdio clients can send notifications/cancelled (hard cancel, no output); HTTP clients can use the async /jobs contract with status, POST /jobs/<id>/stop (graceful stop, finalizes DRC/output and retains the best snapshot) and /cancel endpoints, or the MCP job_submit/job_status/job_stop/job_cancel/job_artifacts/job_artifact tools. HTTP /mcp itself is stateless synchronous JSON; job state is shared server-side.
- Omit grid_pitch_um to keep adaptive grid refinement. max_threads=0 requests all available logical processors, bounded by server limits.
- max_grid_refinements bounds automatic finer-grid levels (0 disables them); max_grid_cells_per_layer caps the grid and selects the finest feasible pitch under that cap.
- stagnation_round_limit defaults to 2 consecutive non-improving negotiation rounds; 0 disables that early stop. oscillation_detection (default true) separately stops negotiation when non-improving rounds repeat or alternate their failed-connection set for oscillation_round_limit matches (default 2; 0 disables it), reporting negotiation_stopped oscillation, routing.oscillation and a negotiation_oscillated diagnostic. Window repair tries deterministic alternate configurations after the baseline and dense-bus repairs only when the opt-in window_repair_alternates is true (default false); routing.window_repair_recovered, window_repair_alternate_recovered, window_repair_variants and dense_bus_recovered report repair outcomes.
- max_passes=0 removes the pass ceiling; max_ripups and the pass_no_*_limit guards bound each round, and routing.rounds reports end_routed, best_routed and stopped_by. keep_best_pass retains the best pass state for the optimizer.
- Cost-model, optimizer, adaptive-grid, refinement, fanout/teardrop and octilinear policies are options (for example via_cost, foreign_net_penalty, history_step, history_band_pitches, present_congestion, present_congestion_weight, present_congestion_history_step, reachability_budget_cells, optimizer_via_penalty_pitches, optimizer_detour_threshold_percent, adaptive_grid_pitch_divisor, grid_refinement_factor, fanout_max_distance_cells, teardrop_width_ratio and octilinear_max_iterations); requested_options and effective_options echo them.
- GPU policy is explicit through gpu_enabled, gpu_policy (auto/always/off), gpu_min_builds, gpu_auto_min_elements, gpu_auto_max_elements, gpu_adapter, gpu_backend, gpu_max_elements and gpu_max_tiles. GPU hybrid search defaults on through gpu_search_policy=auto (boards with at least 2500000 layer-cells or 40 connections; skipped boards report auto_skipped without counting fallbacks), with gpu_search_enabled as the master switch (default true; false forces off; an explicit true without gpu_search_policy keeps the legacy always behavior), gpu_search_min_nodes (default 400000) and gpu_search_mode (prune default or path experimental): CPU A* runs up to the threshold, then an exact GPU reverse cost-to-go field prunes the continuing CPU A* (prune keeps the exact CPU path) or extracts the path (path; tie order can differ); unsupported modes and active present-congestion/coarse-guidance costs fall back to CPU. routing.gpu_search reports enabled, policy, attempts, routes, uploads, fallbacks, ms and reasons (auto skips are not fallbacks), and routing.nodes counts CPU pops only. The default auto policy keeps early map builds on the CPU and attempts the GPU only for later rebuilds inside the size window; gpu_policy=always attempts every eligible build and gpu_policy=off or gpu_enabled=false never uses the GPU. effective_options.gpu_fallback_reason, gpu_policy_reason, gpu_policy_skips and diagnostics explain CPU use, and /health reports the last actual GPU adapter/backend plus retained_jobs, max_retained_jobs and config-size limits.
- Coarse G-Cell corridor guidance is opt-in and disabled by default. RouterOptions.gcell / MCP gcell_* arguments control the adaptive coarse grid (gcell_pitch_um, gcell_target_cells, gcell_max_cells), coarse PathFinder negotiation (gcell_max_iterations, gcell_present_weight, gcell_history_weight, gcell_via_cost, gcell_bend_cost, gcell_capacity_scale_permille, gcell_max_expansions, gcell_max_expansions_per_connection), corridor handoff (gcell_corridor_dilation, gcell_off_penalty_factor, gcell_min_corridor_cells, gcell_layer_agnostic, gcell_guide_bus_links), repair/stage gating (gcell_repair_guidance, gcell_max_guided_rounds) and structural/cost gates (gcell_gate_wide_bus, gcell_min_connections, gcell_min_grid_cells, gcell_max_plan_iterations). The structural gates skip planning (SES/DRC stay baseline, routing.gcell.skipped_reason reports why) on wide crossing dense buses (>= 8 crossing links) and on small boards with few connections (below both gcell_min_connections and gcell_min_grid_cells); the cost gate drops guides when coarse negotiation exceeds gcell_max_plan_iterations, does not converge or exhausts its expansion budget. The planner emits one soft corridor per mapped connection; the detailed A* charges a finite per-coarse-cell-entry penalty and never changes passability, angle rules, via slots or DRC. With gcell_enabled=false the planner is not called and SES/DRC/statistics are identical to a build without G-Cell apart from additive routing.gcell:null and gcell_* option fields. routing.gcell reports grid, capacity, mapped/corridor/skipped counts, iterations, overflow, convergence, budget state and emitted penalties.
- Geometry-based BGA escape is controlled by bga_escape (auto/on/off, default off; opt-in) and bga_escape_min_pads (default 16): auto detects BGA-like single-layer SMD pad arrays purely from pad geometry (never names), processes outer-ring pads first and places radial-outward stub+via escapes through the existing via/clearance/DFM maps; components that are not BGA-like and boards without detected arrays are unchanged. routing.bga_escape reports the detected arrays, candidate/via/skip counts (null when the stage did not run). Explicit differential-pair metadata is supplied only through rurouting-diff-pairs/1 (diff_pairs inline object/JSON or diff_pairs_file; never inferred from net names): {schema, pairs:[{name?, a, b, gap?, width?, target_skew?}]} in micrometres. Pair-aware routing (diff_pair_routing auto/on/off, default auto) applies the pair trace width (`<= class width and >= board default width`), requires gap `<= pairwise class clearance`, orders the leader `a` before the follower `b`, guides the follower with a soft distance-band cost derived from the leader's routed copper (never changing hard legality), and reports exact post-route minimum gap and coupling; diff_pair_meander (auto/on/off, default auto) equalizes the shorter net with 45-degree meanders validated by the exact clearance and board-edge rules. routing.diff_pairs reports per-pair length, skew before/after, target, exact gap, coupling ratio and meander status (null when no metadata). Coupled dual-net negotiation and arbitrary multi-pin pair coupling are not implemented; pair members stay ordinary single-net A* routes with the soft guide and width/gap policy.
- The optimizer is enabled by default; fanout, teardrops and octilinear cleanup are disabled by default. The optimizer runs only on completed routes; a partial or stopped snapshot reports optimizer_skipped_partial instead of implying optimization. GPU obstacle-map rasterization is auto-policed when built with the gpu feature: the first gpu_min_builds (default 8) map builds of a route stay on the CPU, and later rebuilds use the GPU only when the map is inside the gpu_auto_min_elements..gpu_auto_max_elements window and within gpu_max_elements/gpu_max_tiles. CPU is the fallback; GPU accelerates obstacle maps, and the gpu_search_policy=auto path accelerates long A* searches on large or dense boards (default auto).
- angle_restriction defaults to 45_degree for newly routed copper; 90_degree and any_angle are explicit overrides. The rule is enforced while constructing and optimizing routes, not only in a post-pass. Fixed input traces outside the selected angle appear in fixed_non_octilinear_copper and are never rewritten; connections left unrouted under a non-any-angle rule report angle_restriction_unrouted.
- Via DFM defaults are via_in_pad=false, via_touching_pad=false, hole_to_hole_clearance_um=250 and hole_clearance_um=250. DSN inputs can map drills with via_drills_um or default_via_drill_um; KiCad project net classes supply via_drill without extra mapping. Missing drill data reports via_drill_unknown and effective_options.via_dfm_checked=false instead of silently treating uncheckable holes as clean. via_dfm_fixed_copper defaults to warn: via DFM findings that exist entirely in fixed input copper are reported in drc.fixed_input_violations and do not block success, while new-copper findings stay in drc.violations; error and ignore are explicit alternatives. The drc tool returns input diagnostics, fixed_copper conversion counts and DRC effective_options (including via_dfm_checked).
- time_budget_ms is a cooperative wall-clock budget; when it expires route returns status partial with the best complete snapshot. graceful stop returns status partial with stop_reason=user_stop and writes the configured outputs; hard cancel remains no-output. memory_budget_mb is a soft admission/preflight budget.
- checkpoint_on_best and checkpoint_interval_ms persist the live global-best snapshot atomically while routing; snapshots are offered as soon as a pass improves the retained best, and a nonzero checkpoint_interval_ms is a real minimum interval across passes. checkpoint_output/checkpoint_drc_output can differ from final output/drc_output, and a .status.json sidecar records status, final round/pass, routed/connections and DRC count. Checkpoints never regress to a lower-routed pass.
- octilinear_style_enabled rewrites final traces on every serialized snapshot, including time-budget partial and graceful-stop snapshots; hard cancellation skips it and writes no output.
- Async job progress preserves the last round/pass/routed/best_routed/connections values across phase-only DRC/output events and fills the terminal progress from the final result; best_routed is never behind end_routed even when a pass is interrupted by a time budget or stop.
- Routing is deterministic; prefer changing the input layout externally or routing options over repeating identical runs.
- Router DRC is not manufacturing sign-off; verify generated output with the downstream PCB workflow.
";
const MCP_PATHS: [&str; 2] = ["/mcp", "/v1/mcp"];
const LAYOUT_FEEDBACK_PATH: &str = "/layout-feedback";
const MAX_JOB_CONFIG_BYTES: u64 = 1024 * 1024;
const JOB_SCHEMA: &str = "rurouting-job/1";

type NotificationSink = Arc<dyn Fn(Value) + Send + Sync>;
type RouteProgressSink = Arc<dyn Fn(RouteProgress) + Send + Sync>;

/// Shared per-server runtime state.
struct ServerState {
    config: Arc<ServerConfig>,
    limiter: JobLimiter,
    jobs: Mutex<HashMap<String, Arc<AsyncJob>>>,
    next_job_id: AtomicU64,
}

impl ServerState {
    fn new(config: ServerConfig) -> Self {
        let config = Arc::new(config);
        Self {
            limiter: JobLimiter::new(Arc::clone(&config)),
            config,
            jobs: Mutex::new(HashMap::new()),
            next_job_id: AtomicU64::new(1),
        }
    }

    #[cfg(test)]
    fn default_state() -> Arc<Self> {
        Arc::new(Self::new(ServerConfig::default()))
    }
}

#[derive(Debug, Clone)]
struct JobResources {
    requested_threads: usize,
    requested_memory_mb: Option<usize>,
}

#[derive(Debug, Clone)]
struct Admission {
    threads: usize,
    memory_mb: Option<usize>,
    thread_reason: Option<String>,
    memory_reason: Option<String>,
    memory_defaulted: bool,
}

struct JobPermit {
    inner: Arc<LimiterInner>,
    admission: Admission,
}

impl std::fmt::Debug for JobPermit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("JobPermit")
            .field("admission", &self.admission)
            .finish_non_exhaustive()
    }
}

impl Drop for JobPermit {
    fn drop(&mut self) {
        if let Ok(mut state) = self.inner.state.lock() {
            state.active_jobs = state.active_jobs.saturating_sub(1);
            state.threads_reserved = state
                .threads_reserved
                .saturating_sub(self.admission.threads);
            state.memory_reserved = state
                .memory_reserved
                .saturating_sub(self.admission.memory_mb.unwrap_or(0));
            self.inner.condvar.notify_all();
        }
    }
}

enum JobTicket {
    Admitted(JobPermit),
    Queued {
        limiter: Arc<LimiterInner>,
        resources: JobResources,
    },
}

#[derive(Debug)]
enum JobAcquireError {
    QueueFull(String),
    Cancelled,
    Stopped,
}

#[derive(Debug, Default)]
struct LimiterState {
    active_jobs: usize,
    queued_jobs: usize,
    threads_reserved: usize,
    memory_reserved: usize,
}

struct LimiterInner {
    config: Arc<ServerConfig>,
    state: Mutex<LimiterState>,
    condvar: Condvar,
}

#[derive(Clone)]
struct JobLimiter {
    inner: Arc<LimiterInner>,
}

impl JobLimiter {
    fn new(config: Arc<ServerConfig>) -> Self {
        Self {
            inner: Arc::new(LimiterInner {
                config,
                state: Mutex::new(LimiterState::default()),
                condvar: Condvar::new(),
            }),
        }
    }

    fn submit(&self, resources: JobResources) -> Result<JobTicket, JobAcquireError> {
        let mut state = match self.inner.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(admission) = Self::try_admit(&self.inner, &mut state, &resources) {
            return Ok(JobTicket::Admitted(JobPermit {
                inner: Arc::clone(&self.inner),
                admission,
            }));
        }
        if state.queued_jobs >= self.inner.config.max_queue_length {
            return Err(JobAcquireError::QueueFull(format!(
                "job queue is full (active={}, queued={}, max_queue_length={})",
                state.active_jobs, state.queued_jobs, self.inner.config.max_queue_length
            )));
        }
        state.queued_jobs += 1;
        self.inner.condvar.notify_all();
        Ok(JobTicket::Queued {
            limiter: Arc::clone(&self.inner),
            resources,
        })
    }

    fn wait(
        ticket: JobTicket,
        cancel: Option<&AtomicBool>,
        stop: Option<&AtomicBool>,
    ) -> Result<JobPermit, JobAcquireError> {
        match ticket {
            JobTicket::Admitted(permit) => Ok(permit),
            JobTicket::Queued { limiter, resources } => {
                let mut state = match limiter.state.lock() {
                    Ok(state) => state,
                    Err(poisoned) => poisoned.into_inner(),
                };
                loop {
                    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                        state.queued_jobs = state.queued_jobs.saturating_sub(1);
                        limiter.condvar.notify_all();
                        return Err(JobAcquireError::Cancelled);
                    }
                    if stop.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                        state.queued_jobs = state.queued_jobs.saturating_sub(1);
                        limiter.condvar.notify_all();
                        return Err(JobAcquireError::Stopped);
                    }
                    if let Some(admission) = Self::try_admit(&limiter, &mut state, &resources) {
                        state.queued_jobs = state.queued_jobs.saturating_sub(1);
                        limiter.condvar.notify_all();
                        drop(state);
                        return Ok(JobPermit {
                            inner: limiter,
                            admission,
                        });
                    }
                    let (next, _) = match limiter
                        .condvar
                        .wait_timeout(state, Duration::from_millis(50))
                    {
                        Ok(result) => result,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    state = next;
                }
            }
        }
    }

    fn try_admit(
        inner: &LimiterInner,
        state: &mut LimiterState,
        resources: &JobResources,
    ) -> Option<Admission> {
        if state.active_jobs >= inner.config.max_active_jobs {
            return None;
        }
        let available_threads = inner
            .config
            .max_total_threads
            .saturating_sub(state.threads_reserved);
        if available_threads == 0 {
            return None;
        }
        let requested_threads = resources.requested_threads.max(1);
        let threads = requested_threads.min(available_threads);
        let thread_reason = (threads < requested_threads).then(|| {
            format!("server thread budget limited job to {threads} of {requested_threads} threads")
        });
        let (memory_mb, memory_reason, memory_defaulted) = match inner.config.max_total_memory_mb {
            None => (resources.requested_memory_mb, None, false),
            Some(maximum) => {
                let requested = resources.requested_memory_mb.unwrap_or(maximum);
                let available = maximum.saturating_sub(state.memory_reserved);
                if available == 0 {
                    return None;
                }
                let memory = requested.min(available).min(maximum);
                let reason = (memory < requested).then(|| {
                    format!("server memory budget limited job to {memory} of {requested} MiB")
                });
                (
                    Some(memory),
                    reason,
                    resources.requested_memory_mb.is_none(),
                )
            }
        };
        state.active_jobs += 1;
        state.threads_reserved += threads;
        state.memory_reserved += memory_mb.unwrap_or(0);
        Some(Admission {
            threads,
            memory_mb,
            thread_reason,
            memory_reason,
            memory_defaulted,
        })
    }

    fn snapshot(&self) -> Value {
        let state = match self.inner.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        json!({
            "active_jobs": state.active_jobs,
            "queued_jobs": state.queued_jobs,
            "reserved_threads": state.threads_reserved,
            "reserved_memory_mb": state.memory_reserved,
            "max_active_jobs": self.inner.config.max_active_jobs,
            "max_queue_length": self.inner.config.max_queue_length,
            "max_total_threads": self.inner.config.max_total_threads,
            "max_total_memory_mb": self.inner.config.max_total_memory_mb,
        })
    }
}

struct AsyncJob {
    id: String,
    tool: String,
    cancel: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    state: Mutex<AsyncJobState>,
}

#[derive(Debug)]
struct AsyncJobState {
    status: String,
    progress: Option<Value>,
    started: Option<Instant>,
    finished: Option<Instant>,
    result: Option<Value>,
    error: Option<String>,
    stop_reason: Option<String>,
    checkpoint: Option<Value>,
    last_checkpoint_ms: Option<u64>,
}

impl AsyncJob {
    fn new(id: String) -> Self {
        Self {
            id,
            tool: "route".to_string(),
            cancel: Arc::new(AtomicBool::new(false)),
            stop: Arc::new(AtomicBool::new(false)),
            state: Mutex::new(AsyncJobState {
                status: "queued".to_string(),
                progress: None,
                started: None,
                finished: None,
                result: None,
                error: None,
                stop_reason: None,
                checkpoint: None,
                last_checkpoint_ms: None,
            }),
        }
    }

    fn snapshot(&self) -> Value {
        let state = match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        let elapsed_ms = state.started.map_or(0, |start| {
            state
                .finished
                .unwrap_or_else(Instant::now)
                .duration_since(start)
                .as_millis()
                .try_into()
                .unwrap_or(u64::MAX)
        });
        // Progress events are emitted at pass boundaries; keep the elapsed
        // value live between events so a long first pass does not look frozen.
        let mut progress = state.progress.clone();
        if state.finished.is_none()
            && let Some(record) = progress.as_mut().and_then(Value::as_object_mut)
        {
            record.insert("elapsed_ms".to_string(), json!(elapsed_ms));
        }
        json!({
            "job_id": self.id,
            "tool": self.tool,
            "status": state.status,
            "cancel_requested": self.cancel.load(Ordering::Relaxed),
            "stop_requested": self.stop.load(Ordering::Relaxed),
            "stop_reason": state.stop_reason,
            "progress": progress,
            "elapsed_ms": elapsed_ms,
            "checkpoint": state.checkpoint,
            "last_checkpoint_ms": state.last_checkpoint_ms,
            "result": state.result,
            "error": state.error,
            "status_url": format!("/jobs/{}", self.id),
            "cancel_url": format!("/jobs/{}/cancel", self.id),
            "stop_url": format!("/jobs/{}/stop", self.id),
        })
    }

    fn request_stop(&self) {
        let mut state = match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        if matches!(
            state.status.as_str(),
            "completed" | "partial" | "cancelled" | "failed"
        ) {
            return;
        }
        self.stop.store(true, Ordering::Relaxed);
        if state.stop_reason.is_none() {
            state.stop_reason = Some("user_stop".to_string());
        }
    }

    fn note_checkpoint(&self, checkpoint: &CheckpointStatus) {
        let mut state = match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        state.checkpoint = Some(checkpoint.to_json());
        state.last_checkpoint_ms = Some(checkpoint.updated_at_ms);
    }

    fn is_terminal(&self) -> bool {
        let state = match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        matches!(
            state.status.as_str(),
            "completed" | "partial" | "cancelled" | "failed"
        )
    }

    fn is_active(&self) -> bool {
        !self.is_terminal()
    }

    fn mark_running(&self) {
        let mut state = match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        if state.status == "queued" {
            state.status = "running".to_string();
        }
        if state.started.is_none() {
            state.started = Some(Instant::now());
        }
    }

    fn update_progress(&self, progress: &RouteProgress) {
        let mut state = match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        let next = route_progress_json(progress);
        state.progress = Some(merge_progress(state.progress.as_ref(), next));
        if state.status == "queued" {
            state.status = "running".to_string();
        }
        if state.started.is_none() {
            state.started = Some(Instant::now());
        }
    }

    fn finish(&self, result: Result<Value, String>) {
        let mut state = match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        match result {
            Ok(value) => {
                let status = value
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or(if self.tool == "route" {
                        "failed"
                    } else {
                        "completed"
                    })
                    .to_string();
                state.stop_reason = value
                    .get("stop_reason")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                state.status = status;
                let elapsed_ms = state.started.map_or(0, |start| {
                    start.elapsed().as_millis().try_into().unwrap_or(u64::MAX)
                });
                if let Some(progress) =
                    terminal_progress(state.progress.as_ref(), &value, elapsed_ms)
                {
                    state.progress = Some(progress);
                }
                state.result = Some(value);
            }
            Err(error) => {
                state.status = "failed".to_string();
                state.error = Some(error);
            }
        }
        state.finished = Some(Instant::now());
    }
}

/// Per-request cancellation, progress and server context.
#[derive(Clone)]
struct RequestContext {
    server: Arc<ServerState>,
    cancel: Arc<AtomicBool>,
    notifications: Option<NotificationSink>,
}

impl RequestContext {
    #[cfg(test)]
    fn default_context() -> Self {
        Self {
            server: ServerState::default_state(),
            cancel: Arc::new(AtomicBool::new(false)),
            notifications: None,
        }
    }
}

#[derive(Clone)]
struct ToolContext {
    server: Arc<ServerState>,
    cancel: Arc<AtomicBool>,
    stop: Option<Arc<AtomicBool>>,
    progress: Option<RouteProgressSink>,
    started: Option<Arc<dyn Fn() + Send + Sync>>,
    job_id: Option<String>,
    job: Option<Arc<AsyncJob>>,
}

fn route_progress_json(progress: &RouteProgress) -> Value {
    json!({
        "phase": progress.phase.as_str(),
        "round": progress.round,
        "pass": progress.pass,
        "refinement_level": progress.refinement_level,
        "routed": progress.routed,
        "best_routed": progress.best_routed,
        "connections": progress.connections,
        "elapsed_ms": progress.elapsed_ms,
    })
}

/// Overwrites a progress snapshot with non-null fields from the latest event,
/// preserving counters and round/pass metadata across phase-only events.
fn merge_progress(previous: Option<&Value>, next: Value) -> Value {
    let mut merged = previous.cloned().unwrap_or_else(|| json!({}));
    let (Some(target), Some(source)) = (merged.as_object_mut(), next.as_object()) else {
        return next;
    };
    for (key, value) in source {
        if key == "phase" || !value.is_null() {
            target.insert(key.clone(), value.clone());
        }
    }
    merged
}

/// Fills a terminal progress object from the route result's final state.
fn terminal_progress(previous: Option<&Value>, result: &Value, elapsed_ms: u64) -> Option<Value> {
    let Some(routing) = result.get("routing").and_then(Value::as_object) else {
        return previous.cloned();
    };
    let mut progress = previous.cloned().unwrap_or_else(|| {
        json!({
            "phase": "output",
            "round": null,
            "pass": null,
            "refinement_level": null,
            "routed": null,
            "best_routed": null,
            "connections": null,
            "elapsed_ms": 0,
        })
    });
    let target = progress.as_object_mut()?;
    if let Some(round) = routing
        .get("rounds")
        .and_then(Value::as_array)
        .and_then(|rounds| rounds.last())
    {
        if let Some(value) = round.get("round") {
            target.insert("round".to_string(), value.clone());
        }
        if let Some(value) = round.get("passes") {
            target.insert("pass".to_string(), value.clone());
        }
    }
    if let Some(value) = routing.get("routed") {
        target.insert("routed".to_string(), value.clone());
        target.insert("best_routed".to_string(), value.clone());
    }
    if let Some(value) = routing.get("connections") {
        target.insert("connections".to_string(), value.clone());
    }
    target.insert("elapsed_ms".to_string(), json!(elapsed_ms));
    Some(progress)
}

fn progress_message(progress: &RouteProgress) -> String {
    format!(
        "phase={} round={} pass={} refinement={} routed={}/{} best={} elapsed_ms={}",
        progress.phase.as_str(),
        progress
            .round
            .map_or_else(String::new, |value| value.to_string()),
        progress
            .pass
            .map_or_else(String::new, |value| value.to_string()),
        progress
            .refinement_level
            .map_or_else(String::new, |value| value.to_string()),
        progress
            .routed
            .map_or_else(String::new, |value| value.to_string()),
        progress
            .connections
            .map_or_else(String::new, |value| value.to_string()),
        progress
            .best_routed
            .map_or_else(String::new, |value| value.to_string()),
        progress.elapsed_ms
    )
}

type ProgressLogKey = (RoutePhase, Option<u32>, Option<u32>, Option<u32>);
type InfoLogKey = (RoutePhase, Option<u32>, Option<u32>);

#[derive(Default)]
struct RouteLogState {
    info_key: Option<InfoLogKey>,
    progress_key: Option<ProgressLogKey>,
    info_at: Option<Instant>,
}

struct RouteLogger {
    config: Arc<ServerConfig>,
    label: String,
    started: Instant,
    state: Mutex<RouteLogState>,
    sink: Arc<dyn Fn(&str) + Send + Sync>,
}

impl RouteLogger {
    fn new(config: Arc<ServerConfig>, job_id: Option<&str>) -> Self {
        let label = job_id.map_or_else(|| "route".to_string(), |id| format!("job {id}"));
        Self {
            config,
            label,
            started: Instant::now(),
            state: Mutex::new(RouteLogState::default()),
            sink: Arc::new(|line| eprintln!("{line}")),
        }
    }

    #[cfg(test)]
    fn with_sink(
        config: Arc<ServerConfig>,
        job_id: Option<&str>,
        sink: Arc<dyn Fn(&str) + Send + Sync>,
    ) -> Self {
        let mut logger = Self::new(config, job_id);
        logger.sink = sink;
        logger
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, RouteLogState> {
        match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn log(&self, level: LogLevel, message: &str) {
        if self.config.log_enabled(level) {
            (self.sink)(&format!("[{}] {message}", self.label));
        }
    }

    fn info(&self, message: &str) {
        self.log(LogLevel::Info, message);
    }

    fn started(&self, summary: &str) {
        self.info(&format!("started {summary}"));
    }

    fn progress(&self, progress: &RouteProgress) {
        let message = progress_log_message(progress);
        if self.config.log_enabled(LogLevel::Trace) {
            self.log(LogLevel::Trace, &message);
            return;
        }
        if self.config.log_enabled(LogLevel::Debug) {
            let key = (
                progress.phase,
                progress.round,
                progress.pass,
                progress.refinement_level,
            );
            let changed = {
                let mut state = self.lock_state();
                if state.progress_key == Some(key) {
                    false
                } else {
                    state.progress_key = Some(key);
                    true
                }
            };
            if changed {
                self.log(LogLevel::Debug, &message);
            }
            return;
        }
        if self.config.log_enabled(LogLevel::Info) {
            let key = (progress.phase, progress.round, progress.refinement_level);
            let interval = self.config.log_progress_interval_ms;
            let changed = {
                let mut state = self.lock_state();
                let interval_due = interval > 0
                    && state
                        .info_at
                        .is_none_or(|at| u128::from(interval) <= at.elapsed().as_millis());
                let changed = state.info_key != Some(key) || interval_due;
                if changed {
                    state.info_key = Some(key);
                    state.info_at = Some(Instant::now());
                }
                changed
            };
            if changed {
                self.log(LogLevel::Info, &message);
            }
        }
    }

    fn round(&self, round: &RoundStats) {
        let message = format!(
            "round={} ended stopped_by={} passes={} end_routed={} best_routed={} elapsed={}ms",
            round.round,
            round.stopped_by.as_str(),
            round.passes,
            round.end_routed,
            round.best_routed,
            round.elapsed_ms
        );
        if self.config.log_enabled(LogLevel::Trace) {
            self.log(LogLevel::Trace, &message);
        } else if self.config.log_enabled(LogLevel::Debug) {
            self.log(LogLevel::Debug, &message);
        }
    }

    fn checkpoint(&self, status: &CheckpointStatus) {
        self.info(&format!(
            "checkpoint status={} routed={}/{} round={} pass={} drc={} violations={} session={} drc_output={} updated_at={}",
            status.status,
            status.routed,
            status.connections,
            status
                .round
                .map_or_else(String::new, |value| value.to_string()),
            status
                .pass
                .map_or_else(String::new, |value| value.to_string()),
            if status.drc_path.is_some() { "on" } else { "off" },
            status
                .drc_violations
                .map_or_else(|| "none".to_string(), |value| value.to_string()),
            status.session_path,
            status.drc_path.as_deref().unwrap_or("none"),
            status.updated_at_ms
        ));
    }

    fn terminal_value(&self, value: &Value) {
        let status = value
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("failed");
        let success = value
            .get("success")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let routing = value.get("routing");
        let field = |name: &str| {
            routing
                .and_then(|routing| routing.get(name))
                .and_then(Value::as_u64)
                .unwrap_or(0)
        };
        let routed = field("routed");
        let connections = field("connections");
        let unrouted = field("unrouted");
        let violations = value
            .pointer("/drc/violations")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let gpu_attempted = value
            .pointer("/effective_options/gpu_attempted")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let gpu_used = value
            .pointer("/effective_options/gpu_used")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let output = value
            .pointer("/wrote/session")
            .and_then(Value::as_str)
            .unwrap_or("none");
        let drc_output = value
            .pointer("/wrote/drc")
            .and_then(Value::as_str)
            .unwrap_or("none");
        let elapsed = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.info(&format!(
            "{status} success={success} routed={routed}/{connections} unrouted={unrouted} drc={violations} gpu_used={gpu_used} gpu_fallback={} output={output} drc_output={drc_output} elapsed={elapsed}ms",
            gpu_attempted && !gpu_used
        ));
    }

    fn terminal_error(&self, error: &str) {
        self.info(&format!("failed error={}", bounded_log_text(error)));
    }
}

fn bounded_log_text(text: &str) -> String {
    let single_line = text.replace(['\r', '\n'], " ");
    let mut bounded: String = single_line.chars().take(240).collect();
    if single_line.chars().count() > 240 {
        bounded.push_str("...");
    }
    bounded
}

fn progress_log_message(progress: &RouteProgress) -> String {
    let mut parts = vec![format!("phase={}", progress.phase.as_str())];
    if let Some(level) = progress.refinement_level {
        parts.push(format!("refinement={level}"));
    }
    if let Some(round) = progress.round {
        parts.push(format!("round={round}"));
    }
    if let Some(pass) = progress.pass {
        parts.push(format!("pass={pass}"));
    }
    if let Some(routed) = progress.routed {
        let connections = progress
            .connections
            .map_or_else(|| "?".to_string(), |value| value.to_string());
        parts.push(format!("routed={routed}/{connections}"));
    }
    if let Some(best) = progress.best_routed {
        parts.push(format!("best_routed={best}"));
    }
    parts.push(format!("elapsed={}ms", progress.elapsed_ms));
    parts.join(" ")
}

struct RpcError {
    code: i64,
    message: String,
}

impl RpcError {
    fn invalid_params(message: impl Into<String>) -> Self {
        Self {
            code: -32_602,
            message: message.into(),
        }
    }
}

struct HttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl HttpRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
}

struct HttpError {
    status: &'static str,
    message: String,
}

impl HttpError {
    fn new(status: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
}

/// Runs the MCP server entry point.
pub fn run(args: &[String]) -> ExitCode {
    if args
        .iter()
        .any(|argument| argument == "--help" || argument == "-h")
    {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let parsed = match parse_mcp_arguments(args) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("rurouting mcp: {error}");
            return ExitCode::from(2);
        }
    };
    let mut config = match parsed.config.as_deref() {
        Some(path) => match ServerConfig::load(path) {
            Ok(config) => config,
            Err(error) => {
                eprintln!("rurouting mcp: {error}");
                return ExitCode::from(2);
            }
        },
        None => ServerConfig::default(),
    };
    if let Err(error) = config.apply_overrides(&parsed.overrides) {
        eprintln!("rurouting mcp: {error}");
        return ExitCode::from(2);
    }
    let http_address = config.http.clone();
    let state = Arc::new(ServerState::new(config));
    let result = match http_address {
        Some(address) => run_http(&address, &state),
        None => run_stdio(&state),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("rurouting mcp: {error}");
            ExitCode::from(1)
        }
    }
}

fn request_id_key(id: &Value) -> String {
    serde_json::to_string(id).unwrap_or_default()
}

fn route_request_id(message: &Value) -> Option<(String, Value)> {
    if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || message.get("method").and_then(Value::as_str) != Some("tools/call")
        || message.pointer("/params/name").and_then(Value::as_str) != Some("route")
    {
        return None;
    }
    let id = message.get("id")?;
    (id.is_string() || id.is_number()).then(|| (request_id_key(id), id.clone()))
}

fn cancellation_request_id(message: &Value) -> Option<String> {
    if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || message.get("method").and_then(Value::as_str) != Some("notifications/cancelled")
    {
        return None;
    }
    let id = message.pointer("/params/requestId")?;
    (id.is_string() || id.is_number()).then(|| request_id_key(id))
}

fn write_json_line(stdout: &Arc<Mutex<std::io::Stdout>>, value: &Value) -> Result<(), String> {
    let text = serde_json::to_string(value).map_err(|error| error.to_string())?;
    let mut output = match stdout.lock() {
        Ok(output) => output,
        Err(poisoned) => poisoned.into_inner(),
    };
    writeln!(output, "{text}").map_err(|error| error.to_string())?;
    output.flush().map_err(|error| error.to_string())
}

fn stdio_notification_sink(stdout: Arc<Mutex<std::io::Stdout>>) -> NotificationSink {
    Arc::new(move |message| {
        let _ = write_json_line(&stdout, &message);
    })
}

fn run_stdio(state: &Arc<ServerState>) -> Result<(), String> {
    let stdin = std::io::stdin();
    let stdout = Arc::new(Mutex::new(std::io::stdout()));
    let cancellations: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let mut workers = Vec::new();
    for line in stdin.lock().lines() {
        let line = line.map_err(|error| error.to_string())?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let value = match serde_json::from_str::<Value>(trimmed) {
            Ok(value) => value,
            Err(error) => {
                let response =
                    error_response(&Value::Null, -32_700, format!("Parse error: {error}"));
                write_json_line(&stdout, &response)?;
                continue;
            }
        };
        if let Some(request_id) = cancellation_request_id(&value) {
            let registry = match cancellations.lock() {
                Ok(registry) => registry,
                Err(poisoned) => poisoned.into_inner(),
            };
            if let Some(flag) = registry.get(&request_id) {
                flag.store(true, Ordering::Relaxed);
            }
            continue;
        }
        if let Some((key, request_id)) = route_request_id(&value) {
            let cancel = Arc::new(AtomicBool::new(false));
            {
                let mut registry = match cancellations.lock() {
                    Ok(registry) => registry,
                    Err(poisoned) => poisoned.into_inner(),
                };
                registry.insert(key.clone(), Arc::clone(&cancel));
            }
            let worker_state = Arc::clone(state);
            let worker_stdout = Arc::clone(&stdout);
            let worker_registry = Arc::clone(&cancellations);
            let worker_value = value.clone();
            let worker_key = key.clone();
            let spawned = std::thread::Builder::new()
                .name("rurouting-mcp-route".to_string())
                .spawn(move || {
                    let notifications = Some(stdio_notification_sink(Arc::clone(&worker_stdout)));
                    let context = RequestContext {
                        server: worker_state,
                        cancel,
                        notifications,
                    };
                    if let Some(response) = handle_payload_with_context(&worker_value, &context) {
                        let _ = write_json_line(&worker_stdout, &response);
                    }
                    let mut registry = match worker_registry.lock() {
                        Ok(registry) => registry,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    registry.remove(&worker_key);
                });
            match spawned {
                Ok(handle) => workers.push(handle),
                Err(error) => {
                    let mut registry = match cancellations.lock() {
                        Ok(registry) => registry,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    registry.remove(&key);
                    let response = error_response(
                        &request_id,
                        -32_603,
                        format!("cannot start route worker: {error}"),
                    );
                    write_json_line(&stdout, &response)?;
                }
            }
            continue;
        }
        let context = RequestContext {
            server: Arc::clone(state),
            cancel: Arc::new(AtomicBool::new(false)),
            notifications: Some(stdio_notification_sink(Arc::clone(&stdout))),
        };
        let response = handle_payload_with_context(&value, &context);
        if let Some(response) = response {
            write_json_line(&stdout, &response)?;
        }
    }
    for worker in workers {
        let _ = worker.join();
    }
    Ok(())
}

fn run_http(address: &str, state: &Arc<ServerState>) -> Result<(), String> {
    let listener =
        TcpListener::bind(address).map_err(|error| format!("cannot bind {address}: {error}"))?;
    let local = listener
        .local_addr()
        .map_err(|error| format!("cannot read local address: {error}"))?;
    let token = std::env::var("RURUTING_MCP_TOKEN")
        .ok()
        .filter(|token| !token.is_empty());
    let config = Arc::clone(&state.config);
    if !local.ip().is_loopback() && token.is_none() && config.log_enabled(LogLevel::Warn) {
        eprintln!(
            "rurouting mcp: warning: listening on non-loopback address {local} without authentication; set RURUTING_MCP_TOKEN"
        );
    }
    println!("rurouting MCP HTTP listening on http://{local}/mcp (alias /v1/mcp)");
    let active = Arc::new(AtomicUsize::new(0));
    for incoming in listener.incoming() {
        match incoming {
            Ok(mut stream) => {
                let previous = active.fetch_add(1, Ordering::SeqCst);
                if previous >= config.max_connections {
                    active.fetch_sub(1, Ordering::SeqCst);
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
                    let _ = send_http_error(
                        &mut stream,
                        "503 Service Unavailable",
                        "too many concurrent connections",
                        &[],
                    );
                    continue;
                }
                let guard = ConnectionGuard(Arc::clone(&active));
                let connection_token = token.clone();
                let connection_state = Arc::clone(state);
                let timeout = Duration::from_secs(config.socket_timeout_seconds);
                let spawned = std::thread::Builder::new()
                    .name("rurouting-mcp-http".to_string())
                    .spawn(move || {
                        let _guard = guard;
                        let _ = stream.set_read_timeout(Some(timeout));
                        let _ = stream.set_write_timeout(Some(timeout));
                        if let Err(error) = handle_http_with_state(
                            &mut stream,
                            connection_token.as_deref(),
                            &connection_state,
                        ) && connection_state.config.log_enabled(LogLevel::Warn)
                        {
                            eprintln!("rurouting mcp http: {error}");
                        }
                    });
                if let Err(error) = spawned {
                    eprintln!("rurouting mcp http spawn: {error}");
                }
            }
            Err(error) => eprintln!("rurouting mcp http accept: {error}"),
        }
    }
    Ok(())
}

struct ConnectionGuard(Arc<AtomicUsize>);

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
fn handle_http(stream: &mut TcpStream, token: Option<&str>) -> Result<(), String> {
    let state = ServerState::default_state();
    handle_http_with_state(stream, token, &state)
}

fn handle_http_with_state(
    stream: &mut TcpStream,
    token: Option<&str>,
    state: &Arc<ServerState>,
) -> Result<(), String> {
    let request = match read_http_request(stream, &state.config) {
        Ok(request) => request,
        Err(error) => {
            let body = serde_json::to_vec(&json!({"error": error.message}))
                .map_err(|error| format!("serialize HTTP error: {error}"))?;
            return send_http_response(stream, error.status, "application/json", &body, &[]);
        }
    };
    let origin = request.header("origin").map(str::to_string);
    if let Some(origin) = origin.as_deref()
        && !allowed_origin(origin)
    {
        return send_http_error(stream, "403 Forbidden", "Origin not allowed", &[]);
    }
    if requires_auth(&request.path)
        && !request.method.eq_ignore_ascii_case("OPTIONS")
        && let Some(expected) = token
        && !bearer_authorized(&request, expected)
    {
        return send_http_error(
            stream,
            "401 Unauthorized",
            "Missing or invalid bearer token",
            &[("WWW-Authenticate", "Bearer")],
        );
    }
    if let Some(version) = request.header("mcp-protocol-version")
        && !supported_protocol_version(version)
    {
        return send_http_error(
            stream,
            "400 Bad Request",
            &format!("Unsupported MCP-Protocol-Version: {version}"),
            &[],
        );
    }
    dispatch_http(stream, &request, origin.as_deref(), state)
}

fn requires_auth(path: &str) -> bool {
    MCP_PATHS.contains(&path)
        || path == "/jobs"
        || path.starts_with("/jobs/")
        || path == LAYOUT_FEEDBACK_PATH
}

const fn supported_protocol_version(version: &str) -> bool {
    version.eq_ignore_ascii_case(PROTOCOL_VERSION)
}

fn bearer_authorized(request: &HttpRequest, expected: &str) -> bool {
    let Some(header) = request.header("authorization") else {
        return false;
    };
    let Some((scheme, token)) = header.split_once(' ') else {
        return false;
    };
    scheme.eq_ignore_ascii_case("Bearer")
        && constant_time_eq(token.trim().as_bytes(), expected.as_bytes())
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    let mut diff = left.len() ^ right.len();
    let (longer, shorter) = if left.len() >= right.len() {
        (left, right)
    } else {
        (right, left)
    };
    for (a, b) in longer
        .iter()
        .copied()
        .zip(shorter.iter().copied().chain(std::iter::repeat(0)))
    {
        diff |= usize::from(a ^ b);
    }
    diff == 0
}

fn allowed_origin(origin: &str) -> bool {
    if !origin.bytes().all(is_visible_byte) {
        return false;
    }
    let Some(rest) = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
    else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or(rest);
    let host = if let Some(after_bracket) = authority.strip_prefix('[') {
        after_bracket.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or(authority)
    };
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

const fn is_visible_byte(byte: u8) -> bool {
    byte >= 0x21 && byte <= 0x7e
}

fn is_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn is_header_value_byte(byte: u8) -> bool {
    byte == b'\t' || (0x20..=0x7e).contains(&byte)
}

fn read_http_request(
    stream: &mut TcpStream,
    config: &ServerConfig,
) -> Result<HttpRequest, HttpError> {
    let (buffer, header_end) = read_http_head(stream, config.max_header_bytes)?;
    let header_text = std::str::from_utf8(&buffer[..header_end])
        .map_err(|_| HttpError::new("400 Bad Request", "request headers are not valid UTF-8"))?;
    let (method, path, headers) = parse_http_head(header_text)?;
    let body = read_http_body(
        stream,
        &buffer[(header_end + 4).min(buffer.len())..],
        &method,
        &headers,
        config.max_body_bytes,
    )?;
    Ok(HttpRequest {
        method,
        path,
        headers,
        body,
    })
}

fn read_http_head(
    stream: &mut TcpStream,
    max_header_bytes: usize,
) -> Result<(Vec<u8>, usize), HttpError> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let header_end = loop {
        if let Some(position) = find_bytes(&buffer, b"\r\n\r\n") {
            break position;
        }
        if buffer.len() > max_header_bytes {
            return Err(HttpError::new(
                "431 Request Header Fields Too Large",
                "request headers too large",
            ));
        }
        let read = stream
            .read(&mut chunk)
            .map_err(|error| read_http_error(&error, "read request"))?;
        if read == 0 {
            return Err(HttpError::new(
                "400 Bad Request",
                "connection closed before request headers",
            ));
        }
        buffer.extend_from_slice(&chunk[..read]);
    };
    if header_end > max_header_bytes {
        return Err(HttpError::new(
            "431 Request Header Fields Too Large",
            "request headers too large",
        ));
    }
    Ok((buffer, header_end))
}

fn parse_http_head(
    header_text: &str,
) -> Result<(String, String, HashMap<String, String>), HttpError> {
    let mut lines = header_text.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| HttpError::new("400 Bad Request", "missing request line"))?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| HttpError::new("400 Bad Request", "missing HTTP method"))?;
    let target = parts
        .next()
        .ok_or_else(|| HttpError::new("400 Bad Request", "missing request target"))?;
    let version = parts
        .next()
        .ok_or_else(|| HttpError::new("400 Bad Request", "missing HTTP version"))?;
    if parts.next().is_some() {
        return Err(HttpError::new("400 Bad Request", "malformed request line"));
    }
    if !method.bytes().all(is_token_byte)
        || !target.bytes().all(is_visible_byte)
        || !version.bytes().all(is_visible_byte)
    {
        return Err(HttpError::new(
            "400 Bad Request",
            "request line contains invalid characters",
        ));
    }
    if !matches!(version, "HTTP/1.0" | "HTTP/1.1") {
        return Err(HttpError::new(
            "505 HTTP Version Not Supported",
            "only HTTP/1.0 and HTTP/1.1 are supported",
        ));
    }
    if !target.starts_with('/') {
        return Err(HttpError::new(
            "400 Bad Request",
            "request target must start with '/'",
        ));
    }
    let path = target.split('?').next().unwrap_or(target).to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| HttpError::new("400 Bad Request", "malformed header"))?;
        let raw_name = name.trim();
        if raw_name.is_empty() || !raw_name.bytes().all(is_token_byte) {
            return Err(HttpError::new("400 Bad Request", "invalid header name"));
        }
        let value = value.trim_matches([' ', '\t']);
        if !value.bytes().all(is_header_value_byte) {
            return Err(HttpError::new("400 Bad Request", "invalid header value"));
        }
        headers.insert(raw_name.to_ascii_lowercase(), value.to_string());
    }
    Ok((method.to_string(), path, headers))
}

fn read_http_body(
    stream: &mut TcpStream,
    initial: &[u8],
    method: &str,
    headers: &HashMap<String, String>,
    max_body_bytes: usize,
) -> Result<Vec<u8>, HttpError> {
    if let Some(transfer) = headers.get("transfer-encoding")
        && !transfer.eq_ignore_ascii_case("identity")
    {
        return Err(HttpError::new(
            "501 Not Implemented",
            "Transfer-Encoding is not supported; send Content-Length",
        ));
    }
    let content_length = match headers.get("content-length") {
        Some(value) => Some(
            value
                .parse::<usize>()
                .map_err(|_| HttpError::new("400 Bad Request", "invalid Content-Length"))?,
        ),
        None => None,
    };
    if let Some(length) = content_length
        && length > max_body_bytes
    {
        return Err(HttpError::new(
            "413 Payload Too Large",
            format!("request body exceeds {max_body_bytes}-byte limit"),
        ));
    }
    if let Some(expect) = headers.get("expect")
        && !expect.eq_ignore_ascii_case("100-continue")
    {
        return Err(HttpError::new(
            "417 Expectation Failed",
            "only Expect: 100-continue is supported",
        ));
    }
    let wants_body = method.eq_ignore_ascii_case("POST");
    if wants_body && content_length.is_none() {
        return Err(HttpError::new(
            "411 Length Required",
            "POST requests require Content-Length",
        ));
    }
    let body_length = if wants_body {
        content_length.unwrap_or(0)
    } else {
        0
    };
    if headers
        .get("expect")
        .is_some_and(|value| value.eq_ignore_ascii_case("100-continue"))
        && body_length > 0
    {
        stream
            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
            .map_err(|error| {
                HttpError::new("400 Bad Request", format!("write 100 Continue: {error}"))
            })?;
        stream.flush().map_err(|error| {
            HttpError::new("400 Bad Request", format!("flush 100 Continue: {error}"))
        })?;
    }
    let mut chunk = [0_u8; 4096];
    let mut body = initial.to_vec();
    while body.len() < body_length {
        let read = stream
            .read(&mut chunk)
            .map_err(|error| read_http_error(&error, "read request body"))?;
        if read == 0 {
            return Err(HttpError::new(
                "400 Bad Request",
                "request body ended early",
            ));
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(body_length);
    Ok(body)
}

fn read_http_error(error: &std::io::Error, context: &str) -> HttpError {
    let status = match error.kind() {
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => "408 Request Timeout",
        _ => "400 Bad Request",
    };
    HttpError::new(status, format!("{context}: {error}"))
}

#[expect(
    clippy::too_many_lines,
    reason = "HTTP routing groups method, auth, MCP, jobs and artifact endpoint dispatch in one place"
)]
fn dispatch_http(
    stream: &mut TcpStream,
    request: &HttpRequest,
    allow_origin: Option<&str>,
    state: &Arc<ServerState>,
) -> Result<(), String> {
    let method = request.method.as_str();
    let path = request.path.as_str();
    if method.eq_ignore_ascii_case("OPTIONS")
        && (MCP_PATHS.contains(&path)
            || path == "/jobs"
            || path.starts_with("/jobs/")
            || path == LAYOUT_FEEDBACK_PATH)
    {
        return handle_preflight(stream, allow_origin, path);
    }
    if method.eq_ignore_ascii_case("POST") && path == LAYOUT_FEEDBACK_PATH {
        return handle_layout_feedback(stream, request, allow_origin);
    }
    if method.eq_ignore_ascii_case("POST") && MCP_PATHS.contains(&path) {
        return handle_mcp_post(stream, request, allow_origin, state);
    }
    if method.eq_ignore_ascii_case("GET") && path == "/health" {
        return send_json_response(
            stream,
            "200 OK",
            &health_value(state),
            &cors_headers(allow_origin),
        );
    }
    if method.eq_ignore_ascii_case("GET") && path == "/.well-known/agent.json" {
        return send_json_response(
            stream,
            "200 OK",
            &agent_card(state),
            &cors_headers(allow_origin),
        );
    }
    if method.eq_ignore_ascii_case("POST") && path == "/jobs" {
        return handle_job_submit(stream, request, allow_origin, state);
    }
    if method.eq_ignore_ascii_case("GET")
        && let Some(job_id) = job_id_from_path(path)
    {
        return handle_job_status(stream, allow_origin, state, job_id);
    }
    if method.eq_ignore_ascii_case("POST")
        && let Some(job_id) = cancel_job_id_from_path(path)
    {
        return handle_job_cancel(stream, allow_origin, state, job_id);
    }
    if method.eq_ignore_ascii_case("POST")
        && let Some(job_id) = stop_job_id_from_path(path)
    {
        return handle_job_stop(stream, allow_origin, state, job_id);
    }
    if method.eq_ignore_ascii_case("GET")
        && let Some(job_id) = job_artifacts_id_from_path(path)
    {
        return handle_job_artifacts(stream, allow_origin, state, job_id);
    }
    if method.eq_ignore_ascii_case("GET")
        && let Some((job_id, name)) = job_artifact_download_from_path(path)
    {
        return handle_job_artifact_download(stream, allow_origin, state, job_id, name);
    }
    if MCP_PATHS.contains(&path) {
        let mut headers = cors_headers(allow_origin);
        headers.push(("Allow", "POST, OPTIONS"));
        return send_http_response(
            stream,
            "405 Method Not Allowed",
            "application/json",
            br#"{"error":"this stateless MCP endpoint only supports POST JSON-RPC requests"}"#,
            &headers,
        );
    }
    if matches!(path, "/health" | "/.well-known/agent.json") {
        let mut headers = cors_headers(allow_origin);
        headers.push(("Allow", "GET"));
        return send_http_response(
            stream,
            "405 Method Not Allowed",
            "application/json",
            br#"{"error":"method not allowed"}"#,
            &headers,
        );
    }
    if path == "/jobs" {
        let mut headers = cors_headers(allow_origin);
        headers.push(("Allow", "POST, OPTIONS"));
        return send_http_response(
            stream,
            "405 Method Not Allowed",
            "application/json",
            br#"{"error":"method not allowed"}"#,
            &headers,
        );
    }
    if path == LAYOUT_FEEDBACK_PATH {
        let mut headers = cors_headers(allow_origin);
        headers.push(("Allow", "POST, OPTIONS"));
        return send_http_response(
            stream,
            "405 Method Not Allowed",
            "application/json",
            br#"{"error":"method not allowed"}"#,
            &headers,
        );
    }
    if path.starts_with("/jobs/") {
        let mut headers = cors_headers(allow_origin);
        headers.push(("Allow", "GET, POST, OPTIONS"));
        return send_http_response(
            stream,
            "405 Method Not Allowed",
            "application/json",
            br#"{"error":"method not allowed"}"#,
            &headers,
        );
    }
    send_http_response(
        stream,
        "404 Not Found",
        "application/json",
        br#"{"error":"not found"}"#,
        &cors_headers(allow_origin),
    )
}

fn handle_preflight(
    stream: &mut TcpStream,
    allow_origin: Option<&str>,
    path: &str,
) -> Result<(), String> {
    let mut headers = cors_headers(allow_origin);
    if allow_origin.is_some() {
        let methods = if MCP_PATHS.contains(&path) || path == LAYOUT_FEEDBACK_PATH {
            "POST, OPTIONS"
        } else {
            "GET, POST, OPTIONS"
        };
        headers.push(("Access-Control-Allow-Methods", methods));
        headers.push((
            "Access-Control-Allow-Headers",
            "Content-Type, Accept, Authorization, MCP-Protocol-Version, Mcp-Session-Id, Last-Event-ID",
        ));
        headers.push(("Access-Control-Max-Age", "600"));
    }
    send_http_response(
        stream,
        "204 No Content",
        "text/plain; charset=utf-8",
        b"",
        &headers,
    )
}

fn handle_mcp_post(
    stream: &mut TcpStream,
    request: &HttpRequest,
    allow_origin: Option<&str>,
    state: &Arc<ServerState>,
) -> Result<(), String> {
    let cors = cors_headers(allow_origin);
    let content_type = request.header("content-type").unwrap_or_default();
    let media_type = content_type.split(';').next().unwrap_or_default().trim();
    if !media_type.eq_ignore_ascii_case("application/json") {
        return send_http_error(
            stream,
            "415 Unsupported Media Type",
            "Content-Type must be application/json",
            &cors,
        );
    }
    if !accepts_json(request.header("accept")) {
        return send_http_error(
            stream,
            "406 Not Acceptable",
            "Accept must allow application/json",
            &cors,
        );
    }
    let value = match serde_json::from_slice::<Value>(&request.body) {
        Ok(value) => value,
        Err(error) => {
            let response = error_response(&Value::Null, -32_700, format!("Parse error: {error}"));
            let body = serde_json::to_vec(&response)
                .map_err(|error| format!("serialize response: {error}"))?;
            return send_http_response(stream, "400 Bad Request", "application/json", &body, &cors);
        }
    };
    let context = RequestContext {
        server: Arc::clone(state),
        cancel: Arc::new(AtomicBool::new(false)),
        notifications: None,
    };
    match handle_payload_with_context(&value, &context) {
        Some(response) => {
            let body = serde_json::to_vec(&response)
                .map_err(|error| format!("serialize response: {error}"))?;
            let status = if invalid_request_response(&response) {
                "400 Bad Request"
            } else {
                "200 OK"
            };
            send_http_response(stream, status, "application/json", &body, &cors)
        }
        None => send_http_response(stream, "202 Accepted", "application/json", b"", &cors),
    }
}

fn handle_layout_feedback(
    stream: &mut TcpStream,
    request: &HttpRequest,
    allow_origin: Option<&str>,
) -> Result<(), String> {
    let cors = cors_headers(allow_origin);
    let content_type = request.header("content-type").unwrap_or_default();
    let media_type = content_type.split(';').next().unwrap_or_default().trim();
    if !media_type.eq_ignore_ascii_case("application/json") {
        return send_http_error(
            stream,
            "415 Unsupported Media Type",
            "Content-Type must be application/json",
            &cors,
        );
    }
    if !accepts_json(request.header("accept")) {
        return send_http_error(
            stream,
            "406 Not Acceptable",
            "Accept must allow application/json",
            &cors,
        );
    }
    let value = match serde_json::from_slice::<Value>(&request.body) {
        Ok(value) => value,
        Err(error) => {
            return send_http_error(
                stream,
                "400 Bad Request",
                &format!("parse error: {error}"),
                &cors,
            );
        }
    };
    if let Err(message) = validate_schema(&layout_feedback_input_schema(), &value, "arguments") {
        return send_http_error(
            stream,
            "400 Bad Request",
            &format!("Invalid arguments: {message}"),
            &cors,
        );
    }
    match run_layout_profile_tool(&value) {
        Ok(result) => send_json_response(stream, "200 OK", &result, &cors),
        Err(error) => send_http_error(stream, "400 Bad Request", &error, &cors),
    }
}

fn send_json_response(
    stream: &mut TcpStream,
    status: &str,
    value: &Value,
    extra_headers: &[(&str, &str)],
) -> Result<(), String> {
    let body =
        serde_json::to_vec(value).map_err(|error| format!("serialize JSON response: {error}"))?;
    send_http_response(stream, status, "application/json", &body, extra_headers)
}

fn health_value(state: &ServerState) -> Value {
    let retained_jobs = match state.jobs.lock() {
        Ok(jobs) => jobs.len(),
        Err(poisoned) => poisoned.into_inner().len(),
    };
    let mut jobs = state.limiter.snapshot();
    if let Some(object) = jobs.as_object_mut() {
        object.insert("retained_jobs".to_string(), json!(retained_jobs));
        object.insert(
            "max_retained_jobs".to_string(),
            json!(state.config.max_retained_jobs),
        );
    }
    json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "protocol_version": PROTOCOL_VERSION,
        "gpu_compiled": cfg!(feature = "gpu"),
        "gpu": gpu_health_value(),
        "capabilities": {
            "tools": [
                "route", "drc", "inspect", "layout_profile", "review",
                "job_submit", "job_status", "job_stop", "job_cancel",
                "job_artifacts", "job_artifact"
            ],
            "stdio_progress": true,
            "http_progress": false,
            "async_jobs": true,
            "cancellation": true,
            "graceful_stop": true,
            "checkpoints": true,
            "job_config": true,
            "agent_schema": agent::AGENT_SCHEMA_VERSION,
            "artifacts": state.config.artifact_dir.is_some(),
            "layout_feedback": true,
            "layout_feedback_endpoint": LAYOUT_FEEDBACK_PATH,
        },
        "limits": {
            "max_connections": state.config.max_connections,
            "max_body_bytes": state.config.max_body_bytes,
            "max_header_bytes": state.config.max_header_bytes,
            "socket_timeout_seconds": state.config.socket_timeout_seconds,
            "max_active_jobs": state.config.max_active_jobs,
            "max_queue_length": state.config.max_queue_length,
            "max_total_threads": state.config.max_total_threads,
            "max_total_memory_mb": state.config.max_total_memory_mb,
            "max_job_time_budget_ms": state.config.max_job_time_budget_ms,
            "default_job_time_budget_ms": state.config.default_job_time_budget_ms,
            "log_level": state.config.log_level.as_str(),
            "log_progress_interval_ms": state.config.log_progress_interval_ms,
            "max_retained_jobs": state.config.max_retained_jobs,
            "max_job_config_bytes": MAX_JOB_CONFIG_BYTES,
            "max_server_config_bytes": crate::mcp_config::MAX_SERVER_CONFIG_BYTES,
            "artifact_dir_configured": state.config.artifact_dir.is_some(),
        },
        "jobs": jobs,
    })
}

fn gpu_health_value() -> Value {
    #[cfg(feature = "gpu")]
    {
        let status = crate::gpu::last_status();
        json!({
            "compiled": true,
            "attempted": status.attempted,
            "used": status.used,
            "adapter": status.adapter,
            "backend": status.backend,
            "device_type": status.device_type,
            "driver": status.driver,
            "failure": status.failure,
        })
    }
    #[cfg(not(feature = "gpu"))]
    {
        json!({
            "compiled": false,
            "attempted": false,
            "used": false,
            "adapter": null,
            "backend": null,
            "device_type": null,
            "driver": null,
            "failure": null,
        })
    }
}

fn job_id_from_path(path: &str) -> Option<&str> {
    let id = path.strip_prefix("/jobs/")?;
    (!id.is_empty() && !id.contains('/')).then_some(id)
}

fn cancel_job_id_from_path(path: &str) -> Option<&str> {
    let id = path.strip_prefix("/jobs/")?.strip_suffix("/cancel")?;
    (!id.is_empty() && !id.contains('/')).then_some(id)
}

fn stop_job_id_from_path(path: &str) -> Option<&str> {
    let id = path.strip_prefix("/jobs/")?.strip_suffix("/stop")?;
    (!id.is_empty() && !id.contains('/')).then_some(id)
}

fn job_artifacts_id_from_path(path: &str) -> Option<&str> {
    let id = path.strip_prefix("/jobs/")?.strip_suffix("/artifacts")?;
    (!id.is_empty() && !id.contains('/')).then_some(id)
}

fn job_artifact_download_from_path(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("/jobs/")?;
    let (id, name) = rest.split_once("/artifacts/")?;
    if id.is_empty()
        || id.contains('/')
        || name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || matches!(name, "." | "..")
    {
        return None;
    }
    Some((id, name))
}

fn prune_finished_jobs(jobs: &mut HashMap<String, Arc<AsyncJob>>, max_retained: usize) {
    if jobs.len() <= max_retained {
        return;
    }
    let finished: Vec<String> = jobs
        .iter()
        .filter(|(_, job)| job.is_terminal())
        .map(|(id, _)| id.clone())
        .collect();
    for id in finished {
        if jobs.len() <= max_retained {
            break;
        }
        jobs.remove(&id);
    }
}

struct PreparedJob {
    arguments: Value,
    artifact_root: Option<PathBuf>,
}

enum JobSubmitError {
    BadRequest(String),
    TooManyRequests(String),
    Internal(String),
}

fn prepare_job_submission(
    body: &Value,
    state: &ServerState,
) -> Result<PreparedJob, JobSubmitError> {
    let object = body
        .as_object()
        .ok_or_else(|| JobSubmitError::BadRequest("job body must be a JSON object".to_string()))?;
    let envelope = object.contains_key("tool")
        || object.contains_key("arguments")
        || object.contains_key("artifacts");
    if !envelope {
        validate_schema(&route_input_schema(), body, "arguments")
            .map_err(JobSubmitError::BadRequest)?;
        let prepared = prepare_route_args(body).map_err(JobSubmitError::BadRequest)?;
        return Ok(PreparedJob {
            arguments: prepared,
            artifact_root: None,
        });
    }
    for key in object.keys() {
        if !matches!(key.as_str(), "tool" | "arguments" | "artifacts") {
            return Err(JobSubmitError::BadRequest(format!(
                "unknown job envelope field '{key}'"
            )));
        }
    }
    let tool = object.get("tool").and_then(Value::as_str).ok_or_else(|| {
        JobSubmitError::BadRequest("job envelope requires string 'tool' (route)".to_string())
    })?;
    if tool != "route" {
        return Err(JobSubmitError::BadRequest(format!(
            "unsupported job envelope tool '{tool}'; /jobs accepts route only (use /layout-feedback for layout feedback)"
        )));
    }
    let arguments = object
        .get("arguments")
        .filter(|value| value.is_object())
        .ok_or_else(|| {
            JobSubmitError::BadRequest("job envelope requires object 'arguments'".to_string())
        })?;
    let artifacts = match object.get("artifacts") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => {
            return Err(JobSubmitError::BadRequest(
                "job envelope 'artifacts' must be a boolean".to_string(),
            ));
        }
    };
    validate_schema(&route_input_schema(), arguments, "arguments")
        .map_err(JobSubmitError::BadRequest)?;
    let prepared = prepare_route_args(arguments).map_err(JobSubmitError::BadRequest)?;
    let artifact_root = if artifacts {
        let root = state.config.artifact_dir.clone().ok_or_else(|| {
            JobSubmitError::BadRequest(
                "artifact jobs require server artifact_dir; start the server with --artifact-dir or server config artifact_dir"
                    .to_string(),
            )
        })?;
        for key in [
            "design",
            "job_config",
            "fixed_copper_map",
            "output",
            "drc_output",
            "manifest_output",
            "profile_output",
            "checkpoint_output",
            "checkpoint_drc_output",
            "placement_report_output",
            "adjusted_dsn_output",
            "adjusted_pcb_output",
            "ses_verification_output",
        ] {
            if prepared.get(key).is_some() {
                return Err(JobSubmitError::BadRequest(format!(
                    "artifact jobs require inline design_text and reject server path field '{key}'"
                )));
            }
        }
        if prepared
            .get("design_text")
            .and_then(Value::as_str)
            .is_none()
        {
            return Err(JobSubmitError::BadRequest(
                "artifact jobs require inline 'design_text'".to_string(),
            ));
        }
        Some(root)
    } else {
        None
    };
    Ok(PreparedJob {
        arguments: prepared,
        artifact_root,
    })
}

fn attach_artifact_arguments(
    arguments: &mut Value,
    job_id: &str,
    root: &Path,
) -> Result<PathBuf, String> {
    let job_dir = root.join(job_id);
    if job_dir.exists() {
        fs::remove_dir_all(&job_dir).map_err(|error| {
            format!(
                "cannot clear stale artifact directory {}: {error}",
                job_dir.display()
            )
        })?;
    }
    fs::create_dir_all(&job_dir).map_err(|error| {
        format!(
            "cannot create artifact directory {}: {error}",
            job_dir.display()
        )
    })?;
    let manifest = job_dir.join("manifest.json");
    let Some(object) = arguments.as_object_mut() else {
        return Err("job arguments must be an object".to_string());
    };
    object.insert(
        "output".to_string(),
        json!(job_dir.join("route.ses").to_string_lossy()),
    );
    object.insert(
        "drc_output".to_string(),
        json!(job_dir.join("route.drc.json").to_string_lossy()),
    );
    object.insert(
        "manifest_output".to_string(),
        json!(manifest.to_string_lossy()),
    );
    Ok(job_dir)
}

fn job_snapshot(state: &ServerState, job: &AsyncJob) -> Value {
    let mut snapshot = job.snapshot();
    if state.config.artifact_dir.is_some() {
        snapshot["artifacts_url"] = json!(format!("/jobs/{}/artifacts", job.id));
    }
    snapshot
}

fn handle_job_submit(
    stream: &mut TcpStream,
    request: &HttpRequest,
    allow_origin: Option<&str>,
    state: &Arc<ServerState>,
) -> Result<(), String> {
    let cors = cors_headers(allow_origin);
    let content_type = request.header("content-type").unwrap_or_default();
    let media_type = content_type.split(';').next().unwrap_or_default().trim();
    if !media_type.eq_ignore_ascii_case("application/json") {
        return send_http_error(
            stream,
            "415 Unsupported Media Type",
            "Content-Type must be application/json",
            &cors,
        );
    }
    if !accepts_json(request.header("accept")) {
        return send_http_error(
            stream,
            "406 Not Acceptable",
            "Accept must allow application/json",
            &cors,
        );
    }
    let value = match serde_json::from_slice::<Value>(&request.body) {
        Ok(value) => value,
        Err(error) => {
            return send_http_error(
                stream,
                "400 Bad Request",
                &format!("parse error: {error}"),
                &cors,
            );
        }
    };
    let job = match submit_job(state, &value) {
        Ok(job) => job,
        Err(JobSubmitError::BadRequest(message)) => {
            return send_http_error(
                stream,
                "400 Bad Request",
                &format!("Invalid arguments: {message}"),
                &cors,
            );
        }
        Err(JobSubmitError::TooManyRequests(message)) => {
            return send_http_error(stream, "429 Too Many Requests", &message, &cors);
        }
        Err(JobSubmitError::Internal(message)) => {
            return send_http_error(stream, "500 Internal Server Error", &message, &cors);
        }
    };
    send_json_response(stream, "202 Accepted", &job_snapshot(state, &job), &cors)
}

fn submit_job(state: &Arc<ServerState>, body: &Value) -> Result<Arc<AsyncJob>, JobSubmitError> {
    let prepared = prepare_job_submission(body, state)?;
    let job_id = state
        .next_job_id
        .fetch_add(1, Ordering::Relaxed)
        .to_string();
    let mut arguments = prepared.arguments;
    if let Some(root) = prepared.artifact_root.as_deref() {
        match attach_artifact_arguments(&mut arguments, &job_id, root) {
            Ok(_) => {}
            Err(message) => return Err(JobSubmitError::Internal(message)),
        }
    }
    let job = Arc::new(AsyncJob::new(job_id.clone()));
    {
        let mut jobs = match state.jobs.lock() {
            Ok(jobs) => jobs,
            Err(poisoned) => poisoned.into_inner(),
        };
        prune_finished_jobs(&mut jobs, state.config.max_retained_jobs);
        let active = jobs.values().filter(|entry| entry.is_active()).count();
        let capacity = state
            .config
            .max_active_jobs
            .saturating_add(state.config.max_queue_length);
        if active >= capacity {
            return Err(JobSubmitError::TooManyRequests(
                "job queue is full".to_string(),
            ));
        }
        jobs.insert(job_id.clone(), Arc::clone(&job));
    }
    RouteLogger::new(Arc::clone(&state.config), Some(&job_id)).info("accepted (queued)");
    let worker_state = Arc::clone(state);
    let worker_job = Arc::clone(&job);
    let spawned = std::thread::Builder::new()
        .name(format!("rurouting-job-{job_id}"))
        .spawn(move || run_async_job(&worker_state, &worker_job, &arguments));
    if let Err(error) = spawned {
        let mut jobs = match state.jobs.lock() {
            Ok(jobs) => jobs,
            Err(poisoned) => poisoned.into_inner(),
        };
        jobs.remove(&job_id);
        RouteLogger::new(Arc::clone(&state.config), Some(&job_id))
            .terminal_error(&format!("cannot start job worker: {error}"));
        return Err(JobSubmitError::Internal(format!(
            "cannot start job worker: {error}"
        )));
    }
    Ok(job)
}

fn run_async_job(state: &Arc<ServerState>, job: &Arc<AsyncJob>, arguments: &Value) {
    let progress: RouteProgressSink = {
        let job = Arc::clone(job);
        Arc::new(move |progress| job.update_progress(&progress))
    };
    let started: Arc<dyn Fn() + Send + Sync> = {
        let job = Arc::clone(job);
        Arc::new(move || job.mark_running())
    };
    let context = ToolContext {
        server: Arc::clone(state),
        cancel: Arc::clone(&job.cancel),
        stop: Some(Arc::clone(&job.stop)),
        progress: Some(progress),
        started: Some(started),
        job_id: Some(job.id.clone()),
        job: Some(Arc::clone(job)),
    };
    let result = run_route_with_prepared(arguments, &context);
    job.finish(result);
}

fn handle_job_status(
    stream: &mut TcpStream,
    allow_origin: Option<&str>,
    state: &Arc<ServerState>,
    job_id: &str,
) -> Result<(), String> {
    let job = {
        let jobs = match state.jobs.lock() {
            Ok(jobs) => jobs,
            Err(poisoned) => poisoned.into_inner(),
        };
        jobs.get(job_id).cloned()
    };
    let Some(job) = job else {
        return send_http_error(
            stream,
            "404 Not Found",
            "unknown job id",
            &cors_headers(allow_origin),
        );
    };
    send_json_response(
        stream,
        "200 OK",
        &job_snapshot(state, &job),
        &cors_headers(allow_origin),
    )
}

fn handle_job_cancel(
    stream: &mut TcpStream,
    allow_origin: Option<&str>,
    state: &Arc<ServerState>,
    job_id: &str,
) -> Result<(), String> {
    let job = {
        let jobs = match state.jobs.lock() {
            Ok(jobs) => jobs,
            Err(poisoned) => poisoned.into_inner(),
        };
        jobs.get(job_id).cloned()
    };
    let Some(job) = job else {
        return send_http_error(
            stream,
            "404 Not Found",
            "unknown job id",
            &cors_headers(allow_origin),
        );
    };
    job.cancel.store(true, Ordering::Relaxed);
    send_json_response(
        stream,
        "200 OK",
        &job_snapshot(state, &job),
        &cors_headers(allow_origin),
    )
}

fn handle_job_stop(
    stream: &mut TcpStream,
    allow_origin: Option<&str>,
    state: &Arc<ServerState>,
    job_id: &str,
) -> Result<(), String> {
    let job = {
        let jobs = match state.jobs.lock() {
            Ok(jobs) => jobs,
            Err(poisoned) => poisoned.into_inner(),
        };
        jobs.get(job_id).cloned()
    };
    let Some(job) = job else {
        return send_http_error(
            stream,
            "404 Not Found",
            "unknown job id",
            &cors_headers(allow_origin),
        );
    };
    job.request_stop();
    send_json_response(
        stream,
        "200 OK",
        &job_snapshot(state, &job),
        &cors_headers(allow_origin),
    )
}

fn has_extension(name: &str, extension: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case(extension))
}

fn artifact_kind_for_name(name: &str) -> &'static str {
    if name == "manifest.json" {
        "manifest"
    } else if has_extension(name, "ses") {
        "ses"
    } else if name.contains("drc") {
        "drc"
    } else if name.contains("review") {
        "review"
    } else if name.contains("profile") {
        "profile"
    } else {
        "artifact"
    }
}

fn handle_job_artifacts(
    stream: &mut TcpStream,
    allow_origin: Option<&str>,
    state: &Arc<ServerState>,
    job_id: &str,
) -> Result<(), String> {
    let cors = cors_headers(allow_origin);
    let known = {
        let jobs = match state.jobs.lock() {
            Ok(jobs) => jobs,
            Err(poisoned) => poisoned.into_inner(),
        };
        jobs.get(job_id).is_some()
    };
    if !known {
        return send_http_error(stream, "404 Not Found", "unknown job id", &cors);
    }
    let Some(root) = state.config.artifact_dir.as_deref() else {
        return send_http_error(
            stream,
            "404 Not Found",
            "artifacts are not configured on this server",
            &cors,
        );
    };
    let job_dir = root.join(job_id);
    if !job_dir.is_dir() {
        return send_http_error(
            stream,
            "404 Not Found",
            "no artifacts were written for this job",
            &cors,
        );
    }
    let manifest_path = job_dir.join("manifest.json");
    let manifest = if manifest_path.is_file() {
        let text = fs::read_to_string(&manifest_path)
            .map_err(|error| format!("read {}: {error}", manifest_path.display()))?;
        Some(
            serde_json::from_str::<Value>(&text)
                .map_err(|error| format!("parse {}: {error}", manifest_path.display()))?,
        )
    } else {
        None
    };
    let mut names = Vec::new();
    for entry in
        fs::read_dir(&job_dir).map_err(|error| format!("read {}: {error}", job_dir.display()))?
    {
        let entry = entry.map_err(|error| format!("read artifact entry: {error}"))?;
        let file_type = entry
            .file_type()
            .map_err(|error| format!("read artifact type: {error}"))?;
        if file_type.is_file() {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    names.sort();
    if names.is_empty() {
        return send_http_error(
            stream,
            "404 Not Found",
            "no artifacts were written for this job",
            &cors,
        );
    }
    let mut artifacts = Vec::new();
    for name in names {
        let path = job_dir.join(&name);
        let record =
            agent::artifact_record(artifact_kind_for_name(&name), &path.to_string_lossy())?;
        artifacts.push(json!({
            "kind": record.get("kind").cloned().unwrap_or(Value::Null),
            "name": record.get("name").cloned().unwrap_or(Value::Null),
            "bytes": record.get("bytes").cloned().unwrap_or(Value::Null),
            "digest": record.get("digest").cloned().unwrap_or(Value::Null),
            "url": format!("/jobs/{job_id}/artifacts/{name}"),
        }));
    }
    let body = json!({
        "job_id": job_id,
        "artifacts_url": format!("/jobs/{job_id}/artifacts"),
        "manifest": manifest,
        "artifacts": artifacts,
    });
    send_json_response(stream, "200 OK", &body, &cors)
}

fn handle_job_artifact_download(
    stream: &mut TcpStream,
    allow_origin: Option<&str>,
    state: &Arc<ServerState>,
    job_id: &str,
    name: &str,
) -> Result<(), String> {
    let cors = cors_headers(allow_origin);
    let known = {
        let jobs = match state.jobs.lock() {
            Ok(jobs) => jobs,
            Err(poisoned) => poisoned.into_inner(),
        };
        jobs.get(job_id).is_some()
    };
    if !known {
        return send_http_error(stream, "404 Not Found", "unknown job id", &cors);
    }
    let Some(root) = state.config.artifact_dir.as_deref() else {
        return send_http_error(
            stream,
            "404 Not Found",
            "artifacts are not configured on this server",
            &cors,
        );
    };
    let path = root.join(job_id).join(name);
    if !path.is_file() {
        return send_http_error(stream, "404 Not Found", "unknown artifact", &cors);
    }
    let bytes = fs::read(&path).map_err(|error| format!("read {}: {error}", path.display()))?;
    let content_type = if has_extension(name, "json") {
        "application/json"
    } else if has_extension(name, "ses") {
        "text/plain; charset=utf-8"
    } else {
        "application/octet-stream"
    };
    send_http_response(stream, "200 OK", content_type, &bytes, &cors)
}

fn job_by_id(state: &ServerState, job_id: &str) -> Result<Arc<AsyncJob>, String> {
    let jobs = match state.jobs.lock() {
        Ok(jobs) => jobs,
        Err(poisoned) => poisoned.into_inner(),
    };
    jobs.get(job_id)
        .cloned()
        .ok_or_else(|| "unknown job id".to_string())
}

fn job_submit_envelope(arguments: &Value) -> Result<Value, String> {
    let object = arguments
        .as_object()
        .ok_or_else(|| "job_submit arguments must be an object".to_string())?;
    let artifacts = object
        .get("artifacts")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut route_arguments = object.clone();
    route_arguments.remove("artifacts");
    Ok(json!({
        "tool": "route",
        "arguments": Value::Object(route_arguments),
        "artifacts": artifacts,
    }))
}

fn run_job_submit_tool(arguments: &Value, state: &Arc<ServerState>) -> Result<Value, String> {
    let body = job_submit_envelope(arguments)?;
    match submit_job(state, &body) {
        Ok(job) => Ok(job_snapshot(state, &job)),
        Err(
            JobSubmitError::BadRequest(message)
            | JobSubmitError::TooManyRequests(message)
            | JobSubmitError::Internal(message),
        ) => Err(message),
    }
}

fn job_id_argument(arguments: &Value) -> Result<&str, String> {
    arguments
        .get("job_id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "arguments require a non-empty 'job_id'".to_string())
}

fn run_job_status_tool(arguments: &Value, state: &Arc<ServerState>) -> Result<Value, String> {
    let job_id = job_id_argument(arguments)?;
    let job = job_by_id(state, job_id)?;
    Ok(job_snapshot(state, &job))
}

fn run_job_stop_tool(arguments: &Value, state: &Arc<ServerState>) -> Result<Value, String> {
    let job_id = job_id_argument(arguments)?;
    let job = job_by_id(state, job_id)?;
    job.request_stop();
    Ok(job_snapshot(state, &job))
}

fn run_job_cancel_tool(arguments: &Value, state: &Arc<ServerState>) -> Result<Value, String> {
    let job_id = job_id_argument(arguments)?;
    let job = job_by_id(state, job_id)?;
    job.cancel.store(true, Ordering::Relaxed);
    Ok(job_snapshot(state, &job))
}

fn artifact_content_type(name: &str) -> &'static str {
    if has_extension(name, "json") {
        "application/json"
    } else if has_extension(name, "ses") {
        "text/plain; charset=utf-8"
    } else {
        "application/octet-stream"
    }
}

fn job_artifact_index(
    state: &ServerState,
    job_id: &str,
) -> Result<(PathBuf, Option<Value>, Vec<String>), String> {
    job_by_id(state, job_id)?;
    let Some(root) = state.config.artifact_dir.as_deref() else {
        return Err("artifacts are not configured on this server".to_string());
    };
    let job_dir = root.join(job_id);
    if !job_dir.is_dir() {
        return Err("no artifacts were written for this job".to_string());
    }
    let manifest_path = job_dir.join("manifest.json");
    let manifest = if manifest_path.is_file() {
        let text = fs::read_to_string(&manifest_path)
            .map_err(|error| format!("read {}: {error}", manifest_path.display()))?;
        Some(
            serde_json::from_str::<Value>(&text)
                .map_err(|error| format!("parse {}: {error}", manifest_path.display()))?,
        )
    } else {
        None
    };
    let mut names = Vec::new();
    for entry in
        fs::read_dir(&job_dir).map_err(|error| format!("read {}: {error}", job_dir.display()))?
    {
        let entry = entry.map_err(|error| format!("read artifact entry: {error}"))?;
        let file_type = entry
            .file_type()
            .map_err(|error| format!("read artifact type: {error}"))?;
        if file_type.is_file() {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    names.sort();
    if names.is_empty() {
        return Err("no artifacts were written for this job".to_string());
    }
    Ok((job_dir, manifest, names))
}

fn run_job_artifacts_tool(arguments: &Value, state: &Arc<ServerState>) -> Result<Value, String> {
    let job_id = job_id_argument(arguments)?;
    let (job_dir, manifest, names) = job_artifact_index(state, job_id)?;
    let mut artifacts = Vec::new();
    for name in names {
        let path = job_dir.join(&name);
        let record =
            agent::artifact_record(artifact_kind_for_name(&name), &path.to_string_lossy())?;
        artifacts.push(json!({
            "kind": record.get("kind").cloned().unwrap_or(Value::Null),
            "name": record.get("name").cloned().unwrap_or(Value::Null),
            "bytes": record.get("bytes").cloned().unwrap_or(Value::Null),
            "digest": record.get("digest").cloned().unwrap_or(Value::Null),
            "url": format!("/jobs/{job_id}/artifacts/{name}"),
        }));
    }
    Ok(json!({
        "job_id": job_id,
        "artifacts_url": format!("/jobs/{job_id}/artifacts"),
        "manifest": manifest,
        "artifacts": artifacts,
    }))
}

fn run_job_artifact_tool(arguments: &Value, state: &Arc<ServerState>) -> Result<Value, String> {
    let job_id = job_id_argument(arguments)?;
    let name = arguments
        .get("name")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "job_artifact arguments require a non-empty 'name'".to_string())?;
    let (job_dir, _manifest, names) = job_artifact_index(state, job_id)?;
    if !names.iter().any(|entry| entry == name) {
        return Err(format!("unknown artifact '{name}'"));
    }
    let path = job_dir.join(name);
    let bytes = fs::read(&path).map_err(|error| format!("read {}: {error}", path.display()))?;
    let record = agent::artifact_record(artifact_kind_for_name(name), &path.to_string_lossy())?;
    let content = String::from_utf8(bytes).map_err(|_| {
        format!("artifact '{name}' is not UTF-8 text; use the hosted HTTP artifact endpoint")
    })?;
    let kind = record
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| "artifact record missing kind".to_string())?;
    let record_name = record
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| "artifact record missing name".to_string())?;
    let record_bytes = record
        .get("bytes")
        .and_then(Value::as_u64)
        .ok_or_else(|| "artifact record missing bytes".to_string())?;
    let digest = record
        .get("digest")
        .and_then(Value::as_str)
        .ok_or_else(|| "artifact record missing digest".to_string())?;
    Ok(json!({
        "job_id": job_id,
        "kind": kind,
        "name": record_name,
        "bytes": record_bytes,
        "digest": digest,
        "content_type": artifact_content_type(name),
        "encoding": "utf-8",
        "content": content,
    }))
}

fn accepts_json(accept: Option<&str>) -> bool {
    let Some(accept) = accept else {
        return true;
    };
    accept.split(',').any(|part| {
        let media = part.split(';').next().unwrap_or_default().trim();
        media.eq_ignore_ascii_case("application/json")
            || media.eq_ignore_ascii_case("application/*")
            || media == "*/*"
    })
}

fn invalid_request_response(response: &Value) -> bool {
    matches!(
        response.pointer("/error/code").and_then(Value::as_i64),
        Some(-32_700 | -32_600)
    )
}

fn cors_headers(origin: Option<&str>) -> Vec<(&str, &str)> {
    let mut headers = vec![("Vary", "Origin")];
    if let Some(origin) = origin {
        headers.push(("Access-Control-Allow-Origin", origin));
    }
    headers
}

fn send_http_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
    extra_headers: &[(&str, &str)],
) -> Result<(), String> {
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n",
        body.len()
    );
    for (name, value) in extra_headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    stream
        .write_all(head.as_bytes())
        .map_err(|error| format!("write headers: {error}"))?;
    if !body.is_empty() {
        stream
            .write_all(body)
            .map_err(|error| format!("write body: {error}"))?;
    }
    stream
        .flush()
        .map_err(|error| format!("flush response: {error}"))
}

fn send_http_error(
    stream: &mut TcpStream,
    status: &str,
    message: &str,
    extra_headers: &[(&str, &str)],
) -> Result<(), String> {
    let body = serde_json::to_vec(&json!({"error": message}))
        .map_err(|error| format!("serialize HTTP error: {error}"))?;
    send_http_response(stream, status, "application/json", &body, extra_headers)
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn agent_card(state: &ServerState) -> Value {
    json!({
        "name": "rurouting",
        "description": "Headless Rust PCB autorouter for Specctra DSN and KiCad JSON designs",
        "version": env!("CARGO_PKG_VERSION"),
        "protocolVersion": PROTOCOL_VERSION,
        "supportedProtocolVersions": [PROTOCOL_VERSION],
        "capabilities": {
            "tools": {"listChanged": false},
            "stdioProgress": true,
            "httpProgress": false,
            "asyncJobs": true,
            "cancellation": true,
            "gracefulStop": true,
            "checkpoints": true,
            "jobConfig": true,
            "artifacts": state.config.artifact_dir.is_some(),
            "layoutFeedback": true,
        },
        "agentSchema": agent::AGENT_SCHEMA_VERSION,
        "tools": [
            "route", "drc", "inspect", "layout_profile", "review",
            "job_submit", "job_status", "job_stop", "job_cancel",
            "job_artifacts", "job_artifact"
        ],
        "gpuCompiled": cfg!(feature = "gpu"),
        "limits": {
            "max_active_jobs": state.config.max_active_jobs,
            "max_queue_length": state.config.max_queue_length,
            "max_total_threads": state.config.max_total_threads,
            "max_total_memory_mb": state.config.max_total_memory_mb,
            "max_job_time_budget_ms": state.config.max_job_time_budget_ms,
            "default_job_time_budget_ms": state.config.default_job_time_budget_ms,
        },
        "transport": {
            "type": "streamable-http",
            "stateless": true,
            "jsonResponses": true,
            "sse": false,
            "sessions": false,
        },
        "endpoints": {
            "mcp": "/mcp",
            "mcpV1": "/v1/mcp",
            "jobs": "/jobs",
            "layoutFeedback": LAYOUT_FEEDBACK_PATH,
            "artifacts": "/jobs/<id>/artifacts",
            "artifact": "/jobs/<id>/artifacts/<name>",
            "health": "/health",
            "stop": "/jobs/<id>/stop",
            "cancel": "/jobs/<id>/cancel",
        },
    })
}

#[cfg(test)]
fn handle_payload(value: &Value) -> Option<Value> {
    let context = RequestContext::default_context();
    handle_payload_with_context(value, &context)
}

fn handle_payload_with_context(value: &Value, context: &RequestContext) -> Option<Value> {
    if value.is_array() {
        return Some(error_response(
            &Value::Null,
            -32_600,
            "Invalid Request: JSON-RPC batching is not supported",
        ));
    }
    handle_message(value, context)
}

fn handle_message(message: &Value, context: &RequestContext) -> Option<Value> {
    let Some(object) = message.as_object() else {
        return Some(error_response(
            &Value::Null,
            -32_600,
            "Invalid Request: message must be an object",
        ));
    };
    let id = match object.get("id") {
        None => None,
        Some(Value::String(_) | Value::Number(_)) => object.get("id").cloned(),
        Some(_) => {
            return Some(error_response(
                &Value::Null,
                -32_600,
                "Invalid Request: id must be a string or number",
            ));
        }
    };
    let null_id = Value::Null;
    let error_id = id.as_ref().unwrap_or(&null_id);
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Some(error_response(
            error_id,
            -32_600,
            "Invalid Request: jsonrpc must be \"2.0\"",
        ));
    }
    if !object.contains_key("method") {
        if object.contains_key("result") || object.contains_key("error") {
            return None;
        }
        return Some(error_response(
            error_id,
            -32_600,
            "Invalid Request: missing method",
        ));
    }
    let Some(method) = object.get("method").and_then(Value::as_str) else {
        return Some(error_response(
            error_id,
            -32_600,
            "Invalid Request: method must be a string",
        ));
    };
    if method.is_empty() {
        return Some(error_response(
            error_id,
            -32_600,
            "Invalid Request: method must not be empty",
        ));
    }
    let id = id?;
    let params = object.get("params").unwrap_or(&Value::Null);
    let outcome = match method {
        "initialize" => initialize_result(params),
        "ping" => ping_result(params),
        "tools/list" => tools_list_result(params),
        "tools/call" => call_tool(params, context),
        other => Err(RpcError {
            code: -32_601,
            message: format!("Method not found: {other}"),
        }),
    };
    Some(match outcome {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(error) => error_response(&id, error.code, error.message),
    })
}

fn initialize_result(params: &Value) -> Result<Value, RpcError> {
    let object = params
        .as_object()
        .ok_or_else(|| RpcError::invalid_params("initialize params must be an object"))?;
    reject_unknown_keys(
        object,
        &["protocolVersion", "capabilities", "clientInfo"],
        "initialize",
    )?;
    let requested = object
        .get("protocolVersion")
        .and_then(Value::as_str)
        .filter(|version| !version.is_empty())
        .ok_or_else(|| RpcError::invalid_params("initialize requires a string protocolVersion"))?;
    if object
        .get("capabilities")
        .and_then(Value::as_object)
        .is_none()
    {
        return Err(RpcError::invalid_params(
            "initialize requires a capabilities object",
        ));
    }
    let Some(client) = object.get("clientInfo").and_then(Value::as_object) else {
        return Err(RpcError::invalid_params(
            "initialize requires a clientInfo object",
        ));
    };
    if !client.get("name").is_some_and(Value::is_string)
        || !client.get("version").is_some_and(Value::is_string)
    {
        return Err(RpcError::invalid_params(
            "initialize clientInfo requires string name and version",
        ));
    }
    let negotiated = if requested == PROTOCOL_VERSION {
        requested
    } else {
        PROTOCOL_VERSION
    };
    Ok(json!({
        "protocolVersion": negotiated,
        "capabilities": {"tools": {"listChanged": false}},
        "serverInfo": {
            "name": "rurouting",
            "title": "rurouting PCB autorouter",
            "version": env!("CARGO_PKG_VERSION"),
        },
        "instructions": MCP_INSTRUCTIONS,
    }))
}

fn ping_result(params: &Value) -> Result<Value, RpcError> {
    if !params.is_null() {
        let object = params
            .as_object()
            .ok_or_else(|| RpcError::invalid_params("ping params must be an object"))?;
        reject_unknown_keys(object, &[], "ping")?;
    }
    Ok(json!({}))
}

fn tools_list_result(params: &Value) -> Result<Value, RpcError> {
    if !params.is_null() {
        let object = params
            .as_object()
            .ok_or_else(|| RpcError::invalid_params("tools/list params must be an object"))?;
        reject_unknown_keys(object, &["cursor"], "tools/list")?;
        if let Some(cursor) = object.get("cursor")
            && !cursor.is_null()
        {
            let cursor = cursor
                .as_str()
                .ok_or_else(|| RpcError::invalid_params("tools/list cursor must be a string"))?;
            if !cursor.is_empty() {
                return Err(RpcError::invalid_params(format!(
                    "Invalid cursor: {cursor}"
                )));
            }
        }
    }
    Ok(json!({"tools": tool_definitions()}))
}

fn reject_unknown_keys(
    object: &Map<String, Value>,
    allowed: &[&str],
    context: &str,
) -> Result<(), RpcError> {
    if let Some(meta) = object.get("_meta")
        && !meta.is_object()
    {
        return Err(RpcError::invalid_params(format!(
            "{context} '_meta' must be an object"
        )));
    }
    for key in object.keys() {
        if key != "_meta" && !allowed.contains(&key.as_str()) {
            return Err(RpcError::invalid_params(format!(
                "Unknown {context} parameter '{key}'"
            )));
        }
    }
    Ok(())
}

fn error_response(id: &Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message.into()},
    })
}

fn job_id_input_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["job_id"],
        "properties": {
            "job_id": {
                "type": "string",
                "minLength": 1,
                "description": "Job id returned by job_submit."
            }
        }
    })
}

fn job_artifact_input_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["job_id", "name"],
        "properties": {
            "job_id": {
                "type": "string",
                "minLength": 1,
                "description": "Job id returned by job_submit."
            },
            "name": {
                "type": "string",
                "minLength": 1,
                "description": "Artifact basename from job_artifacts, for example route.ses or route.drc.json."
            }
        }
    })
}

fn job_submit_input_schema() -> Value {
    let mut schema = route_input_schema();
    if let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        properties.insert(
            "artifacts".to_string(),
            json!({
                "type": "boolean",
                "description": "Write route.ses, route.drc.json and manifest.json under the server artifact_dir. Default false. Artifact jobs require inline design_text and reject server path fields, matching POST /jobs artifact isolation."
            }),
        );
    }
    schema
}

fn job_snapshot_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "job_id", "tool", "status", "cancel_requested", "stop_requested",
            "stop_reason", "progress", "elapsed_ms", "checkpoint",
            "last_checkpoint_ms", "result", "error", "status_url", "cancel_url",
            "stop_url"
        ],
        "properties": {
            "job_id": {"type": "string"},
            "tool": {"type": "string"},
            "status": {
                "type": "string",
                "enum": ["queued", "running", "completed", "partial", "cancelled", "failed"]
            },
            "cancel_requested": {"type": "boolean"},
            "stop_requested": {"type": "boolean"},
            "stop_reason": {"type": ["string", "null"]},
            "progress": {"type": ["object", "null"]},
            "elapsed_ms": {"type": "integer"},
            "checkpoint": {"type": ["object", "null"]},
            "last_checkpoint_ms": {"type": ["integer", "null"]},
            "result": {"type": ["object", "null"]},
            "error": {"type": ["string", "null"]},
            "status_url": {"type": "string"},
            "cancel_url": {"type": "string"},
            "stop_url": {"type": "string"},
            "artifacts_url": {"type": "string"}
        }
    })
}

fn job_artifacts_output_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["job_id", "artifacts_url", "manifest", "artifacts"],
        "properties": {
            "job_id": {"type": "string"},
            "artifacts_url": {"type": "string"},
            "manifest": {"type": ["object", "null"]},
            "artifacts": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["kind", "name", "bytes", "digest", "url"],
                    "properties": {
                        "kind": {"type": "string"},
                        "name": {"type": "string"},
                        "bytes": {"type": "integer"},
                        "digest": {"type": "string"},
                        "url": {"type": "string"}
                    }
                }
            }
        }
    })
}

fn job_artifact_output_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "job_id", "kind", "name", "bytes", "digest", "content_type",
            "encoding", "content"
        ],
        "properties": {
            "job_id": {"type": "string"},
            "kind": {"type": "string"},
            "name": {"type": "string"},
            "bytes": {"type": "integer"},
            "digest": {"type": "string"},
            "content_type": {"type": "string"},
            "encoding": {"type": "string", "enum": ["utf-8"]},
            "content": {"type": "string"}
        }
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "the MCP tool table is a public contract and reads best as one flat list"
)]
fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "route",
            "title": "Route PCB",
            "description": "Route a Specctra DSN or KiCad JSON design, or a rurouting-job/1 config. Synchronous and long-running; writes SES/DRC only when output/drc_output are supplied, and can checkpoint the live best snapshot from inside routing passes. Optional router-guided placement micro-adjustment (placement_enabled=true) nudges movable components within placement_radius_um while keeping DSN/KiCad-locked and placement_fixed_components immovable; candidates are judged by real routing, the result includes a placement report and moved components, and placement_report_output/adjusted_dsn_output/adjusted_pcb_output write the report and adjusted design copies. Success requires status=completed, routing.unrouted empty and drc.violations empty; fixed-input via DFM findings are reported separately in drc.fixed_input_violations under via_dfm_fixed_copper and do not block success. A supplied routing-intent.json (easyeda-routing-intent/1) or inline routing_intent declares pourNets and fixedObstacleNets: those nets are excluded from routing targets, routing.unrouted and failed connections, but their copper remains a physical obstacle in the map and real DRC (even when their class is also in ignore_net_classes); __ROUTING_NO_NET_OBSTACLES__ is always a fixed no-connect obstacle. Partial/stopped/cancelled results return the best snapshot, requested/effective options and diagnostics. Routing enforces the angle restriction and via DFM constraints (via-in-pad, pad touching, hole spacing) by default, with fixed input copper and unknown drills reported separately. fixed_copper_nets or fixed_copper_map converts mapped width-bearing keepout paths and named net-less wire/via entries into protected net-owned copper and reports per-net counts in diagnostics and the fixed_copper result. Octilinear cleanup applies to serialized partial snapshots; the optimizer stays completed-only and partial snapshots report optimizer_skipped_partial. HTTP async jobs add /stop, /cancel and checkpoint status. Results include pin_escape (connections with no passable pin cell on the returned grid, plus unreachable_pin_refs and an optional pad_escape preview), routing.reachable_connections/routing.unreachable_connections and reason_codes that separate route_unreachable_connections, route_fixed_input_drc and route_new_copper_drc; DRC entries carry pad component/pin references, class/class2 net-class names and new_copper/fixed-input plus same-footprint/placement-fixable counts. pad_escape_width_um sets an absolute local pad-escape neckdown width; unset keeps the 90% class-width neckdown. Routing, placement, round/pass guards, cost-model, optimizer, adaptive-grid, refinement, fanout, teardrop, octilinear, angle, DFM, fixed-copper, checkpoint, GPU policy and G-Cell options are documented in the input schema and echoed in requested/effective options; rurouting-job/1 files share the same names. Coarse G-Cell guidance is opt-in (gcell_enabled=false by default) and reports its optional statistics in routing.gcell (null when disabled). Portfolio racing defaults to the auto policy (portfolio_enabled=true): the baseline always runs first, the G-Cell variant runs only when structural baseline evidence says the board is hard and safe, and the champion keeps the best deterministic score; routing.portfolio is null when portfolio_enabled=false. SES verification is on by default (verify_ses=auto): after routing it re-reads the serialized SES and runs the independent verifier (fresh design reload, SES reparse, exact DRC) against the in-memory route, returning ses_verification and failing success on mismatch; ses_verification_output writes the report. verify_ses=true/always forces verification when no route output is requested; verify_ses=false/never disables it and leaves routing and SES output unchanged. Verification never changes emitted SES bytes. bga_escape (auto/on/off, default off) runs a geometry-only BGA escape/fanout planner for detected BGA-like pad arrays (outer-ring-first radial outward stub+vias through the exact via/clearance/DFM maps) and reports routing.bga_escape; diff_pairs/diff_pairs_file supply explicit rurouting-diff-pairs/1 metadata (no net-name inference) with diff_pair_routing and diff_pair_meander (auto/on/off) controlling pair width/leader-first/follower coupling guide and the shorter-net meander equalization, reported in routing.diff_pairs with skew, exact gap and coupling metrics. Opt-in copper_attach=true lets multi-pin A* start on routed same-net trace/via copper of the connection's component, with dependency tracking through rip-up, repair and the optimizer; boards with dense-bus links and runs with octilinear_style_enabled=true keep pad-only attach; effective_options.copper_attach reports whether attach is requested and not combined with octilinear cleanup (dense-bus gating is applied per board).",
            "inputSchema": route_input_schema(),
            "outputSchema": route_output_schema(),
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": true,
                "idempotentHint": true,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "drc",
            "title": "Run DRC",
            "description": "Run design-rule checking on an existing Specctra DSN or KiCad JSON design without routing; writes files only when output is supplied. Checks clearances, board edges and configured via DFM rules (via-in-pad, pad touching, hole-to-hole and hole-to-copper). Returns violations (blocking findings, including fixed-input geometry of routing-intent physical nets), fixed_input_violations (fixed-input via DFM findings under via_dfm_fixed_copper), ignored_class_violations (other ignored classes), input diagnostics, fixed_copper counts and effective_options including routing_intent and via_dfm_checked. Findings carry fixed_input, pad component/pin references, class/class2 net-class names and same_footprint/placement_fixable flags; the report also counts new_copper_violations, fixed_input_clearance_violations, same_footprint_violations and placement_fixable_violations. Hard-gate messages account for other non-placement findings such as board-edge clearance. Nets declared pour-deferred or fixed-obstacle by routing-intent.json/routing_intent stay in real violations even when their class is listed in ignore_net_classes; __ROUTING_NO_NET_OBSTACLES__ is always such a fixed obstacle. DSN drill data can be mapped with via_drills_um or default_via_drill_um, and KiCad project net classes supply via_drill. fixed_copper_nets or fixed_copper_map is accepted for named fixed copper. Pass ses (path) or ses_text (inline) to verify an emitted SES independently against the design: the DRC fields then describe the design plus SES copper and ses_verification reports resolution, placement, fixed/routed copper, padstack and exact DRC checks, without an in-memory route comparison.",
            "inputSchema": drc_input_schema(),
            "outputSchema": drc_tool_output_schema(),
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": true,
                "idempotentHint": true,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "inspect",
            "title": "Inspect PCB",
            "description": "Read-only preflight: parse a design and return layers, classes, keepouts, existing copper, component_refs, locked_components and unambiguous counts (placements, footprint_images, physical_pads, pad_layer_shapes, via_definitions, placed_vias), plus fixed_copper conversion counts and diagnostics such as fixed copper exported as keepouts. Also returns layout: the read-only rurouting-profile/1 BoardProfile for static risk review (hard gate, residual router connections, pin escape, airwire, density/escape, approximate crossings); pin_escape lists reachable/unreachable connections, unreachable_pin_refs, per-class and top-component counts, examples, and (when pad_escape_width_um is set) a pad_escape preview; its note explains that fallback stages may still recover some. Its connectivity reports pour_deferred_nets, fixed_obstacle_nets, do_not_route_nets and the routing_intent object, and excludes those nets from residual connections. A sibling routing-intent.json, a design '+' sidecar or inline routing_intent declares easyeda-routing-intent/1 roles; use component_refs and locked_components to choose placement_fixed_components or placement_movable_components for the route tool. Accepts fixed_copper_nets or fixed_copper_map to normalize named fixed copper before inspecting. Use the route schema for cost/optimizer/grid/fanout/teardrop/GPU policy knobs.",
            "inputSchema": inspect_input_schema(),
            "outputSchema": inspect_output_schema(),
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "layout_profile",
            "title": "Profile PCB Layout",
            "description": "Read-only static layout review (rurouting-profile/1): parses a DSN/KiCad design and returns a deterministic BoardProfile with hard-gate checks, residual router connection counts, pin-escape preflight, airwire HPWL/MST, local pin density, fine-pitch/escape risk, an approximate straight-line foreign-crossing indicator, localized issues and layout_score. pin_escape counts connections with no passable pin cell at the planned grid, lists unreachable_pin_refs and can include a pad_escape preview at pad_escape_width_um, and emits a pin_escape_unreachable warning issue; refinement or pad-escape neckdown may still recover some. Routing intent (easyeda-routing-intent/1, from a routing-intent.json sidecar or inline routing_intent) removes pourNets and fixedObstacleNets from residual connections but keeps their fixed-input DRC in the hard gate; connectivity echoes the roles. layout_score estimates the probability that the current router policy completes all residual connections within a finite time budget, using the router connection model, planned-grid A* work, failure-pressure retries and layout pressure factors; its optimization advice may suggest improving the input layout externally, while rurouting itself never routes or moves parts and never claims exact routability or infeasibility. Optional output and manifest_output write the full tool result and its manifest; otherwise no file is written. Use review for a route decision and recommended options.",
            "inputSchema": layout_profile_input_schema(),
            "outputSchema": layout_profile_output_schema(),
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "review",
            "title": "Review Routing Plan",
            "description": "Read-only DSN routing review: computes the BoardProfile (including layout_score and its external-layout optimization advice), optionally runs DRC, and returns decision (route_now, route_with_tuning, inspect_input or fix_layout), a route_plan with recommended route options/budget/stages, localized issues, next_actions and optional drc_summary/route_summary from supplied route_result or drc_result. route_summary/drc_summary separate new-copper from fixed-input DRC counts (new_copper_clean, unreachable_connections) and report a fixed-input-only drc_failed route without claiming new copper violations. Routing intent (easyeda-routing-intent/1) removes pour-deferred and fixed-obstacle nets from residual connections and unrouted results, while their copper and fixed-input DRC remain real (hard-gate violations even when the class is in ignore_net_classes). It gives routing guidance only: no placement search, schematic generation, text-to-PCB or global placement. 0496-style high fine-pitch/escape risk is route_with_tuning with fanout/escape/repair emphasis. Deterministic rurouting-agent/1 envelope with reason_codes, input identity and manifest; optional output, profile_output and manifest_output write artifacts explicitly.",
            "inputSchema": review_input_schema(),
            "outputSchema": review_output_schema(),
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "job_submit",
            "title": "Submit Route Job",
            "description": "Submit an asynchronous route job using the same arguments as route plus an optional artifacts boolean (default false). Returns the queued job snapshot with job_id; poll job_status for progress and the final result, and use job_stop or job_cancel to control it. This is the MCP wrapper for POST /jobs; /jobs remains the route-only HTTP endpoint. With artifacts=true, requires server artifact_dir and inline design_text, and rejects server path and output fields (the same isolation rule as /jobs artifact jobs); retrieve files with job_artifacts and job_artifact. Artifact jobs write route.ses, route.drc.json and manifest.json under the server-managed per-job directory. Job snapshot URL fields are relative HTTP convenience paths; MCP clients should use the job tools rather than calling endpoints directly.",
            "inputSchema": job_submit_input_schema(),
            "outputSchema": job_snapshot_schema(),
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": true,
                "idempotentHint": false,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "job_status",
            "title": "Get Route Job Status",
            "description": "Read-only status for a job submitted with job_submit or /jobs. Returns the shared job snapshot: status (queued, running, completed, partial, cancelled or failed), progress, elapsed_ms, checkpoint metadata, stop flags and reason, error, and the route result once finished (including its rurouting-agent/1 envelope and manifest). Unknown ids return an error. The MCP transport remains stateless; job state is server-process state shared with /jobs. This is the MCP wrapper for GET /jobs/<id>.",
            "inputSchema": job_id_input_schema(),
            "outputSchema": job_snapshot_schema(),
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "job_stop",
            "title": "Stop Route Job",
            "description": "Request graceful stop for a route job: queued jobs leave the queue without running; running jobs stop at the next safe boundary, retain the best snapshot, run DRC, write configured outputs and finish with status partial and stop_reason user_stop. Repeating on a terminal job is a no-op. Returns the updated job snapshot. This is the MCP wrapper for POST /jobs/<id>/stop.",
            "inputSchema": job_id_input_schema(),
            "outputSchema": job_snapshot_schema(),
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "job_cancel",
            "title": "Cancel Route Job",
            "description": "Request cooperative hard cancellation for a route job: queued jobs leave the queue; running jobs stop at the next safe boundary without DRC or output writes; cancel takes priority over stop. Repeating on a terminal job is a no-op. Returns the updated job snapshot. This is the MCP wrapper for POST /jobs/<id>/cancel.",
            "inputSchema": job_id_input_schema(),
            "outputSchema": job_snapshot_schema(),
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": true,
                "idempotentHint": true,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "job_artifacts",
            "title": "List Route Job Artifacts",
            "description": "Read-only artifact listing for an artifact route job: returns job_id, artifacts_url, the job manifest and artifacts with kind, name, bytes, digest and a relative HTTP URL. Requires server artifact_dir and an artifact job; jobs without artifacts or unknown ids return an error. This is the MCP wrapper for GET /jobs/<id>/artifacts.",
            "inputSchema": job_id_input_schema(),
            "outputSchema": job_artifacts_output_schema(),
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "job_artifact",
            "title": "Get Route Job Artifact",
            "description": "Read-only retrieval of one UTF-8 text artifact from an artifact route job by basename from job_artifacts (for example route.ses or route.drc.json): returns kind, name, bytes, digest, content_type, encoding utf-8 and content. This avoids a direct HTTP artifact download for MCP clients; non-UTF-8 artifacts return an error directing the caller to the hosted HTTP endpoint. This is the MCP wrapper for GET /jobs/<id>/artifacts/<name>.",
            "inputSchema": job_artifact_input_schema(),
            "outputSchema": job_artifact_output_schema(),
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false,
            },
        }),
    ]
}

fn tool_input_schema(name: &str) -> Option<Value> {
    match name {
        "route" => Some(route_input_schema()),
        "drc" => Some(drc_input_schema()),
        "inspect" => Some(inspect_input_schema()),
        "layout_profile" => Some(layout_profile_input_schema()),
        "review" => Some(review_input_schema()),
        "job_submit" => Some(job_submit_input_schema()),
        "job_status" | "job_stop" | "job_cancel" | "job_artifacts" => Some(job_id_input_schema()),
        "job_artifact" => Some(job_artifact_input_schema()),
        _ => None,
    }
}

fn design_input_schema() -> Value {
    json!({
        "design": {
            "type": "string",
            "minLength": 1,
            "description": "Path to the input Specctra DSN or KiCad JSON board; '+' joins supplemental .rules/.kicad_dru/.kicad_pro/.kicad_pcb files and an optional routing-intent.json sidecar. A sibling routing-intent.json next to the design is discovered automatically."
        },
        "design_text": {
            "type": "string",
            "minLength": 1,
            "description": "Inline Specctra DSN text."
        },
        "name": {
            "type": "string",
            "minLength": 1,
            "description": "Design name used for inline design_text input."
        },
        "routing_intent": {
            "type": "object",
            "description": "Inline easyeda-routing-intent/1 object (pourNets and fixedObstacleNets). Declared nets are excluded from routing targets and unrouted/failed connections while their copper remains an obstacle in real DRC; this cannot be combined with a routing-intent.json sidecar."
        },
    })
}

fn fixed_copper_input_schema() -> Value {
    json!({
        "fixed_copper_nets": {
            "type": "object",
            "additionalProperties": {"type": "string", "minLength": 1},
            "description": "Map DSN keepout, wire or via names to net names; mapped width-bearing keepout paths and named net-less wires/vias become protected net-owned copper."
        },
        "fixed_copper_map": {
            "type": "string",
            "minLength": 1,
            "description": "Path to a JSON file containing either a bare {\"name\": \"net\"} map or a single fixed_copper_nets object."
        },
    })
}

fn merge_properties(parts: &[Value]) -> Value {
    let mut properties = Map::new();
    for part in parts {
        if let Some(object) = part.as_object() {
            for (key, value) in object {
                properties.insert(key.clone(), value.clone());
            }
        }
    }
    Value::Object(properties)
}

fn output_options_schema() -> Value {
    json!({
        "output": {
            "type": "string",
            "minLength": 1,
            "description": "Optional output path for the routed Specctra SES session."
        },
        "drc_output": {
            "type": "string",
            "minLength": 1,
            "description": "Optional output path for the JSON DRC report."
        },
        "manifest_output": {
            "type": "string",
            "minLength": 1,
            "description": "Optional output path for the deterministic rurouting-manifest/1 JSON document."
        },
        "include_session": {
            "type": "boolean",
            "description": "Include generated SES text in the structured result (default false)."
        },
    })
}

fn placement_output_options_schema() -> Value {
    json!({
        "placement_report_output": {
            "type": "string",
            "minLength": 1,
            "description": "Optional output path for the placement search JSON report; requires placement_enabled=true."
        },
        "adjusted_dsn_output": {
            "type": "string",
            "minLength": 1,
            "description": "Optional path for a DSN copy with accepted placement moves; requires placement_enabled=true and a file-based .dsn input."
        },
        "adjusted_pcb_output": {
            "type": "string",
            "minLength": 1,
            "description": "Optional path for a KiCad PCB copy with accepted placement moves; requires placement_enabled=true and a supplemental .kicad_pcb input."
        },
    })
}

fn placement_options_schema() -> Value {
    json!({
        "placement_enabled": {
            "type": "boolean",
            "description": "Enable router-guided placement micro-adjustment search (default false so routing defaults are unchanged)."
        },
        "placement_fixed_components": {
            "type": "array",
            "items": {"type": "string", "minLength": 1},
            "description": "Additional immovable component references. DSN/KiCad-locked placements are always fixed and need not be listed."
        },
        "placement_movable_components": {
            "type": "array",
            "items": {"type": "string", "minLength": 1},
            "description": "Optional allowlist of movable component references; empty means every non-fixed component with routed pads and at most placement_max_movable_pins pins. Listing a large component here allows moving it."
        },
        "placement_max_movable_pins": {
            "type": "integer",
            "minimum": 0,
            "description": "Automatic-move pin-count guard: components with more pins stay in place unless named in placement_movable_components; 0 disables the guard (default 40). This protects large macro parts during micro-adjustment."
        },
        "placement_radius_um": {
            "type": "number",
            "exclusiveMinimum": 0,
            "description": "Maximum displacement of a moved component from its original position in micrometres (default 200); must be at least placement_step_um."
        },
        "placement_step_um": {
            "type": "number",
            "exclusiveMinimum": 0,
            "description": "Translation step between candidate positions in micrometres (default 100)."
        },
        "placement_rotations": {
            "type": "array",
            "items": {"type": "number"},
            "description": "Optional rotation offsets in degrees relative to each component's original rotation (for example [90, 180, 270]); empty means translations only."
        },
        "placement_max_candidates": {
            "type": "integer",
            "minimum": 1,
            "description": "Maximum route-evaluated candidate moves per greedy round (default 8)."
        },
        "placement_max_rounds": {
            "type": "integer",
            "minimum": 1,
            "description": "Maximum greedy placement search rounds (default 2)."
        },
        "placement_evaluation": {
            "type": "string",
            "enum": ["quick", "full"],
            "description": "Candidate routing mode: quick uses a bounded probe route and re-routes the selected placement with full options; full evaluates every candidate with full options (default quick)."
        },
        "placement_time_budget_ms": {
            "type": "integer",
            "minimum": 0,
            "description": "Wall-clock budget for the candidate search stage in milliseconds; 0 disables the search-specific budget (default 0). The enclosing job time budget still applies."
        },
    })
}

fn dfm_options_schema() -> Value {
    json!({
        "via_in_pad": {
            "type": "boolean",
            "description": "Allow a via center inside a same-net SMD pad (default false)."
        },
        "via_touching_pad": {
            "type": "boolean",
            "description": "Allow via copper to touch same-net SMD pad copper (default false)."
        },
        "hole_to_hole_clearance_um": {
            "type": "number",
            "minimum": 0,
            "description": "Minimum edge-to-edge drill spacing between every pair of vias in micrometres (default 250)."
        },
        "hole_clearance_um": {
            "type": "number",
            "minimum": 0,
            "description": "Minimum edge-to-edge spacing between a via drill and foreign copper in micrometres (default 250)."
        },
        "via_drills_um": {
            "type": "object",
            "additionalProperties": {
                "type": "number",
                "exclusiveMinimum": 0
            },
            "description": "Per-via-padstack drill diameter mapping in micrometres, for example {\"via_sig\": 200}."
        },
        "default_via_drill_um": {
            "type": "number",
            "exclusiveMinimum": 0,
            "description": "Fallback via drill diameter in micrometres when the input carries no drill data."
        },
        "via_dfm_fixed_copper": {
            "type": "string",
            "enum": ["error", "warn", "ignore"],
            "description": "Policy for via DFM findings that exist entirely in fixed input copper (default warn: reported separately in fixed_input_violations without blocking success)."
        },
    })
}

fn pad_escape_options_schema() -> Value {
    json!({
        "pad_escape_width_um": {
            "type": "number",
            "exclusiveMinimum": 0,
            "description": "Optional absolute pad-escape neckdown width in micrometres. A set value may go below the narrowest class width; unset keeps the automatic 90% class-width neckdown. Profiles also report a pin_escape.pad_escape preview at this width."
        },
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "the flat G-Cell option schema mirrors the public route policy surface"
)]
fn gcell_options_schema() -> Value {
    json!({
        "gcell_enabled": {
            "type": "boolean",
            "description": "Enable the opt-in coarse G-Cell corridor guidance planner (default false). With false the planner is not called and routing output is identical to a build without G-Cell; only additive routing.gcell:null and gcell_* option fields appear."
        },
        "gcell_pitch_um": {
            "type": "number",
            "exclusiveMinimum": 0,
            "description": "Explicit coarse G-Cell pitch in micrometres; unset keeps the adaptive 0.5/1.0 mm rule."
        },
        "gcell_target_cells": {
            "type": "integer",
            "minimum": 1,
            "description": "Adaptive 0.5 mm coarse-cell budget (default 20000); a larger grid switches to 1.0 mm."
        },
        "gcell_max_cells": {
            "type": "integer",
            "minimum": 1,
            "description": "Hard per-layer coarse-cell cap (default 65536); the pitch coarsens by 1.5x until it fits."
        },
        "gcell_max_iterations": {
            "type": "integer",
            "minimum": 1,
            "description": "Maximum coarse PathFinder negotiation sweeps (default 4)."
        },
        "gcell_present_weight": {
            "type": "integer",
            "minimum": 0,
            "description": "Present-congestion weight per overflowing coarse demand unit (default 60)."
        },
        "gcell_history_weight": {
            "type": "integer",
            "minimum": 0,
            "description": "History weight per overflowing coarse unit added after a sweep (default 40)."
        },
        "gcell_via_cost": {
            "type": "integer",
            "minimum": 0,
            "description": "Coarse via transition cost (default 20)."
        },
        "gcell_bend_cost": {
            "type": "integer",
            "minimum": 0,
            "description": "Coarse bend cost per direction change (default 2)."
        },
        "gcell_corridor_dilation": {
            "type": "integer",
            "minimum": 0,
            "maximum": 8,
            "description": "Corridor near-ring dilation radius in coarse cells (default 1; 0 disables the ring)."
        },
        "gcell_off_penalty_factor": {
            "type": "number",
            "minimum": 0,
            "description": "Multiplier for the off-corridor per-coarse-cell-entry penalty clamp(round(10 * factor * G / p_fine), 20, 2000); the near ring pays half (default 0.5)."
        },
        "gcell_capacity_scale_permille": {
            "type": "integer",
            "minimum": 1,
            "description": "Scale factor applied to the estimated coarse capacity in permille (default 1000)."
        },
        "gcell_max_expansions": {
            "type": "integer",
            "minimum": 1,
            "description": "Deterministic total coarse A* expansion budget (default 20000000); exhaustion keeps the best completed snapshot and reports budget_exhausted."
        },
        "gcell_max_expansions_per_connection": {
            "type": "integer",
            "minimum": 0,
            "description": "Per-connection coarse A* expansion cap; 0 means unlimited (default 200000)."
        },
        "gcell_repair_guidance": {
            "type": "boolean",
            "description": "Allow coarse corridors in last-mile window and dense-bus repairs (default false)."
        },
        "gcell_min_corridor_cells": {
            "type": "integer",
            "minimum": 0,
            "description": "Skip corridor guides whose coarse path spans fewer than this many cells (default 0 = guide every mapped connection)."
        },
        "gcell_layer_agnostic": {
            "type": "boolean",
            "description": "Match corridor cells without requiring the coarse layer mask (default false; layer-specific corridors)."
        },
        "gcell_guide_bus_links": {
            "type": "boolean",
            "description": "Emit coarse guides for dense-bus and layer-biased links (default true; their lane/via guides still take precedence)."
        },
        "gcell_max_guided_rounds": {
            "type": "integer",
            "minimum": 0,
            "description": "Number of negotiation rounds that apply coarse corridors; 0 applies them in every round (default 0)."
        },
        "gcell_gate_wide_bus": {
            "type": "boolean",
            "description": "Skip G-Cell planning on boards with at least 8 crossing dense-bus links (default true; the dense-bus lane planner owns those boards)."
        },
        "gcell_min_connections": {
            "type": "integer",
            "minimum": 0,
            "description": "Connection count below which the small-board gate may skip planning when the fine grid is also below gcell_min_grid_cells (default 24; 0 disables the gate)."
        },
        "gcell_min_grid_cells": {
            "type": "integer",
            "minimum": 0,
            "description": "Fine-grid cell count below which the small-board gate may skip planning when connections are also below gcell_min_connections (default 3000000; 0 disables the gate)."
        },
        "gcell_max_plan_iterations": {
            "type": "integer",
            "minimum": 0,
            "description": "Maximum coarse negotiation iterations that still emit guides; non-converged or slower plans drop their guides so detailed routing stays baseline (default 2; 0 disables the cost gate)."
        },
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "the flat JSON schema table is the public route option contract"
)]
fn routing_options_schema() -> Value {
    let properties = json!({
        "max_passes": {
            "type": "integer",
            "minimum": 0,
            "description": "Routing passes per negotiation round (default 10); 0 removes the pass ceiling."
        },
        "max_ripups": {
            "type": "integer",
            "minimum": 0,
            "description": "Rip-up ceiling per negotiation round (default 200); 0 removes the cap."
        },
        "pass_no_progress_limit": {
            "type": "integer",
            "minimum": 0,
            "description": "Consecutive passes without a newly routed connection before ending a round (default 1); 0 disables the heuristic."
        },
        "pass_no_ripup_limit": {
            "type": "integer",
            "minimum": 0,
            "description": "Consecutive passes without a rip-up or deferred parallel conflict before ending a round (default 1); 0 disables the heuristic."
        },
        "pass_no_improvement_limit": {
            "type": "integer",
            "minimum": 0,
            "description": "Consecutive passes that do not beat the round's best routed count before ending a round (default 0 = disabled)."
        },
        "cycle_detection": {
            "type": "boolean",
            "description": "End a round when the full route, pending set and remaining rip-up budget state repeats (default true)."
        },
        "keep_best_pass": {
            "type": "boolean",
            "description": "Return and optimize the best pass state of each round instead of its final pass (default false)."
        },
        "grid_pitch_um": {
            "type": "number",
            "exclusiveMinimum": 0,
            "description": "Explicit grid pitch in micrometres (default adaptive 25-100 um)."
        },
        "max_grid_cells_per_layer": {
            "type": "integer",
            "minimum": 1,
            "description": "Maximum grid cells per layer before automatic coarsening (default 4000000)."
        },
        "max_grid_refinements": {
            "type": "integer",
            "minimum": 0,
            "description": "Maximum automatic finer-grid refinement levels; 0 disables them (default 2)."
        },
        "adaptive_grid_pitch_divisor": {
            "type": "number",
            "exclusiveMinimum": 0,
            "description": "Divisor applied to the minimum clearance for the adaptive pitch (default 4)."
        },
        "adaptive_grid_pitch_min_um": {
            "type": "number",
            "exclusiveMinimum": 0,
            "description": "Lower adaptive grid pitch bound in micrometres (default 25)."
        },
        "adaptive_grid_pitch_max_um": {
            "type": "number",
            "exclusiveMinimum": 0,
            "description": "Upper adaptive grid pitch bound and no-clearance fallback in micrometres (default 100)."
        },
        "grid_refinement_factor": {
            "type": "integer",
            "minimum": 2,
            "description": "Pitch factor between adaptive refinement levels (default 2)."
        },
        "sequential_retry_enabled": {
            "type": "boolean",
            "description": "Retry the same grid sequentially after a multithreaded attempt leaves connections unrouted (default true)."
        },
        "refinement_threads": {
            "type": "integer",
            "minimum": 0,
            "description": "Worker threads for refinement attempts; 0 uses all available (default 1)."
        },
        "via_cost": {
            "type": "integer",
            "minimum": 0,
            "description": "Step cost added for a via; orthogonal steps cost 10 and diagonal steps 14 (default 80)."
        },
        "foreign_net_penalty": {
            "type": "integer",
            "minimum": 0,
            "description": "Extra step cost for crossing a foreign net in a soft search (default 200)."
        },
        "history_step": {
            "type": "integer",
            "minimum": 0,
            "description": "History cost added per failed connection along its corridor (default 10)."
        },
        "history_band_pitches": {
            "type": "integer",
            "minimum": 0,
            "description": "History corridor half-width in grid pitches (default 8)."
        },
        "present_congestion": {
            "type": "boolean",
            "description": "Opt-in PathFinder-style present-congestion cost for soft/rip-up searches; automatically gated off on dense-bus boards, hard search stays legal-only (default false)."
        },
        "present_congestion_weight": {
            "type": "integer",
            "minimum": 0,
            "description": "Step cost per unit of present-congestion load in a soft search (default 8)."
        },
        "present_congestion_history_step": {
            "type": "integer",
            "minimum": 0,
            "description": "Extra history deposited once per present-congested failed-corridor cell per round; 0 disables the feedback (default 0 = off)."
        },
        "reachability_budget_cells": {
            "type": "integer",
            "minimum": 0,
            "description": "Reverse-reachability pruning budget in cells; 0 disables pruning (default 100000)."
        },
        "copper_to_edge_um": {
            "type": "number",
            "minimum": 0,
            "description": "Copper-to-board-edge clearance in micrometres (default 250)."
        },
        "plane_as_obstacle": {
            "type": "boolean",
            "description": "Treat planes as obstacles for foreign nets (default false)."
        },
        "optimizer_enabled": {
            "type": "boolean",
            "description": "Enable the post-route optimizer (default true)."
        },
        "optimizer_passes": {
            "type": "integer",
            "minimum": 0,
            "description": "Optimizer passes (default 2)."
        },
        "optimizer_improvement_threshold": {
            "type": "number",
            "minimum": 0,
            "description": "Stop optimizing when a pass improves weighted cost by less than this percent (default 2.5)."
        },
        "optimizer_via_penalty_pitches": {
            "type": "integer",
            "minimum": 0,
            "description": "Weighted via penalty used by the optimizer in grid pitches (default 10)."
        },
        "optimizer_detour_threshold_percent": {
            "type": "number",
            "minimum": 0,
            "description": "Optimizer reroutes a connection when its route length exceeds the direct length by this percent (default 50)."
        },
        "optimizer_no_via_retry": {
            "type": "boolean",
            "description": "Try a no-via optimizer reroute when the current route has vias (default true)."
        },
        "max_threads": {
            "type": "integer",
            "minimum": 0,
            "description": "Worker threads; 0 uses all available cores (default 0)."
        },
        "fanout_enabled": {
            "type": "boolean",
            "description": "Pre-place fanout vias for high-pin-count components (default false)."
        },
        "fanout_min_pins": {
            "type": "integer",
            "minimum": 2,
            "description": "Minimum unique pins for fanout via placement (default 12)."
        },
        "fanout_min_distance_cells": {
            "type": "integer",
            "minimum": 0,
            "description": "Minimum fanout ring distance in grid cells (default 2)."
        },
        "fanout_max_distance_cells": {
            "type": "integer",
            "minimum": 0,
            "description": "Maximum fanout ring distance in grid cells (default 16)."
        },
        "bga_escape": {
            "type": "string",
            "enum": ["auto", "on", "off"],
            "description": "Geometry-based BGA escape/fanout policy: auto detects BGA-like single-layer SMD pad arrays and escapes only those components; on forces the radial escape for every component with at least bga_escape_min_pads pads on one layer; off disables the stage (default off; opt-in)."
        },
        "bga_escape_min_pads": {
            "type": "integer",
            "minimum": 2,
            "description": "Minimum single-layer SMD pads for a BGA-like pad array (default 16)."
        },
        "diff_pairs": {
            "type": ["object", "string"],
            "description": "Explicit rurouting-diff-pairs/1 metadata: {schema, pairs:[{name?, a, b, gap?, width?, target_skew?}]} with values in micrometres; inline object or JSON text. Pair membership is never inferred from net names. Cannot be combined with diff_pairs_file."
        },
        "diff_pairs_file": {
            "type": "string",
            "minLength": 1,
            "description": "Path to a rurouting-diff-pairs/1 JSON file; relative paths in a job_config resolve from the job file directory."
        },
        "diff_pair_routing": {
            "type": "string",
            "enum": ["auto", "on", "off"],
            "description": "Pair-aware routing policy when explicit metadata is present (pair trace width, leader-first ordering, follower distance-band coupling guide and exact gap reporting): auto enables with metadata, on requires metadata, off disables (default auto)."
        },
        "diff_pair_meander": {
            "type": "string",
            "enum": ["auto", "on", "off"],
            "description": "Shorter-net length equalization post-pass (45-degree meander validated by exact clearance and board-edge rules, with skew reporting): auto enables with metadata, on requires metadata, off disables (default auto)."
        },
        "teardrops_enabled": {
            "type": "boolean",
            "description": "Add widened teardrop stubs at pad-to-trace junctions (default false)."
        },
        "teardrop_width_ratio": {
            "type": "number",
            "exclusiveMinimum": 0,
            "description": "Teardrop width as a multiple of the trace width (default 2)."
        },
        "teardrop_length_ratio": {
            "type": "number",
            "exclusiveMinimum": 0,
            "description": "Teardrop length as a multiple of the trace width (default 2)."
        },
        "teardrop_min_length_um": {
            "type": "number",
            "minimum": 0,
            "description": "Minimum teardrop length in micrometres; 0 removes the lower bound (default 0)."
        },
        "teardrop_max_length_um": {
            "type": "number",
            "minimum": 0,
            "description": "Maximum teardrop length in micrometres; 0 removes the upper bound (default 0)."
        },
        "teardrop_min_width_um": {
            "type": "number",
            "minimum": 0,
            "description": "Minimum teardrop width in micrometres; 0 removes the lower bound (default 0)."
        },
        "teardrop_max_width_um": {
            "type": "number",
            "minimum": 0,
            "description": "Maximum teardrop width in micrometres; 0 removes the upper bound (default 0)."
        },
        "negotiation_rounds": {
            "type": "integer",
            "minimum": 1,
            "description": "Negotiated-congestion rounds; 1 disables negotiation (default 4)."
        },
        "stagnation_round_limit": {
            "type": "integer",
            "minimum": 0,
            "description": "Consecutive negotiation rounds without improvement that stop the loop; 0 disables the early stop (default 2)."
        },
        "oscillation_detection": {
            "type": "boolean",
            "description": "Stop negotiation early when non-improving rounds repeat or alternate their failed-connection set (default true)."
        },
        "oscillation_round_limit": {
            "type": "integer",
            "minimum": 0,
            "description": "Repeated or alternating failed sets without improvement that stop negotiation; 0 disables the early stop (default 2)."
        },
        "window_repair_alternates": {
            "type": "boolean",
            "description": "Opt-in: try deterministic alternate window configurations after the baseline window repair leaves connections open (default false)."
        },
        "max_steps": {
            "type": "integer",
            "minimum": 0,
            "description": "Deterministic per-search A* step limit; 0 disables the limit (default 10000000)."
        },
        "gpu_enabled": {
            "type": "boolean",
            "description": "Use GPU obstacle-map rasterization when the build has the gpu feature; defaults to true when compiled with it, with CPU fallback."
        },
        "gpu_adapter": {
            "type": "string",
            "minLength": 1,
            "description": "GPU adapter name substring, or 'auto' for automatic selection (default auto)."
        },
        "gpu_backend": {
            "type": "string",
            "enum": ["auto", "vulkan", "dx12"],
            "description": "GPU backend selection (default auto)."
        },
        "gpu_max_elements": {
            "type": "integer",
            "minimum": 1,
            "description": "Maximum layer-cells allowed on the GPU (default 40000000)."
        },
        "gpu_max_tiles": {
            "type": "integer",
            "minimum": 1,
            "description": "Maximum GPU work tiles per rasterization (default 4000000)."
        },
        "gpu_policy": {
            "type": "string",
            "enum": ["auto", "always", "off"],
            "description": "GPU map policy: auto keeps early builds on CPU and uses GPU only for rebuilds in the size window (default auto); always attempts every eligible build; off disables GPU rasterization."
        },
        "gpu_min_builds": {
            "type": "integer",
            "minimum": 0,
            "description": "Number of map builds kept on the CPU before the auto policy may attempt the GPU (default 8; 0 makes the first build eligible)."
        },
        "gpu_auto_min_elements": {
            "type": "integer",
            "minimum": 1,
            "description": "Lower bound of the auto-policy GPU window in layer-cells (default 1000000)."
        },
        "gpu_auto_max_elements": {
            "type": "integer",
            "minimum": 1,
            "description": "Upper bound of the auto-policy GPU window in layer-cells (default 20000000; capped by gpu_max_elements)."
        },
        "gpu_search_enabled": {
            "type": "boolean",
            "description": "Master switch for GPU hybrid search (default true; false forces off; an explicit true without gpu_search_policy keeps the legacy always behavior; requires the gpu feature and gpu_enabled)."
        },
        "gpu_search_policy": {
            "type": "string",
            "enum": ["auto", "always", "off"],
            "description": "GPU hybrid search scheduling policy: auto (default) attempts the GPU field only on boards with at least 2500000 layer-cells or 40 connections; always attempts every search above gpu_search_min_nodes; off disables it."
        },
        "gpu_search_min_nodes": {
            "type": "integer",
            "minimum": 0,
            "description": "CPU A* node threshold before a search may switch to the GPU field (default 400000)."
        },
        "gpu_search_mode": {
            "type": "string",
            "enum": ["prune", "path"],
            "description": "GPU hybrid search mode: prune continues CPU A* with the exact GPU field bound and preserves the CPU path (default); path extracts the route from the field (experimental; tie order can differ from CPU)."
        },
        "octilinear_style_enabled": {
            "type": "boolean",
            "description": "Rewrite final traces into clearance-checked octilinear segments (default false)."
        },
        "copper_attach": {
            "type": "boolean",
            "description": "Opt-in copper-cell mid-trace attach for multi-pin nets: A* may start on routed same-net trace/via copper of the connection's component. Dependency tracking carries attached branches through rip-up, repair and the optimizer; boards with dense-bus links and runs with octilinear_style_enabled=true keep pad-only attach (default false)."
        },
        "octilinear_max_iterations": {
            "type": "integer",
            "minimum": 0,
            "description": "Maximum octilinear simplification iterations per trace (default 3)."
        },
        "angle_restriction": {
            "type": "string",
            "enum": ["45_degree", "90_degree", "any_angle"],
            "description": "Board-level router trace angle policy (default 45_degree); fixed input copper is reported but not rewritten."
        },
        "checkpoint_on_best": {
            "type": "boolean",
            "description": "Write a live-best checkpoint on every global-best routed-count gain (default false)."
        },
        "checkpoint_interval_ms": {
            "type": "integer",
            "minimum": 0,
            "description": "Throttle interval for global-best checkpoint writes in milliseconds; 0 disables the interval trigger (default 0)."
        },
        "checkpoint_drc": {
            "type": "boolean",
            "description": "Run and write a DRC report with each checkpoint (default false)."
        },
        "checkpoint_output": {
            "type": "string",
            "minLength": 1,
            "description": "Optional separate live-best SES path; defaults to output."
        },
        "checkpoint_drc_output": {
            "type": "string",
            "minLength": 1,
            "description": "Optional separate live-best DRC path; defaults to drc_output."
        },
        "portfolio_enabled": {
            "oneOf": [
                {"type": "boolean"},
                {"type": "string", "enum": ["auto"]},
            ],
            "description": "Portfolio racing: true/'auto' = baseline first then gated G-Cell, false = off (default true with auto policy; see effective_options.portfolio_policy). Champion is chosen by (routed, repair_recovered, route_cost, variant_index), never wall time."
        },
        "portfolio_auto": {
            "type": "boolean",
            "description": "Auto-gate the G-Cell variant when portfolio racing is enabled: baseline always runs first; G-Cell runs only when structural baseline evidence (connections, pads, grid area, passes, dense-bus crossings) says the board is hard and structurally safe (skips wide crossing dense-bus, easy/small, over-worked and high-pin-count boards). Default true; false races every selected variant. portfolio_enabled='auto' sets this true."
        },
        "portfolio_variants": {
            "type": "array",
            "items": {"type": "string", "minLength": 1},
            "description": "Ordered portfolio variants; must start with 'baseline' (default [baseline, gcell])."
        },
        "portfolio_max_variants": {
            "type": "integer",
            "minimum": 1,
            "description": "Maximum variants run per route, 1-8 (default 4); later entries are dropped."
        },
        "time_budget_ms": {
            "type": "integer",
            "minimum": 1,
            "description": "Total wall-clock execution budget in milliseconds checked at safe routing boundaries; the server may apply a default or cap it."
        },
        "memory_budget_mb": {
            "type": "integer",
            "minimum": 1,
            "description": "Soft per-job memory budget in MiB used for deterministic grid/search preflight and server admission, not an OS hard limit."
        },
    });
    merge_properties(&[
        properties,
        dfm_options_schema(),
        pad_escape_options_schema(),
        gcell_options_schema(),
    ])
}

fn class_options_schema() -> Value {
    json!({
        "priority_net_classes": {
            "type": "array",
            "items": {"type": "string", "minLength": 1},
            "description": "Net class names routed before other classes."
        },
        "ignore_net_classes": {
            "type": "array",
            "items": {"type": "string", "minLength": 1},
            "description": "Net class names skipped during routing."
        },
    })
}

fn ses_verification_options_schema() -> Value {
    json!({
        "verify_ses": {
            "type": ["boolean", "string"],
            "enum": [true, false, "auto", "always", "never"],
            "description": "SES verification policy. 'auto' (default) verifies every routed run: a DRC or SES report request reports and gates on the verification result and clean DRC, while a bare route verifies silently and gates only on verification failure. true/'always' forces routing when no output is requested and always reports/gates on DRC; false/'never' disables verification. Verification never changes emitted SES bytes."
        },
        "ses_verification_output": {
            "type": "string",
            "minLength": 1,
            "description": "Optional output path for the JSON ses-verification/1 report; requires verification to be enabled (verify_ses is not false/'never')."
        },
    })
}

fn ses_verification_input_schema() -> Value {
    json!({
        "ses": {
            "type": "string",
            "minLength": 1,
            "description": "Optional path to an SES session to verify independently against the design with exact DRC; mutually exclusive with ses_text. When supplied, the DRC report describes the design plus SES copper and ses_verification carries structural, placement and fixed/routed-copper checks (no in-memory route comparison)."
        },
        "ses_text": {
            "type": "string",
            "minLength": 1,
            "description": "Inline SES session text to verify independently against the design; mutually exclusive with ses."
        },
    })
}

fn resolution_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["unit", "value"],
        "properties": {
            "unit": {"type": "string", "enum": ["mil", "inch", "mm", "um"]},
            "value": {"type": "integer"},
        },
    })
}

fn optional_resolution_schema() -> Value {
    json!({
        "oneOf": [
            {"type": "null"},
            resolution_schema(),
        ],
    })
}

fn ses_place_pose_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["x", "y", "front", "rotation", "fixed"],
        "properties": {
            "x": {"type": "integer"},
            "y": {"type": "integer"},
            "front": {"type": "boolean"},
            "rotation": {"type": "number"},
            "fixed": {"type": "boolean"},
        },
    })
}

fn drc_counts_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "violations", "fixed_input_violations", "ignored_class_violations",
            "new_copper_violations", "fixed_input_clearance_violations",
            "same_footprint_violations", "placement_fixable_violations",
            "items_checked", "fixed_input_dfm_findings"
        ],
        "properties": {
            "violations": {"type": "integer"},
            "fixed_input_violations": {"type": "integer"},
            "ignored_class_violations": {"type": "integer"},
            "new_copper_violations": {"type": "integer"},
            "fixed_input_clearance_violations": {"type": "integer"},
            "same_footprint_violations": {"type": "integer"},
            "placement_fixable_violations": {"type": "integer"},
            "items_checked": {"type": "integer"},
            "fixed_input_dfm_findings": {"type": "integer"},
        },
    })
}

fn optional_drc_report_schema() -> Value {
    json!({
        "oneOf": [
            {"type": "null"},
            drc_report_schema(),
        ],
    })
}

fn optional_drc_counts_schema() -> Value {
    json!({
        "oneOf": [
            {"type": "null"},
            drc_counts_schema(),
        ],
    })
}

fn mismatch_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["section", "code", "message", "detail"],
        "properties": {
            "section": {"type": "string", "enum": ["header", "resolution", "placement", "copper", "library", "drc"]},
            "code": {"type": "string"},
            "message": {"type": "string"},
            "detail": {"type": "object"},
        },
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "the SES verification report schema mirrors the complete structured report"
)]
fn ses_verification_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "schema", "status", "verified", "drc_clean", "session", "base_design",
            "resolution", "placement", "copper", "library", "drc", "counts",
            "mismatches", "diagnostics"
        ],
        "properties": {
            "schema": {"type": "string", "enum": ["rurouting-ses-verification/1"]},
            "status": {"type": "string", "enum": ["passed", "failed"]},
            "verified": {"type": "boolean"},
            "drc_clean": {"type": "boolean"},
            "session": {"type": "string"},
            "base_design": {"type": ["string", "null"]},
            "resolution": {
                "type": "object",
                "additionalProperties": false,
                "required": ["design", "placement", "routes", "placement_scale", "routes_scale", "matches_design"],
                "properties": {
                    "design": resolution_schema(),
                    "placement": optional_resolution_schema(),
                    "routes": optional_resolution_schema(),
                    "placement_scale": {"type": "number"},
                    "routes_scale": {"type": "number"},
                    "matches_design": {"type": "boolean"},
                },
            },
            "placement": {
                "type": "object",
                "additionalProperties": false,
                "required": ["design_places", "ses_places", "in_memory_places", "matched_places", "moved_places", "moved", "mismatches"],
                "properties": {
                    "design_places": {"type": "integer"},
                    "ses_places": {"type": "integer"},
                    "in_memory_places": {"type": ["integer", "null"]},
                    "matched_places": {"type": "integer"},
                    "moved_places": {"type": "integer"},
                    "moved": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["reference", "from", "to"],
                            "properties": {
                                "reference": {"type": "string"},
                                "from": ses_place_pose_schema(),
                                "to": ses_place_pose_schema(),
                            },
                        },
                    },
                    "mismatches": {"type": "integer"},
                },
            },
            "copper": {
                "type": "object",
                "additionalProperties": false,
                "required": [
                    "ses_wires", "ses_vias", "fixed_wires_expected", "fixed_wires_matched",
                    "fixed_wires_match", "fixed_vias_expected", "fixed_vias_matched",
                    "fixed_vias_match", "routed_wires", "routed_vias",
                    "expected_routed_wires", "expected_routed_vias", "routed_wires_match",
                    "routed_vias_match", "protected_routed_wires", "protected_routed_vias",
                    "mismatches"
                ],
                "properties": {
                    "ses_wires": {"type": "integer"},
                    "ses_vias": {"type": "integer"},
                    "fixed_wires_expected": {"type": "integer"},
                    "fixed_wires_matched": {"type": "integer"},
                    "fixed_wires_match": {"type": "boolean"},
                    "fixed_vias_expected": {"type": "integer"},
                    "fixed_vias_matched": {"type": "integer"},
                    "fixed_vias_match": {"type": "boolean"},
                    "routed_wires": {"type": "integer"},
                    "routed_vias": {"type": "integer"},
                    "expected_routed_wires": {"type": ["integer", "null"]},
                    "expected_routed_vias": {"type": ["integer", "null"]},
                    "routed_wires_match": {"type": ["boolean", "null"]},
                    "routed_vias_match": {"type": ["boolean", "null"]},
                    "protected_routed_wires": {"type": "integer"},
                    "protected_routed_vias": {"type": "integer"},
                    "mismatches": {"type": "integer"},
                },
            },
            "library": {
                "type": "object",
                "additionalProperties": false,
                "required": ["design_padstacks", "ses_padstacks", "matched_padstacks", "mismatches"],
                "properties": {
                    "design_padstacks": {"type": "integer"},
                    "ses_padstacks": {"type": "integer"},
                    "matched_padstacks": {"type": "integer"},
                    "mismatches": {"type": "integer"},
                },
            },
            "drc": {
                "type": "object",
                "additionalProperties": false,
                "required": ["ses", "in_memory", "agreement", "counts", "mismatches"],
                "properties": {
                    "ses": drc_report_schema(),
                    "in_memory": optional_drc_report_schema(),
                    "agreement": {"type": ["boolean", "null"]},
                    "counts": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["ses", "in_memory"],
                        "properties": {
                            "ses": drc_counts_schema(),
                            "in_memory": optional_drc_counts_schema(),
                        },
                    },
                    "mismatches": {"type": "integer"},
                },
            },
            "counts": {
                "type": "object",
                "additionalProperties": false,
                "required": [
                    "mismatches", "by_section", "ses_wires", "ses_vias",
                    "fixed_wires_expected", "fixed_wires_matched",
                    "fixed_vias_expected", "fixed_vias_matched",
                    "routed_wires", "routed_vias", "expected_routed_wires",
                    "expected_routed_vias", "moved_places", "ses_violations",
                    "in_memory_violations", "drc_agreement"
                ],
                "properties": {
                    "mismatches": {"type": "integer"},
                    "by_section": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["header", "resolution", "placement", "copper", "library", "drc"],
                        "properties": {
                            "header": {"type": "integer"},
                            "resolution": {"type": "integer"},
                            "placement": {"type": "integer"},
                            "copper": {"type": "integer"},
                            "library": {"type": "integer"},
                            "drc": {"type": "integer"},
                        },
                    },
                    "ses_wires": {"type": "integer"},
                    "ses_vias": {"type": "integer"},
                    "fixed_wires_expected": {"type": "integer"},
                    "fixed_wires_matched": {"type": "integer"},
                    "fixed_vias_expected": {"type": "integer"},
                    "fixed_vias_matched": {"type": "integer"},
                    "routed_wires": {"type": "integer"},
                    "routed_vias": {"type": "integer"},
                    "expected_routed_wires": {"type": ["integer", "null"]},
                    "expected_routed_vias": {"type": ["integer", "null"]},
                    "moved_places": {"type": "integer"},
                    "ses_violations": {"type": "integer"},
                    "in_memory_violations": {"type": ["integer", "null"]},
                    "drc_agreement": {"type": ["boolean", "null"]},
                },
            },
            "mismatches": {
                "type": "array",
                "items": mismatch_schema(),
            },
            "diagnostics": diagnostics_schema(),
        },
    })
}

fn route_input_schema() -> Value {
    let mut properties = merge_properties(&[
        design_input_schema(),
        fixed_copper_input_schema(),
        output_options_schema(),
        placement_output_options_schema(),
        ses_verification_options_schema(),
        routing_options_schema(),
        placement_options_schema(),
        class_options_schema(),
    ]);
    if let Some(object) = properties.as_object_mut() {
        object.insert(
            "job_config".to_string(),
            json!({
                "type": "string",
                "minLength": 1,
                "description": "Path to a rurouting-job/1 JSON file. Mutually exclusive with inline design, output and route options; relative paths inside the file resolve from the job file directory."
            }),
        );
    }
    json!({
        "type": "object",
        "additionalProperties": false,
        "oneOf": [
            {"required": ["design"]},
            {"required": ["design_text"]},
            {"required": ["job_config"]},
        ],
        "properties": properties,
    })
}

fn drc_input_schema() -> Value {
    let properties = merge_properties(&[
        design_input_schema(),
        fixed_copper_input_schema(),
        dfm_options_schema(),
        ses_verification_input_schema(),
        json!({
            "output": {
                "type": "string",
                "minLength": 1,
                "description": "Optional output path for the JSON DRC report."
            },
            "manifest_output": {
                "type": "string",
                "minLength": 1,
                "description": "Optional output path for the deterministic rurouting-manifest/1 JSON document."
            },
            "copper_to_edge_um": {
                "type": "number",
                "minimum": 0,
                "description": "Copper-to-board-edge clearance in micrometres (default 250)."
            },
            "ignore_net_classes": {
                "type": "array",
                "items": {"type": "string", "minLength": 1},
                "description": "Net class names whose fixed-input DRC findings are reported separately in ignored_class_violations and do not block the DRC result."
            },
        }),
    ]);
    json!({
        "type": "object",
        "additionalProperties": false,
        "oneOf": [
            {"required": ["design"]},
            {"required": ["design_text"]},
        ],
        "properties": properties,
    })
}

fn inspect_input_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "oneOf": [
            {"required": ["design"]},
            {"required": ["design_text"]},
        ],
        "properties": merge_properties(&[
            design_input_schema(),
            fixed_copper_input_schema(),
            dfm_options_schema(),
            pad_escape_options_schema(),
            json!({
                "ignore_net_classes": {
                    "type": "array",
                    "items": {"type": "string", "minLength": 1},
                    "description": "Net class names skipped when building residual router connections and scoping fixed-input DRC."
                },
            }),
        ]),
    })
}

fn violation_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["type", "layer", "net", "net2", "item", "item2", "x", "y", "required"],
        "properties": {
            "type": {"type": "string", "enum": ["clearance", "edge_clearance", "via_in_pad", "via_touching_pad", "hole_to_hole", "hole_clearance"]},
            "layer": {"type": "string"},
            "net": {"type": ["string", "null"]},
            "net2": {"type": ["string", "null"]},
            "item": {"type": "string"},
            "item2": {"type": "string"},
            "x": {"type": "integer"},
            "y": {"type": "integer"},
            "required": {"type": "integer"},
            "fixed_input": {"type": "boolean"},
            "component": {"type": ["string", "null"]},
            "pin": {"type": ["string", "null"]},
            "component2": {"type": ["string", "null"]},
            "pin2": {"type": ["string", "null"]},
            "same_footprint": {"type": ["boolean", "null"]},
            "placement_fixable": {"type": ["boolean", "null"]},
            "class": {"type": ["string", "null"]},
            "class2": {"type": ["string", "null"]},
        },
    })
}

fn drc_report_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "violations", "fixed_input_violations", "ignored_class_violations",
            "new_copper_violations", "fixed_input_clearance_violations",
            "same_footprint_violations", "placement_fixable_violations"
        ],
        "properties": {
            "violations": {
                "type": "array",
                "items": violation_schema(),
            },
            "fixed_input_violations": {
                "type": "array",
                "items": violation_schema(),
            },
            "ignored_class_violations": {
                "type": "array",
                "items": violation_schema(),
            },
            "new_copper_violations": {"type": "integer"},
            "fixed_input_clearance_violations": {"type": "integer"},
            "same_footprint_violations": {"type": "integer"},
            "placement_fixable_violations": {"type": "integer"},
        },
    })
}

fn fixed_copper_summary_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "mapping_entries", "converted_keepout_paths", "converted_wires",
            "converted_vias", "converted_by_net", "unknown_keys",
            "unconverted_keys", "multiple_matches", "remaining_width_keepout_paths"
        ],
        "properties": {
            "mapping_entries": {"type": "integer"},
            "converted_keepout_paths": {"type": "integer"},
            "converted_wires": {"type": "integer"},
            "converted_vias": {"type": "integer"},
            "converted_by_net": {
                "type": "object",
                "additionalProperties": {"type": "integer"},
            },
            "unknown_keys": {"type": "array", "items": {"type": "string"}},
            "unconverted_keys": {"type": "array", "items": {"type": "string"}},
            "multiple_matches": {"type": "array", "items": {"type": "string"}},
            "remaining_width_keepout_paths": {"type": "integer"},
        },
    })
}

fn drc_tool_output_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "violations", "fixed_input_violations", "ignored_class_violations", "diagnostics",
            "new_copper_violations", "fixed_input_clearance_violations",
            "same_footprint_violations", "placement_fixable_violations",
            "fixed_copper", "effective_options", "wrote",
            "schema_version", "tool", "reason_codes", "input", "manifest"
        ],
        "properties": {
            "violations": {
                "type": "array",
                "items": violation_schema(),
            },
            "fixed_input_violations": {
                "type": "array",
                "items": violation_schema(),
            },
            "ignored_class_violations": {
                "type": "array",
                "items": violation_schema(),
            },
            "new_copper_violations": {"type": "integer"},
            "fixed_input_clearance_violations": {"type": "integer"},
            "same_footprint_violations": {"type": "integer"},
            "placement_fixable_violations": {"type": "integer"},
            "diagnostics": diagnostics_schema(),
            "fixed_copper": fixed_copper_summary_schema(),
            "ses_verification": ses_verification_schema(),
            "effective_options": {"type": "object"},
            "wrote": {
                "type": "object",
                "additionalProperties": false,
                "required": ["output", "manifest"],
                "properties": {
                    "output": {"type": ["string", "null"]},
                    "manifest": {"type": ["string", "null"]},
                },
            },
            "schema_version": {"type": "string", "enum": ["rurouting-agent/1"]},
            "tool": {"type": "string", "enum": ["drc"]},
            "reason_codes": {"type": "array", "items": {"type": "string"}},
            "input": input_identity_schema(),
            "manifest": manifest_schema(),
        },
    })
}

fn diagnostics_schema() -> Value {
    json!({
        "type": "array",
        "items": {
            "type": "object",
            "additionalProperties": false,
            "required": ["code", "severity", "message"],
            "properties": {
                "code": {"type": "string"},
                "severity": {"type": "string"},
                "message": {"type": "string"},
            },
        },
    })
}

fn round_stats_schema() -> Value {
    json!({
        "type": "array",
        "items": {
            "type": "object",
            "additionalProperties": false,
            "required": [
                "round", "passes", "end_routed", "best_routed",
                "stopped_by", "elapsed_ms"
            ],
            "properties": {
                "round": {"type": "integer"},
                "passes": {"type": "integer"},
                "end_routed": {"type": "integer"},
                "best_routed": {"type": "integer"},
                "stopped_by": {
                    "type": "string",
                    "enum": [
                        "completed", "max_passes", "max_ripups",
                        "no_progress", "no_ripup", "no_improvement",
                        "cycle", "time_budget", "cancelled", "stopped"
                    ]
                },
                "elapsed_ms": {"type": "integer"},
            },
        },
    })
}

fn portfolio_stats_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "variants_configured", "variants_truncated", "variants_run",
            "variants_skipped", "auto_mode", "auto_skip_reason",
            "winner", "winner_index", "champion_completed", "stop_reason",
            "total_elapsed_ms", "total_nodes", "total_gpu_maps",
            "total_gpu_search_searches", "total_gpu_search_fields",
            "total_gpu_search_routes", "total_gpu_search_pruned",
            "total_gpu_search_fallbacks", "total_gpu_search_ms", "variants"
        ],
        "properties": {
            "variants_configured": {"type": "integer"},
            "variants_truncated": {"type": "boolean"},
            "variants_run": {"type": "integer"},
            "variants_skipped": {"type": "integer"},
            "auto_mode": {"type": "boolean"},
            "auto_skip_reason": {"type": ["string", "null"]},
            "winner": {"type": "string"},
            "winner_index": {"type": "integer"},
            "champion_completed": {"type": "boolean"},
            "stop_reason": {"type": ["string", "null"]},
            "total_elapsed_ms": {"type": "integer"},
            "total_nodes": {"type": "integer"},
            "total_gpu_maps": {"type": "integer"},
            "total_gpu_search_searches": {"type": "integer"},
            "total_gpu_search_fields": {"type": "integer"},
            "total_gpu_search_routes": {"type": "integer"},
            "total_gpu_search_pruned": {"type": "integer"},
            "total_gpu_search_fallbacks": {"type": "integer"},
            "total_gpu_search_ms": {"type": "integer"},
            "variants": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": [
                        "index", "name", "routed", "connections", "repair_recovered",
                        "route_cost", "status", "nodes", "passes", "gpu_maps",
                        "elapsed_ms", "gcell", "gpu_search_enabled",
                        "gpu_search_searches", "gpu_search_fields",
                        "gpu_search_routes", "gpu_search_pruned",
                        "gpu_search_fallbacks", "gpu_search_ms"
                    ],
                    "properties": {
                        "index": {"type": "integer"},
                        "name": {"type": "string"},
                        "routed": {"type": "integer"},
                        "connections": {"type": "integer"},
                        "repair_recovered": {"type": "integer"},
                        "route_cost": {"type": "integer"},
                        "status": {
                            "type": "string",
                            "enum": ["completed", "time_budget", "stopped", "cancelled"]
                        },
                        "nodes": {"type": "integer"},
                        "passes": {"type": "integer"},
                        "gpu_maps": {"type": "integer"},
                        "elapsed_ms": {"type": "integer"},
                        "gcell": {"type": "boolean"},
                        "gpu_search_enabled": {"type": "boolean"},
                        "gpu_search_searches": {"type": "integer"},
                        "gpu_search_fields": {"type": "integer"},
                        "gpu_search_routes": {"type": "integer"},
                        "gpu_search_pruned": {"type": "integer"},
                        "gpu_search_fallbacks": {"type": "integer"},
                        "gpu_search_ms": {"type": "integer"},
                    },
                },
            },
        },
    })
}

fn gcell_stats_json(stats: Option<&crate::gcell::GcellStats>) -> Value {
    let Some(stats) = stats else {
        return Value::Null;
    };
    json!({
        "skipped_reason": stats.skipped_reason,
        "pitch_um": stats.pitch_um,
        "width": stats.width,
        "height": stats.height,
        "cells": stats.cells,
        "layers": stats.layers,
        "signal_layers": stats.signal_layers,
        "connections": stats.connections,
        "mapped_connections": stats.mapped_connections,
        "terminal_states": stats.terminal_states,
        "iterations": stats.iterations,
        "converged": stats.converged,
        "total_overflow": stats.total_overflow,
        "overflow_resources": stats.overflow_resources,
        "unrouted_connections": stats.unrouted_connections,
        "corridor_connections": stats.corridor_connections,
        "skipped_short_connections": stats.skipped_short_connections,
        "skipped_bus_connections": stats.skipped_bus_connections,
        "near_cells": stats.near_cells,
        "budget_exhausted": stats.budget_exhausted,
        "base_cost": stats.base_cost,
        "off_penalty": stats.off_penalty,
        "near_penalty": stats.near_penalty,
        "min_capacity": stats.min_capacity,
        "max_capacity": stats.max_capacity,
        "active_resources": stats.active_resources,
    })
}

fn bga_escape_stats_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["mode", "arrays", "components", "candidates", "vias", "skipped"],
        "properties": {
            "mode": {"type": "string", "enum": ["auto", "on", "off"]},
            "arrays": {"type": "integer"},
            "components": {"type": "array", "items": {"type": "string"}},
            "candidates": {"type": "integer"},
            "vias": {"type": "integer"},
            "skipped": {"type": "integer"},
        },
    })
}

fn diff_pair_report_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["routing_mode", "meander_mode", "declared", "error", "pairs"],
        "properties": {
            "routing_mode": {"type": "string", "enum": ["auto", "on", "off"]},
            "meander_mode": {"type": "string", "enum": ["auto", "on", "off"]},
            "declared": {"type": "boolean"},
            "error": {"type": ["string", "null"]},
            "pairs": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": [
                        "name", "a", "b", "width_um", "declared_gap_um",
                        "class_clearance_um", "gap_um", "pitch_um", "target_skew_um",
                        "length_a_um", "length_b_um", "skew_before_um", "skew_after_um",
                        "skew_ok", "min_gap_um", "gap_ok", "coupling_ratio",
                        "meander_status", "meander_bumps", "meander_added_um",
                        "meander_rejected"
                    ],
                    "properties": {
                        "name": {"type": "string"},
                        "a": {"type": "string"},
                        "b": {"type": "string"},
                        "width_um": {"type": ["number", "null"]},
                        "declared_gap_um": {"type": ["number", "null"]},
                        "class_clearance_um": {"type": "number"},
                        "gap_um": {"type": "number"},
                        "pitch_um": {"type": "number"},
                        "target_skew_um": {"type": "number"},
                        "length_a_um": {"type": "number"},
                        "length_b_um": {"type": "number"},
                        "skew_before_um": {"type": "number"},
                        "skew_after_um": {"type": "number"},
                        "skew_ok": {"type": "boolean"},
                        "min_gap_um": {"type": ["number", "null"]},
                        "gap_ok": {"type": "boolean"},
                        "coupling_ratio": {"type": "number"},
                        "meander_status": {
                            "type": "string",
                            "enum": [
                                "disabled", "already_within_target", "equalized",
                                "best_effort", "infeasible", "missing_copper"
                            ]
                        },
                        "meander_bumps": {"type": "integer"},
                        "meander_added_um": {"type": "number"},
                        "meander_rejected": {"type": "integer"},
                    },
                },
            },
        },
    })
}

fn gcell_stats_schema() -> Value {
    let object = json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "skipped_reason", "pitch_um", "width", "height", "cells", "layers",
            "signal_layers", "connections", "mapped_connections", "terminal_states",
            "iterations", "converged", "total_overflow", "overflow_resources",
            "unrouted_connections", "corridor_connections", "skipped_short_connections",
            "skipped_bus_connections", "near_cells", "budget_exhausted", "base_cost",
            "off_penalty", "near_penalty", "min_capacity", "max_capacity",
            "active_resources"
        ],
        "properties": {
            "skipped_reason": {"type": ["string", "null"]},
            "pitch_um": {"type": "number"},
            "width": {"type": "integer"},
            "height": {"type": "integer"},
            "cells": {"type": "integer"},
            "layers": {"type": "integer"},
            "signal_layers": {"type": "integer"},
            "connections": {"type": "integer"},
            "mapped_connections": {"type": "integer"},
            "terminal_states": {"type": "integer"},
            "iterations": {"type": "integer"},
            "converged": {"type": "boolean"},
            "total_overflow": {"type": "integer"},
            "overflow_resources": {"type": "integer"},
            "unrouted_connections": {"type": "integer"},
            "corridor_connections": {"type": "integer"},
            "skipped_short_connections": {"type": "integer"},
            "skipped_bus_connections": {"type": "integer"},
            "near_cells": {"type": "integer"},
            "budget_exhausted": {"type": "boolean"},
            "base_cost": {"type": "integer"},
            "off_penalty": {"type": "integer"},
            "near_penalty": {"type": "integer"},
            "min_capacity": {"type": "integer"},
            "max_capacity": {"type": "integer"},
            "active_resources": {"type": "integer"},
        },
    });
    json!({"oneOf": [object, {"type": "null"}]})
}

#[expect(
    clippy::too_many_lines,
    reason = "the route output schema is the public result contract"
)]
fn route_output_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "status", "success", "board", "routing", "unrouted", "pin_escape", "drc", "wrote",
            "requested_options", "effective_options", "diagnostics", "fixed_copper",
            "schema_version", "tool", "reason_codes", "input", "manifest"
        ],
        "properties": {
            "status": {
                "type": "string",
                "enum": ["completed", "partial", "cancelled", "failed"],
            },
            "stop_reason": {"type": ["string", "null"]},
            "success": {"type": "boolean"},
            "board": {
                "type": "object",
                "additionalProperties": false,
                "required": ["name", "layers", "nets", "pads"],
                "properties": {
                    "name": {"type": "string"},
                    "layers": {"type": "integer"},
                    "nets": {"type": "integer"},
                    "pads": {"type": "integer"},
                },
            },
            "routing": {
                "type": "object",
                "additionalProperties": false,
                "required": [
                    "connections", "routed", "unrouted", "reachable_connections",
                    "unreachable_connections", "passes", "nodes",
                    "optimizer_improved", "optimizer_vias_saved", "optimizer_candidates",
                    "optimizer_cost_before", "optimizer_cost_after", "fanout_vias",
                    "fanout_candidates", "fanout_skipped", "teardrops",
                    "teardrops_skipped", "negotiation_rounds", "negotiation_stopped",
                    "oscillation", "window_repair_recovered",
                    "window_repair_alternate_recovered", "window_repair_variants",
                    "dense_bus_recovered",
                    "present_congestion", "present_congestion_gated",
                    "present_congestion_history_cells",
                    "grid_pitch", "grid_pitch_reason", "grid_width", "grid_height", "gpu_maps",
                    "gpu_search", "grid_refinements", "grid_refinement_attempts",
                    "grid_refinement_skipped", "sequential_retry_attempts",
                    "style_traces", "rounds", "portfolio", "gcell",
                    "bga_escape", "diff_pairs"
                ],
                "properties": {
                    "connections": {"type": "integer"},
                    "routed": {"type": "integer"},
                    "unrouted": {"type": "integer"},
                    "reachable_connections": {"type": "integer"},
                    "unreachable_connections": {"type": "integer"},
                    "passes": {"type": "integer"},
                    "nodes": {"type": "integer"},
                    "optimizer_improved": {"type": "integer"},
                    "optimizer_vias_saved": {"type": "integer"},
                    "optimizer_candidates": {"type": "integer"},
                    "optimizer_cost_before": {"type": "integer"},
                    "optimizer_cost_after": {"type": "integer"},
                    "fanout_vias": {"type": "integer"},
                    "fanout_candidates": {"type": "integer"},
                    "fanout_skipped": {"type": "integer"},
                    "teardrops": {"type": "integer"},
                    "teardrops_skipped": {"type": "integer"},
                    "negotiation_rounds": {"type": "integer"},
                    "negotiation_stopped": {"type": ["string", "null"]},
                    "oscillation": {
                        "oneOf": [
                            {"type": "null"},
                            {
                                "type": "object",
                                "additionalProperties": false,
                                "required": [
                                    "pattern", "round", "matches",
                                    "failed_connections", "rounds_without_improvement"
                                ],
                                "properties": {
                                    "pattern": {"type": "string", "enum": ["repeated", "alternating"]},
                                    "round": {"type": "integer"},
                                    "matches": {"type": "integer"},
                                    "failed_connections": {"type": "integer"},
                                    "rounds_without_improvement": {"type": "integer"}
                                }
                            }
                        ]
                    },
                    "window_repair_recovered": {"type": "integer"},
                    "window_repair_alternate_recovered": {"type": "integer"},
                    "window_repair_variants": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["variant", "attempts", "recovered"],
                            "properties": {
                                "variant": {"type": "string"},
                                "attempts": {"type": "integer"},
                                "recovered": {"type": "integer"}
                            }
                        }
                    },
                    "dense_bus_recovered": {"type": "integer"},
                    "present_congestion": {"type": "boolean"},
                    "present_congestion_gated": {"type": "boolean"},
                    "present_congestion_history_cells": {"type": "integer"},
                    "grid_pitch": {"type": "integer"},
                    "grid_pitch_reason": {
                        "type": "string",
                        "enum": ["explicit", "adaptive", "coarsened", "fallback", "refinement"]
                    },
                    "grid_width": {"type": "integer"},
                    "grid_height": {"type": "integer"},
                    "gpu_maps": {"type": "integer"},
                    "gpu_search": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": [
                            "enabled", "policy", "searches", "fields", "pruned", "routes",
                            "uploads", "fallbacks", "ms", "reasons"
                        ],
                        "properties": {
                            "enabled": {"type": "boolean"},
                            "policy": {
                                "type": "string",
                                "enum": ["auto", "always", "off"]
                            },
                            "searches": {"type": "integer"},
                            "fields": {"type": "integer"},
                            "pruned": {"type": "integer"},
                            "routes": {"type": "integer"},
                            "uploads": {"type": "integer"},
                            "fallbacks": {"type": "integer"},
                            "ms": {"type": "integer"},
                            "reasons": {
                                "type": "object",
                                "additionalProperties": {"type": "integer"}
                            }
                        }
                    },
                    "grid_refinements": {"type": "integer"},
                    "grid_refinement_attempts": {"type": "integer"},
                    "grid_refinement_skipped": {"type": "integer"},
                    "sequential_retry_attempts": {"type": "integer"},
                    "style_traces": {"type": "integer"},
                    "rounds": round_stats_schema(),
                    "portfolio": {
                        "oneOf": [
                            {"type": "null"},
                            portfolio_stats_schema(),
                        ],
                    },
                    "gcell": gcell_stats_schema(),
                    "bga_escape": {
                        "oneOf": [
                            {"type": "null"},
                            bga_escape_stats_schema(),
                        ],
                    },
                    "diff_pairs": {
                        "oneOf": [
                            {"type": "null"},
                            diff_pair_report_schema(),
                        ],
                    },
                },
            },
            "unrouted": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["net", "from", "to"],
                    "properties": {
                        "net": {"type": "string"},
                        "from": {"type": "string"},
                        "to": {"type": "string"},
                    },
                },
            },
            "pin_escape": pin_escape_schema(),
            "drc": drc_report_schema(),
            "ses_verification": ses_verification_schema(),
            "fixed_copper": fixed_copper_summary_schema(),
            "wrote": {
                "type": "object",
                "additionalProperties": false,
                "required": ["session", "drc", "manifest"],
                "properties": {
                    "session": {"type": ["string", "null"]},
                    "drc": {"type": ["string", "null"]},
                    "manifest": {"type": ["string", "null"]},
                    "placement_report": {"type": ["string", "null"]},
                    "adjusted_dsn": {"type": ["string", "null"]},
                    "adjusted_pcb": {"type": ["string", "null"]},
                    "ses_verification": {"type": ["string", "null"]},
                },
            },
            "placement": {
                "type": "object",
                "description": "Placement search report: fixed/movable sets, options, baseline/final metrics, moved components, trial log and fallback flag. Present when placement search is enabled.",
            },
            "requested_options": {"type": "object"},
            "effective_options": {"type": "object"},
            "diagnostics": diagnostics_schema(),
            "session": {"type": "string"},
            "schema_version": {"type": "string", "enum": ["rurouting-agent/1"]},
            "tool": {"type": "string", "enum": ["route"]},
            "reason_codes": {"type": "array", "items": {"type": "string"}},
            "input": input_identity_schema(),
            "manifest": manifest_schema(),
        },
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "the inspect output schema is the public preflight contract and reads better as one object"
)]
fn inspect_output_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "name", "resolution", "layers", "nets", "classes", "pads", "vias",
            "planes", "keepouts", "existing_traces", "existing_vias", "components",
            "placements", "footprint_images", "physical_pads", "pad_layer_shapes",
            "via_definitions", "placed_vias", "component_refs", "locked_components",
            "diagnostics", "fixed_copper", "layout", "schema_version", "tool",
            "reason_codes", "input", "manifest"
        ],
        "properties": {
            "name": {"type": "string"},
            "resolution": {
                "type": "object",
                "additionalProperties": false,
                "required": ["unit", "value"],
                "properties": {
                    "unit": {"type": "string"},
                    "value": {"type": "integer"},
                },
            },
            "layers": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["name", "signal"],
                    "properties": {
                        "name": {"type": "string"},
                        "signal": {"type": "boolean"},
                    },
                },
            },
            "nets": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["index", "name", "class", "pins"],
                    "properties": {
                        "index": {"type": "integer"},
                        "name": {"type": "string"},
                        "class": {"type": "string"},
                        "pins": {"type": "integer"},
                    },
                },
            },
            "classes": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["name", "width", "clearance", "nets"],
                    "properties": {
                        "name": {"type": "string"},
                        "width": {"type": "integer"},
                        "clearance": {"type": "integer"},
                        "nets": {"type": "integer"},
                    },
                },
            },
            "pads": {"type": "integer"},
            "vias": {"type": "integer"},
            "planes": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["index", "net", "layer"],
                    "properties": {
                        "index": {"type": "integer"},
                        "net": {"type": "string"},
                        "layer": {"type": "string"},
                    },
                },
            },
            "keepouts": {"type": "integer"},
            "existing_traces": {"type": "integer"},
            "existing_vias": {"type": "integer"},
            "components": {"type": "integer"},
            "placements": {"type": "integer"},
            "footprint_images": {"type": "integer"},
            "physical_pads": {"type": "integer"},
            "pad_layer_shapes": {"type": "integer"},
            "via_definitions": {"type": "integer"},
            "placed_vias": {"type": "integer"},
            "component_refs": {
                "type": "array",
                "items": {"type": "string"},
                "description": "Sorted component references, useful for placement_fixed_components or placement_movable_components.",
            },
            "locked_components": {
                "type": "array",
                "items": {"type": "string"},
                "description": "Component references whose DSN placement is locked or whose KiCad footprint is locked; placement search never moves these.",
            },
            "diagnostics": diagnostics_schema(),
            "fixed_copper": fixed_copper_summary_schema(),
            "layout": profile_schema(),
            "schema_version": {"type": "string", "enum": ["rurouting-agent/1"]},
            "tool": {"type": "string", "enum": ["inspect"]},
            "reason_codes": {"type": "array", "items": {"type": "string"}},
            "input": input_identity_schema(),
            "manifest": manifest_schema(),
        },
    })
}

fn input_identity_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "kind", "design", "supplements", "name", "content_digest",
            "digest_algorithm"
        ],
        "properties": {
            "kind": {"type": "string", "enum": ["file", "inline"]},
            "design": {"type": ["string", "null"]},
            "supplements": {"type": "array", "items": {"type": "string"}},
            "name": {"type": "string"},
            "content_digest": {"type": "string"},
            "digest_algorithm": {"type": "string", "enum": ["fnv1a64"]},
        },
    })
}

fn artifact_record_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["kind", "name", "path", "bytes", "digest"],
        "properties": {
            "kind": {"type": "string"},
            "name": {"type": "string"},
            "path": {"type": "string"},
            "bytes": {"type": "integer"},
            "digest": {"type": "string"},
        },
    })
}

fn manifest_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "schema_version", "run_id", "tool", "engine", "input",
            "options_digest", "reason_codes", "artifacts"
        ],
        "properties": {
            "schema_version": {"type": "string", "enum": ["rurouting-manifest/1"]},
            "run_id": {"type": "string"},
            "tool": {"type": "string"},
            "engine": {
                "type": "object",
                "additionalProperties": false,
                "required": ["name", "version", "agent_schema", "profile_schema"],
                "properties": {
                    "name": {"type": "string"},
                    "version": {"type": "string"},
                    "agent_schema": {"type": "string"},
                    "profile_schema": {"type": "string"},
                },
            },
            "input": input_identity_schema(),
            "options_digest": {"type": "string"},
            "reason_codes": {"type": "array", "items": {"type": "string"}},
            "artifacts": {"type": "array", "items": artifact_record_schema()},
        },
    })
}

fn point_mm_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["x", "y"],
        "properties": {
            "x": {"type": "number"},
            "y": {"type": "number"},
        },
    })
}

fn profile_issue_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["code", "severity", "message", "action"],
        "properties": {
            "code": {"type": "string"},
            "severity": {"type": "string", "enum": ["info", "warning", "error"]},
            "component": {"type": ["string", "null"]},
            "net": {"type": ["string", "null"]},
            "location_mm": {
                "oneOf": [
                    point_mm_schema(),
                    {"type": "null"},
                ],
            },
            "message": {"type": "string"},
            "action": {"type": "string"},
        },
    })
}

fn reason_code_list_schema() -> Value {
    json!({"type": "array", "items": {"type": "string"}})
}

fn profile_issue_list_schema() -> Value {
    json!({"type": "array", "items": profile_issue_schema()})
}

#[expect(
    clippy::too_many_lines,
    reason = "the rurouting-layout-score/1 schema is a public contract and reads better as one nested object"
)]
fn layout_score_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "schema_version", "semantics", "time_budget_ms", "probability",
            "percent", "band", "probability_by_budget_ms", "structural_factor",
            "factors", "router_policy", "estimated", "optimization", "summary",
            "note"
        ],
        "properties": {
            "schema_version": {"type": "string", "enum": ["rurouting-layout-score/1"]},
            "semantics": {"type": "string"},
            "time_budget_ms": {"type": "integer", "minimum": 1},
            "probability": {"type": "number", "minimum": 0, "maximum": 1},
            "percent": {"type": "integer", "minimum": 0, "maximum": 100},
            "band": {
                "type": "string",
                "enum": ["likely", "possible", "unlikely", "blocked"],
            },
            "probability_by_budget_ms": {
                "type": "object",
                "additionalProperties": {"type": "number"},
            },
            "structural_factor": {"type": "number"},
            "factors": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["name", "level", "factor"],
                    "properties": {
                        "name": {"type": "string"},
                        "level": {"type": "string"},
                        "factor": {"type": "number"},
                    },
                },
            },
            "router_policy": {
                "type": "object",
                "additionalProperties": false,
                "required": [
                    "angle_restriction", "fanout_enabled", "max_grid_refinements",
                    "negotiation_rounds", "optimizer_enabled",
                    "sequential_retry_enabled", "via_in_pad", "via_touching_pad"
                ],
                "properties": {
                    "angle_restriction": {"type": "string"},
                    "fanout_enabled": {"type": "boolean"},
                    "max_grid_refinements": {"type": "integer"},
                    "negotiation_rounds": {"type": "integer"},
                    "optimizer_enabled": {"type": "boolean"},
                    "sequential_retry_enabled": {"type": "boolean"},
                    "via_in_pad": {"type": "boolean"},
                    "via_touching_pad": {"type": "boolean"},
                },
            },
            "estimated": {
                "type": "object",
                "additionalProperties": false,
                "required": [
                    "connections", "layers", "grid_pitch_um",
                    "base_grid_pitch_um", "base_grid_cells_per_layer",
                    "grid_pitch_reason", "grid_refinement_levels",
                    "grid_width", "grid_height",
                    "grid_cells_per_layer", "airwire_grid_steps",
                    "a_star_nodes_per_step", "a_star_work_units",
                    "capacity_work_units", "failure_pressure", "work_units",
                    "throughput_units_per_second", "estimated_route_ms"
                ],
                "properties": {
                    "connections": {"type": "integer"},
                    "layers": {"type": "integer"},
                    "base_grid_pitch_um": {"type": "number"},
                    "base_grid_cells_per_layer": {"type": "integer"},
                    "grid_pitch_um": {"type": "number"},
                    "grid_pitch_reason": {"type": "string"},
                    "grid_refinement_levels": {"type": "integer"},
                    "grid_width": {"type": "integer"},
                    "grid_height": {"type": "integer"},
                    "grid_cells_per_layer": {"type": "integer"},
                    "airwire_grid_steps": {"type": "number"},
                    "a_star_nodes_per_step": {"type": "number"},
                    "a_star_work_units": {"type": "number"},
                    "capacity_work_units": {"type": "number"},
                    "failure_pressure": {"type": "number"},
                    "work_units": {"type": "number"},
                    "throughput_units_per_second": {"type": "number"},
                    "estimated_route_ms": {"type": "number"},
                },
            },
            "optimization": {
                "type": "object",
                "additionalProperties": false,
                "required": ["priority", "recommended", "message", "note"],
                "properties": {
                    "priority": {
                        "type": "string",
                        "enum": ["required", "recommended", "consider", "none"],
                    },
                    "recommended": {"type": "boolean"},
                    "message": {"type": "string"},
                    "note": {"type": "string"},
                },
            },
            "summary": {"type": "string"},
            "note": {"type": "string"},
        },
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "the pin-escape object schema documents nominal and pad-escape preview fields together"
)]
fn pin_escape_schema() -> Value {
    let object = json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "grid_pitch_um", "grid_width", "grid_height", "connections",
            "reachable_connections", "unreachable_connections",
            "unreachable_sources", "unreachable_targets", "unreachable_both",
            "unreachable_pins", "by_class", "top_components", "examples",
            "unreachable_pin_refs", "pad_escape", "note"
        ],
        "properties": {
            "grid_pitch_um": {"type": "number"},
            "grid_width": {"type": "integer"},
            "grid_height": {"type": "integer"},
            "connections": {"type": "integer"},
            "reachable_connections": {"type": "integer"},
            "unreachable_connections": {"type": "integer"},
            "unreachable_sources": {"type": "integer"},
            "unreachable_targets": {"type": "integer"},
            "unreachable_both": {"type": "integer"},
            "unreachable_pins": {"type": "integer"},
            "unreachable_pin_refs": {
                "type": "array",
                "items": {"type": "string"},
            },
            "pad_escape": {
                "oneOf": [
                    {
                        "type": "object",
                        "additionalProperties": false,
                        "required": [
                            "width_um", "connections", "reachable_connections",
                            "unreachable_connections", "unreachable_pins",
                            "recoverable_connections", "by_class"
                        ],
                        "properties": {
                            "width_um": {"type": "number"},
                            "connections": {"type": "integer"},
                            "reachable_connections": {"type": "integer"},
                            "unreachable_connections": {"type": "integer"},
                            "unreachable_pins": {"type": "integer"},
                            "recoverable_connections": {"type": "integer"},
                            "by_class": {
                                "type": "array",
                                "items": {
                                    "type": "object",
                                    "additionalProperties": false,
                                    "required": ["class", "connections", "reachable", "unreachable"],
                                    "properties": {
                                        "class": {"type": "string"},
                                        "connections": {"type": "integer"},
                                        "reachable": {"type": "integer"},
                                        "unreachable": {"type": "integer"},
                                    },
                                },
                            },
                        },
                    },
                    {"type": "null"},
                ],
            },
            "by_class": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["class", "connections", "reachable", "unreachable"],
                    "properties": {
                        "class": {"type": "string"},
                        "connections": {"type": "integer"},
                        "reachable": {"type": "integer"},
                        "unreachable": {"type": "integer"},
                    },
                },
            },
            "top_components": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["component", "unreachable_endpoints"],
                    "properties": {
                        "component": {"type": "string"},
                        "unreachable_endpoints": {"type": "integer"},
                    },
                },
            },
            "examples": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["net", "class", "from", "to", "reason"],
                    "properties": {
                        "net": {"type": "string"},
                        "class": {"type": "string"},
                        "from": {"type": "string"},
                        "to": {"type": "string"},
                        "reason": {"type": "string"},
                    },
                },
            },
            "note": {"type": "string"},
        },
    });
    json!({"oneOf": [object, {"type": "null"}]})
}

#[expect(
    clippy::too_many_lines,
    reason = "the rurouting-profile/1 schema is a public contract and reads better as one nested object"
)]
fn profile_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "schema_version", "reason_codes", "design", "hard_gate",
            "connectivity", "airwire", "density", "escape", "crossings",
            "risk", "pin_escape", "layout_score"
        ],
        "properties": {
            "schema_version": {"type": "string", "enum": ["rurouting-profile/1"]},
            "reason_codes": reason_code_list_schema(),
            "design": {
                "type": "object",
                "additionalProperties": false,
                "required": [
                    "name", "layers", "signal_layers", "nets", "components",
                    "placements", "physical_pads", "connections", "existing_traces",
                    "existing_vias", "planes", "keepouts", "outline_present",
                    "board_area_mm2"
                ],
                "properties": {
                    "name": {"type": "string"},
                    "layers": {"type": "integer"},
                    "signal_layers": {"type": "integer"},
                    "nets": {"type": "integer"},
                    "components": {"type": "integer"},
                    "placements": {"type": "integer"},
                    "physical_pads": {"type": "integer"},
                    "connections": {"type": "integer"},
                    "existing_traces": {"type": "integer"},
                    "existing_vias": {"type": "integer"},
                    "planes": {"type": "integer"},
                    "keepouts": {"type": "integer"},
                    "outline_present": {"type": "boolean"},
                    "board_area_mm2": {"type": "number"},
                },
            },
            "hard_gate": {
                "type": "object",
                "additionalProperties": false,
                "required": ["ok", "reasons", "checked", "not_checked"],
                "properties": {
                    "ok": {"type": "boolean"},
                    "reasons": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["code", "severity", "message"],
                            "properties": {
                                "code": {"type": "string"},
                                "severity": {"type": "string", "enum": ["info", "warning", "error"]},
                                "message": {"type": "string"},
                            },
                        },
                    },
                    "checked": {"type": "array", "items": {"type": "string"}},
                    "not_checked": {"type": "array", "items": {"type": "string"}},
                },
            },
            "connectivity": {
                "type": "object",
                "additionalProperties": false,
                "required": [
                    "connections", "pin_connections", "plane_connections",
                    "nets_with_connections", "dangling_pins",
                    "nets_with_dangling_pins", "existing_copper_nets",
                    "ignored_classes", "pour_deferred_nets",
                    "fixed_obstacle_nets", "do_not_route_nets",
                    "routing_intent", "note"
                ],
                "properties": {
                    "connections": {"type": "integer"},
                    "pin_connections": {"type": "integer"},
                    "plane_connections": {"type": "integer"},
                    "nets_with_connections": {"type": "integer"},
                    "dangling_pins": {"type": "integer"},
                    "nets_with_dangling_pins": {"type": "array", "items": {"type": "string"}},
                    "existing_copper_nets": {"type": "integer"},
                    "ignored_classes": {"type": "array", "items": {"type": "string"}},
                    "pour_deferred_nets": {"type": "array", "items": {"type": "string"}},
                    "fixed_obstacle_nets": {"type": "array", "items": {"type": "string"}},
                    "do_not_route_nets": {"type": "array", "items": {"type": "string"}},
                    "routing_intent": {"type": "object"},
                    "note": {"type": "string"},
                },
            },
            "airwire": {
                "type": "object",
                "additionalProperties": false,
                "required": [
                    "unit", "connections_measured", "connections_without_airwire",
                    "hpwl_total_mm", "hpwl_p50_mm", "hpwl_p95_mm", "hpwl_max_mm",
                    "mst_total_mm", "by_class", "longest"
                ],
                "properties": {
                    "unit": {"type": "string", "enum": ["mm"]},
                    "connections_measured": {"type": "integer"},
                    "connections_without_airwire": {"type": "integer"},
                    "hpwl_total_mm": {"type": "number"},
                    "hpwl_p50_mm": {"type": "number"},
                    "hpwl_p95_mm": {"type": "number"},
                    "hpwl_max_mm": {"type": "number"},
                    "mst_total_mm": {"type": "number"},
                    "by_class": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["class", "connections", "hpwl_total_mm", "mst_total_mm"],
                            "properties": {
                                "class": {"type": "string"},
                                "connections": {"type": "integer"},
                                "hpwl_total_mm": {"type": "number"},
                                "mst_total_mm": {"type": "number"},
                            },
                        },
                    },
                    "longest": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["net", "from", "to", "hpwl_mm"],
                            "properties": {
                                "net": {"type": "string"},
                                "from": {"type": "string"},
                                "to": {"type": "string"},
                                "hpwl_mm": {"type": "number"},
                            },
                        },
                    },
                },
            },
            "density": {
                "type": "object",
                "additionalProperties": false,
                "required": [
                    "pin_pads", "pins_per_100mm2", "connections_per_100mm2",
                    "peak_pins_in_10mm_window", "peak_window_center_mm",
                    "pins_per_component_max", "min_pin_pitch_mm",
                    "min_pad_to_edge_mm", "largest_components"
                ],
                "properties": {
                    "pin_pads": {"type": "integer"},
                    "pins_per_100mm2": {"type": "number"},
                    "connections_per_100mm2": {"type": "number"},
                    "peak_pins_in_10mm_window": {"type": "integer"},
                    "peak_window_center_mm": {
                        "oneOf": [
                            point_mm_schema(),
                            {"type": "null"},
                        ],
                    },
                    "pins_per_component_max": {"type": "integer"},
                    "min_pin_pitch_mm": {"type": ["number", "null"]},
                    "min_pad_to_edge_mm": {"type": ["number", "null"]},
                    "largest_components": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": [
                                "reference", "pins", "min_pin_pitch_mm",
                                "center_mm", "fine_pitch"
                            ],
                            "properties": {
                                "reference": {"type": "string"},
                                "pins": {"type": "integer"},
                                "min_pin_pitch_mm": {"type": ["number", "null"]},
                                "center_mm": point_mm_schema(),
                                "fine_pitch": {"type": "boolean"},
                            },
                        },
                    },
                },
            },
            "escape": {
                "type": "object",
                "additionalProperties": false,
                "required": [
                    "risk", "fine_pitch_components", "fine_pitch_component_count",
                    "high_risk_component_count"
                ],
                "properties": {
                    "risk": {"type": "string", "enum": ["low", "moderate", "high"]},
                    "fine_pitch_components": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["reference", "pins", "min_pin_pitch_mm", "center_mm", "risk"],
                            "properties": {
                                "reference": {"type": "string"},
                                "pins": {"type": "integer"},
                                "min_pin_pitch_mm": {"type": ["number", "null"]},
                                "center_mm": point_mm_schema(),
                                "risk": {"type": "string", "enum": ["low", "moderate", "high"]},
                            },
                        },
                    },
                    "fine_pitch_component_count": {"type": "integer"},
                    "high_risk_component_count": {"type": "integer"},
                },
            },
            "crossings": {
                "type": "object",
                "additionalProperties": false,
                "required": [
                    "estimated_foreign_crossings", "connections_measured",
                    "crossings_per_connection", "method"
                ],
                "properties": {
                    "estimated_foreign_crossings": {"type": "integer"},
                    "connections_measured": {"type": "integer"},
                    "crossings_per_connection": {"type": "number"},
                    "method": {"type": "string"},
                },
            },
            "risk": {
                "type": "object",
                "additionalProperties": false,
                "required": ["tier", "dimensions", "reason_codes", "issues", "note"],
                "properties": {
                    "tier": {"type": "string", "enum": ["low", "moderate", "high"]},
                    "dimensions": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": [
                            "hard_gate", "fine_pitch_escape", "local_density",
                            "airwire_crossings", "board_scale"
                        ],
                        "properties": {
                            "hard_gate": {"type": "string", "enum": ["ok", "blocked"]},
                            "fine_pitch_escape": {"type": "string", "enum": ["low", "moderate", "high"]},
                            "local_density": {"type": "string", "enum": ["low", "moderate", "high"]},
                            "airwire_crossings": {"type": "string", "enum": ["low", "moderate", "high"]},
                            "board_scale": {"type": "string", "enum": ["low", "moderate", "high"]},
                        },
                    },
                    "reason_codes": reason_code_list_schema(),
                    "issues": profile_issue_list_schema(),
                    "note": {"type": "string"},
                },
            },
            "pin_escape": pin_escape_schema(),
            "layout_score": layout_score_schema(),
        },
    })
}

fn profile_wrote_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["output", "profile", "manifest"],
        "properties": {
            "output": {"type": ["string", "null"]},
            "profile": {"type": ["string", "null"]},
            "manifest": {"type": ["string", "null"]},
        },
    })
}

fn layout_profile_input_schema() -> Value {
    let properties = merge_properties(&[
        design_input_schema(),
        fixed_copper_input_schema(),
        dfm_options_schema(),
        pad_escape_options_schema(),
        json!({
            "ignore_net_classes": {
                "type": "array",
                "items": {"type": "string", "minLength": 1},
                "description": "Net class names skipped when building residual router connections."
            },
            "time_budget_ms": {
                "type": "integer",
                "minimum": 1,
                "description": "Finite route time budget in milliseconds used by the layout completion-probability estimate (default 900000)."
            },
            "output": {
                "type": "string",
                "minLength": 1,
                "description": "Optional output path for the full layout_profile tool result."
            },
            "manifest_output": {
                "type": "string",
                "minLength": 1,
                "description": "Optional output path for the deterministic manifest."
            },
        }),
    ]);
    json!({
        "type": "object",
        "additionalProperties": false,
        "oneOf": [
            {"required": ["design"]},
            {"required": ["design_text"]},
        ],
        "properties": properties,
    })
}

fn layout_feedback_input_schema() -> Value {
    let properties = merge_properties(&[
        design_input_schema(),
        fixed_copper_input_schema(),
        json!({
            "ignore_net_classes": {
                "type": "array",
                "items": {"type": "string", "minLength": 1},
                "description": "Net class names skipped when building residual router connections."
            },
            "time_budget_ms": {
                "type": "integer",
                "minimum": 1,
                "description": "Finite route time budget in milliseconds used by the layout completion-probability estimate (default 900000)."
            },
        }),
    ]);
    json!({
        "type": "object",
        "additionalProperties": false,
        "oneOf": [
            {"required": ["design"]},
            {"required": ["design_text"]},
        ],
        "properties": properties,
    })
}

fn layout_profile_output_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "schema_version", "tool", "reason_codes", "input", "manifest",
            "profile", "wrote"
        ],
        "properties": {
            "schema_version": {"type": "string", "enum": ["rurouting-agent/1"]},
            "tool": {"type": "string", "enum": ["layout_profile"]},
            "reason_codes": reason_code_list_schema(),
            "input": input_identity_schema(),
            "manifest": manifest_schema(),
            "profile": profile_schema(),
            "wrote": profile_wrote_schema(),
        },
    })
}

fn review_input_schema() -> Value {
    let properties = merge_properties(&[
        design_input_schema(),
        fixed_copper_input_schema(),
        dfm_options_schema(),
        pad_escape_options_schema(),
        json!({
            "ignore_net_classes": {
                "type": "array",
                "items": {"type": "string", "minLength": 1},
                "description": "Net class names skipped when building residual router connections."
            },
            "time_budget_ms": {
                "type": "integer",
                "minimum": 1,
                "description": "Requested route wall-clock budget in milliseconds; review recommends a larger budget when risk warrants it."
            },
            "max_threads": {
                "type": "integer",
                "minimum": 0,
                "description": "Requested route worker threads; 0 requests all available."
            },
            "memory_budget_mb": {
                "type": "integer",
                "minimum": 1,
                "description": "Requested route soft memory budget in MiB."
            },
            "include_drc": {
                "type": "boolean",
                "description": "Run read-only DRC and include drc_summary (default true; ignored when drc_result is supplied)."
            },
            "copper_to_edge_um": {
                "type": "number",
                "minimum": 0,
                "description": "Copper-to-board-edge clearance in micrometres for the DRC summary (default 250 or supplemental KiCad project value)."
            },
            "route_result": {
                "type": "object",
                "description": "Optional route tool result or summary to assess in route_summary."
            },
            "drc_result": {
                "type": "object",
                "description": "Optional drc tool result or summary to assess instead of running DRC."
            },
            "output": {
                "type": "string",
                "minLength": 1,
                "description": "Optional output path for the full review tool result."
            },
            "profile_output": {
                "type": "string",
                "minLength": 1,
                "description": "Optional output path for the plain rurouting-profile/1 BoardProfile JSON."
            },
            "manifest_output": {
                "type": "string",
                "minLength": 1,
                "description": "Optional output path for the deterministic manifest."
            },
        }),
    ]);
    json!({
        "type": "object",
        "additionalProperties": false,
        "oneOf": [
            {"required": ["design"]},
            {"required": ["design_text"]},
        ],
        "properties": properties,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "the review output schema is a public contract and reads better as one nested object"
)]
fn review_output_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "schema_version", "tool", "reason_codes", "input", "manifest",
            "decision", "summary", "profile", "route_plan", "issues",
            "next_actions", "drc_summary", "route_summary", "wrote"
        ],
        "properties": {
            "schema_version": {"type": "string", "enum": ["rurouting-agent/1"]},
            "tool": {"type": "string", "enum": ["review"]},
            "reason_codes": reason_code_list_schema(),
            "input": input_identity_schema(),
            "manifest": manifest_schema(),
            "decision": {
                "type": "string",
                "enum": ["route_now", "route_with_tuning", "inspect_input", "fix_layout"],
            },
            "summary": {"type": "string"},
            "profile": profile_schema(),
            "route_plan": {
                "type": "object",
                "additionalProperties": false,
                "required": ["route", "recommended_options", "budget", "stages", "rationale", "avoid"],
                "properties": {
                    "route": {"type": "boolean"},
                    "recommended_options": {"type": "object"},
                    "budget": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": [
                            "recommended_time_budget_ms", "requested_time_budget_ms",
                            "max_threads", "memory_budget_mb"
                        ],
                        "properties": {
                            "recommended_time_budget_ms": {"type": "integer"},
                            "requested_time_budget_ms": {"type": ["integer", "null"]},
                            "max_threads": {"type": ["integer", "null"]},
                            "memory_budget_mb": {"type": ["integer", "null"]},
                        },
                    },
                    "stages": {"type": "array", "items": {"type": "string"}},
                    "rationale": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["code", "message"],
                            "properties": {
                                "code": {"type": "string"},
                                "message": {"type": "string"},
                            },
                        },
                    },
                    "avoid": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["code", "message"],
                            "properties": {
                                "code": {"type": "string"},
                                "message": {"type": "string"},
                            },
                        },
                    },
                },
            },
            "issues": profile_issue_list_schema(),
            "next_actions": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["code", "tool", "message", "reuse_input", "arguments"],
                    "properties": {
                        "code": {"type": "string"},
                        "tool": {"type": "string"},
                        "message": {"type": "string"},
                        "reuse_input": {"type": "boolean"},
                        "arguments": {"type": "object"},
                    },
                },
            },
            "drc_summary": {
                "oneOf": [
                    {
                        "type": "object",
                        "additionalProperties": false,
                        "required": [
                            "included", "source", "clean", "violations",
                            "fixed_input_violations", "ignored_class_violations",
                            "via_dfm_checked"
                        ],
                        "properties": {
                            "included": {"type": "boolean"},
                            "source": {"type": "string", "enum": ["computed", "provided"]},
                            "clean": {"type": "boolean"},
                            "violations": {"type": "integer"},
                            "fixed_input_violations": {"type": "integer"},
                            "ignored_class_violations": {"type": "integer"},
                            "new_copper_violations": {"type": ["integer", "null"]},
                            "fixed_input_clearance_violations": {"type": ["integer", "null"]},
                            "same_footprint_violations": {"type": ["integer", "null"]},
                            "placement_fixable_violations": {"type": ["integer", "null"]},
                            "via_dfm_checked": {"type": ["boolean", "null"]},
                        },
                    },
                    {"type": "null"},
                ],
            },
            "route_summary": {
                "oneOf": [
                    {
                        "type": "object",
                        "additionalProperties": false,
                        "required": [
                            "status", "success", "connections", "routed", "unrouted",
                            "drc_violations", "fixed_input_violations", "stop_reason",
                            "assessment"
                        ],
                        "properties": {
                            "status": {"type": ["string", "null"]},
                            "success": {"type": ["boolean", "null"]},
                            "connections": {"type": ["integer", "null"]},
                            "routed": {"type": ["integer", "null"]},
                            "unrouted": {"type": ["integer", "null"]},
                            "drc_violations": {"type": ["integer", "null"]},
                            "fixed_input_violations": {"type": ["integer", "null"]},
                            "new_copper_violations": {"type": ["integer", "null"]},
                            "fixed_input_clearance_violations": {"type": ["integer", "null"]},
                            "new_copper_clean": {"type": ["boolean", "null"]},
                            "unreachable_connections": {"type": ["integer", "null"]},
                            "stop_reason": {"type": ["string", "null"]},
                            "assessment": {
                                "type": "string",
                                "enum": ["clean", "incomplete", "drc_failed", "failed"],
                            },
                        },
                    },
                    {"type": "null"},
                ],
            },
            "wrote": profile_wrote_schema(),
        },
    })
}

fn call_tool(params: &Value, context: &RequestContext) -> Result<Value, RpcError> {
    let object = params
        .as_object()
        .ok_or_else(|| RpcError::invalid_params("tools/call params must be an object"))?;
    reject_unknown_keys(object, &["name", "arguments", "_meta"], "tools/call")?;
    if let Some(meta) = object.get("_meta")
        && !meta.is_object()
    {
        return Err(RpcError::invalid_params(
            "tools/call '_meta' must be an object",
        ));
    }
    let progress_token = object
        .get("_meta")
        .and_then(Value::as_object)
        .and_then(|meta| meta.get("progressToken"));
    if let Some(token) = progress_token
        && !token.is_string()
        && !token.is_number()
    {
        return Err(RpcError::invalid_params(
            "tools/call _meta.progressToken must be a string or number",
        ));
    }
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| RpcError::invalid_params("tools/call requires a non-empty tool name"))?;
    let no_arguments = json!({});
    let arguments = match object.get("arguments") {
        None | Some(Value::Null) => &no_arguments,
        Some(value) => value,
    };
    let Some(input_schema) = tool_input_schema(name) else {
        return Err(RpcError::invalid_params(format!("Unknown tool: {name}")));
    };
    validate_schema(&input_schema, arguments, "arguments")
        .map_err(|message| RpcError::invalid_params(format!("Invalid arguments: {message}")))?;
    let progress = if let (Some(token), Some(notifications)) =
        (progress_token, context.notifications.as_ref())
    {
        let token = token.clone();
        let sequence = Arc::new(AtomicU64::new(0));
        let notifications = Arc::clone(notifications);
        Some(Arc::new(move |progress: RouteProgress| {
            let number = sequence.fetch_add(1, Ordering::Relaxed).saturating_add(1);
            let message = progress_message(&progress);
            notifications(json!({
                "jsonrpc": "2.0",
                "method": "notifications/progress",
                "params": {
                    "progressToken": token,
                    "progress": number,
                    "message": message,
                },
            }));
        }) as RouteProgressSink)
    } else {
        None
    };
    let tool_context = ToolContext {
        server: Arc::clone(&context.server),
        cancel: Arc::clone(&context.cancel),
        stop: None,
        progress,
        started: None,
        job_id: None,
        job: None,
    };
    let result = match name {
        "route" => run_route_tool(arguments, &tool_context),
        "drc" => run_drc_tool(arguments),
        "inspect" => run_inspect_tool(arguments),
        "layout_profile" => run_layout_profile_tool(arguments),
        "review" => run_review_tool(arguments),
        "job_submit" => run_job_submit_tool(arguments, &context.server),
        "job_status" => run_job_status_tool(arguments, &context.server),
        "job_stop" => run_job_stop_tool(arguments, &context.server),
        "job_cancel" => run_job_cancel_tool(arguments, &context.server),
        "job_artifacts" => run_job_artifacts_tool(arguments, &context.server),
        "job_artifact" => run_job_artifact_tool(arguments, &context.server),
        _ => return Err(RpcError::invalid_params(format!("Unknown tool: {name}"))),
    };
    Ok(tool_result(result))
}

fn tool_result(result: Result<Value, String>) -> Value {
    match result {
        Ok(value) => {
            let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| String::from("{}"));
            json!({
                "content": [{"type": "text", "text": text}],
                "structuredContent": value,
                "isError": false,
            })
        }
        Err(error) => json!({
            "content": [{"type": "text", "text": error}],
            "isError": true,
        }),
    }
}

fn validate_schema(schema: &Value, value: &Value, path: &str) -> Result<(), String> {
    if let Some(expected) = schema.get("type") {
        let matches = match expected {
            Value::String(kind) => schema_type_matches(kind, value),
            Value::Array(kinds) => kinds
                .iter()
                .filter_map(Value::as_str)
                .any(|kind| schema_type_matches(kind, value)),
            _ => true,
        };
        if !matches {
            return Err(format!("{path} must be {}", describe_types(expected)));
        }
    }
    if let Some(options) = schema.get("oneOf").and_then(Value::as_array) {
        let matches = options
            .iter()
            .filter(|option| validate_schema(option, value, path).is_ok())
            .count();
        if matches != 1 {
            let forms: Vec<String> = options
                .iter()
                .filter_map(|option| {
                    option
                        .get("required")
                        .and_then(Value::as_array)
                        .map(|required| {
                            required
                                .iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join("+")
                        })
                })
                .collect();
            return Err(format!(
                "{path} must match exactly one of: {}",
                forms.join(" or ")
            ));
        }
    }
    if let Some(values) = schema.get("enum").and_then(Value::as_array)
        && !values.iter().any(|candidate| candidate == value)
    {
        return Err(format!("{path} must be one of {values:?}"));
    }
    if let Some(minimum) = schema.get("minimum").and_then(Value::as_f64)
        && let Some(number) = value.as_f64()
        && number < minimum
    {
        return Err(format!("{path} must be at least {minimum}"));
    }
    if let Some(minimum) = schema.get("exclusiveMinimum").and_then(Value::as_f64)
        && let Some(number) = value.as_f64()
        && number <= minimum
    {
        return Err(format!("{path} must be greater than {minimum}"));
    }
    if let Some(min_len) = schema.get("minLength").and_then(Value::as_u64)
        && let Some(text) = value.as_str()
        && usize::try_from(min_len).is_ok_and(|min_len| text.chars().count() < min_len)
    {
        return Err(format!("{path} must have at least {min_len} character(s)"));
    }
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        let Some(object) = value.as_object() else {
            return Err(format!("{path} must be an object"));
        };
        for key in required.iter().filter_map(Value::as_str) {
            if !object.contains_key(key) {
                return Err(format!("{path}.{key} is required"));
            }
        }
    }
    if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
        let Some(object) = value.as_object() else {
            return Err(format!("{path} must be an object"));
        };
        let deny_extra = schema.get("additionalProperties").and_then(Value::as_bool) == Some(false);
        for (key, item) in object {
            if let Some(property_schema) = properties.get(key) {
                validate_schema(property_schema, item, &format!("{path}.{key}"))?;
            } else if deny_extra {
                return Err(format!("{path}.{key} is not allowed"));
            }
        }
    } else if schema.get("additionalProperties").and_then(Value::as_bool) == Some(false)
        && let Some(object) = value.as_object()
        && !object.is_empty()
    {
        return Err(format!("{path} does not allow properties"));
    }
    if let Some(item_schema) = schema.get("items")
        && let Some(array) = value.as_array()
    {
        for (index, item) in array.iter().enumerate() {
            validate_schema(item_schema, item, &format!("{path}[{index}]"))?;
        }
    }
    Ok(())
}

fn schema_type_matches(kind: &str, value: &Value) -> bool {
    match kind {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "number" => value.is_number(),
        "integer" => value.is_i64() || value.is_u64(),
        _ => true,
    }
}

fn describe_types(expected: &Value) -> String {
    match expected {
        Value::String(kind) => kind.clone(),
        Value::Array(kinds) => kinds
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" or "),
        _ => String::from("valid"),
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "flat option parsing mirrors the public route schema"
)]
fn config_from_args(args: &Value) -> Result<RouteConfig, String> {
    let mut config = RouteConfig::default();
    if let Some(value) = arg_verify_ses_mode(args, "verify_ses")? {
        config.verify_ses = value;
    }
    if let Some(value) = arg_u32(args, "max_passes")? {
        config.max_passes = value;
    }
    if let Some(value) = arg_u32(args, "max_ripups")? {
        config.max_ripups = value;
    }
    if let Some(value) = arg_u32(args, "pass_no_progress_limit")? {
        config.pass_no_progress_limit = value;
    }
    if let Some(value) = arg_u32(args, "pass_no_ripup_limit")? {
        config.pass_no_ripup_limit = value;
    }
    if let Some(value) = arg_u32(args, "pass_no_improvement_limit")? {
        config.pass_no_improvement_limit = value;
    }
    if let Some(value) = arg_bool(args, "cycle_detection")? {
        config.cycle_detection = value;
    }
    if let Some(value) = arg_bool(args, "oscillation_detection")? {
        config.oscillation_detection = value;
    }
    if let Some(value) = arg_u32(args, "oscillation_round_limit")? {
        config.oscillation_round_limit = value;
    }
    if let Some(value) = arg_bool(args, "window_repair_alternates")? {
        config.window_repair_alternates = value;
    }
    if let Some(value) = arg_bool(args, "keep_best_pass")? {
        config.keep_best_pass = value;
    }
    if let Some(value) = arg_f64(args, "grid_pitch_um")? {
        config.grid_pitch_um = Some(value);
    }
    if let Some(value) = arg_u32(args, "max_grid_cells_per_layer")? {
        config.max_grid_cells_per_layer =
            usize::try_from(value).map_err(|_| "max_grid_cells_per_layer too large")?;
    }
    if let Some(value) = arg_u32(args, "max_grid_refinements")? {
        config.max_grid_refinements = value;
    }
    if let Some(value) = arg_f64(args, "pad_escape_width_um")? {
        config.pad_escape_width_um = Some(value);
    }
    if let Some(value) = arg_f64(args, "adaptive_grid_pitch_divisor")? {
        config.adaptive_grid_pitch_divisor = value;
    }
    if let Some(value) = arg_f64(args, "adaptive_grid_pitch_min_um")? {
        config.adaptive_grid_pitch_min_um = value;
    }
    if let Some(value) = arg_f64(args, "adaptive_grid_pitch_max_um")? {
        config.adaptive_grid_pitch_max_um = value;
    }
    if let Some(value) = arg_u32(args, "grid_refinement_factor")? {
        config.grid_refinement_factor = value;
    }
    if let Some(value) = arg_bool(args, "sequential_retry_enabled")? {
        config.sequential_retry_enabled = value;
    }
    if let Some(value) = arg_u32(args, "refinement_threads")? {
        config.refinement_threads =
            usize::try_from(value).map_err(|_| "refinement_threads too large")?;
    }
    if let Some(value) = arg_u32(args, "via_cost")? {
        config.via_cost = value;
    }
    if let Some(value) = arg_u32(args, "foreign_net_penalty")? {
        config.foreign_net_penalty = value;
    }
    if let Some(value) = arg_u32(args, "history_step")? {
        config.history_step = value;
    }
    if let Some(value) = arg_u32(args, "history_band_pitches")? {
        config.history_band_pitches = value;
    }
    if let Some(value) = arg_bool(args, "present_congestion")? {
        config.present_congestion = value;
    }
    if let Some(value) = arg_u32(args, "present_congestion_weight")? {
        config.present_congestion_weight = value;
    }
    if let Some(value) = arg_u32(args, "present_congestion_history_step")? {
        config.present_congestion_history_step = value;
    }
    if let Some(value) = arg_u32(args, "reachability_budget_cells")? {
        config.reachability_budget_cells =
            usize::try_from(value).map_err(|_| "reachability_budget_cells too large")?;
    }
    if let Some(value) = arg_f64(args, "copper_to_edge_um")? {
        config.copper_to_edge_um = value;
    }
    if let Some(value) = arg_bool(args, "plane_as_obstacle")? {
        config.plane_as_obstacle = value;
    }
    if let Some(value) = arg_bool(args, "optimizer_enabled")? {
        config.optimizer = value;
    }
    if let Some(value) = arg_u32(args, "optimizer_passes")? {
        config.optimizer_passes = value;
    }
    if let Some(value) = arg_f64(args, "optimizer_improvement_threshold")? {
        config.optimizer_improvement_threshold = value;
    }
    if let Some(value) = arg_u32(args, "optimizer_via_penalty_pitches")? {
        config.optimizer_via_penalty_pitches = value;
    }
    if let Some(value) = arg_f64(args, "optimizer_detour_threshold_percent")? {
        config.optimizer_detour_threshold_percent = value;
    }
    if let Some(value) = arg_bool(args, "optimizer_no_via_retry")? {
        config.optimizer_no_via_retry = value;
    }
    if let Some(value) = arg_u32(args, "max_threads")? {
        config.max_threads = usize::try_from(value).map_err(|_| "max_threads too large")?;
    }
    if let Some(value) = arg_bool(args, "fanout_enabled")? {
        config.fanout = value;
    }
    if let Some(value) = arg_u32(args, "fanout_min_pins")? {
        config.fanout_min_pins = usize::try_from(value).map_err(|_| "fanout_min_pins too large")?;
    }
    if let Some(value) = arg_u32(args, "fanout_min_distance_cells")? {
        config.fanout_min_distance_cells = value;
    }
    if let Some(value) = arg_u32(args, "fanout_max_distance_cells")? {
        config.fanout_max_distance_cells = value;
    }
    if let Some(value) = arg_str(args, "bga_escape") {
        if crate::bga::BgaEscapeMode::parse(value).is_none() {
            return Err("bga_escape must be auto, on or off".to_string());
        }
        config.bga_escape = value.to_string();
    }
    if let Some(value) = arg_u32(args, "bga_escape_min_pads")? {
        config.bga_escape_min_pads =
            usize::try_from(value).map_err(|_| "bga_escape_min_pads too large")?;
    }
    if let Some(value) = args.get("diff_pairs").filter(|value| !value.is_null()) {
        config.diff_pairs = if value.is_object() {
            crate::diff_pair::DiffPairs::parse_value(value, "diff_pairs argument")?
        } else if let Some(text) = value.as_str() {
            crate::diff_pair::DiffPairs::parse_str(text, "diff_pairs argument")?
        } else {
            return Err("'diff_pairs' must be an object or a JSON string".to_string());
        };
    }
    if let Some(path) = arg_str(args, "diff_pairs_file").filter(|path| !path.is_empty()) {
        if config.diff_pairs.is_declared() {
            return Err("diff_pairs and diff_pairs_file are mutually exclusive".to_string());
        }
        let text = fs::read_to_string(path)
            .map_err(|error| format!("cannot read diff_pairs_file {path}: {error}"))?;
        config.diff_pairs =
            crate::diff_pair::DiffPairs::parse_str(&text, &format!("diff_pairs_file {path}"))?;
    }
    if let Some(value) = arg_str(args, "diff_pair_routing") {
        if crate::diff_pair::DiffPairMode::parse(value).is_none() {
            return Err("diff_pair_routing must be auto, on or off".to_string());
        }
        config.diff_pair_routing = value.to_string();
    }
    if let Some(value) = arg_str(args, "diff_pair_meander") {
        if crate::diff_pair::DiffPairMode::parse(value).is_none() {
            return Err("diff_pair_meander must be auto, on or off".to_string());
        }
        config.diff_pair_meander = value.to_string();
    }
    if let Some(value) = arg_bool(args, "teardrops_enabled")? {
        config.teardrops = value;
    }
    if let Some(value) = arg_f64(args, "teardrop_width_ratio")? {
        config.teardrop_width_ratio = value;
    }
    if let Some(value) = arg_f64(args, "teardrop_length_ratio")? {
        config.teardrop_length_ratio = value;
    }
    if let Some(value) = arg_f64(args, "teardrop_min_length_um")? {
        config.teardrop_min_length_um = value;
    }
    if let Some(value) = arg_f64(args, "teardrop_max_length_um")? {
        config.teardrop_max_length_um = value;
    }
    if let Some(value) = arg_f64(args, "teardrop_min_width_um")? {
        config.teardrop_min_width_um = value;
    }
    if let Some(value) = arg_f64(args, "teardrop_max_width_um")? {
        config.teardrop_max_width_um = value;
    }
    if let Some(value) = arg_u32(args, "negotiation_rounds")? {
        config.negotiation_rounds = value;
    }
    if let Some(value) = arg_u32(args, "stagnation_round_limit")? {
        config.stagnation_round_limit = value;
    }
    if let Some(value) = args.get("max_steps")
        && !value.is_null()
    {
        config.max_steps = value
            .as_u64()
            .ok_or_else(|| "'max_steps' must be a non-negative integer".to_string())?;
    }
    if let Some(value) = arg_string_list(args, "priority_net_classes")? {
        config.priority_net_classes = value;
    }
    if let Some(value) = arg_bool(args, "gpu_enabled")? {
        config.gpu = value;
    }
    if let Some(value) = arg_str(args, "gpu_adapter") {
        config.gpu_adapter = value.to_string();
    }
    if let Some(value) = arg_str(args, "gpu_backend") {
        config.gpu_backend = value.to_string();
    }
    if let Some(value) = arg_u32(args, "gpu_max_elements")? {
        config.gpu_max_elements = value;
    }
    if let Some(value) = arg_u32(args, "gpu_max_tiles")? {
        config.gpu_max_tiles = usize::try_from(value).map_err(|_| "gpu_max_tiles too large")?;
    }
    if let Some(value) = arg_str(args, "gpu_policy") {
        config.gpu_policy = value.to_string();
    }
    if let Some(value) = arg_u32(args, "gpu_min_builds")? {
        config.gpu_min_builds = value;
    }
    if let Some(value) = arg_u32(args, "gpu_auto_min_elements")? {
        config.gpu_auto_min_elements = value;
    }
    if let Some(value) = arg_u32(args, "gpu_auto_max_elements")? {
        config.gpu_auto_max_elements = value;
    }
    let (gpu_search_enabled, gpu_search_policy) = crate::gpu_search::resolve_policy(
        arg_bool(args, "gpu_search_enabled")?,
        arg_str(args, "gpu_search_policy"),
    )?;
    config.gpu_search_enabled = gpu_search_enabled;
    config.gpu_search_policy = gpu_search_policy.as_str().to_string();
    if let Some(value) = arg_u64(args, "gpu_search_min_nodes")? {
        config.gpu_search_min_nodes = value;
    }
    if let Some(value) = arg_str(args, "gpu_search_mode") {
        config.gpu_search_mode = value.to_string();
    }
    if let Some(value) = arg_bool(args, "octilinear_style_enabled")? {
        config.octilinear_style = value;
    }
    if let Some(value) = arg_bool(args, "copper_attach")? {
        config.copper_attach = value;
    }
    if let Some(value) = arg_u32(args, "octilinear_max_iterations")? {
        config.octilinear_max_iterations = value;
    }
    if let Some(value) = arg_str(args, "angle_restriction") {
        config.angle_restriction = value.to_string();
    }
    if let Some(value) = arg_bool(args, "gcell_enabled")? {
        config.gcell_enabled = value;
    }
    if let Some(value) = arg_f64(args, "gcell_pitch_um")? {
        config.gcell_pitch_um = Some(value);
    }
    if let Some(value) = arg_u32(args, "gcell_target_cells")? {
        config.gcell_target_cells =
            usize::try_from(value).map_err(|_| "gcell_target_cells too large")?;
    }
    if let Some(value) = arg_u32(args, "gcell_max_cells")? {
        config.gcell_max_cells = usize::try_from(value).map_err(|_| "gcell_max_cells too large")?;
    }
    if let Some(value) = arg_u32(args, "gcell_max_iterations")? {
        config.gcell_max_iterations = value;
    }
    if let Some(value) = arg_u32(args, "gcell_present_weight")? {
        config.gcell_present_weight = value;
    }
    if let Some(value) = arg_u32(args, "gcell_history_weight")? {
        config.gcell_history_weight = value;
    }
    if let Some(value) = arg_u32(args, "gcell_via_cost")? {
        config.gcell_via_cost = value;
    }
    if let Some(value) = arg_u32(args, "gcell_bend_cost")? {
        config.gcell_bend_cost = value;
    }
    if let Some(value) = arg_u32(args, "gcell_corridor_dilation")? {
        config.gcell_corridor_dilation = value;
    }
    if let Some(value) = arg_f64(args, "gcell_off_penalty_factor")? {
        config.gcell_off_penalty_factor = value;
    }
    if let Some(value) = arg_u32(args, "gcell_capacity_scale_permille")? {
        config.gcell_capacity_scale_permille = value;
    }
    if let Some(value) = arg_u64(args, "gcell_max_expansions")? {
        config.gcell_max_expansions = value;
    }
    if let Some(value) = arg_u64(args, "gcell_max_expansions_per_connection")? {
        config.gcell_max_expansions_per_connection = value;
    }
    if let Some(value) = arg_bool(args, "gcell_repair_guidance")? {
        config.gcell_repair_guidance = value;
    }
    if let Some(value) = arg_u32(args, "gcell_min_corridor_cells")? {
        config.gcell_min_corridor_cells = value;
    }
    if let Some(value) = arg_bool(args, "gcell_layer_agnostic")? {
        config.gcell_layer_agnostic = value;
    }
    if let Some(value) = arg_bool(args, "gcell_guide_bus_links")? {
        config.gcell_guide_bus_links = value;
    }
    if let Some(value) = arg_u32(args, "gcell_max_guided_rounds")? {
        config.gcell_max_guided_rounds = value;
    }
    if let Some(value) = arg_bool(args, "gcell_gate_wide_bus")? {
        config.gcell_gate_wide_bus = value;
    }
    if let Some(value) = arg_u64(args, "gcell_min_connections")? {
        config.gcell_min_connections = value;
    }
    if let Some(value) = arg_u64(args, "gcell_min_grid_cells")? {
        config.gcell_min_grid_cells = value;
    }
    if let Some(value) = arg_u32(args, "gcell_max_plan_iterations")? {
        config.gcell_max_plan_iterations = value;
    }
    apply_dfm_args(args, &mut config)?;
    config.fixed_copper_nets = fixed_copper_map_from_args(args)?;
    if let Some(value) = arg_bool(args, "checkpoint_on_best")? {
        config.checkpoint_on_best = value;
    }
    if let Some(value) = arg_u64(args, "checkpoint_interval_ms")? {
        config.checkpoint_interval_ms = value;
    }
    if let Some(value) = arg_bool(args, "checkpoint_drc")? {
        config.checkpoint_drc = value;
    }
    if let Some(value) = arg_str(args, "checkpoint_output") {
        config.checkpoint_output = Some(value.to_string());
    }
    if let Some(value) = arg_str(args, "checkpoint_drc_output") {
        config.checkpoint_drc_output = Some(value.to_string());
    }
    if let Some(value) = arg_string_list(args, "ignore_net_classes")? {
        config.ignore_net_classes = value;
    }
    if let Some(value) = arg_bool(args, "placement_enabled")? {
        config.placement.enabled = value;
    }
    if let Some(value) = arg_string_list(args, "placement_fixed_components")? {
        config.placement.fixed_components = value;
    }
    if let Some(value) = arg_string_list(args, "placement_movable_components")? {
        config.placement.movable_components = value;
    }
    if let Some(value) = arg_u32(args, "placement_max_movable_pins")? {
        config.placement.max_movable_pins =
            usize::try_from(value).map_err(|_| "placement_max_movable_pins too large")?;
    }
    if let Some(value) = arg_f64(args, "placement_radius_um")? {
        config.placement.radius_um = value;
    }
    if let Some(value) = arg_f64(args, "placement_step_um")? {
        config.placement.step_um = value;
    }
    if let Some(value) = arg_f64_list(args, "placement_rotations")? {
        config.placement.rotations_deg = value;
    }
    if let Some(value) = arg_u32(args, "placement_max_candidates")? {
        config.placement.max_candidates =
            usize::try_from(value).map_err(|_| "placement_max_candidates too large")?;
    }
    if let Some(value) = arg_u32(args, "placement_max_rounds")? {
        config.placement.max_rounds = value;
    }
    if let Some(value) = arg_str(args, "placement_evaluation") {
        config.placement.evaluation = PlacementEvaluation::parse(value)?;
    }
    if let Some(value) = arg_u64(args, "placement_time_budget_ms")? {
        config.placement.time_budget_ms = value;
    }
    match args.get("portfolio_enabled") {
        None | Some(Value::Null) => {}
        Some(Value::Bool(value)) => {
            config.portfolio_enabled = *value;
            if !*value {
                config.portfolio_auto = false;
            }
        }
        Some(Value::String(value)) if value.eq_ignore_ascii_case("auto") => {
            config.portfolio_enabled = true;
            config.portfolio_auto = true;
        }
        Some(_) => {
            return Err("'portfolio_enabled' must be a boolean or \"auto\"".to_string());
        }
    }
    if let Some(value) = arg_bool(args, "portfolio_auto")? {
        if value && !config.portfolio_enabled {
            return Err("'portfolio_auto' requires portfolio racing to be enabled".to_string());
        }
        config.portfolio_auto = value;
    }
    if let Some(value) = arg_string_list(args, "portfolio_variants")? {
        config.portfolio_variants = value;
    }
    if let Some(value) = arg_u32(args, "portfolio_max_variants")? {
        config.portfolio_max_variants =
            usize::try_from(value).map_err(|_| "portfolio_max_variants too large")?;
    }
    config.validate()?;
    Ok(config)
}

fn prepare_route_args(args: &Value) -> Result<Value, String> {
    let Some(job_config) = args.get("job_config") else {
        return Ok(args.clone());
    };
    let object = args
        .as_object()
        .ok_or_else(|| "route arguments must be an object".to_string())?;
    if let Some(other) = object.keys().find(|key| key.as_str() != "job_config") {
        return Err(format!(
            "job_config cannot be combined with inline route argument '{other}'"
        ));
    }
    let path = job_config
        .as_str()
        .filter(|path| !path.is_empty())
        .ok_or_else(|| "'job_config' must be a non-empty string".to_string())?;
    load_job_config(path)
}

fn load_job_config(path: &str) -> Result<Value, String> {
    let file =
        fs::File::open(path).map_err(|error| format!("cannot open job config {path}: {error}"))?;
    let mut bytes = Vec::new();
    file.take(MAX_JOB_CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read job config {path}: {error}"))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_JOB_CONFIG_BYTES {
        return Err(format!(
            "job config {path} exceeds the {MAX_JOB_CONFIG_BYTES}-byte limit"
        ));
    }
    let text = String::from_utf8(bytes)
        .map_err(|error| format!("job config {path} is not UTF-8: {error}"))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|error| format!("job config {path} is not valid JSON: {error}"))?;
    validate_schema(&job_file_schema(), &value, "job_config")?;
    let Value::Object(object) = &value else {
        return Err("job config must be a JSON object".to_string());
    };
    let base_dir = Path::new(path).parent().unwrap_or_else(|| Path::new(""));
    let mut arguments = Map::new();
    for (key, value) in object {
        if key == "schema" {
            continue;
        }
        if key == "design" {
            let design = value
                .as_str()
                .ok_or_else(|| "job config 'design' must be a string".to_string())?;
            let resolved = resolve_joined_path(base_dir, design)?;
            arguments.insert(key.clone(), json!(resolved));
        } else if matches!(
            key.as_str(),
            "output"
                | "drc_output"
                | "checkpoint_output"
                | "checkpoint_drc_output"
                | "placement_report_output"
                | "adjusted_dsn_output"
                | "adjusted_pcb_output"
                | "fixed_copper_map"
                | "diff_pairs_file"
                | "ses_verification_output"
                | "manifest_output"
        ) {
            let path_value = value
                .as_str()
                .ok_or_else(|| format!("job config '{key}' must be a string"))?;
            arguments.insert(
                key.clone(),
                json!(resolve_relative_path(base_dir, path_value)),
            );
        } else {
            arguments.insert(key.clone(), value.clone());
        }
    }
    Ok(Value::Object(arguments))
}

fn resolve_relative_path(base_dir: &Path, value: &str) -> String {
    let path = Path::new(value);
    if path.is_absolute() || base_dir.as_os_str().is_empty() {
        value.to_string()
    } else {
        base_dir.join(path).to_string_lossy().into_owned()
    }
}

fn resolve_joined_path(base_dir: &Path, value: &str) -> Result<String, String> {
    let parts: Vec<String> = value
        .split('+')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(|part| resolve_relative_path(base_dir, part))
        .collect();
    if parts.is_empty() {
        return Err("job config 'design' must contain at least one path".to_string());
    }
    Ok(parts.join("+"))
}

fn job_file_schema() -> Value {
    let job_fields = json!({
        "schema": {
            "type": "string",
            "enum": [JOB_SCHEMA],
            "description": "Job configuration schema identifier."
        },
        "design": {
            "type": "string",
            "minLength": 1,
            "description": "Input DSN or KiCad JSON path relative to the job file; '+' joins supplemental files."
        },
        "output": {
            "type": "string",
            "minLength": 1,
            "description": "Optional SES output path relative to the job file."
        },
        "drc_output": {
            "type": "string",
            "minLength": 1,
            "description": "Optional DRC report path relative to the job file."
        },
        "include_session": {
            "type": "boolean",
            "description": "Include generated SES text in the result."
        },
        "manifest_output": {
            "type": "string",
            "minLength": 1,
            "description": "Optional manifest output path relative to the job file."
        },
        "routing_intent": {
            "type": "object",
            "description": "Optional inline easyeda-routing-intent/1 object. Declared nets are excluded from routing targets and unrouted/failed connections while their copper remains an obstacle in real DRC; it cannot be combined with a routing-intent.json file."
        },
    });
    let properties = merge_properties(&[
        job_fields,
        fixed_copper_input_schema(),
        placement_output_options_schema(),
        ses_verification_options_schema(),
        routing_options_schema(),
        placement_options_schema(),
        class_options_schema(),
    ]);
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["schema", "design"],
        "properties": properties,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "requested options echo the complete public route policy surface"
)]
fn requested_options_json(
    config: &RouteConfig,
    time_budget_ms: Option<u64>,
    memory_budget_mb: Option<usize>,
) -> Value {
    json!({
        "max_passes": config.max_passes,
        "max_ripups": config.max_ripups,
        "pass_no_progress_limit": config.pass_no_progress_limit,
        "pass_no_ripup_limit": config.pass_no_ripup_limit,
        "pass_no_improvement_limit": config.pass_no_improvement_limit,
        "cycle_detection": config.cycle_detection,
        "oscillation_detection": config.oscillation_detection,
        "oscillation_round_limit": config.oscillation_round_limit,
        "keep_best_pass": config.keep_best_pass,
        "verify_ses": config.verify_ses.as_str(),
        "grid_pitch_um": config.grid_pitch_um,
        "max_grid_cells_per_layer": config.max_grid_cells_per_layer,
        "max_grid_refinements": config.max_grid_refinements,
        "pad_escape_width_um": config.pad_escape_width_um,
        "adaptive_grid_pitch_divisor": config.adaptive_grid_pitch_divisor,
        "adaptive_grid_pitch_min_um": config.adaptive_grid_pitch_min_um,
        "adaptive_grid_pitch_max_um": config.adaptive_grid_pitch_max_um,
        "grid_refinement_factor": config.grid_refinement_factor,
        "sequential_retry_enabled": config.sequential_retry_enabled,
        "refinement_threads": config.refinement_threads,
        "via_cost": config.via_cost,
        "foreign_net_penalty": config.foreign_net_penalty,
        "history_step": config.history_step,
        "history_band_pitches": config.history_band_pitches,
        "present_congestion": config.present_congestion,
        "present_congestion_weight": config.present_congestion_weight,
        "present_congestion_history_step": config.present_congestion_history_step,
        "reachability_budget_cells": config.reachability_budget_cells,
        "copper_to_edge_um": config.copper_to_edge_um,
        "plane_as_obstacle": config.plane_as_obstacle,
        "optimizer_enabled": config.optimizer,
        "optimizer_passes": config.optimizer_passes,
        "optimizer_improvement_threshold": config.optimizer_improvement_threshold,
        "optimizer_via_penalty_pitches": config.optimizer_via_penalty_pitches,
        "optimizer_detour_threshold_percent": config.optimizer_detour_threshold_percent,
        "optimizer_no_via_retry": config.optimizer_no_via_retry,
        "max_threads": config.max_threads,
        "fanout_enabled": config.fanout,
        "fanout_min_pins": config.fanout_min_pins,
        "fanout_min_distance_cells": config.fanout_min_distance_cells,
        "fanout_max_distance_cells": config.fanout_max_distance_cells,
        "bga_escape": config.bga_escape,
        "bga_escape_min_pads": config.bga_escape_min_pads,
        "diff_pairs": config.diff_pairs.to_json(),
        "diff_pair_routing": config.diff_pair_routing,
        "diff_pair_meander": config.diff_pair_meander,
        "teardrops_enabled": config.teardrops,
        "teardrop_width_ratio": config.teardrop_width_ratio,
        "teardrop_length_ratio": config.teardrop_length_ratio,
        "teardrop_min_length_um": config.teardrop_min_length_um,
        "teardrop_max_length_um": config.teardrop_max_length_um,
        "teardrop_min_width_um": config.teardrop_min_width_um,
        "teardrop_max_width_um": config.teardrop_max_width_um,
        "negotiation_rounds": config.negotiation_rounds,
        "stagnation_round_limit": config.stagnation_round_limit,
        "window_repair_alternates": config.window_repair_alternates,
        "max_steps": config.max_steps,
        "priority_net_classes": config.priority_net_classes,
        "ignore_net_classes": config.ignore_net_classes,
        "routing_intent": config.routing_intent.to_json(),
        "placement_enabled": config.placement.enabled,
        "placement_fixed_components": config.placement.fixed_components,
        "placement_movable_components": config.placement.movable_components,
        "placement_max_movable_pins": config.placement.max_movable_pins,
        "placement_radius_um": config.placement.radius_um,
        "placement_step_um": config.placement.step_um,
        "placement_rotations": config.placement.rotations_deg,
        "placement_max_candidates": config.placement.max_candidates,
        "placement_max_rounds": config.placement.max_rounds,
        "placement_evaluation": config.placement.evaluation.as_str(),
        "placement_time_budget_ms": config.placement.time_budget_ms,
        "gpu_enabled": config.gpu,
        "gpu_adapter": config.gpu_adapter,
        "gpu_backend": config.gpu_backend,
        "gpu_max_elements": config.gpu_max_elements,
        "gpu_max_tiles": config.gpu_max_tiles,
        "gpu_policy": config.gpu_policy,
        "gpu_min_builds": config.gpu_min_builds,
        "gpu_auto_min_elements": config.gpu_auto_min_elements,
        "gpu_auto_max_elements": config.gpu_auto_max_elements,
        "gpu_search_enabled": config.gpu_search_enabled,
        "gpu_search_policy": config.gpu_search_policy,
        "gpu_search_min_nodes": config.gpu_search_min_nodes,
        "gpu_search_mode": config.gpu_search_mode,
        "octilinear_style_enabled": config.octilinear_style,
        "copper_attach": config.copper_attach,
        "octilinear_max_iterations": config.octilinear_max_iterations,
        "angle_restriction": config.angle_restriction,
        "via_in_pad": config.via_in_pad,
        "via_touching_pad": config.via_touching_pad,
        "hole_to_hole_clearance_um": config.hole_to_hole_clearance_um,
        "hole_clearance_um": config.hole_clearance_um,
        "via_drills_um": config.via_drills_um,
        "default_via_drill_um": config.default_via_drill_um,
        "via_dfm_fixed_copper": config.via_dfm_fixed_copper,
        "fixed_copper_nets": config.fixed_copper_nets,
        "checkpoint_on_best": config.checkpoint_on_best,
        "checkpoint_interval_ms": config.checkpoint_interval_ms,
        "checkpoint_drc": config.checkpoint_drc,
        "checkpoint_output": config.checkpoint_output,
        "checkpoint_drc_output": config.checkpoint_drc_output,
        "portfolio_enabled": config.portfolio_enabled,
        "portfolio_auto": config.portfolio_auto,
        "portfolio_policy": crate::portfolio::policy_name(config.portfolio_enabled, config.portfolio_auto),
        "portfolio_variants": config.portfolio_variants,
        "portfolio_max_variants": config.portfolio_max_variants,
        "gcell_enabled": config.gcell_enabled,
        "gcell_pitch_um": config.gcell_pitch_um,
        "gcell_target_cells": config.gcell_target_cells,
        "gcell_max_cells": config.gcell_max_cells,
        "gcell_max_iterations": config.gcell_max_iterations,
        "gcell_present_weight": config.gcell_present_weight,
        "gcell_history_weight": config.gcell_history_weight,
        "gcell_via_cost": config.gcell_via_cost,
        "gcell_bend_cost": config.gcell_bend_cost,
        "gcell_corridor_dilation": config.gcell_corridor_dilation,
        "gcell_off_penalty_factor": config.gcell_off_penalty_factor,
        "gcell_capacity_scale_permille": config.gcell_capacity_scale_permille,
        "gcell_max_expansions": config.gcell_max_expansions,
        "gcell_max_expansions_per_connection": config.gcell_max_expansions_per_connection,
        "gcell_repair_guidance": config.gcell_repair_guidance,
        "gcell_min_corridor_cells": config.gcell_min_corridor_cells,
        "gcell_layer_agnostic": config.gcell_layer_agnostic,
        "gcell_guide_bus_links": config.gcell_guide_bus_links,
        "gcell_max_guided_rounds": config.gcell_max_guided_rounds,
        "gcell_gate_wide_bus": config.gcell_gate_wide_bus,
        "gcell_min_connections": config.gcell_min_connections,
        "gcell_min_grid_cells": config.gcell_min_grid_cells,
        "gcell_max_plan_iterations": config.gcell_max_plan_iterations,
        "time_budget_ms": time_budget_ms,
        "memory_budget_mb": memory_budget_mb,
    })
}

#[expect(
    clippy::cast_precision_loss,
    reason = "grid pitch in board units is a small integer rendered as micrometres"
)]
fn grid_pitch_micrometres(grid_pitch: i64, board: &Board) -> f64 {
    let units_per_micrometer = board.resolution.units_per_micrometer();
    if units_per_micrometer > 0.0 {
        grid_pitch as f64 / units_per_micrometer
    } else {
        0.0
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "effective options report resolved route, memory, thread and GPU state"
)]
#[expect(
    clippy::too_many_lines,
    reason = "flat effective option echo mirrors the public route policy surface"
)]
fn effective_options_json(
    config: &RouteConfig,
    time_budget_ms: Option<u64>,
    memory_budget_mb: Option<usize>,
    routing: &crate::router::RoutingResult,
    board: &Board,
    threads: usize,
    estimated_memory_mb: Option<u64>,
    memory_estimate: Option<RoutingMemoryEstimate>,
    verify_ses_ran: bool,
) -> Value {
    let grid_pitch_um = grid_pitch_micrometres(routing.stats.grid_pitch, board);
    let angle =
        crate::router::AngleRestriction::parse(&config.angle_restriction).unwrap_or_default();
    let dfm = crate::engine::resolve_dfm_options(board, config);
    let dfm_coverage = dfm.drill_coverage(board);
    let requested_gpu_policy =
        crate::grid::GpuPolicy::parse(&config.gpu_policy).unwrap_or_default();
    let gpu_policy = if config.gpu {
        requested_gpu_policy
    } else {
        crate::grid::GpuPolicy::Off
    };
    json!({
        "max_passes": config.max_passes,
        "max_ripups": config.max_ripups,
        "pass_no_progress_limit": config.pass_no_progress_limit,
        "pass_no_ripup_limit": config.pass_no_ripup_limit,
        "pass_no_improvement_limit": config.pass_no_improvement_limit,
        "cycle_detection": config.cycle_detection,
        "oscillation_detection": config.oscillation_detection,
        "oscillation_round_limit": config.oscillation_round_limit,
        "keep_best_pass": config.keep_best_pass,
        "verify_ses": config.verify_ses.as_str(),
        "verify_ses_ran": verify_ses_ran,
        "grid_pitch_um": grid_pitch_um,
        "grid_pitch": routing.stats.grid_pitch,
        "grid_pitch_reason": routing.stats.grid_pitch_reason.as_str(),
        "pad_escape_width_um": config.pad_escape_width_um,
        "adaptive_grid_pitch_divisor": config.adaptive_grid_pitch_divisor,
        "adaptive_grid_pitch_min_um": config.adaptive_grid_pitch_min_um,
        "adaptive_grid_pitch_max_um": config.adaptive_grid_pitch_max_um,
        "grid_refinement_factor": config.grid_refinement_factor,
        "sequential_retry_enabled": config.sequential_retry_enabled,
        "refinement_threads": config.refinement_threads,
        "via_cost": config.via_cost,
        "foreign_net_penalty": config.foreign_net_penalty,
        "history_step": config.history_step,
        "history_band_pitches": config.history_band_pitches,
        "present_congestion": routing.stats.present_congestion,
        "present_congestion_gated": routing.stats.present_congestion_gated,
        "present_congestion_weight": config.present_congestion_weight,
        "present_congestion_history_step": config.present_congestion_history_step,
        "reachability_budget_cells": config.reachability_budget_cells,
        "copper_to_edge_um": config.copper_to_edge_um,
        "plane_as_obstacle": config.plane_as_obstacle,
        "optimizer_enabled": config.optimizer,
        "optimizer_passes": config.optimizer_passes,
        "optimizer_improvement_threshold": config.optimizer_improvement_threshold,
        "optimizer_via_penalty_pitches": config.optimizer_via_penalty_pitches,
        "optimizer_detour_threshold_percent": config.optimizer_detour_threshold_percent,
        "optimizer_no_via_retry": config.optimizer_no_via_retry,
        "max_threads": threads,
        "worker_threads": threads,
        "fanout_enabled": config.fanout,
        "fanout_min_pins": config.fanout_min_pins,
        "fanout_min_distance_cells": config.fanout_min_distance_cells,
        "fanout_max_distance_cells": config.fanout_max_distance_cells,
        "bga_escape": config.bga_escape,
        "bga_escape_min_pads": config.bga_escape_min_pads,
        "diff_pairs": config.diff_pairs.to_json(),
        "diff_pair_routing": config.diff_pair_routing,
        "diff_pair_meander": config.diff_pair_meander,
        "teardrops_enabled": config.teardrops,
        "teardrop_width_ratio": config.teardrop_width_ratio,
        "teardrop_length_ratio": config.teardrop_length_ratio,
        "teardrop_min_length_um": config.teardrop_min_length_um,
        "teardrop_max_length_um": config.teardrop_max_length_um,
        "teardrop_min_width_um": config.teardrop_min_width_um,
        "teardrop_max_width_um": config.teardrop_max_width_um,
        "negotiation_rounds": config.negotiation_rounds,
        "stagnation_round_limit": config.stagnation_round_limit,
        "window_repair_alternates": config.window_repair_alternates,
        "max_steps": config.max_steps,
        "priority_net_classes": config.priority_net_classes,
        "ignore_net_classes": config.ignore_net_classes,
        "routing_intent": config.routing_intent.to_json(),
        "placement_enabled": config.placement.enabled,
        "placement_fixed_components": config.placement.fixed_components,
        "placement_movable_components": config.placement.movable_components,
        "placement_max_movable_pins": config.placement.max_movable_pins,
        "placement_radius_um": config.placement.radius_um,
        "placement_step_um": config.placement.step_um,
        "placement_rotations": config.placement.rotations_deg,
        "placement_max_candidates": config.placement.max_candidates,
        "placement_max_rounds": config.placement.max_rounds,
        "placement_evaluation": config.placement.evaluation.as_str(),
        "placement_time_budget_ms": config.placement.time_budget_ms,
        "gpu_enabled": gpu_policy != crate::grid::GpuPolicy::Off,
        "gpu_adapter": config.gpu_adapter,
        "gpu_backend": config.gpu_backend,
        "gpu_max_elements": config.gpu_max_elements,
        "gpu_max_tiles": config.gpu_max_tiles,
        "gpu_policy": gpu_policy.as_str(),
        "gpu_min_builds": config.gpu_min_builds,
        "gpu_auto_min_elements": config.gpu_auto_min_elements,
        "gpu_auto_max_elements": config.gpu_auto_max_elements,
        "gpu_search_enabled": routing.stats.gpu_search.enabled,
        "gpu_search_policy": routing.stats.gpu_search.policy,
        "gpu_search_min_nodes": config.gpu_search_min_nodes,
        "gpu_search_mode": config.gpu_search_mode,
        "gpu_used": routing.stats.gpu_status.used,
        "gpu_attempted": routing.stats.gpu_status.attempted,
        "gpu_selected_adapter": routing.stats.gpu_status.adapter,
        "gpu_selected_backend": routing.stats.gpu_status.backend,
        "gpu_device_type": routing.stats.gpu_status.device_type,
        "gpu_driver": routing.stats.gpu_status.driver,
        "gpu_fallback_reason": routing.stats.gpu_status.failure,
        "gpu_policy_skips": routing.stats.gpu_status.policy_skips,
        "gpu_policy_reason": routing.stats.gpu_status.policy_reason,
        "octilinear_style_enabled": config.octilinear_style,
        "copper_attach": config.copper_attach && !config.octilinear_style,
        "octilinear_max_iterations": config.octilinear_max_iterations,
        "angle_restriction": config.angle_restriction,
        "via_in_pad": config.via_in_pad,
        "via_touching_pad": config.via_touching_pad,
        "hole_to_hole_clearance_um": config.hole_to_hole_clearance_um,
        "hole_clearance_um": config.hole_clearance_um,
        "via_drills_um": config.via_drills_um,
        "default_via_drill_um": config.default_via_drill_um,
        "via_dfm_fixed_copper": config.via_dfm_fixed_copper,
        "fixed_copper_nets": config.fixed_copper_nets,
        "fixed_non_octilinear_copper": crate::router::non_compliant_fixed_trace_count(board, angle),
        "gcell_enabled": config.gcell_enabled,
        "gcell_pitch_um": config.gcell_pitch_um,
        "gcell_target_cells": config.gcell_target_cells,
        "gcell_max_cells": config.gcell_max_cells,
        "gcell_max_iterations": config.gcell_max_iterations,
        "gcell_present_weight": config.gcell_present_weight,
        "gcell_history_weight": config.gcell_history_weight,
        "gcell_via_cost": config.gcell_via_cost,
        "gcell_bend_cost": config.gcell_bend_cost,
        "gcell_corridor_dilation": config.gcell_corridor_dilation,
        "gcell_off_penalty_factor": config.gcell_off_penalty_factor,
        "gcell_capacity_scale_permille": config.gcell_capacity_scale_permille,
        "gcell_max_expansions": config.gcell_max_expansions,
        "gcell_max_expansions_per_connection": config.gcell_max_expansions_per_connection,
        "gcell_repair_guidance": config.gcell_repair_guidance,
        "gcell_min_corridor_cells": config.gcell_min_corridor_cells,
        "gcell_layer_agnostic": config.gcell_layer_agnostic,
        "gcell_guide_bus_links": config.gcell_guide_bus_links,
        "gcell_max_guided_rounds": config.gcell_max_guided_rounds,
        "gcell_gate_wide_bus": config.gcell_gate_wide_bus,
        "gcell_min_connections": config.gcell_min_connections,
        "gcell_min_grid_cells": config.gcell_min_grid_cells,
        "gcell_max_plan_iterations": config.gcell_max_plan_iterations,
        "via_drills_resolved": dfm_coverage.0,
        "via_drills_total": dfm_coverage.1,
        "via_dfm_checked": dfm_coverage.0 == dfm_coverage.1,
        "optimizer_applied": routing.status == RouteStatus::Completed
            && config.optimizer
            && config.optimizer_passes > 0,
        "octilinear_applied": routing.status != RouteStatus::Cancelled
            && config.octilinear_style,
        "checkpoint_on_best": config.checkpoint_on_best,
        "checkpoint_interval_ms": config.checkpoint_interval_ms,
        "checkpoint_drc": config.checkpoint_drc,
        "checkpoint_output": config.checkpoint_output,
        "checkpoint_drc_output": config.checkpoint_drc_output,
        "portfolio_enabled": config.portfolio_enabled,
        "portfolio_auto": config.portfolio_auto,
        "portfolio_policy": crate::portfolio::policy_name(config.portfolio_enabled, config.portfolio_auto),
        "portfolio_variants": config.portfolio_variants,
        "portfolio_max_variants": config.portfolio_max_variants,
        "portfolio_selected_variants": if config.portfolio_enabled {
            crate::portfolio::selected_variant_names(
                &config.portfolio_variants,
                config.portfolio_max_variants,
            )
        } else {
            Vec::new()
        },
        "time_budget_ms": time_budget_ms,
        "memory_budget_mb": memory_budget_mb,
        "estimated_memory_mb": estimated_memory_mb,
        "memory_estimate_bytes": memory_estimate.map(|estimate| {
            json!({
                "maps": estimate.map_bytes,
                "history": estimate.history_bytes,
                "worker_search": estimate.searcher_bytes,
                "gpu_search": estimate.gpu_search_bytes,
                "fixed": estimate.fixed_bytes,
                "portfolio": estimate.portfolio_bytes,
                "portfolio_variants": estimate.portfolio_variants,
            })
        }),
    })
}

fn diagnostics_json(diagnostics: &[Diagnostic]) -> Vec<Value> {
    diagnostics
        .iter()
        .map(|diagnostic| {
            json!({
                "code": diagnostic.code,
                "severity": diagnostic.severity,
                "message": diagnostic.message,
            })
        })
        .collect()
}

fn run_route_tool(args: &Value, context: &ToolContext) -> Result<Value, String> {
    let prepared = prepare_route_args(args)?;
    run_route_with_prepared(&prepared, context)
}

fn run_route_with_prepared(args: &Value, context: &ToolContext) -> Result<Value, String> {
    let logger = Arc::new(RouteLogger::new(
        Arc::clone(&context.server.config),
        context.job_id.as_deref(),
    ));
    let result = run_route_with_prepared_inner(args, context, &logger)
        .and_then(|mut value| finalize_route_result(args, &mut value).map(|()| value));
    match &result {
        Ok(value) => logger.terminal_value(value),
        Err(error) => logger.terminal_error(error),
    }
    result
}

fn finalize_route_result(args: &Value, value: &mut Value) -> Result<(), String> {
    let mut artifacts = Vec::new();
    let manifest_path = agent::manifest_output_path(args);
    if let Some(manifest) = manifest_path.as_deref() {
        for key in [
            "output",
            "drc_output",
            "checkpoint_output",
            "checkpoint_drc_output",
            "placement_report_output",
            "adjusted_dsn_output",
            "adjusted_pcb_output",
            "ses_verification_output",
        ] {
            if arg_str(args, key) == Some(manifest) {
                return Err(format!(
                    "'manifest_output' must be different from the '{key}' output path"
                ));
            }
        }
    }
    if let Some(wrote) = value.get("wrote").and_then(Value::as_object) {
        for (key, kind) in [
            ("session", "ses"),
            ("drc", "drc"),
            ("placement_report", "placement_report"),
            ("adjusted_dsn", "adjusted_dsn"),
            ("adjusted_pcb", "adjusted_pcb"),
            ("ses_verification", "ses_verification"),
        ] {
            if let Some(path) = wrote.get(key).and_then(Value::as_str) {
                if manifest_path.as_deref() == Some(path) {
                    return Err(format!(
                        "'manifest_output' must be different from the '{key}' output path"
                    ));
                }
                artifacts.push(agent::artifact_record(kind, path)?);
            }
        }
    }
    let reason_codes = agent::route_reason_codes(value);
    value["reason_codes"] = json!(reason_codes);
    agent::attach_agent_metadata("route", args, value, &artifacts)?;
    let status = value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("failed");
    let written_manifest = if status == "cancelled" {
        None
    } else if let Some(path) = manifest_path.as_deref() {
        agent::write_manifest_file(path, value)?;
        Some(path.to_string())
    } else {
        None
    };
    if let Some(wrote) = value.get_mut("wrote").and_then(Value::as_object_mut) {
        wrote.insert("manifest".to_string(), json!(written_manifest));
    }
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "bounded job execution keeps admission, routing, DRC and outputs together"
)]
fn run_route_with_prepared_inner(
    args: &Value,
    context: &ToolContext,
    logger: &Arc<RouteLogger>,
) -> Result<Value, String> {
    let mut config = config_from_args(args)?;
    let mut requested_config = config.clone();
    let requested_time_budget_ms = arg_u64(args, "time_budget_ms")?;
    let requested_memory_budget_mb = arg_u64(args, "memory_budget_mb")?
        .map(|value| {
            usize::try_from(value).map_err(|_| "memory_budget_mb is too large".to_string())
        })
        .transpose()?;
    let LoadedToolDesign {
        board,
        session_name,
        copper_to_edge_um: copper_override,
        mut diagnostics,
        fixed_copper,
        routing_intent,
    } = load_design(args, &config.fixed_copper_nets)?;
    config.routing_intent = routing_intent;
    requested_config.routing_intent = config.routing_intent.clone();
    config.validate_diff_pairs_for_board(&board)?;
    let include_session = arg_bool(args, "include_session")?.unwrap_or(false);
    let output = arg_str(args, "output");
    let drc_output = arg_str(args, "drc_output");
    let placement_report_output = arg_str(args, "placement_report_output");
    let adjusted_dsn_output = arg_str(args, "adjusted_dsn_output");
    let adjusted_pcb_output = arg_str(args, "adjusted_pcb_output");
    let verify_mode = config.verify_ses;
    let verify_ses = verify_mode != verify::VerifySesMode::Never;
    let ses_verification_output = arg_str(args, "ses_verification_output");
    if ses_verification_output.is_some() && !verify_ses {
        return Err(
            "'ses_verification_output' requires verification; verify_ses is 'never'".to_string(),
        );
    }
    if let Some(manifest) = agent::manifest_output_path(args) {
        for (name, path) in [
            ("output", output),
            ("drc_output", drc_output),
            ("placement_report_output", placement_report_output),
            ("adjusted_dsn_output", adjusted_dsn_output),
            ("adjusted_pcb_output", adjusted_pcb_output),
            ("ses_verification_output", ses_verification_output),
            ("checkpoint_output", config.checkpoint_output.as_deref()),
            (
                "checkpoint_drc_output",
                config.checkpoint_drc_output.as_deref(),
            ),
        ] {
            if path == Some(manifest.as_str()) {
                return Err(format!(
                    "'manifest_output' must be different from the '{name}' output path"
                ));
            }
        }
    }
    let placement_outputs_requested = placement_report_output.is_some()
        || adjusted_dsn_output.is_some()
        || adjusted_pcb_output.is_some();
    if placement_outputs_requested && !config.placement.enabled {
        return Err(
            "placement_report_output, adjusted_dsn_output and adjusted_pcb_output require placement_enabled=true"
                .to_string(),
        );
    }
    let design_paths: Option<Vec<PathBuf>> = arg_str(args, "design").map(|path| {
        path.split('+')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(PathBuf::from)
            .collect()
    });
    if placement_outputs_requested && design_paths.is_none() {
        return Err(
            "placement output paths require a file-based 'design' input (not design_text)"
                .to_string(),
        );
    }
    if adjusted_dsn_output.is_some()
        && design_paths
            .as_deref()
            .and_then(|paths| design_path_with_extension(paths, "dsn"))
            .is_none()
    {
        return Err("adjusted_dsn_output requires a .dsn input in 'design'".to_string());
    }
    if adjusted_pcb_output.is_some()
        && design_paths
            .as_deref()
            .and_then(|paths| design_path_with_extension(paths, "kicad_pcb"))
            .is_none()
    {
        return Err("adjusted_pcb_output requires a .kicad_pcb input in 'design'".to_string());
    }
    if arg_f64(args, "copper_to_edge_um")?.is_none()
        && let Some(value) = copper_override
    {
        config.copper_to_edge_um = value;
    }
    let requested_threads = if config.max_threads == 0 {
        std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
    } else {
        config.max_threads
    };
    let ticket = match context.server.limiter.submit(JobResources {
        requested_threads,
        requested_memory_mb: requested_memory_budget_mb,
    }) {
        Ok(ticket) => ticket,
        Err(JobAcquireError::QueueFull(message)) => return Err(message),
        Err(JobAcquireError::Cancelled) => return Ok(cancelled_summary(&board, &requested_config)),
        Err(JobAcquireError::Stopped) => return Ok(stopped_summary(&board, &requested_config)),
    };
    let permit = match JobLimiter::wait(
        ticket,
        Some(context.cancel.as_ref()),
        context.stop.as_deref(),
    ) {
        Ok(permit) => Some(permit),
        Err(JobAcquireError::Cancelled) => None,
        Err(JobAcquireError::Stopped) => return Ok(stopped_summary(&board, &requested_config)),
        Err(JobAcquireError::QueueFull(message)) => return Err(message),
    };
    let admission = permit.as_ref().map(|permit| permit.admission.clone());
    let effective_threads = admission.as_ref().map_or_else(
        || requested_threads.min(context.server.config.max_total_threads),
        |admission| admission.threads,
    );
    let effective_memory_mb = match &admission {
        Some(admission) => admission.memory_mb,
        None => match context.server.config.max_total_memory_mb {
            Some(maximum) => Some(requested_memory_budget_mb.unwrap_or(maximum).min(maximum)),
            None => requested_memory_budget_mb,
        },
    };
    let mut effective_config = config.clone();
    effective_config.max_threads = effective_threads;
    effective_config.gpu = requested_config.gpu && cfg!(feature = "gpu");
    if requested_config.gpu && !cfg!(feature = "gpu") {
        diagnostics.push(Diagnostic::warning(
            "gpu_unavailable",
            "gpu was requested but this binary was built without the gpu feature; using CPU",
        ));
    }
    if let Some(reason) = admission
        .as_ref()
        .and_then(|admission| admission.thread_reason.clone())
    {
        diagnostics.push(Diagnostic::warning("max_threads_clamped", reason));
    }
    if let Some(reason) = admission
        .as_ref()
        .and_then(|admission| admission.memory_reason.clone())
    {
        diagnostics.push(Diagnostic::warning("memory_budget_clamped", reason));
    }
    if admission
        .as_ref()
        .is_some_and(|admission| admission.memory_defaulted)
    {
        diagnostics.push(Diagnostic {
            code: "memory_budget_defaulted".to_string(),
            severity: "info".to_string(),
            message: format!(
                "server memory budget {} MiB applied to the job",
                effective_memory_mb.unwrap_or(0)
            ),
        });
    }
    if admission.is_none() {
        diagnostics.push(Diagnostic::warning(
            "cancelled_while_queued",
            "cancellation was requested while waiting for a job slot",
        ));
    }
    let effective_time_budget_ms = match requested_time_budget_ms {
        Some(requested) => match context.server.config.max_job_time_budget_ms {
            Some(maximum) if requested > maximum => {
                diagnostics.push(Diagnostic::warning(
                    "time_budget_clamped",
                    format!(
                        "time_budget_ms {requested} was clamped to server max_job_time_budget_ms {maximum}"
                    ),
                ));
                Some(maximum)
            }
            _ => Some(requested),
        },
        None => context
            .server
            .config
            .default_job_time_budget_ms
            .map(|default| {
                let effective = context
                    .server
                    .config
                    .max_job_time_budget_ms
                    .map_or(default, |maximum| default.min(maximum));
                diagnostics.push(Diagnostic {
                    code: "time_budget_defaulted".to_string(),
                    severity: "info".to_string(),
                    message: format!(
                        "server default_job_time_budget_ms {effective} applied to the job"
                    ),
                });
                effective
            }),
    };
    if let Some(started) = &context.started {
        started();
    }
    let grid_summary = effective_config
        .grid_pitch_um
        .map_or_else(|| "auto".to_string(), |value| format!("{value}um"));
    logger.started(&format!(
        "threads={} max_passes={} negotiation_rounds={} stagnation_round_limit={} grid_pitch={} max_grid_cells_per_layer={} max_grid_refinements={} optimizer={} gpu={} time_budget_ms={} log_level={}",
        effective_threads,
        effective_config.max_passes,
        effective_config.negotiation_rounds,
        effective_config.stagnation_round_limit,
        grid_summary,
        effective_config.max_grid_cells_per_layer,
        effective_config.max_grid_refinements,
        effective_config.optimizer,
        effective_config.gpu,
        effective_time_budget_ms.map_or_else(|| "none".to_string(), |value| value.to_string()),
        context.server.config.log_level.as_str()
    ));
    let options = effective_config.to_router_options(&board);
    let placement_options = effective_config.placement.to_options(&board);
    let fixed_non_compliant =
        crate::router::non_compliant_fixed_trace_count(&board, options.angle_restriction);
    if fixed_non_compliant > 0
        && options.angle_restriction != crate::router::AngleRestriction::AnyAngle
    {
        diagnostics.push(Diagnostic {
            code: "fixed_non_octilinear_copper".to_string(),
            severity: "warning".to_string(),
            message: format!(
                "{fixed_non_compliant} fixed input trace(s) do not satisfy angle_restriction={}; fixed copper is preserved unchanged",
                options.angle_restriction.as_str()
            ),
        });
    }
    let (resolved_drills, total_drills) = options.dfm.drill_coverage(&board);
    if resolved_drills < total_drills {
        let missing = options.dfm.missing_drills(&board);
        diagnostics.push(Diagnostic::warning(
            "via_drill_unknown",
            format!(
                "via drill data is missing for {}/{} via padstack(s) ({}); hole_to_hole_clearance_um and hole_clearance_um are not checked for routes using them",
                missing.len(),
                total_drills,
                missing.join(", ")
            ),
        ));
    }
    let unused_mappings: Vec<&str> = effective_config
        .via_drills_um
        .keys()
        .filter(|name| {
            !board
                .vias
                .iter()
                .any(|definition| definition.name == **name)
        })
        .map(String::as_str)
        .collect();
    if !unused_mappings.is_empty() {
        diagnostics.push(Diagnostic::warning(
            "via_drill_mapping_unused",
            format!(
                "via_drills_um contains padstack name(s) not present in the design: {}",
                unused_mappings.join(", ")
            ),
        ));
    }
    let memory_estimate = permit
        .is_some()
        .then(|| estimate_routing_memory_breakdown(&board, &options, effective_threads));
    let estimated_mb = memory_estimate.map(|estimate| estimate.total_mb);
    if let (Some(estimate), Some(budget)) = (memory_estimate, effective_memory_mb) {
        if estimate.total_mb > u64::try_from(budget).unwrap_or(u64::MAX) {
            return Err(format!(
                "estimated routing memory {} MiB exceeds effective memory_budget_mb {budget} MiB",
                estimate.total_mb
            ));
        }
        diagnostics.push(Diagnostic {
            code: "memory_budget_soft".to_string(),
            severity: "info".to_string(),
            message: format!(
                "memory_budget_mb is a soft admission and preflight budget, not an OS hard limit; estimate {} MiB = maps {} B + history {} B + worker search {} B + gpu search {} B + fixed {} B + portfolio {} B across {} selected variant(s)",
                estimate.total_mb,
                estimate.map_bytes,
                estimate.history_bytes,
                estimate.searcher_bytes,
                estimate.gpu_search_bytes,
                estimate.fixed_bytes,
                estimate.portfolio_bytes,
                estimate.portfolio_variants
            ),
        });
    }
    let checkpoint_enabled =
        effective_config.checkpoint_on_best || effective_config.checkpoint_interval_ms > 0;
    let checkpoint_output = effective_config.checkpoint_output.as_deref().or(output);
    let checkpoint_drc_output = effective_config
        .checkpoint_drc_output
        .as_deref()
        .or(drc_output);
    if checkpoint_enabled && checkpoint_output.is_none() {
        return Err("checkpointing requires 'output' or 'checkpoint_output'".to_string());
    }
    if checkpoint_enabled && effective_config.checkpoint_drc && checkpoint_drc_output.is_none() {
        return Err("checkpoint_drc requires 'drc_output' or 'checkpoint_drc_output'".to_string());
    }
    let final_output = output.or(checkpoint_enabled.then_some(checkpoint_output).flatten());
    let final_drc_output = drc_output.or(checkpoint_enabled
        .then_some(checkpoint_drc_output)
        .flatten());
    let checkpoint_writer = checkpoint_output
        .filter(|_| checkpoint_enabled)
        .map(|path| {
            Arc::new(CheckpointWriter::new(
                &board,
                session_name.clone(),
                options.map.copper_to_edge,
                CheckpointConfig {
                    on_best: effective_config.checkpoint_on_best,
                    interval_ms: effective_config.checkpoint_interval_ms,
                    drc: effective_config.checkpoint_drc,
                    output: PathBuf::from(path),
                    drc_output: checkpoint_drc_output.map(PathBuf::from),
                    job_id: context.job_id.clone(),
                    dfm: options.dfm.clone(),
                    ignore_net_classes: effective_config.ignore_net_classes.clone(),
                    routing_intent: effective_config.routing_intent.clone(),
                },
            ))
        });
    let checkpoint_sink: Option<RouteSnapshotSink> = checkpoint_writer.as_ref().map(|writer| {
        let writer = Arc::clone(writer);
        let logger = Arc::clone(logger);
        let job = context.job.clone();
        Arc::new(move |snapshot: &RouteSnapshot| {
            if let Some(status) = writer.write_best(snapshot) {
                logger.checkpoint(&status);
                if let Some(job) = &job {
                    job.note_checkpoint(&status);
                }
            }
        }) as RouteSnapshotSink
    });
    let progress_sink: Option<RouteProgressSink> =
        if context.progress.is_some() || context.server.config.log_enabled(LogLevel::Info) {
            let logger = Arc::clone(logger);
            let client_progress = context.progress.clone();
            Some(Arc::new(move |progress: RouteProgress| {
                logger.progress(&progress);
                if let Some(sink) = &client_progress {
                    sink(progress);
                }
            }))
        } else {
            None
        };
    let round_logger = logger.clone();
    let control = RouteControl::new(
        effective_time_budget_ms.map(Duration::from_millis),
        Some(Arc::clone(&context.cancel)),
        progress_sink,
    )
    .with_stop(context.stop.clone())
    .with_snapshot_sink(checkpoint_sink)
    .with_round_progress(Arc::new(move |round: RoundStats| {
        round_logger.round(&round);
    }));
    let original_board = board.clone();
    let outcome = placement::search_and_route(&board, &options, &placement_options, &control);
    diagnostics.extend(outcome.diagnostics);
    let placement_report = outcome.report;
    let board = outcome.board;
    let routing = outcome.routing;
    let (status, stop_reason) = match routing.status {
        RouteStatus::Completed => ("completed", None),
        RouteStatus::TimeBudgetExceeded => ("partial", Some("time_budget")),
        RouteStatus::Stopped => ("partial", Some("user_stop")),
        RouteStatus::Cancelled => ("cancelled", Some("cancelled")),
    };
    if routing.stats.negotiation_stopped.as_deref() == Some("stagnation") {
        diagnostics.push(Diagnostic {
            code: "negotiation_stagnated".to_string(),
            severity: "info".to_string(),
            message: format!(
                "negotiation stopped after {} round(s) at best routed {}/{} due to stagnation_round_limit={}",
                routing.stats.negotiation_rounds,
                routing.stats.routed,
                routing.stats.connections,
                effective_config.stagnation_round_limit
            ),
        });
    }
    if let Some(oscillation) = &routing.stats.oscillation {
        diagnostics.push(Diagnostic {
            code: "negotiation_oscillated".to_string(),
            severity: "info".to_string(),
            message: format!(
                "negotiation stopped after {} round(s) at routed {}/{} because the {} failed-set pattern matched {} time(s) without improvement (oscillation_round_limit={})",
                routing.stats.negotiation_rounds,
                routing.stats.routed,
                routing.stats.connections,
                oscillation.pattern.as_str(),
                oscillation.matches,
                effective_config.oscillation_round_limit
            ),
        });
    }
    if let Some(portfolio) = &routing.stats.portfolio {
        diagnostics.push(Diagnostic {
            code: "portfolio_summary".to_string(),
            severity: "info".to_string(),
            message: format!(
                "portfolio ran {}/{} selected variant(s), skipped {}, truncated {}, auto {} in {} ms with {} A* node(s) total; winner {} (index {}, completed {}) with {}/{} routed and route cost {}; race stop {}; auto skip {}",
                portfolio.variants_run,
                portfolio.variants_configured,
                portfolio.variants_skipped,
                portfolio.variants_truncated,
                portfolio.auto_mode,
                portfolio.total_elapsed_ms,
                portfolio.total_nodes,
                portfolio.winner,
                portfolio.winner_index,
                portfolio.champion_completed,
                portfolio
                    .variants
                    .iter()
                    .find(|variant| variant.index == portfolio.winner_index)
                    .map_or(0, |variant| variant.routed),
                portfolio
                    .variants
                    .iter()
                    .find(|variant| variant.index == portfolio.winner_index)
                    .map_or(0, |variant| variant.connections),
                portfolio
                    .variants
                    .iter()
                    .find(|variant| variant.index == portfolio.winner_index)
                    .map_or(0, |variant| variant.route_cost),
                portfolio.stop_reason.as_deref().unwrap_or("none"),
                portfolio.auto_skip_reason.as_deref().unwrap_or("none"),
            ),
        });
    }
    if let Some(bga) = &routing.stats.bga_escape {
        diagnostics.push(Diagnostic {
            code: "bga_escape_summary".to_string(),
            severity: "info".to_string(),
            message: format!(
                "bga_escape mode {} ran on {} detected/forced array(s) ({}), placing {} via(s) from {} candidate(s) and skipping {}",
                bga.mode,
                bga.arrays,
                bga.components.join(", "),
                bga.vias,
                bga.candidates,
                bga.skipped,
            ),
        });
    }
    if let Some(diff_pairs) = &routing.stats.diff_pairs {
        if let Some(error) = &diff_pairs.error {
            diagnostics.push(Diagnostic {
                code: "diff_pairs_metadata_error".to_string(),
                severity: "error".to_string(),
                message: format!("differential-pair metadata was not applied: {error}"),
            });
        }
        for pair in &diff_pairs.pairs {
            diagnostics.push(Diagnostic {
                code: "diff_pair_summary".to_string(),
                severity: "info".to_string(),
                message: format!(
                    "diff_pair {} ({} -> {}): length {:.3}/{:.3} um, skew {:.3} -> {:.3} um (target {:.3} um, ok {}), min gap {} um (required {:.3} um, ok {}), coupling {:.1}%, meander {} with {} bump(s) and {} rejected candidate(s)",
                    pair.name,
                    pair.a,
                    pair.b,
                    pair.length_a_um,
                    pair.length_b_um,
                    pair.skew_before_um,
                    pair.skew_after_um,
                    pair.target_skew_um,
                    pair.skew_ok,
                    pair.min_gap_um
                        .map_or_else(|| "n/a".to_string(), |gap| format!("{gap:.3}")),
                    pair.gap_um,
                    pair.gap_ok,
                    pair.coupling_ratio * 100.0,
                    pair.meander_status.as_str(),
                    pair.meander_bumps,
                    pair.meander_rejected,
                ),
            });
        }
    }
    if effective_config.optimizer && effective_config.optimizer_passes > 0 {
        if routing.status == RouteStatus::Completed {
            diagnostics.push(Diagnostic {
                code: "optimizer_summary".to_string(),
                severity: "info".to_string(),
                message: format!(
                    "optimizer considered {} candidate(s), improved {} connection(s) and saved {} via(s); weighted cost {} -> {}",
                    routing.stats.optimizer_candidates,
                    routing.stats.optimizer_improved,
                    routing.stats.optimizer_vias_saved,
                    routing.stats.optimizer_cost_before,
                    routing.stats.optimizer_cost_after
                ),
            });
        } else {
            diagnostics.push(Diagnostic::warning(
                "optimizer_skipped_partial",
                format!(
                    "optimizer was requested but only runs on completed routes; the {status} snapshot with status {} was not optimized",
                    routing.status.as_str()
                ),
            ));
        }
    }
    if effective_config.octilinear_style {
        if routing.status == RouteStatus::Cancelled {
            diagnostics.push(Diagnostic::warning(
                "octilinear_skipped_cancelled",
                "octilinear cleanup was skipped because routing was cancelled and no output is written",
            ));
        } else {
            diagnostics.push(Diagnostic {
                code: "octilinear_cleanup".to_string(),
                severity: "info".to_string(),
                message: format!(
                    "octilinear cleanup rewrote {} trace(s) on the {status} snapshot",
                    routing.stats.style_traces
                ),
            });
        }
    } else {
        diagnostics.push(Diagnostic {
            code: "octilinear_skipped_disabled".to_string(),
            severity: "info".to_string(),
            message: "octilinear cleanup was skipped because octilinear_style_enabled is false"
                .to_string(),
        });
    }
    if effective_config.fanout {
        diagnostics.push(Diagnostic {
            code: "fanout_summary".to_string(),
            severity: "info".to_string(),
            message: format!(
                "fanout considered {} candidate pad(s), placed {} via(s) and skipped {}",
                routing.stats.fanout_candidates,
                routing.stats.fanout_vias,
                routing.stats.fanout_skipped
            ),
        });
    }
    if effective_config.teardrops {
        diagnostics.push(Diagnostic {
            code: "teardrop_summary".to_string(),
            severity: "info".to_string(),
            message: format!(
                "teardrops accepted {} and skipped {}",
                routing.stats.teardrops, routing.stats.teardrops_skipped
            ),
        });
    }
    if routing.stats.grid_refinement_attempts > 0 || routing.stats.grid_refinement_skipped > 0 {
        diagnostics.push(Diagnostic {
            code: "grid_refinement_summary".to_string(),
            severity: "info".to_string(),
            message: format!(
                "grid refinement attempted {}, accepted {} and skipped {}; final grid pitch {:.3} um ({})",
                routing.stats.grid_refinement_attempts,
                routing.stats.grid_refinements,
                routing.stats.grid_refinement_skipped,
                grid_pitch_micrometres(routing.stats.grid_pitch, &board),
                routing.stats.grid_pitch_reason.as_str()
            ),
        });
    }
    if routing.stats.sequential_retry_attempts > 0 {
        diagnostics.push(Diagnostic {
            code: "sequential_retry".to_string(),
            severity: "info".to_string(),
            message: format!(
                "performed {} same-grid sequential retry attempt(s) after a multithreaded routing pass",
                routing.stats.sequential_retry_attempts
            ),
        });
    }
    if matches!(
        routing.stats.grid_pitch_reason.as_str(),
        "coarsened" | "fallback"
    ) {
        diagnostics.push(Diagnostic {
            code: "grid_pitch_selected".to_string(),
            severity: "info".to_string(),
            message: format!(
                "grid pitch {:.3} um selected because of {}",
                grid_pitch_micrometres(routing.stats.grid_pitch, &board),
                routing.stats.grid_pitch_reason.as_str()
            ),
        });
    }
    if routing.status == RouteStatus::TimeBudgetExceeded {
        diagnostics.push(Diagnostic::warning(
            "time_budget_exhausted",
            "time budget expired; returning the best complete snapshot reached so far",
        ));
        if !routing.unrouted.is_empty() {
            let unreachable = routing
                .pin_escape
                .as_ref()
                .map_or(0, |summary| summary.unreachable_connections);
            let reachable_unrouted = routing.unrouted.len().saturating_sub(unreachable);
            let message = if unreachable > 0 {
                format!(
                    "time budget ended during the negotiation rounds with {} connection(s) unrouted; {} have at least one endpoint with no passable pin cell at the current class width/clearance and grid and cannot be started at that grid; the automatic same-grid retry (enabled={}), finer-grid refinement (max levels={}) and pad-escape neckdown were not attempted and may recover some; raise time_budget_ms if those fallback stages should run (the other {} unrouted connection(s) may be reachable)",
                    routing.unrouted.len(),
                    unreachable,
                    options.sequential_retry_enabled,
                    options.max_grid_refinements,
                    reachable_unrouted,
                )
            } else {
                format!(
                    "time budget ended during the negotiation rounds with {} connection(s) unrouted; the automatic same-grid retry (enabled={}), finer-grid refinement (max levels={}) and pad-escape neckdown were not attempted; raise time_budget_ms if those fallback stages should run",
                    routing.unrouted.len(),
                    options.sequential_retry_enabled,
                    options.max_grid_refinements,
                )
            };
            diagnostics.push(Diagnostic::warning("fallback_skipped_time_budget", message));
        }
    }
    if let Some(summary) = routing.pin_escape.as_ref()
        && summary.unreachable_connections > 0
    {
        let guidance = if routing.status == RouteStatus::Completed {
            "the returned result is the best route under the configured grid, refinement and pad-escape neckdown; these connections were not started; change net-class width/clearance or footprint geometry, or accept them"
        } else {
            "finer-grid refinement and pad-escape neckdown may still recover some; if the final route result still reports them unreachable, change net-class width/clearance or footprint geometry, or accept them"
        };
        diagnostics.push(Diagnostic::warning(
            "pin_escape_unreachable",
            format!(
                "{} of {} connection(s) have at least one endpoint with no passable pin cell at the {:.3} um grid ({} source-only, {} target-only, {} both); {guidance}",
                summary.unreachable_connections,
                summary.connections,
                summary.grid_pitch_um,
                summary
                    .unreachable_sources
                    .saturating_sub(summary.unreachable_both),
                summary
                    .unreachable_targets
                    .saturating_sub(summary.unreachable_both),
                summary.unreachable_both,
            ),
        ));
    }
    if routing.status == RouteStatus::Stopped {
        diagnostics.push(Diagnostic::warning(
            "stopped",
            "routing was stopped gracefully; returning the best complete snapshot reached so far",
        ));
    }
    if routing.status == RouteStatus::Cancelled {
        diagnostics.push(Diagnostic::warning(
            "cancelled",
            "routing was cancelled; returning the best complete snapshot reached so far",
        ));
    }
    let neckdown = crate::router::reduced_width_trace_count(&board, &routing.traces);
    if neckdown > 0 {
        diagnostics.push(Diagnostic {
            code: "escape_width_neckdown".to_string(),
            severity: "info".to_string(),
            message: format!(
                "{neckdown} routed trace(s) keep a reduced pad-escape width; segments were widened back to the net-class width wherever legal"
            ),
        });
    }
    if routing.stats.unrouted > 0
        && options.angle_restriction != crate::router::AngleRestriction::AnyAngle
    {
        diagnostics.push(Diagnostic::warning(
            "angle_restriction_unrouted",
            format!(
                "{} connection(s) remained unrouted under angle_restriction={}",
                routing.stats.unrouted,
                options.angle_restriction.as_str()
            ),
        ));
    }
    let requested_gpu_policy =
        crate::grid::GpuPolicy::parse(&effective_config.gpu_policy).unwrap_or_default();
    let gpu_policy = if effective_config.gpu {
        requested_gpu_policy
    } else {
        crate::grid::GpuPolicy::Off
    };
    if gpu_policy != crate::grid::GpuPolicy::Off {
        let gpu = &routing.stats.gpu_status;
        if gpu.used {
            if let Some(adapter) = &gpu.adapter {
                let policy_note = if gpu.policy_skips > 0 {
                    format!(
                        "; {} map build(s) before the window were kept on the CPU by the {} policy",
                        gpu.policy_skips,
                        gpu_policy.as_str()
                    )
                } else {
                    String::new()
                };
                diagnostics.push(Diagnostic {
                    code: "gpu_adapter".to_string(),
                    severity: "info".to_string(),
                    message: format!(
                        "GPU obstacle maps used adapter '{}' (backend {}, device {}, driver {}){policy_note}",
                        adapter,
                        gpu.backend.as_deref().unwrap_or("unknown"),
                        gpu.device_type.as_deref().unwrap_or("unknown"),
                        gpu.driver.as_deref().unwrap_or("unknown")
                    ),
                });
            }
        } else if gpu.attempted {
            let reason = gpu
                .failure
                .as_deref()
                .unwrap_or("GPU onboarding failed for an unknown reason");
            diagnostics.push(Diagnostic::warning(
                "gpu_fallback",
                format!(
                    "GPU rasterization was requested but not used; CPU fallback was used: {reason}"
                ),
            ));
        } else if let Some(reason) = gpu.policy_reason.as_deref() {
            diagnostics.push(Diagnostic {
                code: "gpu_policy_skipped".to_string(),
                severity: "info".to_string(),
                message: format!(
                    "GPU rasterization was not attempted under the {} map policy: {reason}",
                    gpu_policy.as_str()
                ),
            });
        }
    }
    let mut report = if routing.status == RouteStatus::Cancelled {
        diagnostics.push(Diagnostic {
            code: "drc_skipped_cancelled".to_string(),
            severity: "info".to_string(),
            message: "DRC was skipped because routing was cancelled".to_string(),
        });
        crate::drc::DrcReport {
            violations: Vec::new(),
            fixed_input_violations: Vec::new(),
            ignored_class_violations: Vec::new(),
            fixed_input_dfm_findings: 0,
            items_checked: 0,
        }
    } else {
        control.report(RoutePhase::Drc, None, None, None, None, None, None);
        check_routed_board(&board, &routing, &options)
    };
    report.scope_ignored_classes_with_intent(
        &board,
        &options.ignore_net_classes,
        &options.routing_intent,
    );
    if let Some(diagnostic) = engine::fixed_input_dfm_diagnostic(&report, &effective_config) {
        diagnostics.push(diagnostic);
    }
    let write_outputs = routing.status != RouteStatus::Cancelled;
    let ses_text = if include_session
        || (final_output.is_some() && write_outputs)
        || (verify_ses && write_outputs)
    {
        Some(ses::write_ses(
            &board,
            &routing.traces,
            &routing.vias,
            &session_name,
        ))
    } else {
        None
    };
    let mut wrote_placement_report: Option<&str> = None;
    let mut wrote_adjusted_dsn: Option<&str> = None;
    let mut wrote_adjusted_pcb: Option<&str> = None;
    if write_outputs {
        if let Some(path) = final_output {
            control.report(RoutePhase::Output, None, None, None, None, None, None);
            let text = ses_text.as_deref().unwrap_or_default();
            checkpoint::write_bytes_atomic(Path::new(path), text.as_bytes())
                .map_err(|error| format!("cannot write {path}: {error}"))?;
        }
        if let Some(path) = final_drc_output {
            checkpoint::write_bytes_atomic(Path::new(path), report.to_json().as_bytes())
                .map_err(|error| format!("cannot write {path}: {error}"))?;
        }
        if let Some(path) = placement_report_output {
            let Some(placement_report) = &placement_report else {
                return Err("placement report is unavailable".to_string());
            };
            checkpoint::write_bytes_atomic(Path::new(path), placement_report.to_json().as_bytes())
                .map_err(|error| format!("cannot write {path}: {error}"))?;
            wrote_placement_report = Some(path);
        }
        if let Some(path) = adjusted_dsn_output {
            let source = design_paths
                .as_deref()
                .and_then(|paths| design_path_with_extension(paths, "dsn"))
                .ok_or_else(|| "adjusted_dsn_output requires a .dsn input".to_string())?;
            placement::write_adjusted_dsn(&original_board, &board, source, Path::new(path))
                .map_err(|error| format!("cannot write {path}: {error}"))?;
            wrote_adjusted_dsn = Some(path);
        }
        if let Some(path) = adjusted_pcb_output {
            let source = design_paths
                .as_deref()
                .and_then(|paths| design_path_with_extension(paths, "kicad_pcb"))
                .ok_or_else(|| "adjusted_pcb_output requires a .kicad_pcb input".to_string())?;
            placement::write_adjusted_pcb(&original_board, &board, source, Path::new(path))
                .map_err(|error| format!("cannot write {path}: {error}"))?;
            wrote_adjusted_pcb = Some(path);
        }
    }
    let mut wrote_ses_verification: Option<&str> = None;
    let mut ses_verification_value: Option<Value> = None;
    if verify_ses {
        if write_outputs {
            let ses_source = if let Some(path) = final_output {
                fs::read_to_string(path)
                    .map_err(|error| format!("cannot read back {path}: {error}"))?
            } else {
                ses_text.clone().unwrap_or_default()
            };
            let loaded_original = load_design(args, &effective_config.fixed_copper_nets)?;
            let expected = verify::ExpectedRoute {
                board: &board,
                traces: &routing.traces,
                vias: &routing.vias,
                report: &report,
            };
            let verification = verify::verify_ses(
                &loaded_original.board,
                &session_name,
                &effective_config,
                &ses_source,
                Some(&expected),
            )?;
            let value = verification.to_json();
            diagnostics.extend(verification.diagnostics().iter().cloned());
            if let Some(path) = ses_verification_output {
                let text = serde_json::to_string_pretty(&value)
                    .map_err(|error| format!("serialize SES verification: {error}"))?;
                checkpoint::write_bytes_atomic(Path::new(path), format!("{text}\n").as_bytes())
                    .map_err(|error| format!("cannot write {path}: {error}"))?;
                wrote_ses_verification = Some(path);
            }
            ses_verification_value = Some(value);
        } else {
            diagnostics.push(Diagnostic::warning(
                "ses_verification_skipped_cancelled",
                "SES verification was skipped because routing was cancelled and no SES output was written",
            ));
        }
    }
    let mut checkpoint_status = None;
    if let Some(writer) = &checkpoint_writer {
        let elapsed_ms = control.elapsed_ms();
        let terminal_report = (routing.status != RouteStatus::Cancelled).then_some(&report);
        let final_round = routing.stats.rounds.last().map(|round| round.round);
        let final_pass = routing.stats.rounds.last().map(|round| round.passes);
        if let Some(written) = writer.finalize(
            &routing.traces,
            &routing.vias,
            routing.stats.routed,
            routing.stats.connections,
            status,
            stop_reason,
            final_round,
            final_pass,
            elapsed_ms,
            terminal_report,
        ) {
            logger.checkpoint(&written);
            if let Some(job) = &context.job {
                job.note_checkpoint(&written);
            }
            checkpoint_status = Some(written);
        }
        if let Some(error) = writer.last_error() {
            diagnostics.push(Diagnostic::warning(
                "checkpoint_failed",
                format!("checkpoint write failed: {error}"),
            ));
        } else if writer.writes() > 0 || checkpoint_status.is_some() {
            diagnostics.push(Diagnostic {
                code: "checkpoint_summary".to_string(),
                severity: "info".to_string(),
                message: format!(
                    "wrote {} checkpoint(s); sidecar {}; latest {}/{} routed",
                    writer.writes(),
                    writer.config().sidecar_path().display(),
                    checkpoint_status.as_ref().map_or(0, |status| status.routed),
                    checkpoint_status
                        .as_ref()
                        .map_or(0, |status| status.connections)
                ),
            });
        }
    }
    let routing_stats = &routing.stats;
    let unrouted: Vec<Value> = routing
        .unrouted
        .iter()
        .map(|entry| {
            json!({
                "net": entry.net,
                "from": format!("{}-{}", entry.from.component, entry.from.pin),
                "to": entry.to,
            })
        })
        .collect();
    let drc_json = serde_json::from_str::<Value>(&report.to_json())
        .map_err(|error| format!("serialize DRC report: {error}"))?;
    let pin_escape_json = routing
        .pin_escape
        .as_ref()
        .map(crate::router::PinEscapeSummary::to_json);
    let reachable_connections = routing
        .pin_escape
        .as_ref()
        .map_or(0, |summary| summary.reachable_connections);
    let unreachable_connections = routing
        .pin_escape
        .as_ref()
        .map_or(0, |summary| summary.unreachable_connections);
    let violations = drc_json
        .get("violations")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let verification_passed = ses_verification_value
        .as_ref()
        .is_none_or(|value| value["verified"].as_bool() == Some(true));
    let success = status == "completed"
        && routing.unrouted.is_empty()
        && violations == 0
        && verification_passed;
    let mut summary = json!({
        "status": status,
        "stop_reason": stop_reason,
        "success": success,
        "board": {
            "name": board.name,
            "layers": board.layers.len(),
            "nets": board.nets.len(),
            "pads": board.pads.len(),
        },
        "routing": {
            "connections": routing_stats.connections,
            "routed": routing_stats.routed,
            "unrouted": routing_stats.unrouted,
            "reachable_connections": reachable_connections,
            "unreachable_connections": unreachable_connections,
            "passes": routing_stats.passes,
            "nodes": routing_stats.nodes,
            "optimizer_improved": routing_stats.optimizer_improved,
            "optimizer_vias_saved": routing_stats.optimizer_vias_saved,
            "optimizer_candidates": routing_stats.optimizer_candidates,
            "optimizer_cost_before": routing_stats.optimizer_cost_before,
            "optimizer_cost_after": routing_stats.optimizer_cost_after,
            "fanout_vias": routing_stats.fanout_vias,
            "fanout_candidates": routing_stats.fanout_candidates,
            "fanout_skipped": routing_stats.fanout_skipped,
            "teardrops": routing_stats.teardrops,
            "teardrops_skipped": routing_stats.teardrops_skipped,
            "negotiation_rounds": routing_stats.negotiation_rounds,
            "negotiation_stopped": routing_stats.negotiation_stopped,
            "oscillation": routing_stats.oscillation.as_ref().map(|oscillation| {
                json!({
                    "pattern": oscillation.pattern.as_str(),
                    "round": oscillation.round,
                    "matches": oscillation.matches,
                    "failed_connections": oscillation.failed_connections,
                    "rounds_without_improvement": oscillation.rounds_without_improvement,
                })
            }),
            "window_repair_recovered": routing_stats.window_repair_recovered,
            "window_repair_alternate_recovered": routing_stats.window_repair_alternate_recovered,
            "dense_bus_recovered": routing_stats.dense_bus_recovered,
            "window_repair_variants": routing_stats
                .window_repair_variants
                .iter()
                .map(|variant| {
                    json!({
                        "variant": variant.variant,
                        "attempts": variant.attempts,
                        "recovered": variant.recovered,
                    })
                })
                .collect::<Vec<Value>>(),
            "present_congestion": routing_stats.present_congestion,
            "present_congestion_gated": routing_stats.present_congestion_gated,
            "present_congestion_history_cells": routing_stats.present_congestion_history_cells,
            "grid_pitch": routing_stats.grid_pitch,
            "grid_width": routing_stats.grid_width,
            "grid_height": routing_stats.grid_height,
            "grid_pitch_reason": routing_stats.grid_pitch_reason.as_str(),
            "gpu_maps": routing_stats.gpu_maps,
            "gpu_search": routing_stats.gpu_search.to_json(),
            "grid_refinements": routing_stats.grid_refinements,
            "grid_refinement_attempts": routing_stats.grid_refinement_attempts,
            "grid_refinement_skipped": routing_stats.grid_refinement_skipped,
            "sequential_retry_attempts": routing_stats.sequential_retry_attempts,
            "style_traces": routing_stats.style_traces,
            "portfolio": routing_stats
                .portfolio
                .as_ref()
                .map(crate::portfolio::PortfolioStats::to_json),
            "gcell": gcell_stats_json(routing_stats.gcell.as_ref()),
            "bga_escape": routing_stats
                .bga_escape
                .as_ref()
                .map(crate::bga::BgaEscapeStats::to_json),
            "diff_pairs": routing_stats
                .diff_pairs
                .as_ref()
                .map(crate::diff_pair::DiffPairReport::to_json),
            "rounds": routing_stats
                .rounds
                .iter()
                .map(|round| {
                    json!({
                        "round": round.round,
                        "passes": round.passes,
                        "end_routed": round.end_routed,
                        "best_routed": round.best_routed,
                        "stopped_by": round.stopped_by.as_str(),
                        "elapsed_ms": round.elapsed_ms,
                    })
                })
                .collect::<Vec<Value>>(),
        },
        "unrouted": unrouted,
        "pin_escape": pin_escape_json,
        "drc": drc_json,
        "fixed_copper": engine::fixed_copper_json(&fixed_copper),
        "wrote": {
            "session": if write_outputs { final_output } else { None },
            "drc": if write_outputs { final_drc_output } else { None },
            "placement_report": wrote_placement_report,
            "adjusted_dsn": wrote_adjusted_dsn,
            "adjusted_pcb": wrote_adjusted_pcb,
        },
        "requested_options": requested_options_json(
            &requested_config,
            requested_time_budget_ms,
            requested_memory_budget_mb,
        ),
        "effective_options": effective_options_json(
            &effective_config,
            effective_time_budget_ms,
            effective_memory_mb,
            &routing,
            &board,
            effective_threads,
            estimated_mb,
            memory_estimate,
            ses_verification_value.is_some(),
        ),
        "diagnostics": diagnostics_json(&diagnostics),
    });
    if include_session && let Some(text) = ses_text {
        summary["session"] = json!(text);
    }
    if verify_mode != verify::VerifySesMode::Never {
        summary["wrote"]["ses_verification"] = json!(wrote_ses_verification);
    }
    if let Some(value) = &ses_verification_value {
        summary["ses_verification"] = value.clone();
    }
    if let Some(placement_report) = &placement_report {
        summary["placement"] = placement_report.value().clone();
    }
    drop(permit);
    Ok(summary)
}

fn check_routed_board(
    board: &Board,
    routing: &crate::router::RoutingResult,
    options: &crate::router::RouterOptions,
) -> crate::drc::DrcReport {
    crate::drc::check_board_with_options(
        board,
        &routing.traces,
        &routing.vias,
        options.map.copper_to_edge,
        &options.dfm,
    )
}

fn cancelled_summary(board: &Board, config: &RouteConfig) -> Value {
    interrupted_summary(
        board,
        config,
        "cancelled",
        "cancelled",
        "cancelled_while_queued",
        "cancellation was requested while waiting for a job slot",
    )
}

fn stopped_summary(board: &Board, config: &RouteConfig) -> Value {
    interrupted_summary(
        board,
        config,
        "partial",
        "user_stop",
        "stopped_while_queued",
        "a graceful stop was requested while the job was waiting for a slot",
    )
}

fn interrupted_summary(
    board: &Board,
    config: &RouteConfig,
    status: &str,
    stop_reason: &str,
    diagnostic_code: &str,
    diagnostic_message: &str,
) -> Value {
    let mut effective_options = requested_options_json(config, None, None);
    if let Some(object) = effective_options.as_object_mut() {
        object.insert("verify_ses_ran".to_string(), json!(false));
    }
    json!({
        "status": status,
        "stop_reason": stop_reason,
        "success": false,
        "board": {
            "name": board.name,
            "layers": board.layers.len(),
            "nets": board.nets.len(),
            "pads": board.pads.len(),
        },
        "routing": {
            "connections": 0,
            "routed": 0,
            "unrouted": 0,
            "reachable_connections": 0,
            "unreachable_connections": 0,
            "passes": 0,
            "nodes": 0,
            "optimizer_improved": 0,
            "optimizer_vias_saved": 0,
            "optimizer_candidates": 0,
            "optimizer_cost_before": 0,
            "optimizer_cost_after": 0,
            "fanout_vias": 0,
            "fanout_candidates": 0,
            "fanout_skipped": 0,
            "teardrops": 0,
            "teardrops_skipped": 0,
            "negotiation_rounds": 0,
            "negotiation_stopped": null,
            "oscillation": null,
            "window_repair_recovered": 0,
            "window_repair_alternate_recovered": 0,
            "dense_bus_recovered": 0,
            "window_repair_variants": [],
            "present_congestion": false,
            "present_congestion_gated": false,
            "present_congestion_history_cells": 0,
            "grid_pitch": 0,
            "grid_width": 0,
            "grid_height": 0,
            "grid_pitch_reason": "adaptive",
            "gpu_maps": 0,
            "gpu_search": crate::gpu_search::GpuSearchStats::default().to_json(),
            "grid_refinements": 0,
            "grid_refinement_attempts": 0,
            "grid_refinement_skipped": 0,
            "sequential_retry_attempts": 0,
            "style_traces": 0,
            "gcell": null,
            "rounds": [],
        },
        "unrouted": [],
        "pin_escape": null,
        "drc": {
            "violations": [],
            "fixed_input_violations": [],
            "ignored_class_violations": [],
            "new_copper_violations": 0,
            "fixed_input_clearance_violations": 0,
            "same_footprint_violations": 0,
            "placement_fixable_violations": 0,
        },
        "fixed_copper": engine::fixed_copper_json(&FixedCopperSummary::default()),
        "wrote": {"session": null, "drc": null},
        "requested_options": requested_options_json(config, None, None),
        "effective_options": effective_options,
        "diagnostics": [{
            "code": diagnostic_code,
            "severity": "warning",
            "message": diagnostic_message,
        }],
    })
}

fn run_drc_tool(args: &Value) -> Result<Value, String> {
    let mut config = config_from_args(args)?;
    let ses_path = arg_str(args, "ses");
    let ses_text_inline = arg_str(args, "ses_text");
    if ses_path.is_some() && ses_text_inline.is_some() {
        return Err("'ses' and 'ses_text' are mutually exclusive; provide one".to_string());
    }
    let LoadedToolDesign {
        board,
        session_name,
        copper_to_edge_um: copper_override,
        mut diagnostics,
        fixed_copper,
        routing_intent,
        ..
    } = load_design(args, &config.fixed_copper_nets)?;
    config.routing_intent = routing_intent;
    if arg_f64(args, "copper_to_edge_um")?.is_none()
        && let Some(value) = copper_override
    {
        config.copper_to_edge_um = value;
    }
    config.validate()?;
    let options = config.to_router_options(&board);
    let verification = if let Some(path) = ses_path {
        let text =
            fs::read_to_string(path).map_err(|error| format!("cannot read {path}: {error}"))?;
        Some(verify::verify_ses(
            &board,
            &session_name,
            &config,
            &text,
            None,
        )?)
    } else if let Some(text) = ses_text_inline {
        Some(verify::verify_ses(
            &board,
            &session_name,
            &config,
            text,
            None,
        )?)
    } else {
        None
    };
    let report = if let Some(verification) = &verification {
        verification.report().clone()
    } else {
        let mut report = drc::check_board_with_options(
            &board,
            &[],
            &[],
            options.map.copper_to_edge,
            &options.dfm,
        );
        report.scope_ignored_classes_with_intent(
            &board,
            &config.ignore_net_classes,
            &config.routing_intent,
        );
        report
    };
    engine::append_drc_diagnostics(&board, &config, &report, &mut diagnostics);
    if let Some(verification) = &verification {
        diagnostics.extend(verification.diagnostics().iter().cloned());
    }
    let mut result = serde_json::from_str::<Value>(&report.to_json())
        .map_err(|error| format!("serialize DRC report: {error}"))?;
    result["diagnostics"] = json!(diagnostics_json(&diagnostics));
    result["fixed_copper"] = engine::fixed_copper_json(&fixed_copper);
    let mut effective_options = engine::drc_effective_options_json(&board, &config);
    if verification.is_some()
        && let Some(object) = effective_options.as_object_mut()
    {
        object.insert("verify_ses".to_string(), json!("always"));
        object.insert("verify_ses_ran".to_string(), json!(true));
    }
    result["effective_options"] = effective_options;
    if let Some(verification) = &verification {
        result["ses_verification"] = verification.to_json();
    }
    let output_path = arg_str(args, "output").map(str::to_string);
    let manifest_path = agent::manifest_output_path(args);
    if output_path.is_some() && output_path == manifest_path {
        return Err("'output' and 'manifest_output' must be different paths".to_string());
    }
    let reason_codes = agent::drc_reason_codes(&result);
    result["reason_codes"] = json!(reason_codes);
    result["wrote"] = json!({"output": output_path, "manifest": null});
    agent::attach_agent_metadata("drc", args, &mut result, &[])?;
    if let Some(path) = manifest_path {
        agent::write_manifest_file(&path, &result)?;
        result["wrote"]["manifest"] = json!(path);
    }
    if let Some(path) = output_path.as_deref() {
        write_json_file(path, &result)?;
    }
    Ok(result)
}

fn write_json_file(path: &str, value: &Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|error| format!("serialize JSON output: {error}"))?;
    fs::write(path, format!("{text}\n")).map_err(|error| format!("cannot write {path}: {error}"))
}

#[expect(
    clippy::too_many_lines,
    reason = "the preflight summary gathers all board counts and placement lists in one response"
)]
fn run_inspect_tool(args: &Value) -> Result<Value, String> {
    let fixed_copper_nets = fixed_copper_map_from_args(args)?;
    let LoadedToolDesign {
        board,
        copper_to_edge_um: copper_override,
        diagnostics,
        fixed_copper,
        routing_intent,
        ..
    } = load_design(args, &fixed_copper_nets)?;
    let mut profile_config = profile_config_from_args(args)?;
    profile_config.routing_intent = routing_intent;
    if let Some(value) = copper_override {
        profile_config.copper_to_edge_um = value;
    }
    let layout = profile::build_board_profile(&board, &profile_config, Some(&fixed_copper));
    let layers: Vec<Value> = board
        .layers
        .iter()
        .map(|layer| json!({"name": layer.name, "signal": layer.signal}))
        .collect();
    let classes: Vec<Value> = board
        .classes
        .iter()
        .map(|class| {
            json!({
                "name": class.name,
                "width": class.width,
                "clearance": class.clearance,
                "nets": class.nets.len(),
            })
        })
        .collect();
    let planes: Vec<Value> = board
        .planes
        .iter()
        .enumerate()
        .map(|(index, plane)| {
            json!({
                "index": index,
                "net": board.nets.get(plane.net).map_or("", |net| net.name.as_str()),
                "layer": board.layers.get(plane.layer).map_or("", |layer| layer.name.as_str()),
            })
        })
        .collect();
    let nets: Vec<Value> = board
        .nets
        .iter()
        .enumerate()
        .map(|(index, net)| {
            json!({
                "index": index,
                "name": net.name,
                "class": board.classes.get(net.class).map_or("", |class| class.name.as_str()),
                "pins": net.pins.len(),
            })
        })
        .collect();
    let placements: usize = board
        .components
        .iter()
        .map(|entry| entry.places.len())
        .sum();
    let physical_pads = board
        .pads
        .iter()
        .map(|pad| &pad.pin)
        .collect::<std::collections::HashSet<_>>()
        .len();
    let mut component_refs: Vec<String> = board
        .components
        .iter()
        .flat_map(|component| component.places.iter())
        .map(|place| place.reference.clone())
        .collect();
    component_refs.sort();
    component_refs.dedup();
    let mut locked_components: Vec<String> = board
        .components
        .iter()
        .flat_map(|component| component.places.iter())
        .filter(|place| place.fixed)
        .map(|place| place.reference.clone())
        .collect();
    locked_components.sort();
    locked_components.dedup();
    let mut result = json!({
        "name": board.name,
        "resolution": {
            "unit": board.resolution.unit.as_str(),
            "value": board.resolution.value,
        },
        "layers": layers,
        "nets": nets,
        "classes": classes,
        "pads": board.pads.len(),
        "vias": board.vias.len(),
        "planes": planes,
        "keepouts": board.keepouts.len(),
        "existing_traces": board.traces.len(),
        "existing_vias": board.placed_vias.len(),
        "components": board.components.len(),
        "placements": placements,
        "footprint_images": board.components.len(),
        "physical_pads": physical_pads,
        "pad_layer_shapes": board.pads.len(),
        "via_definitions": board.vias.len(),
        "placed_vias": board.placed_vias.len(),
        "component_refs": component_refs,
        "locked_components": locked_components,
        "fixed_copper": engine::fixed_copper_json(&fixed_copper),
        "diagnostics": diagnostics_json(&diagnostics),
        "layout": layout,
    });
    let reason_codes = agent::inspect_reason_codes(&result);
    result["reason_codes"] = json!(reason_codes);
    agent::attach_agent_metadata("inspect", args, &mut result, &[])?;
    Ok(result)
}

fn profile_reason_codes(profile: &Value) -> Vec<String> {
    let mut codes = Vec::new();
    let hard_ok = profile
        .pointer("/hard_gate/ok")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    codes.push(
        if hard_ok {
            "layout_profile_ok"
        } else {
            "layout_profile_blocked"
        }
        .to_string(),
    );
    if let Some(entries) = profile.get("reason_codes").and_then(Value::as_array) {
        for code in entries.iter().filter_map(Value::as_str) {
            if !codes.iter().any(|existing| existing == code) {
                codes.push(code.to_string());
            }
        }
    }
    if let Some(entries) = profile
        .pointer("/risk/reason_codes")
        .and_then(Value::as_array)
    {
        for code in entries.iter().filter_map(Value::as_str) {
            if !codes.iter().any(|existing| existing == code) {
                codes.push(code.to_string());
            }
        }
    }
    codes
}

fn profile_config_from_args(args: &Value) -> Result<RouteConfig, String> {
    let config = config_from_args(args)?;
    config.validate()?;
    Ok(config)
}

fn run_layout_profile_tool(args: &Value) -> Result<Value, String> {
    let fixed_copper_nets = fixed_copper_map_from_args(args)?;
    let LoadedToolDesign {
        board,
        copper_to_edge_um: copper_override,
        fixed_copper,
        routing_intent,
        ..
    } = load_design(args, &fixed_copper_nets)?;
    let mut config = profile_config_from_args(args)?;
    config.routing_intent = routing_intent;
    if arg_f64(args, "copper_to_edge_um")?.is_none()
        && let Some(value) = copper_override
    {
        config.copper_to_edge_um = value;
    }
    let profile = profile::build_board_profile_with_budget(
        &board,
        &config,
        Some(&fixed_copper),
        arg_u64(args, "time_budget_ms")?,
    );
    let output_path = arg_str(args, "output").map(str::to_string);
    let manifest_path = arg_str(args, "manifest_output").map(str::to_string);
    if output_path.is_some() && output_path == manifest_path {
        return Err("'output' and 'manifest_output' must be different paths".to_string());
    }
    let reason_codes = profile_reason_codes(&profile);
    let mut result = json!({
        "schema_version": agent::AGENT_SCHEMA_VERSION,
        "tool": "layout_profile",
        "reason_codes": reason_codes,
        "profile": profile,
        "wrote": {
            "output": output_path,
            "profile": output_path,
            "manifest": null,
        },
    });
    agent::attach_agent_metadata("layout_profile", args, &mut result, &[])?;
    if let Some(path) = manifest_path.as_deref() {
        agent::write_manifest_file(path, &result)?;
        result["wrote"]["manifest"] = json!(path);
    }
    if let Some(path) = output_path.as_deref() {
        write_json_file(path, &result)?;
    }
    Ok(result)
}

fn computed_drc_summary(board: &Board, config: &RouteConfig) -> Value {
    let options = config.to_router_options(board);
    let mut report =
        drc::check_board_with_options(board, &[], &[], options.map.copper_to_edge, &options.dfm);
    report.scope_ignored_classes_with_intent(
        board,
        &config.ignore_net_classes,
        &config.routing_intent,
    );
    let (resolved, total) = options.dfm.drill_coverage(board);
    json!({
        "included": true,
        "source": "computed",
        "clean": report.violations.is_empty(),
        "violations": report.violations.len(),
        "fixed_input_violations": report.fixed_input_violations.len(),
        "ignored_class_violations": report.ignored_class_violations.len(),
        "new_copper_violations": report.new_copper_violations(),
        "fixed_input_clearance_violations": report.fixed_input_clearance_violations(),
        "same_footprint_violations": report.same_footprint_violations(),
        "placement_fixable_violations": report.placement_fixable_violations(),
        "via_dfm_checked": resolved == total,
    })
}

fn run_review_tool(args: &Value) -> Result<Value, String> {
    let fixed_copper_nets = fixed_copper_map_from_args(args)?;
    let LoadedToolDesign {
        board,
        copper_to_edge_um: copper_override,
        fixed_copper,
        routing_intent,
        ..
    } = load_design(args, &fixed_copper_nets)?;
    let mut config = profile_config_from_args(args)?;
    config.routing_intent = routing_intent;
    if arg_f64(args, "copper_to_edge_um")?.is_none()
        && let Some(value) = copper_override
    {
        config.copper_to_edge_um = value;
    }
    let profile = profile::build_board_profile_with_budget(
        &board,
        &config,
        Some(&fixed_copper),
        arg_u64(args, "time_budget_ms")?,
    );
    let provided_drc = args.get("drc_result").is_some_and(Value::is_object);
    let include_drc = arg_bool(args, "include_drc")?.unwrap_or(true);
    let computed_drc = if include_drc && !provided_drc {
        Some(computed_drc_summary(&board, &config))
    } else {
        None
    };
    let mut result = agent::build_review_body(args, &profile, computed_drc.as_ref())?;
    let output_path = arg_str(args, "output").map(str::to_string);
    let profile_output = arg_str(args, "profile_output").map(str::to_string);
    let manifest_path = arg_str(args, "manifest_output").map(str::to_string);
    let paths = [
        ("output", output_path.as_deref()),
        ("profile_output", profile_output.as_deref()),
        ("manifest_output", manifest_path.as_deref()),
    ];
    for (index, (first_name, first)) in paths.iter().enumerate() {
        for (second_name, second) in paths.iter().skip(index + 1) {
            if first.is_some() && first == second {
                return Err(format!(
                    "'{first_name}' and '{second_name}' must be different paths"
                ));
            }
        }
    }
    let mut artifacts = Vec::new();
    if let Some(path) = profile_output.as_deref() {
        artifacts.push(agent::write_json_artifact("profile", path, &profile)?);
    }
    result["wrote"] = json!({
        "output": output_path,
        "profile": profile_output,
        "manifest": null,
    });
    agent::attach_agent_metadata("review", args, &mut result, &artifacts)?;
    if let Some(path) = manifest_path.as_deref() {
        agent::write_manifest_file(path, &result)?;
        result["wrote"]["manifest"] = json!(path);
    }
    if let Some(path) = output_path.as_deref() {
        write_json_file(path, &result)?;
    }
    Ok(result)
}

struct LoadedToolDesign {
    board: Board,
    session_name: String,
    copper_to_edge_um: Option<f64>,
    diagnostics: Vec<Diagnostic>,
    fixed_copper: FixedCopperSummary,
    routing_intent: RoutingIntent,
}

fn inline_routing_intent(args: &Value) -> Result<Option<RoutingIntent>, String> {
    let Some(value) = args.get("routing_intent") else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    RoutingIntent::parse_value(value, "routing_intent argument").map(Some)
}

fn load_design(
    args: &Value,
    fixed_copper_nets: &BTreeMap<String, String>,
) -> Result<LoadedToolDesign, String> {
    let inline_intent = inline_routing_intent(args)?;
    if let Some(path) = arg_str(args, "design") {
        let paths: Vec<PathBuf> = path
            .split('+')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(PathBuf::from)
            .collect();
        if paths.is_empty() {
            return Err("'design' must contain at least one path".to_string());
        }
        let loaded = engine::load_design_with_fixed_copper(&paths, fixed_copper_nets)?;
        let mut diagnostics = loaded.diagnostics;
        let mut routing_intent = loaded.routing_intent;
        if let Some(inline) = inline_intent {
            if routing_intent.is_declared() {
                return Err(
                    "routing intent is supplied both inline and by routing-intent.json; provide one"
                        .to_string(),
                );
            }
            diagnostics.retain(|diagnostic| !diagnostic.code.starts_with("routing_intent"));
            routing_intent = inline;
            diagnostics.push(routing_intent.loaded_diagnostic("routing_intent argument"));
            diagnostics.extend(routing_intent.diagnostics_for_board(&loaded.board));
        }
        return Ok(LoadedToolDesign {
            board: loaded.board,
            session_name: loaded.session_name,
            copper_to_edge_um: loaded.copper_to_edge_um,
            diagnostics,
            fixed_copper: loaded.fixed_copper,
            routing_intent,
        });
    }
    if let Some(text) = arg_str(args, "design_text") {
        let name = arg_str(args, "name").unwrap_or("design");
        let (board, mut diagnostics, fixed_copper) =
            engine::parse_board_text_with_fixed_copper(text, name, fixed_copper_nets)?;
        let routing_intent = inline_intent.unwrap_or_default();
        if routing_intent.is_declared() {
            diagnostics.push(routing_intent.loaded_diagnostic("routing_intent argument"));
        }
        diagnostics.extend(routing_intent.diagnostics_for_board(&board));
        return Ok(LoadedToolDesign {
            board,
            session_name: name.to_string(),
            copper_to_edge_um: None,
            diagnostics,
            fixed_copper,
            routing_intent,
        });
    }
    Err("tool requires 'design' (file path) or 'design_text'".to_string())
}

fn design_path_with_extension<'a>(paths: &'a [PathBuf], extension: &str) -> Option<&'a PathBuf> {
    paths.iter().find(|path| {
        path.extension()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case(extension))
    })
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

fn apply_dfm_args(args: &Value, config: &mut RouteConfig) -> Result<(), String> {
    if let Some(value) = arg_bool(args, "via_in_pad")? {
        config.via_in_pad = value;
    }
    if let Some(value) = arg_bool(args, "via_touching_pad")? {
        config.via_touching_pad = value;
    }
    if let Some(value) = arg_f64(args, "hole_to_hole_clearance_um")? {
        config.hole_to_hole_clearance_um = value;
    }
    if let Some(value) = arg_f64(args, "hole_clearance_um")? {
        config.hole_clearance_um = value;
    }
    if let Some(value) = arg_f64_map(args, "via_drills_um")? {
        config.via_drills_um = value;
    }
    if let Some(value) = arg_f64(args, "default_via_drill_um")? {
        config.default_via_drill_um = Some(value);
    }
    if let Some(value) = arg_str(args, "via_dfm_fixed_copper") {
        config.via_dfm_fixed_copper = value.to_string();
    }
    Ok(())
}

fn fixed_copper_map_from_args(args: &Value) -> Result<BTreeMap<String, String>, String> {
    let inline = match args.get("fixed_copper_nets") {
        None | Some(Value::Null) => BTreeMap::new(),
        Some(Value::Object(entries)) => {
            let mut map = BTreeMap::new();
            for (key, value) in entries {
                let Some(net) = value.as_str() else {
                    return Err("'fixed_copper_nets' values must be net name strings".to_string());
                };
                if key.trim().is_empty() {
                    return Err("'fixed_copper_nets' keys must be non-empty names".to_string());
                }
                if net.trim().is_empty() {
                    return Err(format!(
                        "'fixed_copper_nets' value for '{key}' must be a non-empty net name"
                    ));
                }
                map.insert(key.clone(), net.to_string());
            }
            map
        }
        Some(_) => {
            return Err("'fixed_copper_nets' must be an object mapping names to nets".to_string());
        }
    };
    let from_file = match arg_str(args, "fixed_copper_map") {
        Some(path) if !path.is_empty() => {
            Some(engine::load_fixed_copper_map_file(Path::new(path))?)
        }
        Some(_) => return Err("'fixed_copper_map' must be a non-empty path".to_string()),
        None => None,
    };
    engine::merge_fixed_copper_maps(inline, from_file)
}

fn arg_bool(args: &Value, key: &str) -> Result<Option<bool>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_bool()
            .map(Some)
            .ok_or_else(|| format!("'{key}' must be a boolean")),
    }
}

fn arg_verify_ses_mode(args: &Value, key: &str) -> Result<Option<verify::VerifySesMode>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(flag)) => Ok(Some(if *flag {
            verify::VerifySesMode::Always
        } else {
            verify::VerifySesMode::Never
        })),
        Some(Value::String(text)) => verify::VerifySesMode::parse(text).map(Some),
        Some(_) => Err(format!(
            "'{key}' must be a boolean or one of auto, always, never"
        )),
    }
}

fn arg_u32(args: &Value, key: &str) -> Result<Option<u32>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .and_then(|number| u32::try_from(number).ok())
            .map(Some)
            .ok_or_else(|| format!("'{key}' must be a non-negative integer")),
    }
}

fn arg_u64(args: &Value, key: &str) -> Result<Option<u64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("'{key}' must be a non-negative integer")),
    }
}

fn arg_f64(args: &Value, key: &str) -> Result<Option<f64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_f64()
            .map(Some)
            .ok_or_else(|| format!("'{key}' must be a number")),
    }
}

fn arg_f64_map(args: &Value, key: &str) -> Result<Option<BTreeMap<String, f64>>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(entries)) => {
            let mut result = BTreeMap::new();
            for (name, value) in entries {
                let Some(number) = value.as_f64() else {
                    return Err(format!("'{key}' values must be numbers"));
                };
                result.insert(name.clone(), number);
            }
            Ok(Some(result))
        }
        Some(_) => Err(format!("'{key}' must be an object of numbers")),
    }
}

fn arg_string_list(args: &Value, key: &str) -> Result<Option<Vec<String>>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            let mut result = Vec::with_capacity(items.len());
            for item in items {
                let Some(text) = item.as_str() else {
                    return Err(format!("'{key}' must contain only strings"));
                };
                result.push(text.to_string());
            }
            Ok(Some(result))
        }
        Some(_) => Err(format!("'{key}' must be an array of strings")),
    }
}

fn arg_f64_list(args: &Value, key: &str) -> Result<Option<Vec<f64>>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            let mut result = Vec::with_capacity(items.len());
            for item in items {
                let Some(number) = item.as_f64() else {
                    return Err(format!("'{key}' must contain only numbers"));
                };
                result.push(number);
            }
            Ok(Some(result))
        }
        Some(_) => Err(format!("'{key}' must be an array of numbers")),
    }
}

const USAGE: &str = "\
rurouting MCP server

USAGE:
  rurouting mcp                      newline-delimited JSON-RPC over stdio
  rurouting mcp --http <address>     stateless Streamable HTTP at POST /mcp
                                     (alias /v1/mcp; e.g. 127.0.0.1:8765)
  rurouting mcp --config <path>      optional rurouting-server/1 JSON config

SERVER OPTIONS (CLI values override --config):
  --max-connections <n>              maximum concurrent HTTP connections
  --max-body-bytes <n>               maximum HTTP request body bytes
  --max-header-bytes <n>             maximum HTTP header block bytes
  --socket-timeout-seconds <n>       HTTP read/write timeout
  --max-active-jobs <n>              concurrently running route jobs
  --max-queue-length <n>             waiting route jobs
  --max-total-threads <n>            global worker-thread budget
  --max-total-memory-mb <n>          soft global memory admission budget
  --max-job-time-budget-ms <n>       hard job wall-clock ceiling
  --default-job-time-budget-ms <n>   default job wall-clock budget
  --log-level <level>                stderr log level: error, warn, info, debug or trace
  --log-progress-interval-ms <n>     info routing heartbeat interval in ms (default 60000; 0 = off)
  --max-retained-jobs <n>            retained async jobs in memory (default 256)
  --artifact-dir <path>              hosted per-job artifact root; enables artifact jobs

TOOLS:
  route     route a DSN/KiCad design, optionally write SES/DRC files
  drc       run DRC on an existing design
  inspect   return a board summary
  layout_profile  read-only static BoardProfile (risk, density, escape, crossings)
  review    DSN routing review: decision, route plan/options/budget, next actions

HTTP ENDPOINTS:
  POST /mcp                           stateless synchronous MCP JSON-RPC
  POST /layout-feedback               synchronous static layout score/feedback (separate from /jobs routing)
  GET /health                         JSON capabilities, limits and job state
  GET /.well-known/agent.json         public server metadata
  POST /jobs                          submit an asynchronous route job
  GET /jobs/<id>                      job status, progress and result
  GET /jobs/<id>/artifacts            artifact manifest and download URLs
  GET /jobs/<id>/artifacts/<name>     download one artifact
  POST /jobs/<id>/stop                request graceful stop with saved outputs
  POST /jobs/<id>/cancel              request cooperative hard cancellation
";

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use serde_json::{Value, json};

    use super::{
        AsyncJob, JobAcquireError, JobLimiter, JobResources, JobTicket, LAYOUT_FEEDBACK_PATH,
        NotificationSink, PROTOCOL_VERSION, RequestContext, RouteLogger, ServerConfig, ServerState,
        ToolContext, cancellation_request_id, drc_tool_output_schema, handle_http,
        handle_http_with_state, handle_payload, handle_payload_with_context, has_extension,
        job_artifact_output_schema, job_artifacts_output_schema, job_snapshot_schema,
        prune_finished_jobs, route_output_schema, route_request_id, run_async_job,
        run_route_with_prepared, stop_job_id_from_path, validate_schema,
    };

    fn fixture(name: &str) -> String {
        format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))
    }

    fn hard_gate_reason_codes(profile: &Value) -> Vec<String> {
        let Some(reasons) = profile
            .pointer("/hard_gate/reasons")
            .and_then(Value::as_array)
        else {
            return Vec::new();
        };
        reasons
            .iter()
            .filter_map(|reason| reason.get("code").and_then(Value::as_str))
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn retained_job_cap_prunes_finished_jobs() {
        let mut jobs = HashMap::new();
        for index in 0..4 {
            let job = Arc::new(AsyncJob::new(format!("job-{index}")));
            job.finish(Ok(json!({"status": "completed"})));
            jobs.insert(format!("job-{index}"), job);
        }
        prune_finished_jobs(&mut jobs, 2);
        assert_eq!(jobs.len(), 2);
        assert!(jobs.values().all(|job| job.is_terminal()));
    }

    fn temp_dir(name: &str) -> Result<PathBuf, String> {
        let directory =
            std::env::temp_dir().join(format!("rurouting-mcp-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
        Ok(directory)
    }

    fn initialize_request(protocol_version: &str) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": protocol_version,
                "capabilities": {},
                "clientInfo": {"name": "rurouting-test", "version": "1.0.0"},
            },
        })
    }

    fn dispatch(request: &Value) -> Result<Value, String> {
        handle_payload(request).ok_or_else(|| "no response".to_string())
    }

    fn response_error(response: &Value) -> Result<(i64, String), String> {
        let error = response
            .get("error")
            .ok_or_else(|| format!("unexpected response: {response}"))?;
        let code = error
            .get("code")
            .and_then(Value::as_i64)
            .ok_or_else(|| "missing error code".to_string())?;
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing error message".to_string())?
            .to_string();
        Ok((code, message))
    }

    fn call_tool_result(name: &str, arguments: &Value) -> Result<Value, String> {
        let response = dispatch(&json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments},
        }))?;
        if let Some(error) = response.get("error") {
            return Err(format!("JSON-RPC error: {error}"));
        }
        response
            .get("result")
            .cloned()
            .ok_or_else(|| "missing result".to_string())
    }

    fn call_tool_with_context(
        context: &RequestContext,
        name: &str,
        arguments: &Value,
    ) -> Result<Value, String> {
        let request = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments},
        });
        let response = handle_payload_with_context(&request, context)
            .ok_or_else(|| "no response".to_string())?;
        if let Some(error) = response.get("error") {
            return Err(format!("JSON-RPC error: {error}"));
        }
        response
            .get("result")
            .cloned()
            .ok_or_else(|| "missing result".to_string())
    }

    fn wait_mcp_job(context: &RequestContext, job_id: &str) -> Result<Value, String> {
        for _ in 0..400 {
            let result = call_tool_with_context(context, "job_status", &json!({"job_id": job_id}))?;
            if result.get("isError") == Some(&json!(true)) {
                return Err(format!("job_status failed: {result}"));
            }
            let snapshot = result
                .get("structuredContent")
                .cloned()
                .ok_or_else(|| "job_status missing structuredContent".to_string())?;
            validate_schema(&job_snapshot_schema(), &snapshot, "job_status")?;
            let status = snapshot
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if matches!(status, "completed" | "partial" | "cancelled" | "failed") {
                return Ok(snapshot);
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        Err(format!("MCP job {job_id} did not finish"))
    }

    fn ses_mismatch_codes(structured: &Value) -> Vec<&str> {
        structured
            .pointer("/ses_verification/mismatches")
            .and_then(Value::as_array)
            .map_or_default(|items| {
                items
                    .iter()
                    .filter_map(|item| item.get("code").and_then(Value::as_str))
                    .collect()
            })
    }

    fn tool_definition(name: &str) -> Result<Value, String> {
        let response = dispatch(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {},
        }))?;
        response
            .pointer("/result/tools")
            .and_then(Value::as_array)
            .and_then(|tools| {
                tools
                    .iter()
                    .find(|tool| tool.get("name").and_then(Value::as_str) == Some(name))
            })
            .cloned()
            .ok_or_else(|| format!("missing tool {name}"))
    }

    fn http_exchange(request: &str) -> Result<String, String> {
        http_exchange_with_token(request, None)
    }

    fn http_exchange_with_token(request: &str, token: Option<&str>) -> Result<String, String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|error| error.to_string())?;
        let address = listener.local_addr().map_err(|error| error.to_string())?;
        let token = token.map(str::to_string);
        let server = std::thread::spawn(move || -> Result<(), String> {
            let (mut stream, _) = listener.accept().map_err(|error| error.to_string())?;
            handle_http(&mut stream, token.as_deref())
        });
        let mut client = TcpStream::connect(address).map_err(|error| error.to_string())?;
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .map_err(|error| error.to_string())?;
        client
            .set_write_timeout(Some(Duration::from_secs(5)))
            .map_err(|error| error.to_string())?;
        client
            .write_all(request.as_bytes())
            .map_err(|error| error.to_string())?;
        let _ = client.shutdown(std::net::Shutdown::Write);
        let mut response = Vec::new();
        client
            .read_to_end(&mut response)
            .map_err(|error| error.to_string())?;
        server
            .join()
            .map_err(|_| "HTTP test server panicked".to_string())??;
        String::from_utf8(response).map_err(|error| error.to_string())
    }

    fn http_exchange_with_state(request: &str, state: Arc<ServerState>) -> Result<String, String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|error| error.to_string())?;
        let address = listener.local_addr().map_err(|error| error.to_string())?;
        let server = std::thread::spawn(move || -> Result<(), String> {
            let (mut stream, _) = listener.accept().map_err(|error| error.to_string())?;
            handle_http_with_state(&mut stream, None, &state)
        });
        let mut client = TcpStream::connect(address).map_err(|error| error.to_string())?;
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .map_err(|error| error.to_string())?;
        client
            .set_write_timeout(Some(Duration::from_secs(5)))
            .map_err(|error| error.to_string())?;
        client
            .write_all(request.as_bytes())
            .map_err(|error| error.to_string())?;
        let _ = client.shutdown(std::net::Shutdown::Write);
        let mut response = Vec::new();
        client
            .read_to_end(&mut response)
            .map_err(|error| error.to_string())?;
        server
            .join()
            .map_err(|_| "HTTP test server panicked".to_string())??;
        String::from_utf8(response).map_err(|error| error.to_string())
    }

    fn http_request(method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> String {
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n",
            body.len()
        );
        for (name, value) in headers {
            request.push_str(name);
            request.push_str(": ");
            request.push_str(value);
            request.push_str("\r\n");
        }
        request.push_str("\r\n");
        request.push_str(body);
        request
    }

    fn split_http_response(response: &str) -> Result<(&str, &str), String> {
        response
            .split_once("\r\n\r\n")
            .ok_or_else(|| format!("malformed HTTP response: {response}"))
    }

    #[test]
    fn initialize_negotiates_version_and_requires_shape() -> Result<(), String> {
        let response = dispatch(&initialize_request(PROTOCOL_VERSION))?;
        let result = response
            .get("result")
            .ok_or_else(|| "missing initialize result".to_string())?;
        assert_eq!(
            result.get("protocolVersion").and_then(Value::as_str),
            Some(PROTOCOL_VERSION)
        );
        assert_eq!(
            result
                .pointer("/capabilities/tools/listChanged")
                .and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            result.pointer("/serverInfo/name").and_then(Value::as_str),
            Some("rurouting")
        );

        let older = dispatch(&initialize_request("2025-03-26"))?;
        assert_eq!(
            older
                .pointer("/result/protocolVersion")
                .and_then(Value::as_str),
            Some(PROTOCOL_VERSION)
        );

        let missing = dispatch(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "initialize",
            "params": {"protocolVersion": PROTOCOL_VERSION},
        }))?;
        let (code, message) = response_error(&missing)?;
        assert_eq!(code, -32_602);
        assert!(message.contains("capabilities"), "{message}");

        let mut invalid_client = initialize_request(PROTOCOL_VERSION);
        invalid_client["params"]["clientInfo"] = json!({"name": "test"});
        let response = dispatch(&invalid_client)?;
        let (code, message) = response_error(&response)?;
        assert_eq!(code, -32_602);
        assert!(message.contains("version"), "{message}");
        Ok(())
    }

    #[test]
    fn jsonrpc_classifies_requests_notifications_and_responses() -> Result<(), String> {
        let batch = dispatch(&json!([
            {"jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}}
        ]))?;
        let (code, message) = response_error(&batch)?;
        assert_eq!(code, -32_600);
        assert!(message.contains("batching"), "{message}");
        assert_eq!(batch.get("id"), Some(&Value::Null));

        let invalid_version = dispatch(&json!({
            "jsonrpc": "1.0",
            "id": 2,
            "method": "ping",
            "params": {},
        }))?;
        let (code, _) = response_error(&invalid_version)?;
        assert_eq!(code, -32_600);

        let unknown = dispatch(&json!({
            "jsonrpc": "2.0",
            "id": "abc",
            "method": "unknown/method",
            "params": {},
        }))?;
        let (code, message) = response_error(&unknown)?;
        assert_eq!(code, -32_601);
        assert_eq!(unknown.get("id"), Some(&json!("abc")));
        assert!(message.contains("unknown/method"), "{message}");

        let notification = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
        });
        assert!(handle_payload(&notification).is_none());

        let response = json!({"jsonrpc": "2.0", "id": 4, "result": {}});
        assert!(handle_payload(&response).is_none());

        let ping = dispatch(&json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "ping",
            "params": {},
        }))?;
        assert_eq!(ping.get("result"), Some(&json!({})));
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one fixture round-trips every new route policy option"
    )]
    fn route_exposes_cost_optimizer_grid_and_geometry_options() -> Result<(), String> {
        let result = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "gpu_adapter": "Auto Adapter",
                "gpu_backend": "dx12",
                "gpu_max_elements": 123_456,
                "gpu_max_tiles": 7_890,
                "gpu_policy": "always",
                "gpu_min_builds": 3,
                "gpu_auto_min_elements": 1_000,
                "gpu_auto_max_elements": 5_000,
                "via_cost": 100,
                "foreign_net_penalty": 300,
                "history_step": 20,
                "history_band_pitches": 4,
                "present_congestion": true,
                "present_congestion_weight": 24,
                "present_congestion_history_step": 6,
                "reachability_budget_cells": 0,
                "optimizer_via_penalty_pitches": 20,
                "optimizer_detour_threshold_percent": 25.0,
                "optimizer_no_via_retry": false,
                "adaptive_grid_pitch_divisor": 5.0,
                "adaptive_grid_pitch_min_um": 30.0,
                "adaptive_grid_pitch_max_um": 90.0,
                "grid_refinement_factor": 3,
                "sequential_retry_enabled": false,
                "pad_escape_width_um": 150.0,
                "refinement_threads": 2,
                "fanout_enabled": true,
                "fanout_min_distance_cells": 1,
                "fanout_max_distance_cells": 4,
                "teardrops_enabled": true,
                "teardrop_width_ratio": 3.0,
                "teardrop_length_ratio": 1.5,
                "teardrop_min_length_um": 10.0,
                "teardrop_max_length_um": 500.0,
                "teardrop_min_width_um": 5.0,
                "teardrop_max_width_um": 400.0,
                "octilinear_style_enabled": true,
                "octilinear_max_iterations": 1,
                "angle_restriction": "90_degree",
                "via_in_pad": true,
                "via_touching_pad": true,
                "hole_to_hole_clearance_um": 300.0,
                "hole_clearance_um": 150.0,
                "via_drills_um": {"unused_via": 200.0},
                "default_via_drill_um": 275.0,
            }),
        )?;
        let structured = result
            .get("structuredContent")
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(&route_output_schema(), structured, "route")?;
        for (key, expected) in [
            ("via_cost", 100_u64),
            ("foreign_net_penalty", 300),
            ("history_step", 20),
            ("history_band_pitches", 4),
            ("present_congestion_weight", 24),
            ("present_congestion_history_step", 6),
            ("reachability_budget_cells", 0),
            ("optimizer_via_penalty_pitches", 20),
            ("grid_refinement_factor", 3),
            ("refinement_threads", 2),
            ("fanout_min_distance_cells", 1),
            ("fanout_max_distance_cells", 4),
            ("octilinear_max_iterations", 1),
            ("gpu_max_elements", 123_456),
            ("gpu_max_tiles", 7_890),
            ("gpu_min_builds", 3),
            ("gpu_auto_min_elements", 1_000),
            ("gpu_auto_max_elements", 5_000),
        ] {
            assert_eq!(
                structured
                    .pointer(&format!("/requested_options/{key}"))
                    .and_then(Value::as_u64),
                Some(expected),
                "requested {key}"
            );
            assert_eq!(
                structured
                    .pointer(&format!("/effective_options/{key}"))
                    .and_then(Value::as_u64),
                Some(expected),
                "effective {key}"
            );
        }
        for (key, expected) in [
            ("optimizer_detour_threshold_percent", 25.0),
            ("adaptive_grid_pitch_divisor", 5.0),
            ("adaptive_grid_pitch_min_um", 30.0),
            ("adaptive_grid_pitch_max_um", 90.0),
            ("teardrop_width_ratio", 3.0),
            ("teardrop_length_ratio", 1.5),
            ("teardrop_min_length_um", 10.0),
            ("teardrop_max_length_um", 500.0),
            ("teardrop_min_width_um", 5.0),
            ("teardrop_max_width_um", 400.0),
            ("pad_escape_width_um", 150.0),
            ("hole_to_hole_clearance_um", 300.0),
            ("hole_clearance_um", 150.0),
            ("default_via_drill_um", 275.0),
        ] {
            assert_eq!(
                structured
                    .pointer(&format!("/requested_options/{key}"))
                    .and_then(Value::as_f64),
                Some(expected),
                "requested {key}"
            );
            assert_eq!(
                structured
                    .pointer(&format!("/effective_options/{key}"))
                    .and_then(Value::as_f64),
                Some(expected),
                "effective {key}"
            );
        }
        assert_eq!(
            structured
                .pointer("/effective_options/optimizer_no_via_retry")
                .and_then(Value::as_bool),
            Some(false)
        );
        for pointer in [
            "/requested_options/present_congestion",
            "/effective_options/present_congestion",
            "/routing/present_congestion",
        ] {
            assert_eq!(
                structured.pointer(pointer).and_then(Value::as_bool),
                Some(true),
                "{pointer}"
            );
        }
        for pointer in [
            "/effective_options/present_congestion_gated",
            "/routing/present_congestion_gated",
        ] {
            assert_eq!(
                structured.pointer(pointer).and_then(Value::as_bool),
                Some(false),
                "{pointer}"
            );
        }
        assert_eq!(
            structured
                .pointer("/effective_options/sequential_retry_enabled")
                .and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            structured
                .pointer("/effective_options/gpu_adapter")
                .and_then(Value::as_str),
            Some("Auto Adapter")
        );
        assert_eq!(
            structured
                .pointer("/effective_options/gpu_backend")
                .and_then(Value::as_str),
            Some("dx12")
        );
        assert_eq!(
            structured
                .pointer("/requested_options/gpu_policy")
                .and_then(Value::as_str),
            Some("always")
        );
        assert_eq!(
            structured
                .pointer("/effective_options/gpu_policy")
                .and_then(Value::as_str),
            Some("off"),
            "gpu_enabled=false forces the effective policy off"
        );
        assert_eq!(
            structured
                .pointer("/effective_options/angle_restriction")
                .and_then(Value::as_str),
            Some("90_degree")
        );
        for key in ["via_in_pad", "via_touching_pad"] {
            assert_eq!(
                structured
                    .pointer(&format!("/requested_options/{key}"))
                    .and_then(Value::as_bool),
                Some(true),
                "requested {key}"
            );
        }
        assert_eq!(
            structured
                .pointer("/requested_options/via_drills_um/unused_via")
                .and_then(Value::as_f64),
            Some(200.0)
        );
        let diagnostics = structured
            .get("diagnostics")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing diagnostics".to_string())?;
        for code in [
            "optimizer_summary",
            "fanout_summary",
            "teardrop_summary",
            "via_drill_mapping_unused",
        ] {
            assert!(
                diagnostics
                    .iter()
                    .any(|entry| entry.get("code").and_then(Value::as_str) == Some(code)),
                "missing {code} diagnostic"
            );
        }
        Ok(())
    }

    #[test]
    fn route_rejects_inconsistent_policy_ranges() -> Result<(), String> {
        let cases = [
            (
                json!({"design": fixture("two_pin.dsn"), "adaptive_grid_pitch_min_um": 100, "adaptive_grid_pitch_max_um": 50}),
                "adaptive_grid_pitch_max_um must not be below",
            ),
            (
                json!({"design": fixture("two_pin.dsn"), "fanout_min_distance_cells": 8, "fanout_max_distance_cells": 2}),
                "fanout_max_distance_cells must not be below",
            ),
            (
                json!({"design": fixture("two_pin.dsn"), "grid_refinement_factor": 1}),
                "grid_refinement_factor must be at least 2",
            ),
            (
                json!({"design": fixture("two_pin.dsn"), "teardrop_max_width_um": 10, "teardrop_min_width_um": 20}),
                "teardrop_max_width_um must not be below",
            ),
        ];
        for (arguments, expected) in cases {
            let response = dispatch(&json!({
                "jsonrpc": "2.0",
                "id": 9,
                "method": "tools/call",
                "params": {"name": "route", "arguments": arguments},
            }))?;
            let text = if let Some(error) = response.get("error") {
                error
                    .get("message")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("missing error message: {response}"))?
                    .to_string()
            } else {
                let result = response
                    .get("result")
                    .ok_or_else(|| format!("missing result: {response}"))?;
                assert_eq!(result.get("isError"), Some(&json!(true)), "{result}");
                result
                    .pointer("/content/0/text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing error text".to_string())?
                    .to_string()
            };
            assert!(text.contains(expected), "expected '{expected}' in '{text}'");
        }
        Ok(())
    }

    #[test]
    #[cfg(feature = "gpu")]
    fn route_reports_gpu_element_limit_fallback() -> Result<(), String> {
        let result = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "gpu_enabled": true,
                "gpu_max_elements": 1,
                "gpu_policy": "always",
            }),
        )?;
        let structured = result
            .get("structuredContent")
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(&route_output_schema(), structured, "route")?;
        assert_eq!(
            structured.pointer("/effective_options/gpu_selected_adapter"),
            Some(&Value::Null)
        );
        let reason = structured
            .pointer("/effective_options/gpu_fallback_reason")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing gpu_fallback_reason".to_string())?;
        assert!(
            reason.contains("gpu_max_elements 1"),
            "unexpected GPU fallback reason: {reason}"
        );
        let diagnostics = structured
            .get("diagnostics")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing diagnostics".to_string())?;
        assert!(diagnostics.iter().any(|entry| {
            entry.get("code").and_then(Value::as_str) == Some("gpu_fallback")
                && entry
                    .get("message")
                    .and_then(Value::as_str)
                    .is_some_and(|message| message.contains("gpu_max_elements 1"))
        }));
        Ok(())
    }

    #[test]
    #[cfg(feature = "gpu")]
    fn route_reports_auto_gpu_policy_skip() -> Result<(), String> {
        let result = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "gpu_enabled": true,
            }),
        )?;
        let structured = result
            .get("structuredContent")
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(&route_output_schema(), structured, "route")?;
        assert_eq!(
            structured
                .pointer("/effective_options/gpu_enabled")
                .and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            structured
                .pointer("/requested_options/gpu_policy")
                .and_then(Value::as_str),
            Some("auto")
        );
        assert_eq!(
            structured
                .pointer("/effective_options/gpu_policy")
                .and_then(Value::as_str),
            Some("auto")
        );
        assert_eq!(
            structured
                .pointer("/routing/gpu_maps")
                .and_then(Value::as_u64),
            Some(0),
            "a single-build board must stay on the CPU under auto"
        );
        assert_eq!(
            structured
                .pointer("/effective_options/gpu_used")
                .and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            structured
                .pointer("/effective_options/gpu_attempted")
                .and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            structured.pointer("/effective_options/gpu_fallback_reason"),
            Some(&Value::Null)
        );
        assert!(
            structured
                .pointer("/effective_options/gpu_policy_skips")
                .and_then(Value::as_u64)
                .is_some_and(|skips| skips >= 1)
        );
        let reason = structured
            .pointer("/effective_options/gpu_policy_reason")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing gpu_policy_reason".to_string())?;
        assert!(
            reason.contains("gpu_min_builds") || reason.contains("CPU"),
            "unexpected policy reason: {reason}"
        );
        let diagnostics = structured
            .get("diagnostics")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing diagnostics".to_string())?;
        assert!(diagnostics.iter().any(|entry| {
            entry.get("code").and_then(Value::as_str) == Some("gpu_policy_skipped")
                && entry
                    .get("message")
                    .and_then(Value::as_str)
                    .is_some_and(|message| message.contains("auto map policy"))
        }));
        Ok(())
    }
    #[test]
    fn route_reports_memory_estimate_breakdown() -> Result<(), String> {
        let result = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "memory_budget_mb": 256,
            }),
        )?;
        let structured = result
            .get("structuredContent")
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(&route_output_schema(), structured, "route")?;
        let breakdown = structured
            .pointer("/effective_options/memory_estimate_bytes")
            .and_then(Value::as_object)
            .ok_or_else(|| "missing memory_estimate_bytes".to_string())?;
        for field in ["maps", "history", "worker_search", "gpu_search", "fixed"] {
            assert!(
                breakdown.get(field).and_then(Value::as_u64).is_some(),
                "missing memory breakdown field {field}"
            );
        }
        assert!(
            structured
                .pointer("/effective_options/estimated_memory_mb")
                .and_then(Value::as_u64)
                .is_some()
        );
        Ok(())
    }

    #[test]
    fn route_reports_portfolio_options_stats_and_diagnostic() -> Result<(), String> {
        let result = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "portfolio_enabled": true,
                "portfolio_auto": false,
                "portfolio_variants": ["baseline", "gcell"],
                "portfolio_max_variants": 2,
            }),
        )?;
        let structured = result
            .get("structuredContent")
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(&route_output_schema(), structured, "route")?;
        assert_eq!(
            structured.pointer("/requested_options/portfolio_enabled"),
            Some(&json!(true))
        );
        assert_eq!(
            structured.pointer("/requested_options/portfolio_variants"),
            Some(&json!(["baseline", "gcell"]))
        );
        assert_eq!(
            structured.pointer("/requested_options/portfolio_max_variants"),
            Some(&json!(2))
        );
        assert_eq!(
            structured.pointer("/effective_options/portfolio_enabled"),
            Some(&json!(true))
        );
        assert_eq!(
            structured.pointer("/effective_options/portfolio_selected_variants"),
            Some(&json!(["baseline", "gcell"]))
        );
        assert_eq!(
            structured.pointer("/requested_options/portfolio_auto"),
            Some(&json!(false))
        );
        assert_eq!(
            structured.pointer("/effective_options/portfolio_policy"),
            Some(&json!("always"))
        );
        let portfolio = structured
            .pointer("/routing/portfolio")
            .and_then(Value::as_object)
            .ok_or_else(|| "missing routing.portfolio".to_string())?;
        assert_eq!(portfolio.get("variants_configured"), Some(&json!(2)));
        assert_eq!(portfolio.get("variants_run"), Some(&json!(2)));
        assert_eq!(portfolio.get("variants_skipped"), Some(&json!(0)));
        assert_eq!(portfolio.get("auto_mode"), Some(&json!(false)));
        assert_eq!(portfolio.get("auto_skip_reason"), Some(&Value::Null));
        assert_eq!(portfolio.get("variants_truncated"), Some(&json!(false)));
        assert_eq!(portfolio.get("champion_completed"), Some(&json!(true)));
        assert_eq!(portfolio.get("stop_reason"), Some(&Value::Null));
        assert_eq!(portfolio.get("winner"), Some(&json!("baseline")));
        assert_eq!(portfolio.get("winner_index"), Some(&json!(0)));
        let variants = portfolio
            .get("variants")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing portfolio variants".to_string())?;
        assert_eq!(variants.len(), 2);
        assert_eq!(variants[0].get("name"), Some(&json!("baseline")));
        assert_eq!(variants[0].get("gcell"), Some(&json!(false)));
        assert_eq!(variants[1].get("name"), Some(&json!("gcell")));
        assert_eq!(variants[1].get("gcell"), Some(&json!(true)));
        for variant in variants {
            assert_eq!(variant.get("gpu_search_enabled"), Some(&json!(false)));
            assert_eq!(variant.get("gpu_search_searches"), Some(&json!(0)));
            assert_eq!(variant.get("gpu_search_fields"), Some(&json!(0)));
            assert_eq!(variant.get("gpu_search_fallbacks"), Some(&json!(0)));
        }
        assert_eq!(portfolio.get("total_gpu_search_searches"), Some(&json!(0)));
        assert_eq!(portfolio.get("total_gpu_search_fields"), Some(&json!(0)));
        assert_eq!(portfolio.get("total_gpu_search_fallbacks"), Some(&json!(0)));
        assert_eq!(portfolio.get("total_gpu_search_ms"), Some(&json!(0)));
        let diagnostics = structured
            .get("diagnostics")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing diagnostics".to_string())?;
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.get("code").and_then(Value::as_str) == Some("portfolio_summary")
        }));
        Ok(())
    }

    #[test]
    fn route_portfolio_auto_gates_gcell_and_echoes_policy() -> Result<(), String> {
        let result = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "portfolio_enabled": "auto",
                "portfolio_variants": ["baseline", "gcell"],
                "portfolio_max_variants": 2,
            }),
        )?;
        let structured = result
            .get("structuredContent")
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(&route_output_schema(), structured, "route")?;
        assert_eq!(
            structured.pointer("/requested_options/portfolio_enabled"),
            Some(&json!(true))
        );
        assert_eq!(
            structured.pointer("/requested_options/portfolio_auto"),
            Some(&json!(true))
        );
        assert_eq!(
            structured.pointer("/effective_options/portfolio_policy"),
            Some(&json!("auto"))
        );
        let portfolio = structured
            .pointer("/routing/portfolio")
            .and_then(Value::as_object)
            .ok_or_else(|| "missing routing.portfolio".to_string())?;
        assert_eq!(portfolio.get("auto_mode"), Some(&json!(true)));
        assert_eq!(portfolio.get("variants_configured"), Some(&json!(2)));
        assert_eq!(portfolio.get("variants_run"), Some(&json!(1)));
        assert_eq!(portfolio.get("variants_skipped"), Some(&json!(1)));
        assert_eq!(
            portfolio.get("auto_skip_reason"),
            Some(&json!("small board with few connections"))
        );
        assert_eq!(portfolio.get("winner"), Some(&json!("baseline")));
        let variants = portfolio
            .get("variants")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing portfolio variants".to_string())?;
        assert_eq!(variants.len(), 1);
        assert_eq!(variants[0].get("name"), Some(&json!("baseline")));
        Ok(())
    }

    fn normalized_routing(mut routing: Value) -> Value {
        if let Some(rounds) = routing.get_mut("rounds").and_then(Value::as_array_mut) {
            for round in rounds {
                if let Some(object) = round.as_object_mut() {
                    object.remove("elapsed_ms");
                }
            }
        }
        if let Some(object) = routing.as_object_mut() {
            object.remove("portfolio");
        }
        routing
    }

    #[test]
    fn route_portfolio_baseline_only_matches_flag_off_output() -> Result<(), String> {
        let directory = temp_dir("portfolio-baseline")?;
        let off_output = directory.join("off.ses");
        let on_output = directory.join("on.ses");
        let off = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "output": off_output.to_string_lossy(),
                "portfolio_enabled": false,
            }),
        )?;
        let on = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "output": on_output.to_string_lossy(),
                "portfolio_enabled": true,
                "portfolio_auto": false,
                "portfolio_variants": ["baseline"],
                "portfolio_max_variants": 1,
            }),
        )?;
        let off_structured = off
            .get("structuredContent")
            .ok_or_else(|| "missing off structuredContent".to_string())?;
        let on_structured = on
            .get("structuredContent")
            .ok_or_else(|| "missing on structuredContent".to_string())?;
        validate_schema(&route_output_schema(), off_structured, "route")?;
        validate_schema(&route_output_schema(), on_structured, "route")?;
        assert_eq!(off_structured.get("status"), on_structured.get("status"));
        assert_eq!(
            off_structured.get("stop_reason"),
            on_structured.get("stop_reason")
        );
        assert_eq!(off_structured.get("success"), on_structured.get("success"));
        assert_eq!(off_structured.get("board"), on_structured.get("board"));
        assert_eq!(
            off_structured.get("unrouted"),
            on_structured.get("unrouted")
        );
        assert_eq!(off_structured.get("drc"), on_structured.get("drc"));
        assert_eq!(
            off_structured.get("pin_escape"),
            on_structured.get("pin_escape")
        );
        assert_eq!(
            off_structured.get("fixed_copper"),
            on_structured.get("fixed_copper")
        );
        let off_routing = off_structured
            .get("routing")
            .cloned()
            .ok_or_else(|| "missing off routing".to_string())?;
        let on_routing = on_structured
            .get("routing")
            .cloned()
            .ok_or_else(|| "missing on routing".to_string())?;
        assert!(off_routing.get("portfolio").is_some_and(Value::is_null));
        assert!(on_routing.get("portfolio").is_some_and(Value::is_object));
        assert_eq!(
            normalized_routing(off_routing),
            normalized_routing(on_routing)
        );
        let off_ses = fs::read(&off_output).map_err(|error| error.to_string())?;
        let on_ses = fs::read(&on_output).map_err(|error| error.to_string())?;
        assert_eq!(off_ses, on_ses, "baseline-only SES must match flag-off");
        Ok(())
    }

    #[test]
    fn route_portfolio_rejects_invalid_variants_and_limits() -> Result<(), String> {
        for (arguments, expected) in [
            (
                json!({"portfolio_enabled": true, "portfolio_variants": ["gcell"]}),
                "must start with 'baseline'",
            ),
            (
                json!({"portfolio_enabled": true, "portfolio_variants": ["baseline", "bogus"]}),
                "unknown portfolio variant",
            ),
            (
                json!({"portfolio_enabled": true, "portfolio_variants": ["baseline", "baseline"]}),
                "more than once",
            ),
            (
                json!({"portfolio_enabled": true, "portfolio_variants": []}),
                "at least one variant",
            ),
            (
                json!({"portfolio_enabled": true, "portfolio_max_variants": 9}),
                "between 1 and 8",
            ),
            (
                json!({"portfolio_enabled": false, "portfolio_auto": true}),
                "requires portfolio racing to be enabled",
            ),
        ] {
            let mut request =
                json!({"design": fixture("two_pin.dsn"), "max_threads": 1, "gpu_enabled": false});
            if let (Some(target), Some(extra)) = (request.as_object_mut(), arguments.as_object()) {
                for (key, value) in extra {
                    target.insert(key.clone(), value.clone());
                }
            }
            let result = call_tool_result("route", &request)?;
            assert_eq!(result.get("isError"), Some(&json!(true)), "{arguments}");
            let text = result
                .pointer("/content/0/text")
                .and_then(Value::as_str)
                .unwrap_or_default();
            assert!(text.contains(expected), "{arguments}: {text}");
        }
        Ok(())
    }

    #[test]
    fn route_portfolio_memory_estimate_reserves_retained_results() -> Result<(), String> {
        let off = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "memory_budget_mb": 256,
                "portfolio_enabled": false,
            }),
        )?;
        let race = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "memory_budget_mb": 256,
                "portfolio_enabled": true,
                "portfolio_variants": ["baseline", "gcell"],
                "portfolio_max_variants": 2,
            }),
        )?;
        let off_structured = off
            .get("structuredContent")
            .ok_or_else(|| "missing off structuredContent".to_string())?;
        let race_structured = race
            .get("structuredContent")
            .ok_or_else(|| "missing race structuredContent".to_string())?;
        let off_breakdown = off_structured
            .pointer("/effective_options/memory_estimate_bytes")
            .and_then(Value::as_object)
            .ok_or_else(|| "missing off memory estimate".to_string())?;
        let race_breakdown = race_structured
            .pointer("/effective_options/memory_estimate_bytes")
            .and_then(Value::as_object)
            .ok_or_else(|| "missing race memory estimate".to_string())?;
        for field in ["maps", "history", "worker_search", "fixed"] {
            assert_eq!(
                off_breakdown.get(field),
                race_breakdown.get(field),
                "sequential portfolio must not multiply {field}"
            );
        }
        assert_eq!(off_breakdown.get("portfolio"), Some(&json!(0)));
        assert_eq!(
            race_breakdown.get("portfolio"),
            Some(&json!(8 * 1024 * 1024_u64))
        );
        assert_eq!(off_breakdown.get("portfolio_variants"), Some(&json!(1)));
        assert_eq!(race_breakdown.get("portfolio_variants"), Some(&json!(2)));
        let off_mb = off_structured
            .pointer("/effective_options/estimated_memory_mb")
            .and_then(Value::as_u64)
            .ok_or_else(|| "missing off estimated memory".to_string())?;
        let race_mb = race_structured
            .pointer("/effective_options/estimated_memory_mb")
            .and_then(Value::as_u64)
            .ok_or_else(|| "missing race estimated memory".to_string())?;
        assert!(race_mb >= off_mb + 8, "{race_mb} vs {off_mb}");
        let baseline_only = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "memory_budget_mb": off_mb,
                "portfolio_enabled": true,
                "portfolio_variants": ["baseline"],
                "portfolio_max_variants": 1,
            }),
        )?;
        assert_eq!(baseline_only.get("isError"), Some(&json!(false)));
        let rejected = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "memory_budget_mb": off_mb,
                "portfolio_enabled": true,
                "portfolio_variants": ["baseline", "gcell"],
                "portfolio_max_variants": 2,
            }),
        )?;
        assert_eq!(rejected.get("isError"), Some(&json!(true)));
        let text = rejected
            .pointer("/content/0/text")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(
            text.contains("exceeds effective memory_budget_mb"),
            "{text}"
        );
        Ok(())
    }
    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one test validates every published tool schema and annotation"
    )]
    fn tools_list_publishes_schemas_and_annotations() -> Result<(), String> {
        for name in [
            "route",
            "drc",
            "inspect",
            "layout_profile",
            "review",
            "job_submit",
            "job_status",
            "job_stop",
            "job_cancel",
            "job_artifacts",
            "job_artifact",
        ] {
            let tool = tool_definition(name)?;
            assert!(tool.get("title").and_then(Value::as_str).is_some());
            assert!(tool.get("description").and_then(Value::as_str).is_some());
            let input = tool
                .get("inputSchema")
                .and_then(Value::as_object)
                .ok_or_else(|| format!("{name} missing inputSchema"))?;
            assert_eq!(input.get("type"), Some(&json!("object")));
            assert_eq!(input.get("additionalProperties"), Some(&json!(false)));
            if matches!(
                name,
                "route" | "drc" | "inspect" | "layout_profile" | "review"
            ) {
                assert!(input.contains_key("oneOf"), "{name} missing oneOf");
            }
            assert!(
                tool.get("outputSchema")
                    .and_then(Value::as_object)
                    .is_some(),
                "{name} missing outputSchema"
            );
            let annotations = tool
                .get("annotations")
                .and_then(Value::as_object)
                .ok_or_else(|| format!("{name} missing annotations"))?;
            for hint in [
                "readOnlyHint",
                "destructiveHint",
                "idempotentHint",
                "openWorldHint",
            ] {
                assert!(
                    annotations.get(hint).is_some_and(Value::is_boolean),
                    "{name} missing {hint}"
                );
            }
        }
        let job_submit = tool_definition("job_submit")?;
        assert!(
            job_submit
                .pointer("/inputSchema/properties/artifacts")
                .is_some()
        );
        for name in ["job_submit", "job_status", "job_stop", "job_cancel"] {
            assert!(
                tool_definition(name)?
                    .pointer("/outputSchema/properties/status")
                    .is_some(),
                "{name} output schema missing status"
            );
        }
        assert!(
            tool_definition("job_artifacts")?
                .pointer("/outputSchema/properties/artifacts")
                .is_some()
        );
        assert!(
            tool_definition("job_artifact")?
                .pointer("/outputSchema/properties/content")
                .is_some()
        );
        let inspect = tool_definition("inspect")?;
        assert_eq!(
            inspect
                .pointer("/annotations/readOnlyHint")
                .and_then(Value::as_bool),
            Some(true)
        );
        let route = tool_definition("route")?;
        assert_eq!(
            route
                .pointer("/inputSchema/properties/gpu_enabled/type")
                .and_then(Value::as_str),
            Some("boolean")
        );
        let required = route
            .pointer("/outputSchema/properties/routing/required")
            .and_then(Value::as_array)
            .ok_or("route output schema missing routing required fields")?;
        assert!(
            required.iter().any(|value| value == "gpu_maps"),
            "route output schema missing gpu_maps"
        );
        assert!(
            required.iter().any(|value| value == "grid_refinements"),
            "route output schema missing grid_refinements"
        );
        assert!(
            required
                .iter()
                .any(|value| value == "grid_refinement_attempts"),
            "route output schema missing grid_refinement_attempts"
        );
        assert!(
            required
                .iter()
                .any(|value| value == "grid_refinement_skipped"),
            "route output schema missing grid_refinement_skipped"
        );
        assert!(
            required.iter().any(|value| value == "negotiation_stopped"),
            "route output schema missing negotiation_stopped"
        );
        assert!(
            required.iter().any(|value| value == "present_congestion"),
            "route output schema missing present_congestion"
        );
        assert!(
            required
                .iter()
                .any(|value| value == "present_congestion_gated"),
            "route output schema missing present_congestion_gated"
        );
        assert!(
            required
                .iter()
                .any(|value| value == "present_congestion_history_cells"),
            "route output schema missing present_congestion_history_cells"
        );
        assert!(
            required.iter().any(|value| value == "rounds"),
            "route output schema missing rounds"
        );
        assert!(
            required.iter().any(|value| value == "style_traces"),
            "route output schema missing style_traces"
        );
        assert!(
            required.iter().any(|value| value == "gcell"),
            "route output schema missing gcell"
        );
        assert!(
            route
                .pointer("/outputSchema/properties/routing/properties/gcell")
                .is_some(),
            "route output schema missing gcell property"
        );
        assert_eq!(
            route
                .pointer("/outputSchema/properties/routing/properties/gpu_maps/type")
                .and_then(Value::as_str),
            Some("integer")
        );
        let layout_profile = tool_definition("layout_profile")?;
        assert_eq!(
            layout_profile
                .pointer("/annotations/readOnlyHint")
                .and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            layout_profile
                .pointer("/annotations/destructiveHint")
                .and_then(Value::as_bool),
            Some(false)
        );
        assert!(
            layout_profile
                .pointer("/inputSchema/properties/design")
                .is_some()
        );
        assert!(
            layout_profile
                .pointer("/outputSchema/properties/profile/required")
                .is_some()
        );
        let review = tool_definition("review")?;
        assert!(
            review
                .pointer("/inputSchema/properties/route_result")
                .is_some()
        );
        assert!(
            review
                .pointer("/inputSchema/properties/time_budget_ms")
                .is_some()
        );
        assert!(
            review
                .pointer("/outputSchema/properties/route_plan/required")
                .is_some()
        );
        assert!(
            review
                .pointer("/outputSchema/properties/decision/enum")
                .and_then(Value::as_array)
                .is_some_and(|values| values.len() == 4)
        );
        for name in ["route", "drc", "inspect", "layout_profile", "review"] {
            let tool = tool_definition(name)?;
            for field in ["schema_version", "reason_codes", "input", "manifest"] {
                assert!(
                    tool.pointer(&format!("/outputSchema/properties/{field}"))
                        .is_some(),
                    "{name} output schema missing {field}"
                );
            }
        }
        let config = super::config_from_args(&json!({"gpu_enabled": true}))?;
        assert!(config.gpu);
        let default_search = super::config_from_args(&json!({}))?;
        assert!(default_search.gpu_search_enabled);
        assert_eq!(default_search.gpu_search_policy, "auto");
        let legacy_search = super::config_from_args(&json!({"gpu_search_enabled": true}))?;
        assert!(legacy_search.gpu_search_enabled);
        assert_eq!(legacy_search.gpu_search_policy, "always");
        let off_search = super::config_from_args(&json!({"gpu_search_policy": "off"}))?;
        assert!(!off_search.gpu_search_enabled);
        assert_eq!(off_search.gpu_search_policy, "off");
        let auto_search = super::config_from_args(&json!({
            "gpu_search_enabled": true,
            "gpu_search_policy": "auto",
        }))?;
        assert!(auto_search.gpu_search_enabled);
        assert_eq!(auto_search.gpu_search_policy, "auto");
        for invalid in [
            json!({"gpu_search_policy": "sometimes"}),
            json!({"gpu_search_enabled": false, "gpu_search_policy": "always"}),
            json!({"gpu_search_enabled": true, "gpu_search_policy": "off"}),
        ] {
            assert!(
                super::config_from_args(&invalid).is_err(),
                "expected error for {invalid}"
            );
        }
        assert!(super::config_from_args(&json!({"gpu_policy": "sometimes"})).is_err());
        assert!(
            super::config_from_args(&json!({
                "gpu_auto_min_elements": 5,
                "gpu_auto_max_elements": 4,
            }))
            .is_err()
        );
        for property in [
            "max_grid_cells_per_layer",
            "max_grid_refinements",
            "stagnation_round_limit",
            "via_cost",
            "foreign_net_penalty",
            "present_congestion",
            "present_congestion_weight",
            "present_congestion_history_step",
            "optimizer_detour_threshold_percent",
            "adaptive_grid_pitch_divisor",
            "grid_refinement_factor",
            "fanout_max_distance_cells",
            "teardrop_width_ratio",
            "octilinear_max_iterations",
            "gpu_adapter",
            "gpu_backend",
            "gpu_max_elements",
            "gpu_max_tiles",
            "gpu_policy",
            "gpu_min_builds",
            "gpu_auto_min_elements",
            "gpu_auto_max_elements",
            "gpu_search_enabled",
            "gpu_search_policy",
            "gpu_search_min_nodes",
            "gpu_search_mode",
        ] {
            assert!(
                route
                    .pointer(&format!("/inputSchema/properties/{property}"))
                    .is_some(),
                "route input schema missing {property}"
            );
        }
        let job = super::job_file_schema();
        for property in [
            "schema",
            "design",
            "via_cost",
            "max_ripups",
            "max_grid_refinements",
            "ignore_net_classes",
            "gpu_max_elements",
            "octilinear_max_iterations",
        ] {
            assert!(
                job.pointer(&format!("/properties/{property}")).is_some(),
                "job schema missing {property}"
            );
        }
        Ok(())
    }

    #[test]
    fn tool_errors_separate_protocol_and_execution_failures() -> Result<(), String> {
        let cases = [
            ("route", json!({}), "design"),
            (
                "route",
                json!({"design": "a.dsn", "design_text": "(pcb)"}),
                "exactly one",
            ),
            (
                "route",
                json!({"design": "a.dsn", "typo": true}),
                "not allowed",
            ),
            (
                "route",
                json!({"design": "a.dsn", "max_passes": -1}),
                "at least 0",
            ),
            (
                "route",
                json!({"design": "a.dsn", "priority_net_classes": "default"}),
                "array",
            ),
            (
                "inspect",
                json!({"design": "a.dsn", "max_threads": 1}),
                "not allowed",
            ),
        ];
        for (tool, arguments, expected) in cases {
            let response = dispatch(&json!({
                "jsonrpc": "2.0",
                "id": 8,
                "method": "tools/call",
                "params": {"name": tool, "arguments": arguments},
            }))?;
            let (code, message) = response_error(&response)?;
            assert_eq!(code, -32_602, "{message}");
            assert!(
                message.contains(expected),
                "expected '{expected}' in '{message}'"
            );
        }

        let unknown_tool = dispatch(&json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {"name": "missing", "arguments": {}},
        }))?;
        let (code, message) = response_error(&unknown_tool)?;
        assert_eq!(code, -32_602);
        assert!(message.contains("Unknown tool"), "{message}");

        let missing_file = call_tool_result(
            "inspect",
            &json!({"design": "/nonexistent/rurouting-design.dsn"}),
        )?;
        assert_eq!(missing_file.get("isError"), Some(&json!(true)));
        assert!(missing_file.get("structuredContent").is_none());
        assert!(
            missing_file
                .pointer("/content/0/text")
                .and_then(Value::as_str)
                .is_some_and(|text| !text.is_empty())
        );

        let invalid_arguments = dispatch(&json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {"name": "inspect", "arguments": "not-an-object"},
        }))?;
        let (code, message) = response_error(&invalid_arguments)?;
        assert_eq!(code, -32_602);
        assert!(message.contains("must be object"), "{message}");
        Ok(())
    }

    #[test]
    fn tool_results_include_schema_valid_structured_content() -> Result<(), String> {
        for (name, arguments) in [
            (
                "route",
                json!({"design": fixture("two_pin.dsn"), "max_threads": 1, "include_session": true}),
            ),
            ("drc", json!({"design": fixture("two_pin.dsn")})),
            ("inspect", json!({"design": fixture("two_pin.dsn")})),
            ("layout_profile", json!({"design": fixture("two_pin.dsn")})),
            ("review", json!({"design": fixture("two_pin.dsn")})),
        ] {
            let result = call_tool_result(name, &arguments)?;
            assert_eq!(result.get("isError"), Some(&json!(false)));
            let structured = result
                .get("structuredContent")
                .ok_or_else(|| format!("{name} missing structuredContent"))?;
            let text = result
                .pointer("/content/0/text")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{name} missing text content"))?;
            let parsed: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
            assert_eq!(&parsed, structured);
            let tool = tool_definition(name)?;
            let output_schema = tool
                .get("outputSchema")
                .ok_or_else(|| format!("{name} missing outputSchema"))?;
            validate_schema(output_schema, structured, "structuredContent")?;
            match name {
                "route" => {
                    assert_eq!(
                        structured
                            .pointer("/routing/routed")
                            .and_then(Value::as_u64),
                        Some(1)
                    );
                    assert!(
                        structured
                            .pointer("/session")
                            .and_then(Value::as_str)
                            .is_some()
                    );
                }
                "drc" => {
                    assert!(
                        structured
                            .get("violations")
                            .and_then(Value::as_array)
                            .is_some()
                    );
                }
                "inspect" => {
                    assert_eq!(
                        structured.get("name").and_then(Value::as_str),
                        Some("two_pin")
                    );
                    assert!(
                        structured
                            .pointer("/layout/risk/tier")
                            .and_then(Value::as_str)
                            .is_some()
                    );
                }
                "layout_profile" => {
                    assert_eq!(
                        structured
                            .pointer("/profile/risk/tier")
                            .and_then(Value::as_str),
                        Some("low")
                    );
                    assert_eq!(
                        structured
                            .pointer("/profile/design/connections")
                            .and_then(Value::as_u64),
                        Some(1)
                    );
                }
                "review" => {
                    assert_eq!(
                        structured.get("decision").and_then(Value::as_str),
                        Some("route_now")
                    );
                }
                _ => {}
            }
        }
        Ok(())
    }

    #[test]
    fn inspect_and_drc_accept_ignore_net_classes() -> Result<(), String> {
        let args = json!({
            "design": fixture("two_pin.dsn"),
            "ignore_net_classes": ["default"],
        });
        let inspect = call_tool_result("inspect", &args)?;
        assert_eq!(inspect.get("isError"), Some(&json!(false)));
        let structured = inspect
            .get("structuredContent")
            .ok_or("inspect missing structuredContent")?;
        assert_eq!(
            structured
                .pointer("/layout/connectivity/connections")
                .and_then(Value::as_u64),
            Some(0)
        );
        let tool = tool_definition("inspect")?;
        let output_schema = tool
            .get("outputSchema")
            .ok_or("inspect missing outputSchema")?;
        validate_schema(output_schema, structured, "inspect")?;

        let drc = call_tool_result("drc", &args)?;
        assert_eq!(drc.get("isError"), Some(&json!(false)));
        let structured = drc
            .get("structuredContent")
            .ok_or("drc missing structuredContent")?;
        assert_eq!(
            structured
                .get("violations")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(0)
        );
        let ignored = structured
            .pointer("/effective_options/ignore_net_classes")
            .and_then(Value::as_array)
            .ok_or("drc effective_options missing ignore_net_classes")?;
        assert_eq!(ignored, &vec![json!("default")]);
        let tool = tool_definition("drc")?;
        let output_schema = tool.get("outputSchema").ok_or("drc missing outputSchema")?;
        validate_schema(output_schema, structured, "drc")?;
        Ok(())
    }

    #[test]
    fn inspect_accepts_inline_routing_intent() -> Result<(), String> {
        let inspect = call_tool_result(
            "inspect",
            &json!({
                "design": fixture("two_pin.dsn"),
                "routing_intent": {
                    "schema": "easyeda-routing-intent/1",
                    "pourNets": [{"net": "SIG", "routerAction": "do-not-route"}],
                    "fixedObstacleNets": []
                }
            }),
        )?;
        assert_eq!(inspect.get("isError"), Some(&json!(false)));
        let structured = inspect
            .get("structuredContent")
            .ok_or("inspect missing structuredContent")?;
        assert_eq!(
            structured
                .pointer("/layout/connectivity/connections")
                .and_then(Value::as_u64),
            Some(0),
            "inline pour net must not be a connection target"
        );
        assert_eq!(
            structured
                .pointer("/layout/connectivity/pour_deferred_nets/0")
                .and_then(Value::as_str),
            Some("SIG")
        );
        assert_eq!(
            structured
                .pointer("/layout/connectivity/routing_intent/schema")
                .and_then(Value::as_str),
            Some("easyeda-routing-intent/1")
        );
        let tool = tool_definition("inspect")?;
        let output_schema = tool
            .get("outputSchema")
            .ok_or("inspect missing outputSchema")?;
        validate_schema(output_schema, structured, "inspect")?;
        Ok(())
    }

    #[test]
    fn output_schemas_accept_violations_and_unrouted_entries() -> Result<(), String> {
        let violation = json!({
            "type": "clearance",
            "layer": "F.Cu",
            "net": "SIG",
            "net2": null,
            "item": "trace",
            "item2": "pad",
            "x": 10,
            "y": 20,
            "required": 30,
        });
        let drc_tool = tool_definition("drc")?;
        let drc_schema = drc_tool
            .get("outputSchema")
            .ok_or("drc missing outputSchema")?;
        let drc_result = call_tool_result("drc", &json!({"design": fixture("two_pin.dsn")}))?;
        let mut drc_structured = drc_result
            .get("structuredContent")
            .cloned()
            .ok_or("drc missing structuredContent")?;
        drc_structured["violations"] = json!([violation.clone()]);
        drc_structured["fixed_input_violations"] = json!([violation.clone()]);
        validate_schema(drc_schema, &drc_structured, "drc")?;
        let route_result = call_tool_result(
            "route",
            &json!({"design": fixture("two_pin.dsn"), "max_threads": 1}),
        )?;
        let mut structured = route_result
            .get("structuredContent")
            .cloned()
            .ok_or("route missing structuredContent")?;
        structured["drc"] = json!({
            "violations": [violation.clone()],
            "fixed_input_violations": [],
            "ignored_class_violations": [],
            "new_copper_violations": 0,
            "fixed_input_clearance_violations": 0,
            "same_footprint_violations": 0,
            "placement_fixable_violations": 0,
        });
        structured["unrouted"] = json!([
            {"net": "SIG", "from": "U1-1", "to": "U1-2"}
        ]);
        let route_tool = tool_definition("route")?;
        let route_schema = route_tool
            .get("outputSchema")
            .ok_or("route missing outputSchema")?;
        validate_schema(route_schema, &structured, "route")?;
        Ok(())
    }

    #[test]
    fn http_initialize_and_origin_policy() -> Result<(), String> {
        let body = serde_json::to_string(&initialize_request(PROTOCOL_VERSION))
            .map_err(|error| error.to_string())?;
        let request = http_request(
            "POST",
            "/mcp",
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json, text/event-stream"),
                ("Origin", "http://localhost:3000"),
                ("MCP-Protocol-Version", PROTOCOL_VERSION),
            ],
            &body,
        );
        let response = http_exchange(&request)?;
        let (head, response_body) = split_http_response(&response)?;
        assert!(head.starts_with("HTTP/1.1 200 OK"), "{head}");
        assert!(
            head.to_ascii_lowercase()
                .contains("access-control-allow-origin: http://localhost:3000"),
            "{head}"
        );
        assert!(
            head.to_ascii_lowercase()
                .contains("cache-control: no-store")
        );
        let parsed: Value =
            serde_json::from_str(response_body).map_err(|error| error.to_string())?;
        assert_eq!(
            parsed
                .pointer("/result/protocolVersion")
                .and_then(Value::as_str),
            Some(PROTOCOL_VERSION)
        );

        let disallowed_origin = http_exchange(&http_request(
            "POST",
            "/mcp",
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json"),
                ("Origin", "https://attacker.example"),
            ],
            &body,
        ))?;
        assert!(
            disallowed_origin.starts_with("HTTP/1.1 403 Forbidden"),
            "{disallowed_origin}"
        );

        let unsupported_version = http_exchange(&http_request(
            "POST",
            "/mcp",
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json"),
                ("MCP-Protocol-Version", "1999-01-01"),
            ],
            &body,
        ))?;
        assert!(
            unsupported_version.starts_with("HTTP/1.1 400 Bad Request"),
            "{unsupported_version}"
        );
        Ok(())
    }

    #[test]
    fn http_post_validation_and_jsonrpc_status() -> Result<(), String> {
        let body = serde_json::to_string(&initialize_request(PROTOCOL_VERSION))
            .map_err(|error| error.to_string())?;
        let wrong_type = http_exchange(&http_request(
            "POST",
            "/v1/mcp",
            &[
                ("Content-Type", "text/plain"),
                ("Accept", "application/json"),
            ],
            &body,
        ))?;
        assert!(
            wrong_type.starts_with("HTTP/1.1 415 Unsupported Media Type"),
            "{wrong_type}"
        );

        let wrong_accept = http_exchange(&http_request(
            "POST",
            "/mcp",
            &[
                ("Content-Type", "application/json"),
                ("Accept", "text/plain"),
            ],
            &body,
        ))?;
        assert!(
            wrong_accept.starts_with("HTTP/1.1 406 Not Acceptable"),
            "{wrong_accept}"
        );

        let parse_error = http_exchange(&http_request(
            "POST",
            "/mcp",
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json"),
            ],
            "{",
        ))?;
        assert!(
            parse_error.starts_with("HTTP/1.1 400 Bad Request"),
            "{parse_error}"
        );
        let (_, parse_body) = split_http_response(&parse_error)?;
        let parsed: Value = serde_json::from_str(parse_body).map_err(|error| error.to_string())?;
        assert_eq!(
            parsed.pointer("/error/code").and_then(Value::as_i64),
            Some(-32_700)
        );

        let batch_error = http_exchange(&http_request(
            "POST",
            "/mcp",
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json"),
            ],
            "[]",
        ))?;
        assert!(
            batch_error.starts_with("HTTP/1.1 400 Bad Request"),
            "{batch_error}"
        );
        let (_, batch_body) = split_http_response(&batch_error)?;
        let parsed: Value = serde_json::from_str(batch_body).map_err(|error| error.to_string())?;
        assert_eq!(
            parsed.pointer("/error/code").and_then(Value::as_i64),
            Some(-32_600)
        );

        let missing_length = http_exchange(
            "POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nAccept: application/json\r\n\r\n",
        )?;
        assert!(
            missing_length.starts_with("HTTP/1.1 411 Length Required"),
            "{missing_length}"
        );
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one scenario covers HTTP methods, preflight, health and agent-card capabilities"
    )]
    fn http_notifications_methods_and_preflight() -> Result<(), String> {
        let notification = http_exchange(&http_request(
            "POST",
            "/mcp",
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json"),
            ],
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        ))?;
        assert!(
            notification.starts_with("HTTP/1.1 202 Accepted"),
            "{notification}"
        );
        let (_, empty_body) = split_http_response(&notification)?;
        assert_eq!(empty_body, "");

        let get_mcp = http_exchange(&http_request("GET", "/mcp", &[], ""))?;
        assert!(
            get_mcp.starts_with("HTTP/1.1 405 Method Not Allowed"),
            "{get_mcp}"
        );
        assert!(
            get_mcp
                .to_ascii_lowercase()
                .contains("allow: post, options")
        );

        let delete_mcp = http_exchange(&http_request("DELETE", "/mcp", &[], ""))?;
        assert!(
            delete_mcp.starts_with("HTTP/1.1 405 Method Not Allowed"),
            "{delete_mcp}"
        );
        let get_feedback = http_exchange(&http_request("GET", LAYOUT_FEEDBACK_PATH, &[], ""))?;
        assert!(
            get_feedback.starts_with("HTTP/1.1 405 Method Not Allowed"),
            "{get_feedback}"
        );

        let health = http_exchange(&http_request("GET", "/health", &[], ""))?;
        assert!(health.starts_with("HTTP/1.1 200 OK"), "{health}");
        let (_, health_body) = split_http_response(&health)?;
        let health: Value = serde_json::from_str(health_body).map_err(|error| error.to_string())?;
        assert_eq!(health.get("status").and_then(Value::as_str), Some("ok"));
        assert!(health.get("gpu_compiled").is_some_and(Value::is_boolean));
        assert!(health.pointer("/limits/max_active_jobs").is_some());
        assert!(health.pointer("/limits/max_retained_jobs").is_some());
        assert!(health.pointer("/limits/max_job_config_bytes").is_some());
        assert!(health.pointer("/limits/max_server_config_bytes").is_some());
        assert!(health.pointer("/jobs/active_jobs").is_some());
        assert!(health.pointer("/jobs/retained_jobs").is_some());
        assert!(health.pointer("/jobs/max_retained_jobs").is_some());
        assert!(health.get("gpu").is_some_and(Value::is_object));
        assert_eq!(
            health
                .pointer("/capabilities/async_jobs")
                .and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            health
                .pointer("/capabilities/layout_feedback")
                .and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            health
                .pointer("/capabilities/layout_feedback_endpoint")
                .and_then(Value::as_str),
            Some(LAYOUT_FEEDBACK_PATH)
        );
        let health_tools = health
            .pointer("/capabilities/tools")
            .and_then(Value::as_array)
            .ok_or_else(|| "health missing tools".to_string())?;
        for tool in [
            "route",
            "drc",
            "inspect",
            "layout_profile",
            "review",
            "job_submit",
            "job_status",
            "job_stop",
            "job_cancel",
            "job_artifacts",
            "job_artifact",
        ] {
            assert!(
                health_tools
                    .iter()
                    .any(|entry| entry.as_str() == Some(tool)),
                "health tools missing {tool}"
            );
        }

        let card = http_exchange(&http_request("GET", "/.well-known/agent.json", &[], ""))?;
        let (_, card_body) = split_http_response(&card)?;
        let parsed: Value = serde_json::from_str(card_body).map_err(|error| error.to_string())?;
        assert_eq!(
            parsed.get("protocolVersion").and_then(Value::as_str),
            Some(PROTOCOL_VERSION)
        );
        assert_eq!(
            parsed.pointer("/endpoints/mcp").and_then(Value::as_str),
            Some("/mcp")
        );
        assert_eq!(
            parsed
                .pointer("/endpoints/artifacts")
                .and_then(Value::as_str),
            Some("/jobs/<id>/artifacts")
        );
        assert_eq!(
            parsed
                .pointer("/endpoints/layoutFeedback")
                .and_then(Value::as_str),
            Some(LAYOUT_FEEDBACK_PATH)
        );
        assert!(
            parsed
                .get("tools")
                .and_then(Value::as_array)
                .is_some_and(|tools| {
                    ["review", "job_submit", "job_status", "job_artifacts"]
                        .iter()
                        .all(|name| tools.iter().any(|tool| tool.as_str() == Some(name)))
                })
        );

        let preflight = http_exchange(&http_request(
            "OPTIONS",
            "/mcp",
            &[("Origin", "http://127.0.0.1:5173")],
            "",
        ))?;
        assert!(
            preflight.starts_with("HTTP/1.1 204 No Content"),
            "{preflight}"
        );
        assert!(
            preflight
                .to_ascii_lowercase()
                .contains("access-control-allow-origin: http://127.0.0.1:5173")
        );
        assert!(
            preflight
                .to_ascii_lowercase()
                .contains("access-control-allow-methods: post, options")
        );
        assert!(
            preflight
                .to_ascii_lowercase()
                .contains("access-control-allow-headers: content-type")
        );
        Ok(())
    }

    #[test]
    fn http_bearer_token_authentication() -> Result<(), String> {
        let body = serde_json::to_string(&initialize_request(PROTOCOL_VERSION))
            .map_err(|error| error.to_string())?;
        let request = http_request(
            "POST",
            "/mcp",
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json"),
            ],
            &body,
        );
        let unauthorized = http_exchange_with_token(&request, Some("secret-token"))?;
        assert!(
            unauthorized.starts_with("HTTP/1.1 401 Unauthorized"),
            "{unauthorized}"
        );
        assert!(
            unauthorized
                .to_ascii_lowercase()
                .contains("www-authenticate: bearer")
        );

        let wrong = http_request(
            "POST",
            "/mcp",
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json"),
                ("Authorization", "Bearer wrong-token"),
            ],
            &body,
        );
        let unauthorized = http_exchange_with_token(&wrong, Some("secret-token"))?;
        assert!(
            unauthorized.starts_with("HTTP/1.1 401 Unauthorized"),
            "{unauthorized}"
        );

        let authorized = http_request(
            "POST",
            "/mcp",
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json"),
                ("Authorization", "Bearer secret-token"),
            ],
            &body,
        );
        let response = http_exchange_with_token(&authorized, Some("secret-token"))?;
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");

        let jobs_unauthorized = http_exchange_with_token(
            &http_request("POST", "/jobs", &[], "{}"),
            Some("secret-token"),
        )?;
        assert!(
            jobs_unauthorized.starts_with("HTTP/1.1 401 Unauthorized"),
            "{jobs_unauthorized}"
        );
        let artifacts_unauthorized = http_exchange_with_token(
            &http_request("GET", "/jobs/1/artifacts", &[], ""),
            Some("secret-token"),
        )?;
        assert!(
            artifacts_unauthorized.starts_with("HTTP/1.1 401 Unauthorized"),
            "{artifacts_unauthorized}"
        );
        let feedback_unauthorized = http_exchange_with_token(
            &http_request("POST", LAYOUT_FEEDBACK_PATH, &[], "{}"),
            Some("secret-token"),
        )?;
        assert!(
            feedback_unauthorized.starts_with("HTTP/1.1 401 Unauthorized"),
            "{feedback_unauthorized}"
        );
        Ok(())
    }

    #[test]
    fn inspect_reports_unambiguous_counts_and_input_diagnostics() -> Result<(), String> {
        let design = r"(pcb count_test
  (resolution um 10)
  (unit um)
  (structure
    (layer F.Cu (type signal) (property (index 0)))
    (layer B.Cu (type signal) (property (index 1)))
    (boundary (path pcb 0 0 0 20000 0 20000 -20000 0 -20000 0 0))
    (boundary (path pcb 0 0 0 20000 0 20000 -20000 0 -20000 0 0))
    (snap 100)
    (rule (width 250) (clearance 200))
  )
  (placement
    (component Pkg
      (place U1 3000 -10000 front 0)
      (place U2 17000 -10000 front 0)
    )
  )
  (library
    (image Pkg
      (pin TH 1 0 0)
    )
    (padstack TH
      (shape (circle F.Cu 800))
      (shape (circle B.Cu 800))
      (attach off)
    )
  )
  (network
    (net SIG (pins U1-1 U2-1))
    (class default SIG (rule (width 250) (clearance 200)))
  )
)";
        let result = call_tool_result(
            "inspect",
            &json!({"design_text": design, "name": "count_test"}),
        )?;
        assert_eq!(result.get("isError"), Some(&json!(false)));
        let structured = result
            .get("structuredContent")
            .ok_or_else(|| "inspect result missing structuredContent".to_string())?;
        assert_eq!(
            structured.get("components").and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            structured.get("placements").and_then(Value::as_u64),
            Some(2)
        );
        assert_eq!(
            structured.get("footprint_images").and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            structured.get("physical_pads").and_then(Value::as_u64),
            Some(2)
        );
        assert_eq!(
            structured.get("pad_layer_shapes").and_then(Value::as_u64),
            Some(4)
        );
        assert_eq!(
            structured.get("via_definitions").and_then(Value::as_u64),
            Some(0)
        );
        assert_eq!(
            structured.get("placed_vias").and_then(Value::as_u64),
            Some(0)
        );
        let diagnostics = structured
            .get("diagnostics")
            .and_then(Value::as_array)
            .ok_or_else(|| "inspect result missing diagnostics".to_string())?;
        assert!(diagnostics.iter().any(|entry| {
            entry.get("code").and_then(Value::as_str) == Some("duplicate_outline_normalized")
        }));
        assert!(diagnostics.iter().any(|entry| {
            entry.get("code").and_then(Value::as_str) == Some("ignored_structure_construct")
        }));
        let schema = tool_definition("inspect")?
            .get("outputSchema")
            .cloned()
            .ok_or_else(|| "inspect tool missing outputSchema".to_string())?;
        validate_schema(&schema, structured, "inspect")?;
        Ok(())
    }

    #[test]
    fn route_reports_stagnation_stop_and_can_disable_it() -> Result<(), String> {
        let stopped = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "max_steps": 1,
                "negotiation_rounds": 4,
                "gpu_enabled": false,
            }),
        )?;
        let structured = stopped
            .get("structuredContent")
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(&route_output_schema(), structured, "route")?;
        assert_eq!(
            structured
                .pointer("/routing/negotiation_rounds")
                .and_then(Value::as_u64),
            Some(3)
        );
        assert_eq!(
            structured
                .pointer("/routing/negotiation_stopped")
                .and_then(Value::as_str),
            Some("stagnation")
        );
        let diagnostics = structured
            .get("diagnostics")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing diagnostics".to_string())?;
        assert!(diagnostics.iter().any(|entry| {
            entry.get("code").and_then(Value::as_str) == Some("negotiation_stagnated")
        }));

        let disabled = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "max_steps": 1,
                "negotiation_rounds": 4,
                "stagnation_round_limit": 0,
                "oscillation_detection": false,
                "gpu_enabled": false,
            }),
        )?;
        let structured = disabled
            .get("structuredContent")
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(&route_output_schema(), structured, "route")?;
        assert_eq!(
            structured
                .pointer("/routing/negotiation_rounds")
                .and_then(Value::as_u64),
            Some(4)
        );
        assert_eq!(
            structured.pointer("/routing/negotiation_stopped"),
            Some(&Value::Null)
        );
        let diagnostics = structured
            .get("diagnostics")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing diagnostics".to_string())?;
        assert!(!diagnostics.iter().any(|entry| {
            entry.get("code").and_then(Value::as_str) == Some("negotiation_stagnated")
        }));
        Ok(())
    }

    #[test]
    fn route_reports_oscillation_stop_and_can_disable_it() -> Result<(), String> {
        let oscillated = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "max_steps": 1,
                "negotiation_rounds": 6,
                "stagnation_round_limit": 0,
                "gpu_enabled": false,
            }),
        )?;
        let structured = oscillated
            .get("structuredContent")
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(&route_output_schema(), structured, "route")?;
        assert_eq!(
            structured
                .pointer("/routing/negotiation_rounds")
                .and_then(Value::as_u64),
            Some(3)
        );
        assert_eq!(
            structured
                .pointer("/routing/negotiation_stopped")
                .and_then(Value::as_str),
            Some("oscillation")
        );
        assert_eq!(
            structured
                .pointer("/routing/oscillation/pattern")
                .and_then(Value::as_str),
            Some("repeated")
        );
        assert_eq!(
            structured
                .pointer("/routing/oscillation/round")
                .and_then(Value::as_u64),
            Some(3)
        );
        assert_eq!(
            structured
                .pointer("/routing/oscillation/matches")
                .and_then(Value::as_u64),
            Some(2)
        );
        let diagnostics = structured
            .get("diagnostics")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing diagnostics".to_string())?;
        assert!(diagnostics.iter().any(|entry| {
            entry.get("code").and_then(Value::as_str) == Some("negotiation_oscillated")
        }));
        Ok(())
    }
    #[test]
    fn route_reports_round_diagnostics_and_round_policy_options() -> Result<(), String> {
        let result = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "max_passes": 0,
                "max_ripups": 0,
                "pass_no_progress_limit": 0,
                "pass_no_ripup_limit": 0,
                "pass_no_improvement_limit": 3,
                "cycle_detection": false,
                "keep_best_pass": true,
            }),
        )?;
        let structured = result
            .get("structuredContent")
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(&route_output_schema(), structured, "route")?;
        let rounds = structured
            .pointer("/routing/rounds")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing routing.rounds".to_string())?;
        assert_eq!(rounds.len(), 1);
        assert_eq!(
            rounds[0].get("stopped_by").and_then(Value::as_str),
            Some("completed")
        );
        assert_eq!(
            rounds[0].get("best_routed").and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(rounds[0].get("end_routed").and_then(Value::as_u64), Some(1));
        for (key, expected) in [
            ("max_passes", 0_u64),
            ("max_ripups", 0),
            ("pass_no_progress_limit", 0),
            ("pass_no_ripup_limit", 0),
            ("pass_no_improvement_limit", 3),
        ] {
            assert_eq!(
                structured
                    .pointer(&format!("/requested_options/{key}"))
                    .and_then(Value::as_u64),
                Some(expected),
                "requested {key}"
            );
            assert_eq!(
                structured
                    .pointer(&format!("/effective_options/{key}"))
                    .and_then(Value::as_u64),
                Some(expected),
                "effective {key}"
            );
        }
        for key in ["cycle_detection", "keep_best_pass"] {
            let expected = key == "keep_best_pass";
            assert_eq!(
                structured
                    .pointer(&format!("/effective_options/{key}"))
                    .and_then(Value::as_bool),
                Some(expected),
                "effective {key}"
            );
        }
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one test covers all log levels, round changes and round summaries"
    )]
    fn route_logger_bounds_progress_by_level() -> Result<(), String> {
        use std::sync::Arc;

        use crate::mcp_config::LogLevel;
        use crate::router::{RoundStats, RoundStopReason, RoutePhase, RouteProgress};

        fn capture(
            level: LogLevel,
            job_id: Option<&str>,
        ) -> (RouteLogger, Arc<Mutex<Vec<String>>>) {
            let lines = Arc::new(Mutex::new(Vec::new()));
            let captured = Arc::clone(&lines);
            let sink: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |line| {
                if let Ok(mut lines) = captured.lock() {
                    lines.push(line.to_string());
                }
            });
            let config = Arc::new(ServerConfig {
                log_level: level,
                ..ServerConfig::default()
            });
            (RouteLogger::with_sink(config, job_id, sink), lines)
        }

        let progress = |pass: u32| RouteProgress {
            phase: RoutePhase::Routing,
            round: Some(1),
            pass: Some(pass),
            refinement_level: None,
            routed: Some(usize::try_from(pass).unwrap_or(0)),
            best_routed: Some(usize::try_from(pass).unwrap_or(0)),
            connections: Some(3),
            elapsed_ms: u64::from(pass),
        };
        let (logger, lines) = capture(LogLevel::Info, Some("3"));
        logger.started("threads=1");
        for pass in 1..=3 {
            logger.progress(&progress(pass));
        }
        let snapshot = lines.lock().map_err(|_| "log lock poisoned")?.clone();
        assert_eq!(snapshot[0], "[job 3] started threads=1");
        assert_eq!(
            snapshot
                .iter()
                .filter(|line| line.contains("phase=routing"))
                .count(),
            1,
            "info must log a phase change once: {snapshot:?}"
        );
        logger.progress(&RouteProgress {
            round: Some(2),
            ..progress(1)
        });
        let snapshot = lines.lock().map_err(|_| "log lock poisoned")?.clone();
        assert_eq!(
            snapshot
                .iter()
                .filter(|line| line.contains("phase=routing"))
                .count(),
            2,
            "info must log an additional heartbeat on a round change: {snapshot:?}"
        );

        let (logger, lines) = capture(LogLevel::Debug, Some("4"));
        for pass in 1..=3 {
            logger.progress(&progress(pass));
        }
        let snapshot = lines.lock().map_err(|_| "log lock poisoned")?.clone();
        for pass in 1..=3 {
            assert!(
                snapshot
                    .iter()
                    .any(|line| line.contains(&format!("pass={pass}"))),
                "debug must include per-pass progress: {snapshot:?}"
            );
        }
        logger.round(&RoundStats {
            round: 1,
            passes: 3,
            end_routed: 2,
            best_routed: 3,
            stopped_by: RoundStopReason::Cycle,
            elapsed_ms: 12,
        });
        let snapshot = lines.lock().map_err(|_| "log lock poisoned")?.clone();
        assert!(
            snapshot.iter().any(|line| {
                line.contains("round=1 ended")
                    && line.contains("stopped_by=cycle")
                    && line.contains("best_routed=3")
            }),
            "debug must include one round-end summary: {snapshot:?}"
        );

        let (logger, lines) = capture(LogLevel::Trace, None);
        for pass in 1..=3 {
            logger.progress(&progress(pass));
        }
        let lines = lines.lock().map_err(|_| "log lock poisoned")?.clone();
        assert!(
            lines.iter().all(|line| line.starts_with("[route]")),
            "sync route logs use the route label: {lines:?}"
        );
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.contains("phase=routing"))
                .count(),
            3,
            "trace logs every progress event once: {lines:?}"
        );

        let (logger, lines) = capture(LogLevel::Warn, Some("5"));
        logger.started("threads=1");
        logger.progress(&progress(1));
        assert!(
            lines.lock().map_err(|_| "log lock poisoned")?.is_empty(),
            "warn must stay quiet for normal lifecycle messages"
        );
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one fixture covers path resolution, clamps, diagnostics and schema validation"
    )]
    fn job_config_resolves_relative_paths_and_clamps_server_limits() -> Result<(), String> {
        let directory = temp_dir("job-config")?;
        fs::copy(fixture("two_pin.dsn"), directory.join("design.dsn"))
            .map_err(|error| error.to_string())?;
        let job_path = directory.join("job.json");
        fs::write(
            &job_path,
            serde_json::to_string_pretty(&json!({
                "schema": "rurouting-job/1",
                "design": "design.dsn",
                "output": "out.ses",
                "drc_output": "out.drc.json",
                "max_threads": 8,
                "time_budget_ms": 100_000,
                "memory_budget_mb": 256,
                "gpu_enabled": false,
                "max_passes": 2,
                "negotiation_rounds": 1,
                "ignore_net_classes": ["SKIP"],
                "priority_net_classes": ["default"],
            }))
            .map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        let config = ServerConfig {
            max_total_threads: 2,
            max_job_time_budget_ms: Some(5000),
            max_total_memory_mb: Some(128),
            ..ServerConfig::default()
        };
        let context = RequestContext {
            server: Arc::new(ServerState::new(config)),
            cancel: Arc::new(AtomicBool::new(false)),
            notifications: None,
        };
        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "route",
                "arguments": {"job_config": job_path.to_string_lossy().into_owned()},
            },
        });
        let response = handle_payload_with_context(&request, &context)
            .ok_or_else(|| "no response".to_string())?;
        let result = response
            .get("result")
            .ok_or_else(|| "missing tool result".to_string())?;
        assert_eq!(result.get("isError"), Some(&json!(false)), "{result}");
        let structured = result
            .get("structuredContent")
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(&route_output_schema(), structured, "route")?;
        assert_eq!(
            structured.get("status").and_then(Value::as_str),
            Some("completed")
        );
        assert_eq!(
            structured.get("success").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            structured
                .pointer("/requested_options/max_threads")
                .and_then(Value::as_u64),
            Some(8)
        );
        assert_eq!(
            structured
                .pointer("/effective_options/max_threads")
                .and_then(Value::as_u64),
            Some(2)
        );
        assert_eq!(
            structured
                .pointer("/requested_options/time_budget_ms")
                .and_then(Value::as_u64),
            Some(100_000)
        );
        assert_eq!(
            structured
                .pointer("/effective_options/time_budget_ms")
                .and_then(Value::as_u64),
            Some(5_000)
        );
        assert_eq!(
            structured
                .pointer("/requested_options/memory_budget_mb")
                .and_then(Value::as_u64),
            Some(256)
        );
        assert_eq!(
            structured
                .pointer("/requested_options/ignore_net_classes")
                .and_then(Value::as_array)
                .and_then(|values| values.first())
                .and_then(Value::as_str),
            Some("SKIP")
        );
        assert_eq!(
            structured
                .pointer("/requested_options/priority_net_classes")
                .and_then(Value::as_array)
                .and_then(|values| values.first())
                .and_then(Value::as_str),
            Some("default")
        );
        assert_eq!(
            structured
                .pointer("/effective_options/memory_budget_mb")
                .and_then(Value::as_u64),
            Some(128)
        );
        let codes: Vec<&str> = structured
            .get("diagnostics")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing diagnostics".to_string())?
            .iter()
            .filter_map(|entry| entry.get("code").and_then(Value::as_str))
            .collect();
        for expected in [
            "max_threads_clamped",
            "time_budget_clamped",
            "memory_budget_clamped",
        ] {
            assert!(codes.contains(&expected), "missing {expected}: {codes:?}");
        }
        assert!(directory.join("out.ses").is_file());
        assert!(directory.join("out.drc.json").is_file());
        let wrote_session = structured
            .pointer("/wrote/session")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing wrote.session".to_string())?;
        assert!(wrote_session.ends_with("out.ses"), "{wrote_session}");
        let _ = fs::remove_dir_all(&directory);
        Ok(())
    }

    #[test]
    fn job_config_rejects_mixing_and_invalid_files() -> Result<(), String> {
        let directory = temp_dir("invalid-job")?;
        fs::copy(fixture("two_pin.dsn"), directory.join("design.dsn"))
            .map_err(|error| error.to_string())?;
        let valid = directory.join("valid.json");
        fs::write(
            &valid,
            serde_json::to_string(&json!({
                "schema": "rurouting-job/1",
                "design": "design.dsn",
            }))
            .map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        let mixed = call_tool_result(
            "route",
            &json!({
                "job_config": valid.to_string_lossy().into_owned(),
                "max_passes": 1,
            }),
        )?;
        assert_eq!(mixed.get("isError"), Some(&json!(true)));
        let text = mixed
            .pointer("/content/0/text")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(text.contains("job_config cannot be combined"), "{text}");

        let unknown = directory.join("unknown.json");
        fs::write(
            &unknown,
            serde_json::to_string(&json!({
                "schema": "rurouting-job/1",
                "design": "design.dsn",
                "typo": true,
            }))
            .map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        let result = call_tool_result(
            "route",
            &json!({"job_config": unknown.to_string_lossy().into_owned()}),
        )?;
        assert_eq!(result.get("isError"), Some(&json!(true)));
        let text = result
            .pointer("/content/0/text")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(
            text.contains("typo") || text.contains("not allowed"),
            "{text}"
        );

        let schema = directory.join("schema.json");
        fs::write(
            &schema,
            serde_json::to_string(&json!({
                "schema": "rurouting-job/2",
                "design": "design.dsn",
            }))
            .map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        let result = call_tool_result(
            "route",
            &json!({"job_config": schema.to_string_lossy().into_owned()}),
        )?;
        assert_eq!(result.get("isError"), Some(&json!(true)));
        let text = result
            .pointer("/content/0/text")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(text.contains("must be one of"), "{text}");
        let _ = fs::remove_dir_all(&directory);
        Ok(())
    }

    #[test]
    fn route_applies_server_default_budget_and_plus_joined_design_paths() -> Result<(), String> {
        let config = ServerConfig {
            default_job_time_budget_ms: Some(4000),
            max_job_time_budget_ms: Some(5000),
            ..ServerConfig::default()
        };
        let context = RequestContext {
            server: Arc::new(ServerState::new(config)),
            cancel: Arc::new(AtomicBool::new(false)),
            notifications: None,
        };
        let design = format!("{}+{}", fixture("two_pin.dsn"), fixture("two_pin.rules"));
        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "route",
                "arguments": {
                    "design": design,
                    "max_threads": 1,
                    "gpu_enabled": false,
                },
            },
        });
        let response = handle_payload_with_context(&request, &context)
            .ok_or_else(|| "no response".to_string())?;
        let result = response
            .get("result")
            .ok_or_else(|| "missing result".to_string())?;
        assert_eq!(result.get("isError"), Some(&json!(false)), "{result}");
        let structured = result
            .get("structuredContent")
            .ok_or_else(|| "missing structuredContent".to_string())?;
        assert_eq!(
            structured.get("status").and_then(Value::as_str),
            Some("completed")
        );
        assert_eq!(
            structured
                .pointer("/requested_options/time_budget_ms")
                .cloned()
                .unwrap_or(Value::Null),
            Value::Null
        );
        assert_eq!(
            structured
                .pointer("/effective_options/time_budget_ms")
                .and_then(Value::as_u64),
            Some(4000)
        );
        let codes: Vec<&str> = structured
            .get("diagnostics")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing diagnostics".to_string())?
            .iter()
            .filter_map(|entry| entry.get("code").and_then(Value::as_str))
            .collect();
        assert!(codes.contains(&"time_budget_defaulted"), "{codes:?}");
        validate_schema(&route_output_schema(), structured, "route")?;
        Ok(())
    }

    #[test]
    fn limiter_enforces_queue_thread_and_memory_caps() -> Result<(), String> {
        let config = ServerConfig {
            max_active_jobs: 1,
            max_queue_length: 1,
            max_total_threads: 4,
            max_total_memory_mb: Some(128),
            ..ServerConfig::default()
        };
        let limiter = ServerState::new(config).limiter.clone();
        let first = limiter
            .submit(JobResources {
                requested_threads: 4,
                requested_memory_mb: Some(128),
            })
            .map_err(|error| format!("{error:?}"))?;
        let JobTicket::Admitted(first) = first else {
            return Err("first job should be admitted".to_string());
        };
        assert_eq!(first.admission.threads, 4);
        assert_eq!(first.admission.memory_mb, Some(128));
        let second = limiter
            .submit(JobResources {
                requested_threads: 4,
                requested_memory_mb: Some(128),
            })
            .map_err(|error| format!("{error:?}"))?;
        let JobTicket::Queued { .. } = &second else {
            return Err("second job should be queued".to_string());
        };
        let third = limiter.submit(JobResources {
            requested_threads: 4,
            requested_memory_mb: Some(128),
        });
        assert!(matches!(third, Err(JobAcquireError::QueueFull(_))));
        drop(first);
        let second = JobLimiter::wait(second, None, None).map_err(|error| format!("{error:?}"))?;
        assert_eq!(second.admission.threads, 4);
        assert_eq!(second.admission.memory_mb, Some(128));
        drop(second);

        let clamped = ServerConfig {
            max_total_threads: 2,
            max_total_memory_mb: Some(64),
            ..ServerConfig::default()
        };
        let limiter = ServerState::new(clamped).limiter.clone();
        let ticket = limiter
            .submit(JobResources {
                requested_threads: 8,
                requested_memory_mb: Some(128),
            })
            .map_err(|error| format!("{error:?}"))?;
        let JobTicket::Admitted(permit) = ticket else {
            return Err("clamped job should be admitted".to_string());
        };
        assert_eq!(permit.admission.threads, 2);
        assert!(permit.admission.thread_reason.is_some());
        assert_eq!(permit.admission.memory_mb, Some(64));
        assert!(permit.admission.memory_reason.is_some());
        Ok(())
    }

    #[test]
    fn limiter_wait_cancels_a_queued_job() -> Result<(), String> {
        let config = ServerConfig {
            max_active_jobs: 1,
            max_queue_length: 1,
            max_total_threads: 1,
            ..ServerConfig::default()
        };
        let limiter = ServerState::new(config).limiter.clone();
        let first = limiter
            .submit(JobResources {
                requested_threads: 1,
                requested_memory_mb: None,
            })
            .map_err(|error| format!("{error:?}"))?;
        let JobTicket::Admitted(_permit) = first else {
            return Err("first job should be admitted".to_string());
        };
        let second = limiter
            .submit(JobResources {
                requested_threads: 1,
                requested_memory_mb: None,
            })
            .map_err(|error| format!("{error:?}"))?;
        let cancel = AtomicBool::new(true);
        let result = JobLimiter::wait(second, Some(&cancel), None);
        assert!(matches!(result, Err(JobAcquireError::Cancelled)));
        assert_eq!(limiter.snapshot().get("queued_jobs"), Some(&json!(0)));
        Ok(())
    }

    #[test]
    fn route_rejects_memory_budget_below_preflight_estimate() -> Result<(), String> {
        let config = ServerConfig {
            max_total_memory_mb: Some(1),
            ..ServerConfig::default()
        };
        let context = RequestContext {
            server: Arc::new(ServerState::new(config)),
            cancel: Arc::new(AtomicBool::new(false)),
            notifications: None,
        };
        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "route",
                "arguments": {
                    "design": fixture("two_pin.dsn"),
                    "max_threads": 1,
                    "gpu_enabled": false,
                },
            },
        });
        let response = handle_payload_with_context(&request, &context)
            .ok_or_else(|| "no response".to_string())?;
        let result = response
            .get("result")
            .ok_or_else(|| "missing result".to_string())?;
        assert_eq!(result.get("isError"), Some(&json!(true)));
        let text = result
            .pointer("/content/0/text")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(
            text.contains("exceeds effective memory_budget_mb"),
            "{text}"
        );
        Ok(())
    }

    #[test]
    fn cancelled_route_returns_structured_cancelled_status() -> Result<(), String> {
        let context = RequestContext {
            server: ServerState::default_state(),
            cancel: Arc::new(AtomicBool::new(true)),
            notifications: None,
        };
        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "route",
                "arguments": {"design": fixture("two_pin.dsn"), "max_threads": 1},
            },
        });
        let response = handle_payload_with_context(&request, &context)
            .ok_or_else(|| "no response".to_string())?;
        let result = response
            .get("result")
            .ok_or_else(|| "missing result".to_string())?;
        assert_eq!(result.get("isError"), Some(&json!(false)));
        let structured = result
            .get("structuredContent")
            .ok_or_else(|| "missing structuredContent".to_string())?;
        assert_eq!(
            structured.get("status").and_then(Value::as_str),
            Some("cancelled")
        );
        assert_eq!(
            structured.get("success").and_then(Value::as_bool),
            Some(false)
        );
        let codes: Vec<&str> = structured
            .get("diagnostics")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing diagnostics".to_string())?
            .iter()
            .filter_map(|entry| entry.get("code").and_then(Value::as_str))
            .collect();
        assert!(codes.contains(&"cancelled"), "{codes:?}");
        validate_schema(&route_output_schema(), structured, "route")?;
        Ok(())
    }

    #[test]
    fn route_emits_bounded_progress_notifications() -> Result<(), String> {
        let messages = Arc::new(Mutex::new(Vec::new()));
        let collected = Arc::clone(&messages);
        let sink: NotificationSink = Arc::new(move |message| {
            if let Ok(mut entries) = collected.lock() {
                entries.push(message);
            }
        });
        let context = RequestContext {
            server: ServerState::default_state(),
            cancel: Arc::new(AtomicBool::new(false)),
            notifications: Some(sink),
        };
        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "route",
                "arguments": {
                    "design": fixture("two_pin.dsn"),
                    "max_threads": 1,
                },
                "_meta": {"progressToken": "progress-1"},
            },
        });
        let response = handle_payload_with_context(&request, &context)
            .ok_or_else(|| "no response".to_string())?;
        assert_eq!(
            response.pointer("/result/isError").and_then(Value::as_bool),
            Some(false)
        );
        let entries = messages
            .lock()
            .map_err(|_| "progress message lock poisoned".to_string())?;
        assert!(!entries.is_empty(), "expected progress notifications");
        assert!(
            entries.len() < 100,
            "progress was not bounded: {}",
            entries.len()
        );
        for (index, message) in entries.iter().enumerate() {
            assert_eq!(
                message.get("method").and_then(Value::as_str),
                Some("notifications/progress")
            );
            assert_eq!(
                message
                    .pointer("/params/progressToken")
                    .and_then(Value::as_str),
                Some("progress-1")
            );
            assert_eq!(
                message.pointer("/params/progress").and_then(Value::as_u64),
                Some(u64::try_from(index + 1).unwrap_or(u64::MAX))
            );
            assert!(
                message
                    .pointer("/params/message")
                    .and_then(Value::as_str)
                    .is_some_and(|text| text.starts_with("phase="))
            );
        }
        Ok(())
    }

    #[test]
    fn route_time_budget_returns_partial_snapshot() -> Result<(), String> {
        let result = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "grid_pitch_um": 20,
                "time_budget_ms": 1,
            }),
        )?;
        assert_eq!(result.get("isError"), Some(&json!(false)), "{result}");
        let structured = result
            .get("structuredContent")
            .ok_or_else(|| "missing structuredContent".to_string())?;
        assert_eq!(
            structured.get("status").and_then(Value::as_str),
            Some("partial"),
            "{structured}"
        );
        assert_eq!(
            structured.get("success").and_then(Value::as_bool),
            Some(false)
        );
        let codes: Vec<&str> = structured
            .get("diagnostics")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing diagnostics".to_string())?
            .iter()
            .filter_map(|entry| entry.get("code").and_then(Value::as_str))
            .collect();
        assert!(codes.contains(&"time_budget_exhausted"), "{codes:?}");
        if structured
            .pointer("/routing/unrouted")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            > 0
        {
            assert!(
                codes.contains(&"fallback_skipped_time_budget"),
                "time-budget fallback skip must be reported: {codes:?}"
            );
        }
        assert_eq!(
            structured
                .pointer("/effective_options/time_budget_ms")
                .and_then(Value::as_u64),
            Some(1)
        );
        let rounds = structured
            .pointer("/routing/rounds")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing routing.rounds".to_string())?;
        for round in rounds {
            let best = round
                .get("best_routed")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let end = round.get("end_routed").and_then(Value::as_u64).unwrap_or(0);
            assert!(
                best >= end,
                "best_routed {best} < end_routed {end}: {round}"
            );
        }
        validate_schema(&route_output_schema(), structured, "route")?;
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one test covers initialize instructions and descriptions for all five public tools"
    )]
    fn instructions_and_tool_descriptions_cover_safe_workflow() -> Result<(), String> {
        let response = dispatch(&initialize_request(PROTOCOL_VERSION))?;
        let instructions = response
            .pointer("/result/instructions")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing initialize instructions".to_string())?
            .to_lowercase();
        for term in [
            "inspect first",
            "drc",
            "unrouted",
            "drc.violations",
            "server os",
            "job_config",
            "time_budget_ms",
            "partial",
            "cancel",
            "deterministic",
            "manufacturing sign-off",
            "fixed_copper_exported_as_keepout",
            "via_cost",
            "optimizer_detour_threshold_percent",
            "teardrop_width_ratio",
            "gpu_fallback_reason",
            "max_retained_jobs",
            "layout_profile",
            "layout_score",
            "layout-feedback",
            "route jobs only",
            "route_with_tuning",
            "manifest",
            "artifact",
            "job_submit",
            "job_status",
            "job_stop",
            "job_cancel",
            "job_artifacts",
            "job_artifact",
        ] {
            assert!(instructions.contains(term), "instructions missing '{term}'");
        }
        for (name, terms) in [
            (
                "job_submit",
                &["asynchronous", "job_status", "artifact"][..],
            ),
            ("job_status", &["job_submit", "result"][..]),
            ("job_stop", &["graceful stop"][..]),
            ("job_cancel", &["cancellation"][..]),
            ("job_artifacts", &["manifest"][..]),
            ("job_artifact", &["content"][..]),
        ] {
            let description = tool_definition(name)?
                .get("description")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{name} missing description"))?
                .to_lowercase();
            for term in terms {
                assert!(
                    description.contains(term),
                    "{name} description missing '{term}'"
                );
            }
        }
        let route = tool_definition("route")?;
        let route_description = route
            .get("description")
            .and_then(Value::as_str)
            .ok_or_else(|| "route missing description".to_string())?
            .to_lowercase();
        for term in [
            "synchronous",
            "long-running",
            "unrouted",
            "drc.violations",
            "partial",
            "requested/effective",
            "cost-model",
            "adaptive-grid",
            "gpu policy",
        ] {
            assert!(
                route_description.contains(term),
                "route description missing '{term}'"
            );
        }
        let drc = tool_definition("drc")?;
        assert!(
            drc.get("description")
                .and_then(Value::as_str)
                .is_some_and(|text| text.to_lowercase().contains("without routing"))
        );
        let inspect = tool_definition("inspect")?;
        let inspect_description = inspect
            .get("description")
            .and_then(Value::as_str)
            .ok_or_else(|| "inspect missing description".to_string())?
            .to_lowercase();
        for term in ["preflight", "physical_pads", "via_definitions"] {
            assert!(
                inspect_description.contains(term),
                "inspect description missing '{term}'"
            );
        }
        let layout_profile = tool_definition("layout_profile")?;
        let layout_description = layout_profile
            .get("description")
            .and_then(Value::as_str)
            .ok_or_else(|| "layout_profile missing description".to_string())?
            .to_lowercase();
        for term in [
            "read-only",
            "hard-gate",
            "escape",
            "infeasibility",
            "layout_score",
        ] {
            assert!(
                layout_description.contains(term),
                "layout_profile description missing '{term}'"
            );
        }
        let review = tool_definition("review")?;
        let review_description = review
            .get("description")
            .and_then(Value::as_str)
            .ok_or_else(|| "review missing description".to_string())?
            .to_lowercase();
        for term in [
            "route_plan",
            "next_actions",
            "no placement",
            "route_with_tuning",
            "layout_score",
        ] {
            assert!(
                review_description.contains(term),
                "review description missing '{term}'"
            );
        }
        let route_input = route
            .get("inputSchema")
            .ok_or_else(|| "route missing inputSchema".to_string())?;
        assert!(route_input.pointer("/properties/job_config").is_some());
        assert!(route_input.pointer("/properties/time_budget_ms").is_some());
        assert!(
            route_input
                .pointer("/properties/memory_budget_mb")
                .is_some()
        );
        Ok(())
    }

    #[test]
    fn partial_route_reports_octilinear_cleanup_and_skipped_optimizer() -> Result<(), String> {
        let result = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "grid_pitch_um": 20,
                "time_budget_ms": 1,
                "octilinear_style_enabled": true,
            }),
        )?;
        let structured = result
            .get("structuredContent")
            .ok_or_else(|| "missing structuredContent".to_string())?;
        assert_eq!(
            structured.get("status").and_then(Value::as_str),
            Some("partial")
        );
        assert_eq!(
            structured.get("stop_reason").and_then(Value::as_str),
            Some("time_budget")
        );
        let codes: Vec<&str> = structured
            .get("diagnostics")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing diagnostics".to_string())?
            .iter()
            .filter_map(|entry| entry.get("code").and_then(Value::as_str))
            .collect();
        assert!(codes.contains(&"optimizer_skipped_partial"), "{codes:?}");
        assert!(codes.contains(&"octilinear_cleanup"), "{codes:?}");
        assert_eq!(
            structured
                .pointer("/effective_options/optimizer_applied")
                .and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            structured
                .pointer("/effective_options/octilinear_applied")
                .and_then(Value::as_bool),
            Some(true)
        );
        validate_schema(&route_output_schema(), structured, "route")?;
        Ok(())
    }

    #[test]
    fn graceful_stop_writes_outputs_and_skips_optimizer() -> Result<(), String> {
        let dir = std::env::temp_dir().join(format!(
            "rurouting-stop-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
        let output = dir.join("stopped.ses");
        let drc_output = dir.join("stopped.drc.json");
        let context = ToolContext {
            server: ServerState::default_state(),
            cancel: Arc::new(AtomicBool::new(false)),
            stop: Some(Arc::new(AtomicBool::new(true))),
            progress: None,
            started: None,
            job_id: None,
            job: None,
        };
        let result = run_route_with_prepared(
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "output": output.display().to_string(),
                "drc_output": drc_output.display().to_string(),
                "octilinear_style_enabled": true,
            }),
            &context,
        );
        let structured = result?;
        let session_exists = output.is_file();
        let drc_exists = drc_output.is_file();
        let cleanup = fs::remove_dir_all(&dir).map_err(|error| error.to_string());
        cleanup?;
        assert!(session_exists, "stopped route wrote no SES");
        assert!(drc_exists, "stopped route wrote no DRC report");
        assert_eq!(
            structured.get("status").and_then(Value::as_str),
            Some("partial")
        );
        assert_eq!(
            structured.get("stop_reason").and_then(Value::as_str),
            Some("user_stop")
        );
        assert_eq!(
            structured.pointer("/wrote/session").and_then(Value::as_str),
            Some(output.display().to_string().as_str())
        );
        assert_eq!(
            structured.pointer("/wrote/drc").and_then(Value::as_str),
            Some(drc_output.display().to_string().as_str())
        );
        let codes: Vec<&str> = structured
            .get("diagnostics")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing diagnostics".to_string())?
            .iter()
            .filter_map(|entry| entry.get("code").and_then(Value::as_str))
            .collect();
        assert!(codes.contains(&"stopped"), "{codes:?}");
        assert!(codes.contains(&"optimizer_skipped_partial"), "{codes:?}");
        validate_schema(&route_output_schema(), &structured, "route")?;
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one end-to-end test covers checkpoint files, sidecar metadata and schema output"
    )]
    fn checkpoint_on_best_writes_atomic_snapshot_and_sidecar() -> Result<(), String> {
        let dir = std::env::temp_dir().join(format!(
            "rurouting-checkpoint-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
        let output = dir.join("route.ses");
        let drc_output = dir.join("route.drc.json");
        let checkpoint = dir.join("live.ses");
        let checkpoint_drc = dir.join("live.drc.json");
        let result = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "output": output.display().to_string(),
                "drc_output": drc_output.display().to_string(),
                "checkpoint_on_best": true,
                "checkpoint_drc": true,
                "checkpoint_output": checkpoint.display().to_string(),
                "checkpoint_drc_output": checkpoint_drc.display().to_string(),
            }),
        );
        let structured = result?
            .get("structuredContent")
            .cloned()
            .ok_or_else(|| "missing structuredContent".to_string())?;
        let sidecar = checkpoint.with_file_name("live.ses.status.json");
        let session_exists = checkpoint.is_file();
        let drc_exists = checkpoint_drc.is_file();
        let sidecar_text = fs::read_to_string(&sidecar).map_err(|error| error.to_string());
        let output_exists = output.is_file();
        let cleanup = fs::remove_dir_all(&dir);
        cleanup.map_err(|error| error.to_string())?;
        assert_eq!(
            structured.get("status").and_then(Value::as_str),
            Some("completed")
        );
        assert!(session_exists, "checkpoint session missing");
        assert!(drc_exists, "checkpoint DRC missing");
        assert!(output_exists, "final output missing");
        let sidecar_text = sidecar_text?;
        let sidecar: Value =
            serde_json::from_str(&sidecar_text).map_err(|error| error.to_string())?;
        assert_eq!(
            sidecar.get("status").and_then(Value::as_str),
            Some("completed")
        );
        assert_eq!(sidecar.get("job_id"), Some(&Value::Null));
        assert_eq!(
            sidecar.pointer("/routed").and_then(Value::as_u64),
            sidecar.pointer("/connections").and_then(Value::as_u64)
        );
        assert_eq!(sidecar.pointer("/drc_violations"), Some(&json!(0)));
        let final_round = structured
            .pointer("/routing/rounds")
            .and_then(Value::as_array)
            .and_then(|rounds| rounds.last())
            .and_then(|round| round.get("round"))
            .cloned();
        let final_pass = structured
            .pointer("/routing/rounds")
            .and_then(Value::as_array)
            .and_then(|rounds| rounds.last())
            .and_then(|round| round.get("passes"))
            .cloned();
        assert_eq!(sidecar.get("round").cloned(), final_round);
        assert_eq!(sidecar.get("pass").cloned(), final_pass);
        assert!(sidecar.get("round").is_some_and(Value::is_u64));
        assert!(
            sidecar
                .pointer("/elapsed_ms")
                .and_then(Value::as_u64)
                .is_some_and(|elapsed| elapsed < 60_000),
            "sidecar elapsed_ms should be route duration, not a timestamp: {sidecar}"
        );
        assert_eq!(
            structured
                .pointer("/requested_options/checkpoint_on_best")
                .and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            structured
                .pointer("/effective_options/checkpoint_output")
                .and_then(Value::as_str),
            Some(checkpoint.display().to_string().as_str())
        );
        let codes: Vec<&str> = structured
            .get("diagnostics")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing diagnostics".to_string())?
            .iter()
            .filter_map(|entry| entry.get("code").and_then(Value::as_str))
            .collect();
        assert!(codes.contains(&"checkpoint_summary"), "{codes:?}");
        validate_schema(&route_output_schema(), &structured, "route")?;
        Ok(())
    }

    #[test]
    fn async_job_progress_keeps_counters_and_fills_terminal_state() {
        use crate::router::{RoutePhase, RouteProgress};

        let job = AsyncJob::new("progress".to_string());
        job.update_progress(&RouteProgress {
            phase: RoutePhase::Routing,
            round: Some(2),
            pass: Some(3),
            refinement_level: None,
            routed: Some(5),
            best_routed: Some(7),
            connections: Some(9),
            elapsed_ms: 100,
        });
        job.update_progress(&RouteProgress {
            phase: RoutePhase::Drc,
            round: None,
            pass: None,
            refinement_level: None,
            routed: None,
            best_routed: None,
            connections: None,
            elapsed_ms: 110,
        });
        let progress = job
            .snapshot()
            .get("progress")
            .cloned()
            .unwrap_or(Value::Null);
        assert_eq!(progress.get("phase").and_then(Value::as_str), Some("drc"));
        assert_eq!(progress.get("routed").and_then(Value::as_u64), Some(5));
        assert_eq!(progress.get("best_routed").and_then(Value::as_u64), Some(7));
        assert_eq!(progress.get("round").and_then(Value::as_u64), Some(2));
        assert_eq!(progress.get("pass").and_then(Value::as_u64), Some(3));
        job.finish(Ok(json!({
            "status": "partial",
            "stop_reason": "time_budget",
            "routing": {
                "connections": 9,
                "routed": 6,
                "rounds": [
                    {"round": 1, "passes": 1},
                    {"round": 4, "passes": 2},
                ],
            },
        })));
        let snapshot = job.snapshot();
        let progress = snapshot.get("progress").cloned().unwrap_or(Value::Null);
        assert_eq!(
            snapshot.get("status").and_then(Value::as_str),
            Some("partial")
        );
        assert_eq!(progress.get("routed").and_then(Value::as_u64), Some(6));
        assert_eq!(progress.get("best_routed").and_then(Value::as_u64), Some(6));
        assert_eq!(progress.get("connections").and_then(Value::as_u64), Some(9));
        assert_eq!(progress.get("round").and_then(Value::as_u64), Some(4));
        assert_eq!(progress.get("pass").and_then(Value::as_u64), Some(2));
        assert!(progress.get("elapsed_ms").and_then(Value::as_u64).is_some());
    }

    #[test]
    fn async_job_terminal_progress_matches_completed_and_partial_results() -> Result<(), String> {
        let state = ServerState::default_state();
        for (extra, expected_status) in [
            (json!({}), "completed"),
            (json!({"time_budget_ms": 1, "grid_pitch_um": 20}), "partial"),
        ] {
            let job = Arc::new(AsyncJob::new("terminal-progress".to_string()));
            let mut arguments = json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
            });
            if let (Some(target), Some(extra)) = (arguments.as_object_mut(), extra.as_object()) {
                for (key, value) in extra {
                    target.insert(key.clone(), value.clone());
                }
            }
            run_async_job(&state, &job, &arguments);
            let snapshot = job.snapshot();
            assert_eq!(
                snapshot.get("status").and_then(Value::as_str),
                Some(expected_status),
                "{snapshot}"
            );
            let result = snapshot
                .get("result")
                .ok_or_else(|| format!("missing result: {snapshot}"))?;
            let progress = snapshot
                .get("progress")
                .ok_or_else(|| format!("missing progress: {snapshot}"))?;
            assert_eq!(
                progress.get("routed"),
                result.pointer("/routing/routed"),
                "{snapshot}"
            );
            assert_eq!(
                progress.get("connections"),
                result.pointer("/routing/connections"),
                "{snapshot}"
            );
            assert_eq!(
                progress.get("best_routed"),
                result.pointer("/routing/routed"),
                "{snapshot}"
            );
            if let Some(round) = result
                .pointer("/routing/rounds")
                .and_then(Value::as_array)
                .and_then(|rounds| rounds.last())
            {
                assert_eq!(progress.get("round"), round.get("round"), "{snapshot}");
                assert_eq!(progress.get("pass"), round.get("passes"), "{snapshot}");
            }
        }
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one fixture covers inspect, drc, route and file-map fixed-copper behavior"
    )]
    fn fixed_copper_map_converts_keepouts_wires_and_vias() -> Result<(), String> {
        let map = json!({
            "kodb_pwr": "PWR",
            "kodb_gnd": "GND",
            "w_fixed": "GND",
            "v_fixed": "PWR",
            "k_poly": "GND",
            "missing_key": "PWR",
        });
        let inspect = call_tool_result(
            "inspect",
            &json!({"design": fixture("fixed_copper_map.dsn"), "fixed_copper_nets": map.clone()}),
        )?;
        let structured = inspect
            .get("structuredContent")
            .cloned()
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(
            &tool_definition("inspect")?
                .get("outputSchema")
                .cloned()
                .ok_or_else(|| "inspect missing outputSchema".to_string())?,
            &structured,
            "inspect",
        )?;
        assert_eq!(structured.get("keepouts").and_then(Value::as_u64), Some(2));
        assert_eq!(
            structured.get("existing_traces").and_then(Value::as_u64),
            Some(3)
        );
        assert_eq!(
            structured.get("placed_vias").and_then(Value::as_u64),
            Some(1)
        );
        let summary = structured
            .get("fixed_copper")
            .ok_or_else(|| "missing fixed_copper".to_string())?;
        assert_eq!(
            summary
                .get("converted_keepout_paths")
                .and_then(Value::as_u64),
            Some(2)
        );
        assert_eq!(
            summary.get("converted_wires").and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            summary.get("converted_vias").and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            summary
                .pointer("/converted_by_net/PWR")
                .and_then(Value::as_u64),
            Some(2)
        );
        assert_eq!(
            summary
                .pointer("/converted_by_net/GND")
                .and_then(Value::as_u64),
            Some(2)
        );
        assert_eq!(summary.get("unknown_keys"), Some(&json!(["missing_key"])));
        assert_eq!(summary.get("unconverted_keys"), Some(&json!(["k_poly"])));
        let codes: Vec<&str> = structured
            .get("diagnostics")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing diagnostics".to_string())?
            .iter()
            .filter_map(|entry| entry.get("code").and_then(Value::as_str))
            .collect();
        assert!(codes.contains(&"fixed_copper_map_applied"), "{codes:?}");
        assert!(codes.contains(&"fixed_copper_map_unknown_key"), "{codes:?}");
        assert!(codes.contains(&"fixed_copper_map_unconverted"), "{codes:?}");
        assert!(!codes.contains(&"ignored_structure_construct"), "{codes:?}");

        let drc = call_tool_result(
            "drc",
            &json!({"design": fixture("fixed_copper_map.dsn"), "fixed_copper_nets": map.clone()}),
        )?;
        let structured = drc
            .get("structuredContent")
            .cloned()
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(
            &tool_definition("drc")?
                .get("outputSchema")
                .cloned()
                .ok_or_else(|| "drc missing outputSchema".to_string())?,
            &structured,
            "drc",
        )?;
        let codes: Vec<&str> = structured
            .get("diagnostics")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing diagnostics".to_string())?
            .iter()
            .filter_map(|entry| entry.get("code").and_then(Value::as_str))
            .collect();
        assert!(codes.contains(&"fixed_copper_map_applied"), "{codes:?}");
        assert_eq!(
            structured
                .pointer("/fixed_copper/converted_keepout_paths")
                .and_then(Value::as_u64),
            Some(2)
        );
        assert_eq!(
            structured
                .pointer("/effective_options/via_dfm_fixed_copper")
                .and_then(Value::as_str),
            Some("warn")
        );
        assert_eq!(
            structured
                .pointer("/effective_options/via_dfm_checked")
                .and_then(Value::as_bool),
            Some(false)
        );

        let route = call_tool_result(
            "route",
            &json!({
                "design": fixture("fixed_copper_map.dsn"),
                "fixed_copper_nets": map.clone(),
                "max_threads": 1,
                "gpu_enabled": false,
            }),
        )?;
        let structured = route
            .get("structuredContent")
            .cloned()
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(&route_output_schema(), &structured, "route")?;
        assert_eq!(
            structured.get("status").and_then(Value::as_str),
            Some("completed")
        );
        assert_eq!(
            structured.get("success").and_then(Value::as_bool),
            Some(true),
            "{structured}"
        );
        assert_eq!(
            structured
                .pointer("/fixed_copper/converted_keepout_paths")
                .and_then(Value::as_u64),
            Some(2)
        );
        assert_eq!(
            structured
                .pointer("/requested_options/fixed_copper_nets/kodb_pwr")
                .and_then(Value::as_str),
            Some("PWR")
        );

        let directory = temp_dir("fixed-copper-map")?;
        let map_path = directory.join("map.json");
        fs::write(
            &map_path,
            serde_json::to_string(&map).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        let inspect_file = call_tool_result(
            "inspect",
            &json!({
                "design": fixture("fixed_copper_map.dsn"),
                "fixed_copper_map": map_path.to_string_lossy().into_owned(),
            }),
        )?;
        let structured = inspect_file
            .get("structuredContent")
            .cloned()
            .ok_or_else(|| "missing structuredContent".to_string())?;
        assert_eq!(
            structured
                .pointer("/fixed_copper/converted_keepout_paths")
                .and_then(Value::as_u64),
            Some(2)
        );
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one fixture covers input diagnostics, drill coverage and DRC output parity"
    )]
    fn drc_returns_input_diagnostics_and_effective_options() -> Result<(), String> {
        let inspect = call_tool_result(
            "inspect",
            &json!({"design": fixture("keepout_diagnostics.dsn")}),
        )?;
        let inspected = inspect
            .get("structuredContent")
            .cloned()
            .ok_or_else(|| "missing structuredContent".to_string())?;
        let inspect_codes: Vec<&str> = inspected
            .get("diagnostics")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing diagnostics".to_string())?
            .iter()
            .filter_map(|entry| entry.get("code").and_then(Value::as_str))
            .collect();
        assert!(
            inspect_codes.contains(&"fixed_copper_exported_as_keepout"),
            "{inspect_codes:?}"
        );

        let drc = call_tool_result(
            "drc",
            &json!({"design": fixture("keepout_diagnostics.dsn")}),
        )?;
        let structured = drc
            .get("structuredContent")
            .cloned()
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(
            &tool_definition("drc")?
                .get("outputSchema")
                .cloned()
                .ok_or_else(|| "drc missing outputSchema".to_string())?,
            &structured,
            "drc",
        )?;
        let codes: Vec<&str> = structured
            .get("diagnostics")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing diagnostics".to_string())?
            .iter()
            .filter_map(|entry| entry.get("code").and_then(Value::as_str))
            .collect();
        assert!(
            codes.contains(&"fixed_copper_exported_as_keepout"),
            "drc dropped input diagnostics: {codes:?}"
        );
        assert!(codes.contains(&"via_drill_unknown"), "{codes:?}");
        assert_eq!(
            structured
                .pointer("/effective_options/via_in_pad")
                .and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            structured
                .pointer("/effective_options/via_touching_pad")
                .and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            structured
                .pointer("/effective_options/hole_to_hole_clearance_um")
                .and_then(Value::as_f64),
            Some(250.0)
        );
        assert_eq!(
            structured
                .pointer("/effective_options/copper_to_edge_um")
                .and_then(Value::as_f64),
            Some(250.0)
        );
        assert_eq!(
            structured
                .pointer("/effective_options/via_dfm_checked")
                .and_then(Value::as_bool),
            Some(false)
        );

        let mapped = call_tool_result(
            "drc",
            &json!({
                "design": fixture("keepout_diagnostics.dsn"),
                "via_drills_um": {"pvia": 304.8},
            }),
        )?;
        let mapped = mapped
            .get("structuredContent")
            .cloned()
            .ok_or_else(|| "missing structuredContent".to_string())?;
        let mapped_codes: Vec<&str> = mapped
            .get("diagnostics")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing diagnostics".to_string())?
            .iter()
            .filter_map(|entry| entry.get("code").and_then(Value::as_str))
            .collect();
        assert!(
            !mapped_codes.contains(&"via_drill_unknown"),
            "{mapped_codes:?}"
        );
        assert_eq!(
            mapped
                .pointer("/effective_options/via_dfm_checked")
                .and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            mapped
                .pointer("/effective_options/via_drills_resolved")
                .and_then(Value::as_u64),
            Some(1)
        );

        let directory = temp_dir("drc-output")?;
        let output_path = directory.join("drc.json");
        let with_output = call_tool_result(
            "drc",
            &json!({
                "design": fixture("keepout_diagnostics.dsn"),
                "via_drills_um": {"pvia": 304.8},
                "output": output_path.to_string_lossy().into_owned(),
            }),
        )?;
        let returned = with_output
            .get("structuredContent")
            .cloned()
            .ok_or_else(|| "missing structuredContent".to_string())?;
        let written: Value = serde_json::from_str(
            &fs::read_to_string(&output_path).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(written, returned);
        Ok(())
    }

    #[test]
    fn inspect_review_and_layout_profile_apply_via_drill_mapping() -> Result<(), String> {
        let design = fixture("keepout_diagnostics.dsn");
        for (tool, pointer) in [("inspect", "/layout"), ("layout_profile", "/profile")] {
            let result = call_tool_result(tool, &json!({"design": design}))?;
            let structured = result
                .get("structuredContent")
                .ok_or_else(|| format!("{tool} missing structuredContent"))?;
            let profile = structured
                .pointer(pointer)
                .ok_or_else(|| format!("{tool} missing {pointer}"))?;
            let codes = hard_gate_reason_codes(profile);
            assert!(
                codes.contains(&"hard_gate_dfm_coverage".to_string()),
                "{tool} baseline should report missing drill coverage: {codes:?}"
            );
        }
        let unresolved_review = call_tool_result("review", &json!({"design": design}))?;
        let unresolved_review = unresolved_review
            .get("structuredContent")
            .ok_or_else(|| "review missing structuredContent".to_string())?;
        assert_eq!(
            unresolved_review
                .pointer("/drc_summary/via_dfm_checked")
                .and_then(Value::as_bool),
            Some(false),
            "baseline review should report unchecked via DFM"
        );

        let drill_mappings = [
            ("via_drills_um", json!({"pvia": 304.8})),
            ("default_via_drill_um", json!(304.8)),
        ];
        for tool in ["inspect", "layout_profile", "review"] {
            let pointer = if tool == "inspect" {
                "/layout"
            } else {
                "/profile"
            };
            for (argument, value) in drill_mappings.clone() {
                let mut arguments = json!({"design": design});
                arguments[argument] = value;
                let result = call_tool_result(tool, &arguments)
                    .map_err(|error| format!("{tool} rejected {argument}: {error}"))?;
                let structured = result
                    .get("structuredContent")
                    .ok_or_else(|| format!("{tool} missing structuredContent"))?;
                validate_schema(
                    tool_definition(tool)?
                        .get("outputSchema")
                        .ok_or_else(|| format!("{tool} missing outputSchema"))?,
                    structured,
                    tool,
                )?;
                let profile = structured
                    .pointer(pointer)
                    .ok_or_else(|| format!("{tool} missing {pointer}"))?;
                let codes = hard_gate_reason_codes(profile);
                assert!(
                    !codes.contains(&"hard_gate_dfm_coverage".to_string()),
                    "{tool} still reported missing drill coverage with {argument}: {codes:?}"
                );
                if tool == "review" {
                    assert_eq!(
                        structured
                            .pointer("/drc_summary/via_dfm_checked")
                            .and_then(Value::as_bool),
                        Some(true),
                        "review should report checked via DFM with {argument}"
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn job_config_accepts_fixed_copper_map() -> Result<(), String> {
        let directory = temp_dir("fixed-copper-job")?;
        fs::copy(
            fixture("fixed_copper_map.dsn"),
            directory.join("design.dsn"),
        )
        .map_err(|error| error.to_string())?;
        fs::write(
            directory.join("map.json"),
            r#"{"kodb_pwr":"PWR","kodb_gnd":"GND"}"#,
        )
        .map_err(|error| error.to_string())?;
        let job_path = directory.join("job.json");
        fs::write(
            &job_path,
            serde_json::to_string_pretty(&json!({
                "schema": "rurouting-job/1",
                "design": "design.dsn",
                "fixed_copper_map": "map.json",
                "max_threads": 1,
                "gpu_enabled": false,
            }))
            .map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        let result = call_tool_result(
            "route",
            &json!({"job_config": job_path.to_string_lossy().into_owned()}),
        )?;
        let structured = result
            .get("structuredContent")
            .cloned()
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(&route_output_schema(), &structured, "route")?;
        assert_eq!(
            structured.get("status").and_then(Value::as_str),
            Some("completed")
        );
        assert_eq!(
            structured
                .pointer("/fixed_copper/converted_keepout_paths")
                .and_then(Value::as_u64),
            Some(2)
        );
        assert_eq!(
            structured
                .pointer("/requested_options/fixed_copper_nets/kodb_gnd")
                .and_then(Value::as_str),
            Some("GND")
        );
        Ok(())
    }

    #[test]
    fn protected_fixed_via_does_not_block_route_by_default() -> Result<(), String> {
        let drc = call_tool_result(
            "drc",
            &json!({
                "design": fixture("fixed_via_dfm.dsn"),
                "via_drills_um": {"pvia": 304.8},
            }),
        )?;
        let structured = drc
            .get("structuredContent")
            .cloned()
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(
            &tool_definition("drc")?
                .get("outputSchema")
                .cloned()
                .ok_or_else(|| "drc missing outputSchema".to_string())?,
            &structured,
            "drc",
        )?;
        let violations = structured
            .get("violations")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing violations".to_string())?;
        assert!(
            violations.is_empty(),
            "fixed-input via should not be a blocking violation: {violations:?}"
        );
        let fixed_input = structured
            .get("fixed_input_violations")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing fixed_input_violations".to_string())?;
        assert!(
            fixed_input.iter().any(|violation| {
                violation.get("type").and_then(Value::as_str) == Some("via_touching_pad")
            }),
            "expected fixed-input via_touching_pad: {fixed_input:?}"
        );
        let codes: Vec<&str> = structured
            .get("diagnostics")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing diagnostics".to_string())?
            .iter()
            .filter_map(|entry| entry.get("code").and_then(Value::as_str))
            .collect();
        assert!(codes.contains(&"fixed_input_via_dfm"), "{codes:?}");
        assert_eq!(
            structured
                .pointer("/effective_options/via_dfm_fixed_copper")
                .and_then(Value::as_str),
            Some("warn")
        );

        let strict = call_tool_result(
            "drc",
            &json!({
                "design": fixture("fixed_via_dfm.dsn"),
                "via_drills_um": {"pvia": 304.8},
                "via_dfm_fixed_copper": "error",
            }),
        )?;
        let strict = strict
            .get("structuredContent")
            .cloned()
            .ok_or_else(|| "missing structuredContent".to_string())?;
        let violations = strict
            .get("violations")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing violations".to_string())?;
        assert!(
            violations.iter().any(|violation| {
                violation.get("type").and_then(Value::as_str) == Some("via_touching_pad")
            }),
            "error policy should expose the fixed-input violation: {violations:?}"
        );

        let route = call_tool_result(
            "route",
            &json!({
                "design": fixture("fixed_via_dfm.dsn"),
                "via_drills_um": {"pvia": 304.8},
                "max_threads": 1,
                "gpu_enabled": false,
            }),
        )?;
        let structured = route
            .get("structuredContent")
            .cloned()
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(&route_output_schema(), &structured, "route")?;
        assert_eq!(
            structured.get("success").and_then(Value::as_bool),
            Some(true),
            "{structured}"
        );
        assert_eq!(
            structured
                .pointer("/drc/fixed_input_violations")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(1)
        );
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one fixture covers configured and missing-drill via DFM behavior"
    )]
    fn via_dfm_fixture_reports_hole_violations_and_missing_drill_diagnostics() -> Result<(), String>
    {
        let configured = call_tool_result(
            "route",
            &json!({
                "design": fixture("via_dfm.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "via_drills_um": {"via_pwr": 400},
                "hole_to_hole_clearance_um": 254,
                "hole_clearance_um": 0,
            }),
        )?;
        let structured = configured
            .get("structuredContent")
            .cloned()
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(&route_output_schema(), &structured, "route")?;
        assert_eq!(
            structured.get("status").and_then(Value::as_str),
            Some("completed")
        );
        assert_eq!(
            structured.get("success").and_then(Value::as_bool),
            Some(true)
        );
        let violations = structured
            .pointer("/drc/violations")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing drc violations".to_string())?;
        assert!(
            violations.is_empty(),
            "fixed-input findings should not block: {violations:?}"
        );
        let fixed_input = structured
            .pointer("/drc/fixed_input_violations")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing fixed_input_violations".to_string())?;
        assert!(
            fixed_input.iter().any(|violation| {
                violation.get("type").and_then(Value::as_str) == Some("hole_to_hole")
            }),
            "expected fixed-input hole_to_hole violation: {fixed_input:?}"
        );
        let codes: Vec<&str> = structured
            .get("diagnostics")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing diagnostics".to_string())?
            .iter()
            .filter_map(|entry| entry.get("code").and_then(Value::as_str))
            .collect();
        assert!(!codes.contains(&"via_drill_unknown"), "{codes:?}");
        assert!(codes.contains(&"fixed_input_via_dfm"), "{codes:?}");
        assert_eq!(
            structured
                .pointer("/effective_options/via_dfm_fixed_copper")
                .and_then(Value::as_str),
            Some("warn")
        );
        assert_eq!(
            structured
                .pointer("/effective_options/via_drills_resolved")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            structured
                .pointer("/effective_options/via_dfm_checked")
                .and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            structured
                .pointer("/requested_options/via_drills_um/via_pwr")
                .and_then(Value::as_f64),
            Some(400.0)
        );

        let strict = call_tool_result(
            "route",
            &json!({
                "design": fixture("via_dfm.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "via_drills_um": {"via_pwr": 400},
                "hole_to_hole_clearance_um": 254,
                "hole_clearance_um": 0,
                "via_dfm_fixed_copper": "error",
            }),
        )?;
        let structured = strict
            .get("structuredContent")
            .cloned()
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(&route_output_schema(), &structured, "route")?;
        assert_eq!(
            structured.get("success").and_then(Value::as_bool),
            Some(false)
        );
        let violations = structured
            .pointer("/drc/violations")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing drc violations".to_string())?;
        assert!(
            violations.iter().any(|violation| {
                violation.get("type").and_then(Value::as_str) == Some("hole_to_hole")
            }),
            "expected blocking hole_to_hole violation under error policy: {violations:?}"
        );
        assert_eq!(
            structured
                .pointer("/effective_options/via_dfm_fixed_copper")
                .and_then(Value::as_str),
            Some("error")
        );

        let missing = call_tool_result(
            "route",
            &json!({
                "design": fixture("via_dfm.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "hole_clearance_um": 0,
            }),
        )?;
        let structured = missing
            .get("structuredContent")
            .cloned()
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(&route_output_schema(), &structured, "route")?;
        let codes: Vec<&str> = structured
            .get("diagnostics")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing diagnostics".to_string())?
            .iter()
            .filter_map(|entry| entry.get("code").and_then(Value::as_str))
            .collect();
        assert!(codes.contains(&"via_drill_unknown"), "{codes:?}");
        assert_eq!(
            structured
                .pointer("/effective_options/via_dfm_checked")
                .and_then(Value::as_bool),
            Some(false)
        );
        Ok(())
    }

    #[test]
    fn job_stop_endpoint_is_idempotent_and_leaves_terminal_jobs_unchanged() -> Result<(), String> {
        assert_eq!(stop_job_id_from_path("/jobs/7/stop"), Some("7"));
        assert_eq!(stop_job_id_from_path("/jobs/7/cancel"), None);
        let state = ServerState::default_state();
        let queued = Arc::new(AsyncJob::new("queued".to_string()));
        let terminal = Arc::new(AsyncJob::new("terminal".to_string()));
        terminal.finish(Ok(json!({"status": "completed"})));
        {
            let mut jobs = state
                .jobs
                .lock()
                .map_err(|_| "jobs lock poisoned".to_string())?;
            jobs.insert("queued".to_string(), Arc::clone(&queued));
            jobs.insert("terminal".to_string(), Arc::clone(&terminal));
        }
        let racing = AsyncJob::new("racing".to_string());
        racing.request_stop();
        racing.finish(Ok(json!({"status": "completed", "stop_reason": null})));
        let racing_snapshot = racing.snapshot();
        assert_eq!(
            racing_snapshot.get("status").and_then(Value::as_str),
            Some("completed")
        );
        assert_eq!(racing_snapshot.get("stop_reason"), Some(&Value::Null));
        let request = http_request("POST", "/jobs/queued/stop", &[], "");
        let response = http_exchange_with_state(&request, Arc::clone(&state))?;
        let (head, body) = response
            .split_once("\r\n\r\n")
            .ok_or_else(|| format!("malformed response: {response}"))?;
        assert!(head.starts_with("HTTP/1.1 200 OK"), "{head}");
        let snapshot: Value = serde_json::from_str(body).map_err(|error| error.to_string())?;
        assert_eq!(
            snapshot.get("stop_requested").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            snapshot.get("stop_reason").and_then(Value::as_str),
            Some("user_stop")
        );
        assert_eq!(
            snapshot.get("stop_url").and_then(Value::as_str),
            Some("/jobs/queued/stop")
        );
        let response = http_exchange_with_state(&request, Arc::clone(&state))?;
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
        let request = http_request("POST", "/jobs/terminal/stop", &[], "");
        let response = http_exchange_with_state(&request, Arc::clone(&state))?;
        let (_, body) = response
            .split_once("\r\n\r\n")
            .ok_or_else(|| format!("malformed response: {response}"))?;
        let snapshot: Value = serde_json::from_str(body).map_err(|error| error.to_string())?;
        assert_eq!(
            snapshot.get("status").and_then(Value::as_str),
            Some("completed")
        );
        assert_eq!(
            snapshot.get("stop_requested").and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(snapshot.get("stop_reason"), Some(&Value::Null));
        Ok(())
    }

    #[test]
    fn limiter_wait_stops_a_queued_job() -> Result<(), String> {
        let config = ServerConfig {
            max_active_jobs: 1,
            max_queue_length: 1,
            max_total_threads: 1,
            ..ServerConfig::default()
        };
        let limiter = ServerState::new(config).limiter.clone();
        let first = limiter
            .submit(JobResources {
                requested_threads: 1,
                requested_memory_mb: None,
            })
            .map_err(|error| format!("{error:?}"))?;
        let JobTicket::Admitted(_permit) = first else {
            return Err("first job should be admitted".to_string());
        };
        let second = limiter
            .submit(JobResources {
                requested_threads: 1,
                requested_memory_mb: None,
            })
            .map_err(|error| format!("{error:?}"))?;
        let cancel = AtomicBool::new(false);
        let stop = AtomicBool::new(true);
        let result = JobLimiter::wait(second, Some(&cancel), Some(&stop));
        assert!(matches!(result, Err(JobAcquireError::Stopped)));
        assert_eq!(limiter.snapshot().get("queued_jobs"), Some(&json!(0)));
        Ok(())
    }

    #[test]
    fn cancellation_and_route_request_detection_are_strict() {
        let route = json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {"name": "route", "arguments": {}},
        });
        assert!(route_request_id(&route).is_some());
        let inspect = json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {"name": "inspect", "arguments": {}},
        });
        assert!(route_request_id(&inspect).is_none());
        let cancel = json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": {"requestId": 9},
        });
        assert_eq!(cancellation_request_id(&cancel).as_deref(), Some("9"));
        let invalid = json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": {"requestId": {"bad": true}},
        });
        assert!(cancellation_request_id(&invalid).is_none());
    }

    #[test]
    fn route_placement_search_reports_moves_and_writes_adjusted_files() -> Result<(), String> {
        let directory =
            std::env::temp_dir().join(format!("rurouting-mcp-placement-{}", std::process::id()));
        fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
        let report_path = directory.join("placement.json");
        let adjusted_path = directory.join("adjusted.dsn");
        let result = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "placement_enabled": true,
                "placement_fixed_components": ["U2"],
                "placement_max_rounds": 1,
                "placement_max_candidates": 4,
                "placement_report_output": report_path.to_string_lossy(),
                "adjusted_dsn_output": adjusted_path.to_string_lossy(),
            }),
        )?;
        let structured = result
            .get("structuredContent")
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(&route_output_schema(), structured, "route")?;
        assert_eq!(
            structured.get("status").and_then(Value::as_str),
            Some("completed")
        );
        let placement = structured
            .get("placement")
            .ok_or_else(|| "missing placement report".to_string())?;
        assert_eq!(placement.get("fixed_components"), Some(&json!(["U2"])));
        assert_eq!(
            placement
                .pointer("/baseline_profile/schema_version")
                .and_then(Value::as_str),
            Some("rurouting-profile/1")
        );
        assert!(
            placement
                .pointer("/baseline_profile/risk/tier")
                .and_then(Value::as_str)
                .is_some()
        );
        assert_eq!(
            placement.get("selected_placement").and_then(Value::as_str),
            Some("adjusted")
        );
        let moved = placement
            .get("moved_components")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing moved_components".to_string())?;
        assert_eq!(moved.len(), 1);
        assert_eq!(
            moved[0].get("reference").and_then(Value::as_str),
            Some("U1")
        );
        assert_eq!(
            structured
                .pointer("/wrote/placement_report")
                .and_then(Value::as_str),
            Some(report_path.to_string_lossy().as_ref())
        );
        assert_eq!(
            structured
                .pointer("/wrote/adjusted_dsn")
                .and_then(Value::as_str),
            Some(adjusted_path.to_string_lossy().as_ref())
        );
        assert!(report_path.is_file());
        let adjusted = fs::read_to_string(&adjusted_path).map_err(|error| error.to_string())?;
        assert!(!adjusted.contains("(place U1 3000 "));
        assert!(adjusted.contains("(place U2 17000 -10000 front 0)"));
        let inspect = call_tool_result("inspect", &json!({"design": fixture("two_pin.dsn")}))?;
        let inspect_structured = inspect
            .get("structuredContent")
            .ok_or_else(|| "missing inspect structuredContent".to_string())?;
        assert_eq!(
            inspect_structured.get("component_refs"),
            Some(&json!(["U1", "U2"]))
        );
        assert_eq!(
            inspect_structured.get("locked_components"),
            Some(&json!([]))
        );
        let _ = fs::remove_dir_all(&directory);
        Ok(())
    }

    fn http_json(state: Arc<ServerState>, request: &str) -> Result<(String, Value), String> {
        let response = http_exchange_with_state(request, state)?;
        let (head, body) = split_http_response(&response)?;
        let value = if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(body).map_err(|error| error.to_string())?
        };
        Ok((head.to_string(), value))
    }

    fn http_raw(state: Arc<ServerState>, request: &str) -> Result<(String, String), String> {
        let response = http_exchange_with_state(request, state)?;
        let (head, body) = split_http_response(&response)?;
        Ok((head.to_string(), body.to_string()))
    }

    fn submit_json(state: &Arc<ServerState>, body: &Value) -> Result<(String, Value), String> {
        let request = http_request(
            "POST",
            "/jobs",
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json"),
            ],
            &body.to_string(),
        );
        http_json(Arc::clone(state), &request)
    }

    fn wait_job(state: &Arc<ServerState>, job_id: &str) -> Result<Value, String> {
        let path = format!("/jobs/{job_id}");
        for _ in 0..400 {
            let request = http_request("GET", &path, &[], "");
            let (head, value) = http_json(Arc::clone(state), &request)?;
            assert!(head.starts_with("HTTP/1.1 200 OK"), "{head} {value}");
            let status = value
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if matches!(status, "completed" | "partial" | "cancelled" | "failed") {
                return Ok(value);
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        Err(format!("job {job_id} did not finish"))
    }

    fn mcp_http_call(
        state: &Arc<ServerState>,
        name: &str,
        arguments: &Value,
    ) -> Result<Value, String> {
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments},
        })
        .to_string();
        let request = http_request(
            "POST",
            "/mcp",
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json"),
            ],
            &body,
        );
        let (head, value) = http_json(Arc::clone(state), &request)?;
        assert!(head.starts_with("HTTP/1.1 200 OK"), "{head} {value}");
        if let Some(error) = value.get("error") {
            return Err(format!("JSON-RPC error: {error}"));
        }
        value
            .get("result")
            .cloned()
            .ok_or_else(|| "MCP HTTP response missing result".to_string())
    }

    fn wait_mcp_http_job(state: &Arc<ServerState>, job_id: &str) -> Result<Value, String> {
        for _ in 0..400 {
            let result = mcp_http_call(state, "job_status", &json!({"job_id": job_id}))?;
            if result.get("isError") == Some(&json!(true)) {
                return Err(format!("job_status failed: {result}"));
            }
            let snapshot = result
                .get("structuredContent")
                .cloned()
                .ok_or_else(|| "job_status missing structuredContent".to_string())?;
            validate_schema(&job_snapshot_schema(), &snapshot, "job_status")?;
            let status = snapshot
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if matches!(status, "completed" | "partial" | "cancelled" | "failed") {
                return Ok(snapshot);
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        Err(format!("MCP HTTP job {job_id} did not finish"))
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one scenario covers profile/review contract, inspect layout reuse and local/HTTP parity"
    )]
    fn layout_profile_review_contract_and_local_http_parity() -> Result<(), String> {
        let design = fixture("two_pin.dsn");
        let local_profile = call_tool_result("layout_profile", &json!({"design": design}))?;
        let profile_structured = local_profile
            .get("structuredContent")
            .ok_or_else(|| "layout_profile missing structuredContent".to_string())?;
        validate_schema(
            tool_definition("layout_profile")?
                .get("outputSchema")
                .ok_or("layout_profile missing outputSchema")?,
            profile_structured,
            "layout_profile",
        )?;
        assert_eq!(
            profile_structured
                .pointer("/profile/risk/tier")
                .and_then(Value::as_str),
            Some("low")
        );
        assert_eq!(
            profile_structured
                .pointer("/profile/design/connections")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            profile_structured
                .pointer("/profile/connectivity/connections")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            profile_structured
                .pointer("/profile/hard_gate/ok")
                .and_then(Value::as_bool),
            Some(true)
        );
        let repeat = call_tool_result("layout_profile", &json!({"design": design}))?;
        let repeat_structured = repeat
            .get("structuredContent")
            .ok_or_else(|| "layout_profile repeat missing structuredContent".to_string())?;
        assert_eq!(
            profile_structured
                .pointer("/manifest/run_id")
                .and_then(Value::as_str),
            repeat_structured
                .pointer("/manifest/run_id")
                .and_then(Value::as_str)
        );
        assert_eq!(
            profile_structured.get("profile"),
            repeat_structured.get("profile")
        );

        let inspect = call_tool_result("inspect", &json!({"design": design}))?;
        let inspect_structured = inspect
            .get("structuredContent")
            .ok_or_else(|| "inspect missing structuredContent".to_string())?;
        assert_eq!(
            inspect_structured.get("layout"),
            profile_structured.get("profile")
        );

        let local_review = call_tool_result("review", &json!({"design": design}))?;
        let local_structured = local_review
            .get("structuredContent")
            .ok_or_else(|| "review missing structuredContent".to_string())?;
        validate_schema(
            tool_definition("review")?
                .get("outputSchema")
                .ok_or("review missing outputSchema")?,
            local_structured,
            "review",
        )?;
        assert_eq!(
            local_structured.get("decision").and_then(Value::as_str),
            Some("route_now")
        );
        assert_eq!(
            local_structured.get("profile"),
            profile_structured.get("profile")
        );
        assert!(
            local_structured
                .pointer("/route_plan/route")
                .and_then(Value::as_bool)
                .is_some()
        );
        let actions = local_structured
            .get("next_actions")
            .and_then(Value::as_array)
            .ok_or_else(|| "review missing next_actions".to_string())?;
        assert!(
            actions
                .iter()
                .any(|action| { action.get("tool").and_then(Value::as_str) == Some("route") })
        );
        let plan_text = serde_json::to_string(
            local_structured
                .get("route_plan")
                .ok_or_else(|| "review missing route_plan".to_string())?,
        )
        .map_err(|error| error.to_string())?;
        assert!(!plan_text.contains("placement"), "{plan_text}");

        let http_body = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {"name": "review", "arguments": {"design": design}},
        }))
        .map_err(|error| error.to_string())?;
        let request = http_request(
            "POST",
            "/mcp",
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json"),
            ],
            &http_body,
        );
        let (head, value) = http_json(ServerState::default_state(), &request)?;
        assert!(head.starts_with("HTTP/1.1 200 OK"), "{head} {value}");
        let http_structured = value
            .pointer("/result/structuredContent")
            .ok_or_else(|| format!("hosted review missing structuredContent: {value}"))?;
        validate_schema(
            tool_definition("review")?
                .get("outputSchema")
                .ok_or("review missing outputSchema")?,
            http_structured,
            "hosted review",
        )?;
        assert_eq!(
            local_review.get("isError"),
            Some(&json!(false)),
            "local review failed: {local_review}"
        );
        assert_eq!(
            http_structured, local_structured,
            "local and hosted review results differ"
        );
        Ok(())
    }

    #[test]
    fn review_0496_is_high_risk_and_recommends_escape_tuning() -> Result<(), String> {
        let board = format!(
            "{}/reference/pcbworld_data_d3c/pcbench/exacad_sorted_dsn/0496_kitspace_f-91w/processed_v9_guide_v3_unrouted.dsn",
            env!("CARGO_MANIFEST_DIR")
        );
        if !std::path::Path::new(&board).is_file() {
            return Ok(());
        }
        let result = call_tool_result("review", &json!({"design": board}))?;
        assert_eq!(result.get("isError"), Some(&json!(false)), "{result}");
        let structured = result
            .get("structuredContent")
            .ok_or_else(|| "review missing structuredContent".to_string())?;
        validate_schema(
            tool_definition("review")?
                .get("outputSchema")
                .ok_or("review missing outputSchema")?,
            structured,
            "review",
        )?;
        assert_eq!(
            structured
                .pointer("/profile/risk/tier")
                .and_then(Value::as_str),
            Some("high")
        );
        assert_eq!(
            structured
                .pointer("/profile/connectivity/connections")
                .and_then(Value::as_u64),
            Some(83)
        );
        assert_eq!(
            structured.get("decision").and_then(Value::as_str),
            Some("route_with_tuning")
        );
        assert_eq!(
            structured
                .pointer("/route_plan/recommended_options/fanout_enabled")
                .and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            structured
                .pointer("/profile/layout_score/band")
                .and_then(Value::as_str),
            Some("unlikely")
        );
        assert_eq!(
            structured
                .pointer("/profile/layout_score/percent")
                .and_then(Value::as_u64),
            Some(27)
        );
        assert_eq!(
            structured
                .pointer("/profile/layout_score/optimization/priority")
                .and_then(Value::as_str),
            Some("recommended")
        );
        assert_eq!(
            structured
                .pointer("/profile/layout_score/optimization/recommended")
                .and_then(Value::as_bool),
            Some(true)
        );
        assert!(
            structured
                .pointer("/profile/layout_score/optimization/message")
                .and_then(Value::as_str)
                .is_some_and(|message| !message.to_lowercase().contains("placement")),
            "layout guidance must not recommend internal placement search"
        );
        let issues = structured
            .pointer("/profile/risk/issues")
            .and_then(Value::as_array)
            .ok_or_else(|| "review profile missing issues".to_string())?;
        assert!(
            issues.iter().any(|issue| {
                issue
                    .get("message")
                    .and_then(Value::as_str)
                    .is_some_and(|message| {
                        message.to_lowercase().contains("pitch")
                            || message.to_lowercase().contains("escape")
                    })
            }),
            "{issues:?}"
        );
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one scenario covers route-only artifact jobs, layout-feedback separation and isolation rejections"
    )]
    fn hosted_route_artifacts_and_layout_feedback_are_separate() -> Result<(), String> {
        let artifact_root = temp_dir("artifacts")?;
        let state = Arc::new(ServerState::new(ServerConfig {
            artifact_dir: Some(artifact_root.clone()),
            max_active_jobs: 1,
            ..ServerConfig::default()
        }));
        let design_text =
            fs::read_to_string(fixture("two_pin.dsn")).map_err(|error| error.to_string())?;

        // Layout feedback is synchronous and independent of the route job
        // limiter: hold the only route admission slot while calling it.
        let permit = state
            .limiter
            .submit(JobResources {
                requested_threads: 1,
                requested_memory_mb: None,
            })
            .map_err(|_| "cannot acquire test route permit".to_string())?;
        let feedback_body = serde_json::to_string(&json!({
            "design_text": design_text.clone(),
            "name": "two_pin",
            "time_budget_ms": 900_000,
        }))
        .map_err(|error| error.to_string())?;
        let feedback_request = http_request(
            "POST",
            LAYOUT_FEEDBACK_PATH,
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json"),
            ],
            &feedback_body,
        );
        let (feedback_head, feedback) = http_json(Arc::clone(&state), &feedback_request)?;
        drop(permit);
        assert!(
            feedback_head.starts_with("HTTP/1.1 200 OK"),
            "{feedback_head} {feedback}"
        );
        assert_eq!(
            feedback.get("tool").and_then(Value::as_str),
            Some("layout_profile")
        );
        validate_schema(
            tool_definition("layout_profile")?
                .get("outputSchema")
                .ok_or("layout_profile missing outputSchema")?,
            &feedback,
            "layout feedback",
        )?;
        assert_eq!(
            feedback
                .pointer("/profile/layout_score/band")
                .and_then(Value::as_str),
            Some("likely")
        );
        assert_eq!(
            feedback
                .pointer("/profile/layout_score/probability")
                .and_then(Value::as_f64),
            Some(1.0)
        );
        assert!(
            state
                .jobs
                .lock()
                .map_err(|_| "jobs lock poisoned".to_string())?
                .is_empty(),
            "layout feedback must not create a route job"
        );
        let get_feedback = http_request("GET", LAYOUT_FEEDBACK_PATH, &[], "");
        let response = http_exchange_with_state(&get_feedback, Arc::clone(&state))?;
        assert!(
            response.starts_with("HTTP/1.1 405 Method Not Allowed"),
            "{response}"
        );

        // Existing route artifact jobs remain isolated and retrievable.
        let (route_head, route_accepted) = submit_json(
            &state,
            &json!({
                "tool": "route",
                "arguments": {
                    "design_text": design_text.clone(),
                    "name": "two_pin",
                    "max_threads": 1,
                    "gpu_enabled": false,
                },
                "artifacts": true,
            }),
        )?;
        assert!(
            route_head.starts_with("HTTP/1.1 202 Accepted"),
            "{route_head} {route_accepted}"
        );
        assert_eq!(
            route_accepted.get("tool").and_then(Value::as_str),
            Some("route")
        );
        let route_job = route_accepted
            .get("job_id")
            .and_then(Value::as_str)
            .ok_or_else(|| "route job response missing job_id".to_string())?;
        let expected_artifacts_url = format!("/jobs/{route_job}/artifacts");
        assert_eq!(
            route_accepted.get("artifacts_url").and_then(Value::as_str),
            Some(expected_artifacts_url.as_str())
        );
        let route_finished = wait_job(&state, route_job)?;
        assert_eq!(
            route_finished.get("status").and_then(Value::as_str),
            Some("completed"),
            "{route_finished}"
        );
        let route_result = route_finished
            .get("result")
            .ok_or_else(|| format!("route job missing result: {route_finished}"))?;
        validate_schema(&route_output_schema(), route_result, "route")?;
        assert_eq!(
            route_result.get("status").and_then(Value::as_str),
            Some("completed")
        );
        let route_artifacts = route_result
            .pointer("/manifest/artifacts")
            .and_then(Value::as_array)
            .ok_or_else(|| "route manifest missing artifacts".to_string())?;
        for kind in ["ses", "drc"] {
            assert!(
                route_artifacts
                    .iter()
                    .any(|artifact| artifact.get("kind").and_then(Value::as_str) == Some(kind)),
                "{route_artifacts:?}"
            );
        }

        let artifacts_request =
            http_request("GET", &format!("/jobs/{route_job}/artifacts"), &[], "");
        let (artifact_head, artifact_index) = http_json(Arc::clone(&state), &artifacts_request)?;
        assert!(
            artifact_head.starts_with("HTTP/1.1 200 OK"),
            "{artifact_head}"
        );
        assert!(
            artifact_index.get("manifest").is_some_and(Value::is_object),
            "{artifact_index}"
        );
        let names: Vec<&str> = artifact_index
            .get("artifacts")
            .and_then(Value::as_array)
            .ok_or_else(|| "artifact index missing artifacts".to_string())?
            .iter()
            .filter_map(|artifact| artifact.get("name").and_then(Value::as_str))
            .collect();
        for expected in ["route.ses", "route.drc.json", "manifest.json"] {
            assert!(names.contains(&expected), "{names:?}");
        }
        let ses_request = http_request(
            "GET",
            &format!("/jobs/{route_job}/artifacts/route.ses"),
            &[],
            "",
        );
        let (ses_head, ses_body) = http_raw(Arc::clone(&state), &ses_request)?;
        assert!(ses_head.starts_with("HTTP/1.1 200 OK"), "{ses_head}");
        assert!(ses_body.contains("(session"), "{ses_body}");
        let drc_request = http_request(
            "GET",
            &format!("/jobs/{route_job}/artifacts/route.drc.json"),
            &[],
            "",
        );
        let (drc_head, drc_artifact) = http_json(Arc::clone(&state), &drc_request)?;
        assert!(drc_head.starts_with("HTTP/1.1 200 OK"), "{drc_head}");
        assert!(
            drc_artifact
                .get("violations")
                .and_then(Value::as_array)
                .is_some(),
            "{drc_artifact}"
        );

        let (review_job_head, _) = submit_json(
            &state,
            &json!({
                "tool": "review",
                "arguments": {"design_text": design_text.clone(), "name": "two_pin"},
                "artifacts": true,
            }),
        )?;
        assert!(
            review_job_head.starts_with("HTTP/1.1 400 Bad Request"),
            "{review_job_head}"
        );
        let (bad_head, _) = submit_json(
            &state,
            &json!({
                "tool": "route",
                "arguments": {"design": fixture("two_pin.dsn")},
                "artifacts": true,
            }),
        )?;
        assert!(
            bad_head.starts_with("HTTP/1.1 400 Bad Request"),
            "{bad_head}"
        );
        let (bad_output_head, _) = submit_json(
            &state,
            &json!({
                "tool": "route",
                "arguments": {
                    "design_text": design_text.clone(),
                    "name": "two_pin",
                    "output": "/tmp/escape.ses",
                },
                "artifacts": true,
            }),
        )?;
        assert!(
            bad_output_head.starts_with("HTTP/1.1 400 Bad Request"),
            "{bad_output_head}"
        );
        let (no_root_head, _) = submit_json(
            &ServerState::default_state(),
            &json!({
                "tool": "route",
                "arguments": {"design_text": design_text.clone(), "name": "two_pin"},
                "artifacts": true,
            }),
        )?;
        assert!(
            no_root_head.starts_with("HTTP/1.1 400 Bad Request"),
            "{no_root_head}"
        );
        let _ = fs::remove_dir_all(&artifact_root);
        Ok(())
    }

    #[test]
    fn tool_output_paths_must_be_distinct_and_fail_before_writing() -> Result<(), String> {
        let directory = temp_dir("path-collisions")?;
        let shared = directory.join("shared.out");
        let shared_path = shared.to_string_lossy().into_owned();
        let route = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "output": shared_path.clone(),
                "manifest_output": shared_path.clone(),
            }),
        )?;
        assert_eq!(route.get("isError"), Some(&json!(true)), "{route}");
        assert!(
            !shared.exists(),
            "colliding route output must not be written"
        );

        for (tool, arguments) in [
            (
                "drc",
                json!({
                    "design": fixture("two_pin.dsn"),
                    "output": shared_path.clone(),
                    "manifest_output": shared_path.clone(),
                }),
            ),
            (
                "layout_profile",
                json!({
                    "design": fixture("two_pin.dsn"),
                    "output": shared_path.clone(),
                    "manifest_output": shared_path.clone(),
                }),
            ),
            (
                "review",
                json!({
                    "design": fixture("two_pin.dsn"),
                    "output": shared_path.clone(),
                    "profile_output": shared_path.clone(),
                }),
            ),
        ] {
            let result = call_tool_result(tool, &arguments)?;
            assert_eq!(
                result.get("isError"),
                Some(&json!(true)),
                "{tool} should reject duplicate output paths: {result}"
            );
        }
        assert!(!shared.exists(), "colliding outputs must not be written");
        let _ = fs::remove_dir_all(&directory);
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one end-to-end test covers MCP job submit/status/artifacts and isolation errors"
    )]
    fn mcp_job_tools_submit_status_and_artifacts() -> Result<(), String> {
        let artifact_root = temp_dir("mcp-job-artifacts")?;
        let state = Arc::new(ServerState::new(ServerConfig {
            artifact_dir: Some(artifact_root.clone()),
            max_active_jobs: 1,
            max_queue_length: 1,
            max_total_threads: 1,
            ..ServerConfig::default()
        }));
        let context = RequestContext {
            server: Arc::clone(&state),
            cancel: Arc::new(AtomicBool::new(false)),
            notifications: None,
        };
        let design_text =
            fs::read_to_string(fixture("two_pin.dsn")).map_err(|error| error.to_string())?;

        let result = call_tool_with_context(
            &context,
            "job_submit",
            &json!({
                "design_text": design_text,
                "name": "two_pin",
                "max_threads": 1,
                "gpu_enabled": false,
                "artifacts": true,
            }),
        )?;
        assert_eq!(result.get("isError"), Some(&json!(false)), "{result}");
        let accepted = result
            .get("structuredContent")
            .cloned()
            .ok_or_else(|| "job_submit missing structuredContent".to_string())?;
        validate_schema(&job_snapshot_schema(), &accepted, "job_submit")?;
        let job_id = accepted
            .get("job_id")
            .and_then(Value::as_str)
            .ok_or_else(|| "job_submit missing job_id".to_string())?
            .to_string();

        let finished = wait_mcp_job(&context, &job_id)?;
        assert_eq!(
            finished.get("status").and_then(Value::as_str),
            Some("completed"),
            "{finished}"
        );
        let route_result = finished
            .get("result")
            .ok_or_else(|| "finished job missing result".to_string())?;
        validate_schema(&route_output_schema(), route_result, "job result")?;
        assert_eq!(
            route_result.get("status").and_then(Value::as_str),
            Some("completed"),
            "{route_result}"
        );

        let listed = call_tool_with_context(&context, "job_artifacts", &json!({"job_id": job_id}))?;
        assert_eq!(listed.get("isError"), Some(&json!(false)), "{listed}");
        let listed = listed
            .get("structuredContent")
            .cloned()
            .ok_or_else(|| "job_artifacts missing structuredContent".to_string())?;
        validate_schema(&job_artifacts_output_schema(), &listed, "job_artifacts")?;
        let names: Vec<&str> = listed
            .get("artifacts")
            .and_then(Value::as_array)
            .ok_or_else(|| "job_artifacts missing artifacts".to_string())?
            .iter()
            .filter_map(|entry| entry.get("name").and_then(Value::as_str))
            .collect();
        for expected in ["route.ses", "route.drc.json", "manifest.json"] {
            assert!(
                names.contains(&expected),
                "job_artifacts missing {expected}: {names:?}"
            );
        }

        for (name, content_type) in [
            ("route.ses", "text/plain; charset=utf-8"),
            ("route.drc.json", "application/json"),
        ] {
            let fetched = call_tool_with_context(
                &context,
                "job_artifact",
                &json!({"job_id": job_id, "name": name}),
            )?;
            assert_eq!(fetched.get("isError"), Some(&json!(false)), "{fetched}");
            let artifact = fetched
                .get("structuredContent")
                .cloned()
                .ok_or_else(|| "job_artifact missing structuredContent".to_string())?;
            validate_schema(&job_artifact_output_schema(), &artifact, "job_artifact")?;
            assert_eq!(artifact.get("name").and_then(Value::as_str), Some(name));
            assert_eq!(
                artifact.get("content_type").and_then(Value::as_str),
                Some(content_type)
            );
            assert_eq!(
                artifact.get("encoding").and_then(Value::as_str),
                Some("utf-8")
            );
            assert!(
                artifact
                    .get("content")
                    .and_then(Value::as_str)
                    .is_some_and(|text| !text.is_empty()),
                "job_artifact content empty for {name}"
            );
            if has_extension(name, "json") {
                let json_text = artifact
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let parsed: Value =
                    serde_json::from_str(json_text).map_err(|error| error.to_string())?;
                assert!(parsed.get("violations").is_some(), "{parsed}");
            }
        }

        let unknown =
            call_tool_with_context(&context, "job_status", &json!({"job_id": "no-such-job"}))?;
        assert_eq!(unknown.get("isError"), Some(&json!(true)), "{unknown}");
        assert!(
            unknown
                .pointer("/content/0/text")
                .and_then(Value::as_str)
                .is_some_and(|text| text.contains("unknown job id")),
            "{unknown}"
        );
        let missing = call_tool_with_context(
            &context,
            "job_artifact",
            &json!({"job_id": job_id, "name": "missing.txt"}),
        )?;
        assert_eq!(missing.get("isError"), Some(&json!(true)), "{missing}");
        assert!(
            missing
                .pointer("/content/0/text")
                .and_then(Value::as_str)
                .is_some_and(|text| text.contains("unknown artifact")),
            "{missing}"
        );
        let path_submit = call_tool_with_context(
            &context,
            "job_submit",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "artifacts": true,
            }),
        )?;
        assert_eq!(
            path_submit.get("isError"),
            Some(&json!(true)),
            "{path_submit}"
        );
        assert!(
            path_submit
                .pointer("/content/0/text")
                .and_then(Value::as_str)
                .is_some_and(|text| text.contains("inline design_text")),
            "{path_submit}"
        );

        let _ = fs::remove_dir_all(&artifact_root);
        Ok(())
    }

    #[test]
    fn mcp_job_stop_and_cancel_control_snapshots() -> Result<(), String> {
        let state = ServerState::default_state();
        let queued = Arc::new(AsyncJob::new("queued".to_string()));
        let terminal = Arc::new(AsyncJob::new("terminal".to_string()));
        terminal.finish(Ok(json!({"status": "completed"})));
        {
            let mut jobs = state
                .jobs
                .lock()
                .map_err(|_| "jobs lock poisoned".to_string())?;
            jobs.insert("queued".to_string(), Arc::clone(&queued));
            jobs.insert("terminal".to_string(), Arc::clone(&terminal));
        }
        let context = RequestContext {
            server: Arc::clone(&state),
            cancel: Arc::new(AtomicBool::new(false)),
            notifications: None,
        };

        let stopped = call_tool_with_context(&context, "job_stop", &json!({"job_id": "queued"}))?;
        assert_eq!(stopped.get("isError"), Some(&json!(false)), "{stopped}");
        let stopped = stopped
            .get("structuredContent")
            .cloned()
            .ok_or_else(|| "job_stop missing structuredContent".to_string())?;
        validate_schema(&job_snapshot_schema(), &stopped, "job_stop")?;
        assert_eq!(
            stopped.get("stop_requested").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            stopped.get("stop_reason").and_then(Value::as_str),
            Some("user_stop")
        );

        let cancelled =
            call_tool_with_context(&context, "job_cancel", &json!({"job_id": "queued"}))?;
        let cancelled = cancelled
            .get("structuredContent")
            .cloned()
            .ok_or_else(|| "job_cancel missing structuredContent".to_string())?;
        validate_schema(&job_snapshot_schema(), &cancelled, "job_cancel")?;
        assert_eq!(
            cancelled.get("cancel_requested").and_then(Value::as_bool),
            Some(true)
        );

        let terminal_stop =
            call_tool_with_context(&context, "job_stop", &json!({"job_id": "terminal"}))?;
        let terminal_stop = terminal_stop
            .get("structuredContent")
            .cloned()
            .ok_or_else(|| "terminal job_stop missing structuredContent".to_string())?;
        assert_eq!(
            terminal_stop.get("status").and_then(Value::as_str),
            Some("completed")
        );
        assert_eq!(
            terminal_stop.get("stop_requested").and_then(Value::as_bool),
            Some(false)
        );

        let unknown =
            call_tool_with_context(&context, "job_stop", &json!({"job_id": "no-such-job"}))?;
        assert_eq!(unknown.get("isError"), Some(&json!(true)), "{unknown}");

        let artifacts =
            call_tool_with_context(&context, "job_artifacts", &json!({"job_id": "queued"}))?;
        assert_eq!(artifacts.get("isError"), Some(&json!(true)), "{artifacts}");
        assert!(
            artifacts
                .pointer("/content/0/text")
                .and_then(Value::as_str)
                .is_some_and(|text| text.contains("artifacts are not configured")),
            "{artifacts}"
        );
        Ok(())
    }

    #[test]
    fn hosted_mcp_job_tools_share_route_job_lifecycle() -> Result<(), String> {
        let artifact_root = temp_dir("mcp-http-job-artifacts")?;
        let state = Arc::new(ServerState::new(ServerConfig {
            artifact_dir: Some(artifact_root.clone()),
            max_active_jobs: 1,
            max_queue_length: 1,
            max_total_threads: 1,
            ..ServerConfig::default()
        }));
        let design_text =
            fs::read_to_string(fixture("two_pin.dsn")).map_err(|error| error.to_string())?;
        let result = mcp_http_call(
            &state,
            "job_submit",
            &json!({
                "design_text": design_text,
                "name": "two_pin",
                "max_threads": 1,
                "gpu_enabled": false,
                "artifacts": true,
            }),
        )?;
        assert_eq!(result.get("isError"), Some(&json!(false)), "{result}");
        let accepted = result
            .get("structuredContent")
            .cloned()
            .ok_or_else(|| "hosted job_submit missing structuredContent".to_string())?;
        validate_schema(&job_snapshot_schema(), &accepted, "job_submit")?;
        let job_id = accepted
            .get("job_id")
            .and_then(Value::as_str)
            .ok_or_else(|| "hosted job_submit missing job_id".to_string())?
            .to_string();

        let finished = wait_mcp_http_job(&state, &job_id)?;
        assert_eq!(
            finished.get("status").and_then(Value::as_str),
            Some("completed"),
            "{finished}"
        );
        let route_result = finished
            .get("result")
            .ok_or_else(|| "hosted job missing result".to_string())?;
        validate_schema(&route_output_schema(), route_result, "hosted job result")?;

        let listed = mcp_http_call(&state, "job_artifacts", &json!({"job_id": job_id}))?;
        assert_eq!(listed.get("isError"), Some(&json!(false)), "{listed}");
        let listed = listed
            .get("structuredContent")
            .cloned()
            .ok_or_else(|| "hosted job_artifacts missing structuredContent".to_string())?;
        validate_schema(&job_artifacts_output_schema(), &listed, "job_artifacts")?;
        assert!(
            listed
                .get("artifacts")
                .and_then(Value::as_array)
                .is_some_and(|artifacts| artifacts
                    .iter()
                    .any(|entry| entry.get("name").and_then(Value::as_str) == Some("route.ses"))),
            "hosted job_artifacts missing route.ses: {listed}"
        );

        let artifact = mcp_http_call(
            &state,
            "job_artifact",
            &json!({"job_id": job_id, "name": "route.ses"}),
        )?;
        assert_eq!(artifact.get("isError"), Some(&json!(false)), "{artifact}");
        let artifact = artifact
            .get("structuredContent")
            .cloned()
            .ok_or_else(|| "hosted job_artifact missing structuredContent".to_string())?;
        validate_schema(&job_artifact_output_schema(), &artifact, "job_artifact")?;
        assert!(
            artifact
                .get("content")
                .and_then(Value::as_str)
                .is_some_and(|text| !text.is_empty()),
            "hosted job_artifact returned empty content"
        );

        let _ = fs::remove_dir_all(&artifact_root);
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one test covers route options, fallback reporting and schema validation"
    )]
    fn route_reports_gpu_search_options_and_stats() -> Result<(), String> {
        let result = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "gpu_search_enabled": true,
                "gpu_search_min_nodes": 12_345,
                "gpu_search_mode": "path",
                "optimizer_enabled": false,
            }),
        )?;
        let structured = result
            .get("structuredContent")
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(&route_output_schema(), structured, "route")?;
        assert_eq!(
            structured.pointer("/requested_options/gpu_search_enabled"),
            Some(&json!(true))
        );
        assert_eq!(
            structured.pointer("/requested_options/gpu_search_policy"),
            Some(&json!("always")),
            "explicit gpu_search_enabled=true without a policy keeps the legacy always meaning"
        );
        assert_eq!(
            structured.pointer("/effective_options/gpu_search_policy"),
            Some(&json!("always"))
        );
        assert_eq!(
            structured
                .pointer("/requested_options/gpu_search_min_nodes")
                .and_then(Value::as_u64),
            Some(12_345)
        );
        assert_eq!(
            structured.pointer("/effective_options/gpu_search_enabled"),
            Some(&json!(false))
        );
        assert_eq!(
            structured
                .pointer("/effective_options/gpu_search_min_nodes")
                .and_then(Value::as_u64),
            Some(12_345)
        );
        assert_eq!(
            structured.pointer("/requested_options/gpu_search_mode"),
            Some(&json!("path"))
        );
        assert_eq!(
            structured.pointer("/effective_options/gpu_search_mode"),
            Some(&json!("path"))
        );
        let search = structured
            .pointer("/routing/gpu_search")
            .ok_or_else(|| "missing routing.gpu_search".to_string())?;
        assert_eq!(search.get("enabled").and_then(Value::as_bool), Some(false));
        assert_eq!(search.get("policy").and_then(Value::as_str), Some("always"));
        assert_eq!(search.get("searches").and_then(Value::as_u64), Some(0));
        let reasons = search
            .get("reasons")
            .and_then(Value::as_object)
            .ok_or_else(|| "gpu_search.reasons must be an object".to_string())?;
        let expected = if cfg!(feature = "gpu") {
            "gpu_disabled"
        } else {
            "gpu_feature_missing"
        };
        assert!(
            reasons.contains_key(expected),
            "expected {expected} in {reasons:?}"
        );
        assert_eq!(
            structured
                .pointer("/routing/routed")
                .and_then(Value::as_u64),
            Some(1)
        );
        // Opt-in with the GPU enabled but an impossible adapter records a
        // structured fallback while the CPU search still routes the board.
        let fallback = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "gpu_adapter": "rurouting-no-such-adapter-mcp",
                "gpu_search_enabled": true,
                "gpu_search_min_nodes": 0,
                "optimizer_enabled": false,
            }),
        )?;
        let structured = fallback
            .get("structuredContent")
            .ok_or_else(|| "missing fallback structuredContent".to_string())?;
        validate_schema(&route_output_schema(), structured, "route")?;
        assert_eq!(
            structured
                .pointer("/routing/routed")
                .and_then(Value::as_u64),
            Some(1)
        );
        let search = structured
            .pointer("/routing/gpu_search")
            .ok_or_else(|| "missing fallback gpu_search".to_string())?;
        if cfg!(feature = "gpu") {
            assert_eq!(search.get("enabled").and_then(Value::as_bool), Some(true));
            assert_eq!(search.get("searches").and_then(Value::as_u64), Some(1));
            assert_eq!(search.get("fallbacks").and_then(Value::as_u64), Some(1));
            assert_eq!(search.get("fields").and_then(Value::as_u64), Some(0));
            let reasons = search
                .get("reasons")
                .and_then(Value::as_object)
                .ok_or_else(|| "fallback reasons must be an object".to_string())?;
            assert!(
                reasons.contains_key("device_unavailable"),
                "expected device_unavailable in {reasons:?}"
            );
        }
        // Default auto policy: a small board is skipped with its own reason
        // (not a fallback) and echoes the auto policy as requested/effective.
        let auto = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "optimizer_enabled": false,
            }),
        )?;
        let structured = auto
            .get("structuredContent")
            .ok_or_else(|| "missing auto structuredContent".to_string())?;
        validate_schema(&route_output_schema(), structured, "route")?;
        assert_eq!(
            structured.pointer("/requested_options/gpu_search_enabled"),
            Some(&json!(true))
        );
        assert_eq!(
            structured.pointer("/requested_options/gpu_search_policy"),
            Some(&json!("auto"))
        );
        assert_eq!(
            structured.pointer("/effective_options/gpu_search_enabled"),
            Some(&json!(false))
        );
        assert_eq!(
            structured.pointer("/effective_options/gpu_search_policy"),
            Some(&json!("auto"))
        );
        let search = structured
            .pointer("/routing/gpu_search")
            .ok_or_else(|| "missing auto gpu_search".to_string())?;
        assert_eq!(search.get("enabled").and_then(Value::as_bool), Some(false));
        assert_eq!(search.get("policy").and_then(Value::as_str), Some("auto"));
        assert_eq!(search.get("searches").and_then(Value::as_u64), Some(0));
        assert_eq!(search.get("fallbacks").and_then(Value::as_u64), Some(0));
        let reasons = search
            .get("reasons")
            .and_then(Value::as_object)
            .ok_or_else(|| "auto skip reasons must be an object".to_string())?;
        let expected = if cfg!(feature = "gpu") {
            "auto_skipped"
        } else {
            "gpu_feature_missing"
        };
        assert!(
            reasons.contains_key(expected),
            "expected {expected} in {reasons:?}"
        );
        assert_eq!(
            structured
                .pointer("/routing/routed")
                .and_then(Value::as_u64),
            Some(1)
        );
        // Explicit policy plus master switch resolves without conflicting.
        let explicit_auto = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "optimizer_enabled": false,
                "gpu_search_enabled": true,
                "gpu_search_policy": "auto",
                "gpu_search_min_nodes": 0,
            }),
        )?;
        let structured = explicit_auto
            .get("structuredContent")
            .ok_or_else(|| "missing explicit auto structuredContent".to_string())?;
        assert_eq!(
            structured.pointer("/requested_options/gpu_search_policy"),
            Some(&json!("auto"))
        );
        assert_eq!(
            structured.pointer("/effective_options/gpu_search_policy"),
            Some(&json!("auto"))
        );
        let search = structured
            .pointer("/routing/gpu_search")
            .ok_or_else(|| "missing explicit auto gpu_search".to_string())?;
        assert_eq!(search.get("policy").and_then(Value::as_str), Some("auto"));
        let conflict = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "gpu_search_enabled": false,
                "gpu_search_policy": "always",
            }),
        )?;
        assert_eq!(
            conflict.get("isError"),
            Some(&json!(true)),
            "contradictory explicit search policy must be rejected"
        );
        assert!(
            conflict
                .pointer("/content/0/text")
                .and_then(Value::as_str)
                .is_some_and(|text| text.contains("conflicts with gpu_search_policy")),
            "conflict error must name the conflicting option: {conflict}"
        );
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one fixture round-trips every G-Cell option and its route statistics"
    )]
    fn route_exposes_gcell_options_and_stats() -> Result<(), String> {
        let result = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "gcell_enabled": true,
                "gcell_pitch_um": 500.0,
                "gcell_target_cells": 1_000,
                "portfolio_enabled": false,
                "gcell_max_cells": 10_000,
                "gcell_max_iterations": 2,
                "gcell_present_weight": 30,
                "gcell_history_weight": 20,
                "gcell_via_cost": 15,
                "gcell_bend_cost": 1,
                "gcell_corridor_dilation": 2,
                "gcell_off_penalty_factor": 0.5,
                "gcell_capacity_scale_permille": 500,
                "gcell_max_expansions": 500_000,
                "gcell_max_expansions_per_connection": 50_000,
                "gcell_repair_guidance": true,
                "gcell_min_corridor_cells": 1_000,
                "gcell_layer_agnostic": true,
                "gcell_guide_bus_links": false,
                "gcell_max_guided_rounds": 1,
                "gcell_gate_wide_bus": false,
                "gcell_min_connections": 0,
                "gcell_min_grid_cells": 2_000_000,
                "gcell_max_plan_iterations": 2,
            }),
        )?;
        let structured = result
            .get("structuredContent")
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(&route_output_schema(), structured, "route")?;
        let gcell = structured
            .pointer("/routing/gcell")
            .ok_or_else(|| "missing routing.gcell".to_string())?;
        assert!(
            gcell.is_object(),
            "routing.gcell should be an object when enabled: {gcell}"
        );
        for (key, expected) in [
            ("gcell_target_cells", 1_000_u64),
            ("gcell_max_cells", 10_000),
            ("gcell_max_iterations", 2),
            ("gcell_present_weight", 30),
            ("gcell_history_weight", 20),
            ("gcell_via_cost", 15),
            ("gcell_bend_cost", 1),
            ("gcell_corridor_dilation", 2),
            ("gcell_capacity_scale_permille", 500),
            ("gcell_max_expansions", 500_000),
            ("gcell_max_expansions_per_connection", 50_000),
            ("gcell_min_corridor_cells", 1_000),
            ("gcell_max_guided_rounds", 1),
            ("gcell_min_connections", 0),
            ("gcell_min_grid_cells", 2_000_000),
            ("gcell_max_plan_iterations", 2),
        ] {
            assert_eq!(
                structured
                    .pointer(&format!("/requested_options/{key}"))
                    .and_then(Value::as_u64),
                Some(expected),
                "requested {key}"
            );
            assert_eq!(
                structured
                    .pointer(&format!("/effective_options/{key}"))
                    .and_then(Value::as_u64),
                Some(expected),
                "effective {key}"
            );
        }
        for (key, expected) in [("gcell_pitch_um", 500.0), ("gcell_off_penalty_factor", 0.5)] {
            for prefix in ["requested_options", "effective_options"] {
                assert_eq!(
                    structured
                        .pointer(&format!("/{prefix}/{key}"))
                        .and_then(Value::as_f64),
                    Some(expected),
                    "{prefix} {key}"
                );
            }
        }
        for (key, expected) in [
            ("gcell_enabled", true),
            ("gcell_repair_guidance", true),
            ("gcell_layer_agnostic", true),
            ("gcell_guide_bus_links", false),
            ("gcell_gate_wide_bus", false),
        ] {
            assert_eq!(
                structured
                    .pointer(&format!("/requested_options/{key}"))
                    .and_then(Value::as_bool),
                Some(expected),
                "requested {key}"
            );
            assert_eq!(
                structured
                    .pointer(&format!("/effective_options/{key}"))
                    .and_then(Value::as_bool),
                Some(expected),
                "effective {key}"
            );
        }
        assert_eq!(
            structured
                .pointer("/routing/routed")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            structured
                .pointer("/routing/gcell/mapped_connections")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            structured
                .pointer("/routing/gcell/skipped_short_connections")
                .and_then(Value::as_u64),
            Some(1),
            "min_corridor_cells must skip the short two-pin corridor"
        );
        assert_eq!(
            structured
                .pointer("/routing/gcell/converged")
                .and_then(Value::as_bool),
            Some(true)
        );

        let disabled = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
            }),
        )?;
        let structured = disabled
            .get("structuredContent")
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(&route_output_schema(), structured, "route")?;
        assert_eq!(structured.pointer("/routing/gcell"), Some(&Value::Null));
        assert_eq!(
            structured
                .pointer("/requested_options/gcell_enabled")
                .and_then(Value::as_bool),
            Some(false)
        );
        Ok(())
    }
    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one test covers default auto verification, disabling, explicit verification, artifacts and option validation"
    )]
    fn route_verify_ses_defaults_to_auto_and_can_be_disabled() -> Result<(), String> {
        let base = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "include_session": true,
            }),
        )?;
        assert_eq!(base.get("isError"), Some(&json!(false)));
        let base_structured = base
            .get("structuredContent")
            .ok_or("base route missing structuredContent")?;
        validate_schema(&route_output_schema(), base_structured, "route")?;
        assert_eq!(
            base_structured.pointer("/ses_verification/verified"),
            Some(&json!(true)),
            "default route must verify"
        );
        assert_eq!(
            base_structured.pointer("/ses_verification/drc/agreement"),
            Some(&json!(true))
        );
        assert_eq!(
            base_structured.pointer("/requested_options/verify_ses"),
            Some(&json!("auto"))
        );
        assert_eq!(
            base_structured.pointer("/effective_options/verify_ses"),
            Some(&json!("auto"))
        );
        assert_eq!(
            base_structured.pointer("/effective_options/verify_ses_ran"),
            Some(&json!(true))
        );
        assert!(base_structured.pointer("/wrote/ses_verification").is_some());
        let base_session = base_structured
            .get("session")
            .and_then(Value::as_str)
            .ok_or("base route missing session")?;
        let base_codes = base_structured
            .get("reason_codes")
            .and_then(Value::as_array)
            .ok_or("base route missing reason_codes")?;
        assert!(
            base_codes.iter().any(|code| code == "ses_verified"),
            "{base_codes:?}"
        );

        let disabled = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "include_session": true,
                "verify_ses": false,
            }),
        )?;
        assert_eq!(disabled.get("isError"), Some(&json!(false)), "{disabled}");
        let disabled_structured = disabled
            .get("structuredContent")
            .ok_or("disabled route missing structuredContent")?;
        validate_schema(&route_output_schema(), disabled_structured, "route")?;
        assert!(disabled_structured.get("ses_verification").is_none());
        assert!(
            disabled_structured
                .pointer("/wrote/ses_verification")
                .is_none()
        );
        assert_eq!(
            disabled_structured.pointer("/requested_options/verify_ses"),
            Some(&json!("never"))
        );
        assert_eq!(
            disabled_structured.pointer("/effective_options/verify_ses"),
            Some(&json!("never"))
        );
        assert_eq!(
            disabled_structured.pointer("/effective_options/verify_ses_ran"),
            Some(&json!(false))
        );
        assert_eq!(
            disabled_structured.get("session").and_then(Value::as_str),
            Some(base_session),
            "verify_ses=false must not change the emitted SES"
        );
        let disabled_codes = disabled_structured
            .get("reason_codes")
            .and_then(Value::as_array)
            .ok_or("disabled route missing reason_codes")?;
        assert!(
            !disabled_codes.iter().any(|code| code == "ses_verified"),
            "{disabled_codes:?}"
        );

        let directory = temp_dir("ses-verify")?;
        let report_path = directory.join("verify.json");
        let verified = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "include_session": true,
                "verify_ses": "always",
                "ses_verification_output": report_path.display().to_string(),
            }),
        )?;
        assert_eq!(verified.get("isError"), Some(&json!(false)), "{verified}");
        let structured = verified
            .get("structuredContent")
            .ok_or("verified route missing structuredContent")?;
        validate_schema(&route_output_schema(), structured, "route")?;
        assert_eq!(structured.get("success"), Some(&json!(true)));
        assert_eq!(
            structured.get("session").and_then(Value::as_str),
            Some(base_session),
            "verify_ses must not change the emitted SES"
        );
        assert_eq!(
            structured.pointer("/ses_verification/schema"),
            Some(&json!("rurouting-ses-verification/1"))
        );
        assert_eq!(
            structured.pointer("/ses_verification/verified"),
            Some(&json!(true))
        );
        assert_eq!(
            structured.pointer("/ses_verification/status"),
            Some(&json!("passed"))
        );
        assert_eq!(
            structured.pointer("/ses_verification/drc/agreement"),
            Some(&json!(true))
        );
        assert_eq!(
            structured.pointer("/ses_verification/counts/mismatches"),
            Some(&json!(0))
        );
        assert_eq!(
            structured.pointer("/requested_options/verify_ses"),
            Some(&json!("always"))
        );
        assert_eq!(
            structured.pointer("/effective_options/verify_ses"),
            Some(&json!("always"))
        );
        assert_eq!(
            structured.pointer("/effective_options/verify_ses_ran"),
            Some(&json!(true))
        );
        assert_eq!(
            structured.pointer("/wrote/ses_verification"),
            Some(&json!(report_path.display().to_string()))
        );
        let reason_codes = structured
            .get("reason_codes")
            .and_then(Value::as_array)
            .ok_or("verified route missing reason_codes")?;
        assert!(
            reason_codes.iter().any(|code| code == "ses_verified"),
            "{reason_codes:?}"
        );
        let diagnostics = structured
            .get("diagnostics")
            .and_then(Value::as_array)
            .ok_or("verified route missing diagnostics")?;
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.get("code") == Some(&json!("ses_verification_passed"))
        }));
        let on_disk: Value = serde_json::from_str(
            &fs::read_to_string(&report_path).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(
            &on_disk,
            structured
                .get("ses_verification")
                .ok_or("missing ses_verification")?
        );
        let artifacts = structured
            .pointer("/manifest/artifacts")
            .and_then(Value::as_array)
            .ok_or("missing manifest artifacts")?;
        assert!(
            artifacts
                .iter()
                .any(|artifact| { artifact.get("kind") == Some(&json!("ses_verification")) }),
            "{artifacts:?}"
        );

        let invalid = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "verify_ses": "never",
                "ses_verification_output": report_path.display().to_string(),
            }),
        )?;
        assert_eq!(invalid.get("isError"), Some(&json!(true)));
        let invalid_mode = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "verify_ses": "sometimes",
            }),
        );
        assert!(
            invalid_mode.is_err(),
            "invalid verify_ses mode must be rejected: {invalid_mode:?}"
        );
        let _ = fs::remove_dir_all(&directory);
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one test covers path/inline verification, net/layer/header mutations, malformed input and exclusivity"
    )]
    fn drc_tool_verifies_ses_and_reports_mutations() -> Result<(), String> {
        let routed = call_tool_result(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "max_threads": 1,
                "include_session": true,
            }),
        )?;
        let session = routed
            .pointer("/structuredContent/session")
            .and_then(Value::as_str)
            .ok_or("route missing session")?
            .to_string();
        let directory = temp_dir("drc-ses-verify")?;
        let ses_path = directory.join("route.ses");
        fs::write(&ses_path, &session).map_err(|error| error.to_string())?;

        let by_path = call_tool_result(
            "drc",
            &json!({
                "design": fixture("two_pin.dsn"),
                "ses": ses_path.display().to_string(),
            }),
        )?;
        assert_eq!(by_path.get("isError"), Some(&json!(false)), "{by_path}");
        let by_path_structured = by_path
            .get("structuredContent")
            .ok_or("drc by path missing structuredContent")?;
        validate_schema(&drc_tool_output_schema(), by_path_structured, "drc")?;
        assert_eq!(
            by_path_structured.pointer("/ses_verification/verified"),
            Some(&json!(true))
        );
        assert_eq!(
            by_path_structured.pointer("/ses_verification/drc/agreement"),
            Some(&json!(Value::Null))
        );
        assert_eq!(
            by_path_structured.pointer("/ses_verification/drc/in_memory"),
            Some(&json!(Value::Null))
        );
        assert_eq!(
            by_path_structured.pointer("/effective_options/verify_ses"),
            Some(&json!("always"))
        );
        assert_eq!(
            by_path_structured.pointer("/effective_options/verify_ses_ran"),
            Some(&json!(true))
        );
        assert_eq!(
            by_path_structured
                .pointer("/ses_verification/copper/routed_wires")
                .and_then(Value::as_u64),
            Some(1)
        );
        let codes = by_path_structured
            .get("reason_codes")
            .and_then(Value::as_array)
            .ok_or("drc missing reason_codes")?;
        assert!(codes.iter().any(|code| code == "ses_verified"), "{codes:?}");

        let inline = call_tool_result(
            "drc",
            &json!({
                "design": fixture("two_pin.dsn"),
                "ses_text": session.clone(),
            }),
        )?;
        assert_eq!(inline.get("isError"), Some(&json!(false)), "{inline}");
        validate_schema(
            &drc_tool_output_schema(),
            inline
                .get("structuredContent")
                .ok_or("inline drc missing structuredContent")?,
            "drc",
        )?;

        let tampered = session.replace("(net SIG", "(net UNKNOWN");
        assert_ne!(tampered, session);
        let bad = call_tool_result(
            "drc",
            &json!({
                "design": fixture("two_pin.dsn"),
                "ses_text": tampered,
            }),
        )?;
        assert_eq!(bad.get("isError"), Some(&json!(false)), "{bad}");
        let bad_structured = bad
            .get("structuredContent")
            .ok_or("tampered drc missing structuredContent")?;
        validate_schema(&drc_tool_output_schema(), bad_structured, "drc")?;
        assert_eq!(
            bad_structured.pointer("/ses_verification/verified"),
            Some(&json!(false))
        );
        let mismatch_codes = ses_mismatch_codes(bad_structured);
        assert!(
            mismatch_codes.contains(&"unknown_net"),
            "{mismatch_codes:?}"
        );
        let bad_codes = bad_structured
            .get("reason_codes")
            .and_then(Value::as_array)
            .ok_or("tampered drc missing reason_codes")?;
        assert!(
            bad_codes
                .iter()
                .any(|code| code == "ses_verification_failed"),
            "{bad_codes:?}"
        );
        assert!(
            bad_codes
                .iter()
                .any(|code| code == "ses_verification_mismatch"),
            "{bad_codes:?}"
        );

        let bad_layer = session.replace("(path F.Cu", "(path X.Cu");
        assert_ne!(bad_layer, session);
        let layer = call_tool_result(
            "drc",
            &json!({
                "design": fixture("two_pin.dsn"),
                "ses_text": bad_layer,
            }),
        )?;
        let layer_structured = layer
            .get("structuredContent")
            .ok_or("layer-tampered drc missing structuredContent")?;
        validate_schema(&drc_tool_output_schema(), layer_structured, "drc")?;
        let layer_codes = ses_mismatch_codes(layer_structured);
        assert!(layer_codes.contains(&"unknown_layer"), "{layer_codes:?}");

        let bad_header = session.replace("(base_design two_pin", "(base_design other");
        assert_ne!(bad_header, session);
        let header = call_tool_result(
            "drc",
            &json!({
                "design": fixture("two_pin.dsn"),
                "ses_text": bad_header,
            }),
        )?;
        let header_structured = header
            .get("structuredContent")
            .ok_or("header-tampered drc missing structuredContent")?;
        validate_schema(&drc_tool_output_schema(), header_structured, "drc")?;
        let header_codes = ses_mismatch_codes(header_structured);
        assert!(
            header_codes.contains(&"base_design_mismatch"),
            "{header_codes:?}"
        );

        let malformed = call_tool_result(
            "drc",
            &json!({
                "design": fixture("two_pin.dsn"),
                "ses_text": "(session broken",
            }),
        )?;
        assert_eq!(malformed.get("isError"), Some(&json!(true)));

        let both = call_tool_result(
            "drc",
            &json!({
                "design": fixture("two_pin.dsn"),
                "ses": ses_path.display().to_string(),
                "ses_text": session,
            }),
        )?;
        assert_eq!(both.get("isError"), Some(&json!(true)));

        let _ = fs::remove_dir_all(&directory);
        Ok(())
    }

    #[test]
    fn ses_verification_options_are_published_in_schemas() -> Result<(), String> {
        let route = tool_definition("route")?;
        assert_eq!(
            route.pointer("/inputSchema/properties/verify_ses/type"),
            Some(&json!(["boolean", "string"]))
        );
        assert_eq!(
            route.pointer("/inputSchema/properties/verify_ses/enum"),
            Some(&json!([true, false, "auto", "always", "never"]))
        );
        assert!(
            route
                .pointer("/inputSchema/properties/ses_verification_output")
                .is_some()
        );
        assert!(
            route
                .pointer("/outputSchema/properties/ses_verification")
                .is_some()
        );
        assert!(
            route
                .pointer("/outputSchema/properties/wrote/properties/ses_verification")
                .is_some()
        );
        let drc = tool_definition("drc")?;
        assert!(drc.pointer("/inputSchema/properties/ses").is_some());
        assert!(drc.pointer("/inputSchema/properties/ses_text").is_some());
        assert!(
            drc.pointer("/outputSchema/properties/ses_verification")
                .is_some()
        );
        let job_schema = super::job_file_schema();
        assert!(job_schema.pointer("/properties/verify_ses").is_some());
        assert!(
            job_schema
                .pointer("/properties/ses_verification_output")
                .is_some()
        );
        Ok(())
    }

    #[test]
    fn bga_escape_and_diff_pair_options_are_published_in_schemas() -> Result<(), String> {
        let route = tool_definition("route")?;
        for property in [
            "bga_escape",
            "bga_escape_min_pads",
            "diff_pairs",
            "diff_pairs_file",
            "diff_pair_routing",
            "diff_pair_meander",
        ] {
            assert!(
                route
                    .pointer(&format!("/inputSchema/properties/{property}"))
                    .is_some(),
                "route input schema missing {property}"
            );
        }
        for property in ["bga_escape", "diff_pairs"] {
            assert!(
                route
                    .pointer(&format!(
                        "/outputSchema/properties/routing/properties/{property}"
                    ))
                    .is_some(),
                "route output schema missing routing.{property}"
            );
        }
        let job_schema = super::job_file_schema();
        for property in [
            "bga_escape",
            "bga_escape_min_pads",
            "diff_pairs",
            "diff_pairs_file",
            "diff_pair_routing",
            "diff_pair_meander",
        ] {
            assert!(
                job_schema
                    .pointer(&format!("/properties/{property}"))
                    .is_some(),
                "job schema missing {property}"
            );
        }
        Ok(())
    }

    #[test]
    fn route_bga_escape_reports_detected_array_and_can_be_disabled() -> Result<(), String> {
        let result = call_tool_result(
            "route",
            &json!({
                "design": fixture("bga_escape.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "max_grid_refinements": 0,
                "negotiation_rounds": 1,
                "bga_escape": "auto",
            }),
        )?;
        assert_ne!(result.get("isError"), Some(&json!(true)), "{result}");
        let structured = result
            .get("structuredContent")
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(&route_output_schema(), structured, "route")?;
        assert_eq!(
            structured.pointer("/routing/bga_escape/mode"),
            Some(&json!("auto"))
        );
        assert_eq!(
            structured.pointer("/routing/bga_escape/arrays"),
            Some(&json!(1))
        );
        assert_eq!(
            structured.pointer("/routing/bga_escape/components"),
            Some(&json!(["U1"]))
        );
        assert_eq!(
            structured.pointer("/routing/bga_escape/vias"),
            Some(&json!(16))
        );
        assert_eq!(
            structured.pointer("/routing/bga_escape/candidates"),
            Some(&json!(16))
        );
        assert_eq!(
            structured.pointer("/routing/bga_escape/skipped"),
            Some(&json!(0))
        );
        assert_eq!(structured.pointer("/success"), Some(&json!(true)));
        assert!(
            structured
                .pointer("/diagnostics")
                .and_then(Value::as_array)
                .is_some_and(|items| items
                    .iter()
                    .any(|item| item["code"] == "bga_escape_summary")),
            "{structured}"
        );

        let off = call_tool_result(
            "route",
            &json!({
                "design": fixture("bga_escape.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "max_grid_refinements": 0,
                "negotiation_rounds": 1,
                "bga_escape": "off",
            }),
        )?;
        assert_ne!(off.get("isError"), Some(&json!(true)), "{off}");
        let off_structured = off
            .get("structuredContent")
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(&route_output_schema(), off_structured, "route")?;
        assert_eq!(
            off_structured.pointer("/routing/bga_escape"),
            Some(&Value::Null)
        );
        assert_eq!(
            off_structured.pointer("/routing/fanout_vias"),
            Some(&json!(0))
        );

        let bad = call_tool_result(
            "route",
            &json!({
                "design": fixture("bga_escape.dsn"),
                "bga_escape": "sometimes",
            }),
        );
        assert!(
            bad.is_err(),
            "invalid bga_escape enum must be rejected: {bad:?}"
        );
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one fixture exercises inline/file metadata, no-metadata null output and validation errors"
    )]
    fn route_diff_pair_metadata_reports_skew_gap_and_meander() -> Result<(), String> {
        let metadata = json!({
            "schema": "rurouting-diff-pairs/1",
            "pairs": [{"name": "TX", "a": "TXP", "b": "TXN", "gap": 200, "width": 150, "target_skew": 50}],
        });
        for pair_input in [
            json!({"diff_pairs": metadata.clone()}),
            json!({"diff_pairs_file": fixture("diff_pair.json")}),
        ] {
            let mut arguments = json!({
                "design": fixture("diff_pair.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "max_grid_refinements": 0,
            });
            if let (Some(target), Some(extra)) = (arguments.as_object_mut(), pair_input.as_object())
            {
                for (key, value) in extra {
                    target.insert(key.clone(), value.clone());
                }
            }
            let result = call_tool_result("route", &arguments)?;
            assert_ne!(result.get("isError"), Some(&json!(true)), "{result}");
            let structured = result
                .get("structuredContent")
                .ok_or_else(|| "missing structuredContent".to_string())?;
            validate_schema(&route_output_schema(), structured, "route")?;
            assert_eq!(
                structured.pointer("/routing/diff_pairs/declared"),
                Some(&json!(true))
            );
            assert_eq!(
                structured.pointer("/routing/diff_pairs/pairs/0/name"),
                Some(&json!("TX"))
            );
            assert_eq!(
                structured.pointer("/routing/diff_pairs/pairs/0/a"),
                Some(&json!("TXP"))
            );
            assert_eq!(
                structured.pointer("/routing/diff_pairs/pairs/0/b"),
                Some(&json!("TXN"))
            );
            assert_eq!(
                structured.pointer("/routing/diff_pairs/pairs/0/width_um"),
                Some(&json!(150.0))
            );
            assert_eq!(
                structured.pointer("/routing/diff_pairs/pairs/0/gap_um"),
                Some(&json!(200.0))
            );
            assert_eq!(
                structured.pointer("/routing/diff_pairs/pairs/0/target_skew_um"),
                Some(&json!(50.0))
            );
            assert_eq!(
                structured.pointer("/routing/diff_pairs/pairs/0/skew_ok"),
                Some(&json!(true))
            );
            assert_eq!(
                structured.pointer("/routing/diff_pairs/pairs/0/gap_ok"),
                Some(&json!(true))
            );
            assert_eq!(
                structured.pointer("/routing/diff_pairs/pairs/0/meander_status"),
                Some(&json!("equalized"))
            );
            assert!(
                structured
                    .pointer("/routing/diff_pairs/pairs/0/skew_after_um")
                    .and_then(Value::as_f64)
                    .is_some_and(|skew| skew <= 50.001),
                "{structured}"
            );
            assert!(
                structured
                    .pointer("/routing/diff_pairs/pairs/0/min_gap_um")
                    .and_then(Value::as_f64)
                    .is_some_and(|gap| gap >= 199.9),
                "{structured}"
            );
            assert!(
                structured
                    .pointer("/routing/diff_pairs/pairs/0/coupling_ratio")
                    .and_then(Value::as_f64)
                    .is_some_and(|ratio| ratio > 0.3),
                "{structured}"
            );
            assert_eq!(structured.pointer("/success"), Some(&json!(true)));
            assert_eq!(
                structured.pointer("/drc/violations"),
                Some(&json!([])),
                "{structured}"
            );
        }

        // Without metadata the pair stage stays inactive and reports null.
        let plain = call_tool_result(
            "route",
            &json!({
                "design": fixture("diff_pair.dsn"),
                "max_threads": 1,
                "gpu_enabled": false,
                "max_grid_refinements": 0,
            }),
        )?;
        let plain_structured = plain
            .get("structuredContent")
            .ok_or_else(|| "missing structuredContent".to_string())?;
        validate_schema(&route_output_schema(), plain_structured, "route")?;
        assert_eq!(
            plain_structured.pointer("/routing/diff_pairs"),
            Some(&Value::Null)
        );

        // Validation errors surface before routing.
        for (extra, needle) in [
            (
                json!({"diff_pair_routing": "on"}),
                "requires explicit diff-pair metadata",
            ),
            (
                json!({"diff_pairs": {"schema": "rurouting-diff-pairs/1", "pairs": [{"a": "TXP", "b": "TXN", "gap": 500}]}}),
                "exceeds the pairwise class clearance",
            ),
            (
                json!({"diff_pairs": metadata, "diff_pairs_file": fixture("diff_pair.json")}),
                "mutually exclusive",
            ),
        ] {
            let mut arguments = json!({"design": fixture("diff_pair.dsn")});
            if let (Some(target), Some(extra_map)) = (arguments.as_object_mut(), extra.as_object())
            {
                for (key, value) in extra_map {
                    target.insert(key.clone(), value.clone());
                }
            }
            let error = call_tool_result("route", &arguments)?;
            assert_eq!(error.get("isError"), Some(&json!(true)), "{error}");
            let text = error
                .pointer("/content/0/text")
                .and_then(Value::as_str)
                .unwrap_or_default();
            assert!(text.contains(needle), "expected {needle:?} in {error}");
        }
        Ok(())
    }
}
