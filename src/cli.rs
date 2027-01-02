//! Headless command-line interface modelled on the Freerouting CLI.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde_json::Value;

use crate::drc;
use crate::engine::{self, DEFAULT_COPPER_TO_EDGE_UM, RouteConfig};
use crate::mcp;
use crate::placement::{
    self, DEFAULT_PLACEMENT_MAX_CANDIDATES, DEFAULT_PLACEMENT_MAX_MOVABLE_PINS,
    DEFAULT_PLACEMENT_MAX_ROUNDS, DEFAULT_PLACEMENT_RADIUS_UM, DEFAULT_PLACEMENT_STEP_UM,
    PlacementConfig, PlacementEvaluation,
};
use crate::router;
use crate::ses;
use crate::verify;

#[derive(Debug, Default)]
struct Cli {
    design_files: Vec<PathBuf>,
    output: Option<PathBuf>,
    drc: Option<PathBuf>,
    max_passes: Option<u32>,
    max_ripups: Option<u32>,
    pass_no_progress_limit: Option<u32>,
    pass_no_ripup_limit: Option<u32>,
    pass_no_improvement_limit: Option<u32>,
    cycle_detection: Option<bool>,
    oscillation_detection: Option<bool>,
    oscillation_round_limit: Option<u32>,
    keep_best_pass: Option<bool>,
    max_threads: Option<usize>,
    optimizer: Option<bool>,
    optimizer_passes: Option<u32>,
    optimizer_threshold_pct: Option<f64>,
    routing_enabled: Option<bool>,
    ignore_classes: Vec<String>,
    grid_pitch_um: Option<f64>,
    max_grid_cells_per_layer: Option<usize>,
    max_grid_refinements: Option<u32>,
    pad_escape_width_um: Option<f64>,
    copper_to_edge_um: Option<f64>,
    plane_as_obstacle: Option<bool>,
    fanout: Option<bool>,
    fanout_min_pins: Option<usize>,
    bga_escape: Option<String>,
    bga_escape_min_pads: Option<usize>,
    diff_pairs: Option<String>,
    diff_pairs_file: Option<PathBuf>,
    diff_pair_routing: Option<String>,
    diff_pair_meander: Option<String>,
    teardrops: Option<bool>,
    negotiation_rounds: Option<u32>,
    stagnation_round_limit: Option<u32>,
    window_repair_alternates: Option<bool>,
    max_steps: Option<u64>,
    via_cost: Option<u32>,
    foreign_net_penalty: Option<u32>,
    history_step: Option<u32>,
    history_band_pitches: Option<u32>,
    present_congestion: Option<bool>,
    present_congestion_weight: Option<u32>,
    present_congestion_history_step: Option<u32>,
    reachability_budget_cells: Option<usize>,
    optimizer_via_penalty_pitches: Option<u32>,
    optimizer_detour_threshold_percent: Option<f64>,
    optimizer_no_via_retry: Option<bool>,
    adaptive_grid_pitch_divisor: Option<f64>,
    adaptive_grid_pitch_min_um: Option<f64>,
    adaptive_grid_pitch_max_um: Option<f64>,
    grid_refinement_factor: Option<u32>,
    sequential_retry_enabled: Option<bool>,
    refinement_threads: Option<usize>,
    fanout_min_distance_cells: Option<u32>,
    fanout_max_distance_cells: Option<u32>,
    teardrop_width_ratio: Option<f64>,
    teardrop_length_ratio: Option<f64>,
    teardrop_min_length_um: Option<f64>,
    teardrop_max_length_um: Option<f64>,
    teardrop_min_width_um: Option<f64>,
    teardrop_max_width_um: Option<f64>,
    octilinear_max_iterations: Option<u32>,
    angle_restriction: Option<String>,
    via_in_pad: Option<bool>,
    via_touching_pad: Option<bool>,
    hole_to_hole_clearance_um: Option<f64>,
    hole_clearance_um: Option<f64>,
    via_drills_um: Option<BTreeMap<String, f64>>,
    default_via_drill_um: Option<f64>,
    via_dfm_fixed_copper: Option<String>,
    fixed_copper_nets: Option<BTreeMap<String, String>>,
    fixed_copper_map: Option<PathBuf>,
    priority_net_classes: Vec<String>,
    gpu: Option<bool>,
    gpu_adapter: Option<String>,
    gpu_backend: Option<String>,
    gpu_max_elements: Option<u32>,
    gpu_max_tiles: Option<usize>,
    gpu_policy: Option<String>,
    gpu_min_builds: Option<u32>,
    gpu_auto_min_elements: Option<u32>,
    gpu_auto_max_elements: Option<u32>,
    gpu_search_enabled: Option<bool>,
    gpu_search_policy: Option<String>,
    gpu_search_min_nodes: Option<u64>,
    gpu_search_mode: Option<String>,
    octilinear_style: Option<bool>,
    copper_attach: Option<bool>,
    gcell_enabled: Option<bool>,
    gcell_pitch_um: Option<f64>,
    gcell_max_iterations: Option<u32>,
    gcell_present_weight: Option<u32>,
    gcell_history_weight: Option<u32>,
    gcell_via_cost: Option<u32>,
    gcell_bend_cost: Option<u32>,
    gcell_corridor_dilation: Option<u32>,
    gcell_off_penalty_factor: Option<f64>,
    gcell_capacity_scale_permille: Option<u32>,
    portfolio_enabled: Option<String>,
    portfolio_auto: Option<bool>,
    portfolio_variants: Vec<String>,
    portfolio_max_variants: Option<usize>,
    gcell_target_cells: Option<usize>,
    gcell_max_cells: Option<usize>,
    gcell_max_expansions: Option<u64>,
    gcell_max_expansions_per_connection: Option<u64>,
    gcell_repair_guidance: Option<bool>,
    gcell_min_corridor_cells: Option<u32>,
    gcell_layer_agnostic: Option<bool>,
    gcell_guide_bus_links: Option<bool>,
    gcell_max_guided_rounds: Option<u32>,
    gcell_gate_wide_bus: Option<bool>,
    gcell_min_connections: Option<u64>,
    gcell_min_grid_cells: Option<u64>,
    gcell_max_plan_iterations: Option<u32>,
    checkpoint_on_best: Option<bool>,
    checkpoint_interval_ms: Option<u64>,
    checkpoint_drc: Option<bool>,
    checkpoint_output: Option<PathBuf>,
    checkpoint_drc_output: Option<PathBuf>,
    verify_ses: Option<verify::VerifySesMode>,
    ses: Option<PathBuf>,
    ses_report: Option<PathBuf>,
    placement: Option<bool>,
    placement_fixed_components: Vec<String>,
    placement_movable_components: Vec<String>,
    placement_max_movable_pins: Option<usize>,
    placement_radius_um: Option<f64>,
    placement_step_um: Option<f64>,
    placement_rotations: Vec<f64>,
    placement_max_candidates: Option<usize>,
    placement_max_rounds: Option<u32>,
    placement_evaluation: Option<String>,
    placement_time_budget_ms: Option<u64>,
    placement_report: Option<PathBuf>,
    adjusted_dsn: Option<PathBuf>,
    adjusted_pcb: Option<PathBuf>,
    help: bool,
    version: bool,
}

/// Runs the command-line program.
#[expect(
    clippy::too_many_lines,
    reason = "the top-level flow reads better as one linear pipeline"
)]
pub fn run(args: &[String]) -> ExitCode {
    if let Some(first) = args.first() {
        if first == "mcp" {
            return mcp::run(&args[1..]);
        }
        if first == "hello" {
            println!("Hello, world!");
            return ExitCode::SUCCESS;
        }
    }
    let (profile_only, args) = if args.first().is_some_and(|argument| argument == "profile") {
        (true, &args[1..])
    } else {
        (false, args)
    };
    let cli = match parse_args(args) {
        Ok(cli) => cli,
        Err(error) => {
            eprintln!("rurouting: {error}");
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    if cli.help {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if cli.version {
        println!("rurouting {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    if cli.design_files.is_empty() {
        eprintln!("rurouting: no input design file specified (use -de <design.dsn>)");
        return ExitCode::from(2);
    }
    let fixed_copper_file = match cli
        .fixed_copper_map
        .as_deref()
        .map(engine::load_fixed_copper_map_file)
        .transpose()
    {
        Ok(value) => value,
        Err(error) => {
            eprintln!("rurouting: {error}");
            return ExitCode::from(2);
        }
    };
    let fixed_copper_nets = match engine::merge_fixed_copper_maps(
        cli.fixed_copper_nets.clone().unwrap_or_default(),
        fixed_copper_file,
    ) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("rurouting: {error}");
            return ExitCode::from(2);
        }
    };
    let loaded = match engine::load_design_with_fixed_copper(&cli.design_files, &fixed_copper_nets)
    {
        Ok(loaded) => loaded,
        Err(error) => {
            eprintln!("rurouting: {error}");
            return ExitCode::from(1);
        }
    };
    for diagnostic in &loaded.diagnostics {
        if diagnostic.code.starts_with("fixed_copper") {
            if diagnostic.severity == "info" {
                println!("fixed copper: {}", diagnostic.message);
            } else {
                eprintln!("warning: {}", diagnostic.message);
            }
        } else if diagnostic.code.starts_with("routing_intent") {
            if diagnostic.severity == "info" {
                println!("routing intent: {}", diagnostic.message);
            } else {
                eprintln!("warning: {}", diagnostic.message);
            }
        }
    }
    let board = loaded.board;
    let session_name = loaded.session_name;
    let routing_intent = loaded.routing_intent.clone();
    println!(
        "board: {} ({} layers, {} nets, {} pads, {} existing traces)",
        board.name,
        board.layers.len(),
        board.nets.len(),
        board.pads.len(),
        board.traces.len()
    );
    let placement_evaluation = match cli.placement_evaluation.as_deref() {
        Some(value) => match PlacementEvaluation::parse(value) {
            Ok(evaluation) => evaluation,
            Err(error) => {
                eprintln!("rurouting: {error}");
                return ExitCode::from(2);
            }
        },
        None => PlacementEvaluation::default(),
    };
    let (portfolio_enabled, portfolio_auto) = {
        let mut enabled = crate::portfolio::DEFAULT_PORTFOLIO_ENABLED;
        let mut auto = crate::portfolio::DEFAULT_PORTFOLIO_AUTO;
        let mut disabled_explicitly = false;
        if let Some(value) = cli.portfolio_enabled.as_deref() {
            match value {
                "auto" => {
                    enabled = true;
                    auto = true;
                }
                "true" => enabled = true,
                "false" => {
                    enabled = false;
                    auto = false;
                    disabled_explicitly = true;
                }
                _ => {}
            }
        }
        if let Some(value) = cli.portfolio_auto {
            if value && disabled_explicitly {
                eprintln!(
                    "rurouting: router.portfolio.auto=true conflicts with router.portfolio.enabled=false"
                );
                return ExitCode::from(2);
            }
            auto = value;
            if auto {
                enabled = true;
            }
        }
        (enabled, auto)
    };
    let diff_pairs =
        match load_diff_pairs(cli.diff_pairs.as_deref(), cli.diff_pairs_file.as_deref()) {
            Ok(diff_pairs) => diff_pairs,
            Err(error) => {
                eprintln!("rurouting: {error}");
                return ExitCode::from(2);
            }
        };
    let (gpu_search_enabled, gpu_search_policy) = match crate::gpu_search::resolve_policy(
        cli.gpu_search_enabled,
        cli.gpu_search_policy.as_deref(),
    ) {
        Ok(resolved) => resolved,
        Err(error) => {
            eprintln!("rurouting: {error}");
            return ExitCode::from(2);
        }
    };
    let config = RouteConfig {
        max_passes: cli.max_passes.unwrap_or(10),
        max_ripups: cli.max_ripups.unwrap_or(200),
        pass_no_progress_limit: cli.pass_no_progress_limit.unwrap_or(1),
        pass_no_ripup_limit: cli.pass_no_ripup_limit.unwrap_or(1),
        pass_no_improvement_limit: cli.pass_no_improvement_limit.unwrap_or(0),
        cycle_detection: cli.cycle_detection.unwrap_or(true),
        oscillation_detection: cli.oscillation_detection.unwrap_or(true),
        oscillation_round_limit: cli.oscillation_round_limit.unwrap_or(2),
        keep_best_pass: cli.keep_best_pass.unwrap_or(false),
        verify_ses: cli.verify_ses.unwrap_or_default(),
        grid_pitch_um: cli.grid_pitch_um,
        max_grid_cells_per_layer: cli.max_grid_cells_per_layer.unwrap_or(4_000_000),
        max_grid_refinements: cli.max_grid_refinements.unwrap_or(2),
        pad_escape_width_um: cli.pad_escape_width_um,
        copper_to_edge_um: cli
            .copper_to_edge_um
            .or(loaded.copper_to_edge_um)
            .unwrap_or(DEFAULT_COPPER_TO_EDGE_UM),
        plane_as_obstacle: cli.plane_as_obstacle.unwrap_or(false),
        optimizer: cli.optimizer.unwrap_or(true),
        optimizer_passes: cli.optimizer_passes.unwrap_or(2),
        optimizer_improvement_threshold: cli.optimizer_threshold_pct.unwrap_or(2.5),
        ignore_net_classes: cli.ignore_classes.clone(),
        routing_intent,
        max_threads: cli.max_threads.unwrap_or(0),
        fanout: cli.fanout.unwrap_or(false),
        fanout_min_pins: cli.fanout_min_pins.unwrap_or(12),
        bga_escape: cli.bga_escape.unwrap_or_else(|| "off".to_string()),
        bga_escape_min_pads: cli
            .bga_escape_min_pads
            .unwrap_or(crate::bga::DEFAULT_BGA_MIN_PADS),
        diff_pairs,
        diff_pair_routing: cli.diff_pair_routing.unwrap_or_else(|| "auto".to_string()),
        diff_pair_meander: cli.diff_pair_meander.unwrap_or_else(|| "auto".to_string()),
        teardrops: cli.teardrops.unwrap_or(false),
        negotiation_rounds: cli.negotiation_rounds.unwrap_or(4),
        stagnation_round_limit: cli.stagnation_round_limit.unwrap_or(2),
        window_repair_alternates: cli.window_repair_alternates.unwrap_or(false),
        max_steps: cli.max_steps.unwrap_or(10_000_000),
        angle_restriction: cli
            .angle_restriction
            .unwrap_or_else(|| "45_degree".to_string()),
        via_in_pad: cli.via_in_pad.unwrap_or(false),
        via_touching_pad: cli.via_touching_pad.unwrap_or(false),
        hole_to_hole_clearance_um: cli
            .hole_to_hole_clearance_um
            .unwrap_or(crate::dfm::DEFAULT_HOLE_TO_HOLE_CLEARANCE_UM),
        hole_clearance_um: cli
            .hole_clearance_um
            .unwrap_or(crate::dfm::DEFAULT_HOLE_CLEARANCE_UM),
        via_drills_um: cli.via_drills_um.unwrap_or_default(),
        default_via_drill_um: cli.default_via_drill_um,
        via_dfm_fixed_copper: cli
            .via_dfm_fixed_copper
            .unwrap_or_else(|| "warn".to_string()),
        fixed_copper_nets,
        via_cost: cli.via_cost.unwrap_or(80),
        foreign_net_penalty: cli.foreign_net_penalty.unwrap_or(200),
        history_step: cli.history_step.unwrap_or(10),
        history_band_pitches: cli.history_band_pitches.unwrap_or(8),
        present_congestion: cli.present_congestion.unwrap_or(false),
        present_congestion_weight: cli.present_congestion_weight.unwrap_or(8),
        present_congestion_history_step: cli.present_congestion_history_step.unwrap_or(0),
        reachability_budget_cells: cli.reachability_budget_cells.unwrap_or(100_000),
        optimizer_via_penalty_pitches: cli.optimizer_via_penalty_pitches.unwrap_or(10),
        optimizer_detour_threshold_percent: cli.optimizer_detour_threshold_percent.unwrap_or(50.0),
        optimizer_no_via_retry: cli.optimizer_no_via_retry.unwrap_or(true),
        adaptive_grid_pitch_divisor: cli.adaptive_grid_pitch_divisor.unwrap_or(4.0),
        adaptive_grid_pitch_min_um: cli.adaptive_grid_pitch_min_um.unwrap_or(25.0),
        adaptive_grid_pitch_max_um: cli.adaptive_grid_pitch_max_um.unwrap_or(100.0),
        grid_refinement_factor: cli.grid_refinement_factor.unwrap_or(2),
        sequential_retry_enabled: cli.sequential_retry_enabled.unwrap_or(true),
        refinement_threads: cli.refinement_threads.unwrap_or(1),
        fanout_min_distance_cells: cli.fanout_min_distance_cells.unwrap_or(2),
        fanout_max_distance_cells: cli.fanout_max_distance_cells.unwrap_or(16),
        teardrop_width_ratio: cli.teardrop_width_ratio.unwrap_or(2.0),
        teardrop_length_ratio: cli.teardrop_length_ratio.unwrap_or(2.0),
        teardrop_min_length_um: cli.teardrop_min_length_um.unwrap_or(0.0),
        teardrop_max_length_um: cli.teardrop_max_length_um.unwrap_or(0.0),
        teardrop_min_width_um: cli.teardrop_min_width_um.unwrap_or(0.0),
        teardrop_max_width_um: cli.teardrop_max_width_um.unwrap_or(0.0),
        octilinear_max_iterations: cli.octilinear_max_iterations.unwrap_or(3),
        priority_net_classes: cli.priority_net_classes.clone(),
        gpu: cli.gpu.unwrap_or(cfg!(feature = "gpu")),
        gpu_adapter: cli.gpu_adapter.unwrap_or_else(|| "auto".to_string()),
        gpu_backend: cli.gpu_backend.unwrap_or_else(|| "auto".to_string()),
        gpu_max_elements: cli
            .gpu_max_elements
            .unwrap_or(crate::grid::DEFAULT_GPU_MAX_ELEMENTS),
        gpu_max_tiles: cli
            .gpu_max_tiles
            .unwrap_or(crate::grid::DEFAULT_GPU_MAX_TILES),
        gpu_policy: cli.gpu_policy.unwrap_or_else(|| "auto".to_string()),
        gpu_min_builds: cli
            .gpu_min_builds
            .unwrap_or(crate::grid::DEFAULT_GPU_MIN_BUILDS),
        gpu_auto_min_elements: cli
            .gpu_auto_min_elements
            .unwrap_or(crate::grid::DEFAULT_GPU_AUTO_MIN_ELEMENTS),
        gpu_auto_max_elements: cli
            .gpu_auto_max_elements
            .unwrap_or(crate::grid::DEFAULT_GPU_AUTO_MAX_ELEMENTS),
        gpu_search_enabled,
        gpu_search_policy: gpu_search_policy.as_str().to_string(),
        gpu_search_min_nodes: cli
            .gpu_search_min_nodes
            .unwrap_or(crate::gpu_search::DEFAULT_GPU_SEARCH_MIN_NODES),
        gpu_search_mode: cli.gpu_search_mode.unwrap_or_else(|| "prune".to_string()),
        octilinear_style: cli.octilinear_style.unwrap_or(false),
        copper_attach: cli.copper_attach.unwrap_or(false),
        gcell_enabled: cli.gcell_enabled.unwrap_or(false),
        gcell_pitch_um: cli.gcell_pitch_um,
        gcell_max_iterations: cli.gcell_max_iterations.unwrap_or(4),
        gcell_present_weight: cli.gcell_present_weight.unwrap_or(60),
        gcell_history_weight: cli.gcell_history_weight.unwrap_or(40),
        gcell_via_cost: cli.gcell_via_cost.unwrap_or(20),
        gcell_bend_cost: cli.gcell_bend_cost.unwrap_or(2),
        gcell_corridor_dilation: cli.gcell_corridor_dilation.unwrap_or(1),
        gcell_off_penalty_factor: cli.gcell_off_penalty_factor.unwrap_or(0.5),
        gcell_capacity_scale_permille: cli.gcell_capacity_scale_permille.unwrap_or(1000),
        portfolio_enabled,
        portfolio_auto,
        portfolio_variants: if cli.portfolio_variants.is_empty() {
            crate::portfolio::DEFAULT_PORTFOLIO_VARIANTS
                .iter()
                .map(|name| (*name).to_string())
                .collect()
        } else {
            cli.portfolio_variants.clone()
        },
        portfolio_max_variants: cli
            .portfolio_max_variants
            .unwrap_or(crate::portfolio::DEFAULT_PORTFOLIO_MAX_VARIANTS),
        gcell_target_cells: cli.gcell_target_cells.unwrap_or(20_000),
        gcell_max_cells: cli.gcell_max_cells.unwrap_or(65_536),
        gcell_max_expansions: cli.gcell_max_expansions.unwrap_or(20_000_000),
        gcell_max_expansions_per_connection: cli
            .gcell_max_expansions_per_connection
            .unwrap_or(200_000),
        gcell_repair_guidance: cli.gcell_repair_guidance.unwrap_or(false),
        gcell_min_corridor_cells: cli.gcell_min_corridor_cells.unwrap_or(0),
        gcell_layer_agnostic: cli.gcell_layer_agnostic.unwrap_or(false),
        gcell_guide_bus_links: cli.gcell_guide_bus_links.unwrap_or(true),
        gcell_max_guided_rounds: cli.gcell_max_guided_rounds.unwrap_or(0),
        gcell_gate_wide_bus: cli.gcell_gate_wide_bus.unwrap_or(true),
        gcell_min_connections: cli
            .gcell_min_connections
            .unwrap_or(crate::gcell::DEFAULT_GCELL_MIN_CONNECTIONS),
        gcell_min_grid_cells: cli
            .gcell_min_grid_cells
            .unwrap_or(crate::gcell::DEFAULT_GCELL_MIN_GRID_CELLS),
        gcell_max_plan_iterations: cli
            .gcell_max_plan_iterations
            .unwrap_or(crate::gcell::DEFAULT_GCELL_MAX_PLAN_ITERATIONS),
        checkpoint_on_best: cli.checkpoint_on_best.unwrap_or(false),
        checkpoint_interval_ms: cli.checkpoint_interval_ms.unwrap_or(0),
        checkpoint_drc: cli.checkpoint_drc.unwrap_or(false),
        checkpoint_output: cli
            .checkpoint_output
            .as_ref()
            .map(|path| path.display().to_string()),
        checkpoint_drc_output: cli
            .checkpoint_drc_output
            .as_ref()
            .map(|path| path.display().to_string()),
        placement: PlacementConfig {
            enabled: cli.placement.unwrap_or(false),
            fixed_components: cli.placement_fixed_components.clone(),
            movable_components: cli.placement_movable_components.clone(),
            max_movable_pins: cli
                .placement_max_movable_pins
                .unwrap_or(DEFAULT_PLACEMENT_MAX_MOVABLE_PINS),
            radius_um: cli
                .placement_radius_um
                .unwrap_or(DEFAULT_PLACEMENT_RADIUS_UM),
            step_um: cli.placement_step_um.unwrap_or(DEFAULT_PLACEMENT_STEP_UM),
            rotations_deg: cli.placement_rotations.clone(),
            max_candidates: cli
                .placement_max_candidates
                .unwrap_or(DEFAULT_PLACEMENT_MAX_CANDIDATES),
            max_rounds: cli
                .placement_max_rounds
                .unwrap_or(DEFAULT_PLACEMENT_MAX_ROUNDS),
            evaluation: placement_evaluation,
            time_budget_ms: cli.placement_time_budget_ms.unwrap_or(0),
        },
    };
    if let Err(error) = config.validate() {
        eprintln!("rurouting: {error}");
        return ExitCode::from(2);
    }
    if let Err(error) = config.validate_diff_pairs_for_board(&board) {
        eprintln!("rurouting: {error}");
        return ExitCode::from(2);
    }
    let router_options = config.to_router_options(&board);
    if profile_only {
        let output_requested = cli.output.is_some()
            || cli.drc.is_some()
            || cli.placement_report.is_some()
            || cli.adjusted_dsn.is_some()
            || cli.adjusted_pcb.is_some()
            || cli.checkpoint_output.is_some()
            || cli.checkpoint_drc_output.is_some()
            || cli.ses.is_some()
            || cli.ses_report.is_some()
            || matches!(cli.verify_ses, Some(verify::VerifySesMode::Always));
        if output_requested {
            eprintln!(
                "rurouting: profile prints a short summary to stdout and does not write route, DRC or placement outputs"
            );
            return ExitCode::from(2);
        }
        let profile = crate::profile::build_board_profile_with_options(
            &board,
            &router_options,
            Some(&loaded.fixed_copper),
        );
        println!("{}", profile_summary(&profile));
        return ExitCode::SUCCESS;
    }
    let verify_mode = config.verify_ses;
    if cli.ses.is_some() {
        if cli.output.is_some() {
            eprintln!("rurouting: --ses verifies an existing SES and cannot be combined with -do");
            return ExitCode::from(2);
        }
        if verify_mode == verify::VerifySesMode::Always {
            eprintln!(
                "rurouting: --ses verifies an existing SES; do not combine it with --verify_ses true/always"
            );
            return ExitCode::from(2);
        }
        if verify_mode == verify::VerifySesMode::Never {
            eprintln!(
                "rurouting: --ses verifies an existing SES; do not combine it with --verify_ses false/never"
            );
            return ExitCode::from(2);
        }
        if cli.placement_report.is_some()
            || cli.adjusted_dsn.is_some()
            || cli.adjusted_pcb.is_some()
            || cli.checkpoint_output.is_some()
            || cli.checkpoint_drc_output.is_some()
            || config.checkpoint_on_best
            || config.checkpoint_interval_ms > 0
        {
            eprintln!(
                "rurouting: --ses is verification-only and cannot be combined with placement or checkpoint outputs"
            );
            return ExitCode::from(2);
        }
    } else if cli.ses_report.is_some() && verify_mode == verify::VerifySesMode::Never {
        eprintln!(
            "rurouting: --ses_report requires --ses <file> or an enabled verification (verify_ses is never)"
        );
        return ExitCode::from(2);
    }
    if let Some(ses_path) = cli.ses.as_deref() {
        return run_ses_verification(
            &board,
            &session_name,
            &config,
            &loaded.diagnostics,
            &loaded.fixed_copper,
            &SesVerificationPaths {
                ses: ses_path,
                report: cli.ses_report.as_deref(),
                drc: cli.drc.as_deref(),
            },
        );
    }
    let placement_outputs_requested =
        cli.placement_report.is_some() || cli.adjusted_dsn.is_some() || cli.adjusted_pcb.is_some();
    if !config.placement.enabled && placement_outputs_requested {
        eprintln!(
            "rurouting: --placement_report/--adjusted_dsn/--adjusted_pcb require --router.placement.enabled true"
        );
        return ExitCode::from(2);
    }
    if config.placement.enabled && !cli.routing_enabled.unwrap_or(true) {
        eprintln!("rurouting: placement search requires routing to be enabled");
        return ExitCode::from(2);
    }
    let placement_options = config.placement.to_options(&board);
    let copper_to_edge = router_options.map.copper_to_edge;
    let fixed_non_compliant =
        router::non_compliant_fixed_trace_count(&board, router_options.angle_restriction);
    if fixed_non_compliant > 0
        && router_options.angle_restriction != router::AngleRestriction::AnyAngle
    {
        eprintln!(
            "fixed copper: {} trace(s) outside angle_restriction={} preserved unchanged",
            fixed_non_compliant,
            router_options.angle_restriction.as_str()
        );
    }
    let (resolved_drills, total_drills) = router_options.dfm.drill_coverage(&board);
    if resolved_drills < total_drills {
        eprintln!(
            "warning: via drill data is missing for {}/{} via padstack(s) ({}); hole DFM spacing is not checked for those vias",
            total_drills.saturating_sub(resolved_drills),
            total_drills,
            router_options.dfm.missing_drills(&board).join(", ")
        );
    }
    let checkpoint_enabled = config.checkpoint_on_best || config.checkpoint_interval_ms > 0;
    let checkpoint_output = config
        .checkpoint_output
        .as_deref()
        .map(PathBuf::from)
        .or_else(|| cli.output.clone());
    let checkpoint_drc_output = config
        .checkpoint_drc_output
        .as_deref()
        .map(PathBuf::from)
        .or_else(|| cli.drc.clone());
    if checkpoint_enabled && checkpoint_output.is_none() {
        eprintln!("rurouting: checkpointing requires -do or --checkpoint_output");
        return ExitCode::from(2);
    }
    if checkpoint_enabled && config.checkpoint_drc && checkpoint_drc_output.is_none() {
        eprintln!("rurouting: checkpoint_drc requires -drc or --checkpoint_drc_output");
        return ExitCode::from(2);
    }
    let checkpoint_writer = checkpoint_output
        .clone()
        .filter(|_| checkpoint_enabled)
        .map(|output_path| {
            std::sync::Arc::new(crate::checkpoint::CheckpointWriter::new(
                &board,
                session_name.clone(),
                copper_to_edge,
                crate::checkpoint::CheckpointConfig {
                    on_best: config.checkpoint_on_best,
                    interval_ms: config.checkpoint_interval_ms,
                    drc: config.checkpoint_drc,
                    output: output_path,
                    drc_output: checkpoint_drc_output.clone(),
                    job_id: None,
                    dfm: router_options.dfm.clone(),
                    ignore_net_classes: config.ignore_net_classes.clone(),
                    routing_intent: config.routing_intent.clone(),
                },
            ))
        });
    let checkpoint_sink = checkpoint_writer.as_ref().map(|writer| {
        let writer = std::sync::Arc::clone(writer);
        std::sync::Arc::new(move |snapshot: &router::RouteSnapshot| {
            if let Some(status) = writer.write_best(snapshot) {
                eprintln!(
                    "checkpoint: status={} routed={}/{} round={} pass={} session={} drc_output={}",
                    status.status,
                    status.routed,
                    status.connections,
                    status
                        .round
                        .map_or_else(String::new, |value| value.to_string()),
                    status
                        .pass
                        .map_or_else(String::new, |value| value.to_string()),
                    status.session_path,
                    status.drc_path.as_deref().unwrap_or("none")
                );
            }
        }) as router::RouteSnapshotSink
    });
    let original_board = board.clone();
    let routing_started = std::time::Instant::now();
    let routing_requested = cli.output.is_some()
        || checkpoint_writer.is_some()
        || config.placement.enabled
        || placement_outputs_requested
        || cli.ses_report.is_some()
        || verify_mode == verify::VerifySesMode::Always;
    let routing_ran = cli.routing_enabled.unwrap_or(true) && routing_requested;
    let verify_runs = match verify_mode {
        verify::VerifySesMode::Auto => routing_ran || cli.ses_report.is_some(),
        verify::VerifySesMode::Always => true,
        verify::VerifySesMode::Never => false,
    };
    let verification_reported = verify_runs
        && (verify_mode == verify::VerifySesMode::Always
            || cli.drc.is_some()
            || cli.ses_report.is_some());
    let outcome = if routing_ran {
        let control = router::RouteControl::unlimited().with_snapshot_sink(checkpoint_sink);
        Some(placement::search_and_route(
            &board,
            &router_options,
            &placement_options,
            &control,
        ))
    } else {
        None
    };
    let routing_elapsed_ms =
        u64::try_from(routing_started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let (board, routing, placement_report, placement_diagnostics) = match outcome {
        Some(outcome) => (
            outcome.board,
            Some(outcome.routing),
            outcome.report,
            outcome.diagnostics,
        ),
        None => (board, None, None, Vec::new()),
    };
    let empty_traces = Vec::new();
    let empty_vias = Vec::new();
    let traces = routing
        .as_ref()
        .map_or(&empty_traces, |result| &result.traces);
    let vias = routing.as_ref().map_or(&empty_vias, |result| &result.vias);
    let mut exit_code = ExitCode::SUCCESS;
    if let Some(result) = &routing {
        let stats = &result.stats;
        println!(
            "routing: {}/{} connections routed in {} passes, {} A* nodes, grid {}x{} at pitch {} ({})",
            stats.routed,
            stats.connections,
            stats.passes,
            stats.nodes,
            stats.grid_width,
            stats.grid_height,
            stats.grid_pitch,
            stats.grid_pitch_reason.as_str()
        );
        if stats.optimizer_candidates > 0 || stats.optimizer_improved > 0 {
            println!(
                "optimizer: {} candidate(s) considered, {} connection(s) improved, {} via(s) removed, weighted cost {} -> {}",
                stats.optimizer_candidates,
                stats.optimizer_improved,
                stats.optimizer_vias_saved,
                stats.optimizer_cost_before,
                stats.optimizer_cost_after
            );
        }
        if stats.fanout_vias > 0 {
            println!(
                "fanout: {} via(s) placed from {} candidate(s), {} skipped",
                stats.fanout_vias, stats.fanout_candidates, stats.fanout_skipped
            );
        }
        if let Some(bga) = &stats.bga_escape {
            println!(
                "bga_escape: mode {}, {} array(s), {} via(s) from {} candidate(s), {} skipped",
                bga.mode, bga.arrays, bga.vias, bga.candidates, bga.skipped
            );
        }
        if let Some(diff_pairs) = &stats.diff_pairs {
            if let Some(error) = &diff_pairs.error {
                println!(
                    "diff_pairs: metadata error ({error}); routing modes {}/{}",
                    diff_pairs.routing_mode, diff_pairs.meander_mode
                );
            }
            for pair in &diff_pairs.pairs {
                println!(
                    "diff_pair {}: {} -> {}, length {:.3}/{:.3} um, skew {:.3} -> {:.3} um (target {:.3} um, ok {}), gap {:.3} um (min {:.3} um, ok {}), coupling {:.1}%, meander {} ({} bump(s), +{:.3} um, {} rejected)",
                    pair.name,
                    pair.a,
                    pair.b,
                    pair.length_a_um,
                    pair.length_b_um,
                    pair.skew_before_um,
                    pair.skew_after_um,
                    pair.target_skew_um,
                    pair.skew_ok,
                    pair.gap_um,
                    pair.min_gap_um.unwrap_or(f64::NAN),
                    pair.gap_ok,
                    pair.coupling_ratio * 100.0,
                    pair.meander_status.as_str(),
                    pair.meander_bumps,
                    pair.meander_added_um,
                    pair.meander_rejected,
                );
            }
        }
        if stats.teardrops > 0 || stats.teardrops_skipped > 0 {
            println!(
                "teardrops: {} stub(s) added, {} skipped",
                stats.teardrops, stats.teardrops_skipped
            );
        }
        if stats.negotiation_rounds > 1 {
            println!("negotiation: {} round(s) used", stats.negotiation_rounds);
        }
        if let Some(reason) = &stats.negotiation_stopped {
            println!("negotiation: stopped early by {reason}");
        }
        if let Some(oscillation) = &stats.oscillation {
            println!(
                "oscillation: {} failed set over {} round(s) without improvement, {} match(es) at round {}, {} failed connection(s)",
                oscillation.pattern.as_str(),
                oscillation.rounds_without_improvement,
                oscillation.matches,
                oscillation.round,
                oscillation.failed_connections,
            );
        }
        if let Some(gcell) = &stats.gcell {
            if let Some(reason) = &gcell.skipped_reason {
                println!("gcell: skipped ({reason})");
            } else {
                println!(
                    "gcell: {:.3} mm grid {}x{}, {}/{} mapped, {} corridor(s), {} iteration(s), overflow {} over {} cell(s), {} unrouted, {} short/bus skipped, base cost {}",
                    gcell.pitch_um / 1000.0,
                    gcell.width,
                    gcell.height,
                    gcell.mapped_connections,
                    gcell.connections,
                    gcell.corridor_connections,
                    gcell.iterations,
                    gcell.total_overflow,
                    gcell.overflow_resources,
                    gcell.unrouted_connections,
                    gcell.skipped_short_connections + gcell.skipped_bus_connections,
                    gcell.base_cost,
                );
            }
        }
        if let Some(portfolio) = &stats.portfolio {
            println!(
                "portfolio: {}/{} variant(s) run, skipped {}, truncated {}, auto {}, winner {} (index {}, completed {}), stop {}{}",
                portfolio.variants_run,
                portfolio.variants_configured,
                portfolio.variants_skipped,
                portfolio.variants_truncated,
                portfolio.auto_mode,
                portfolio.winner,
                portfolio.winner_index,
                portfolio.champion_completed,
                portfolio.stop_reason.as_deref().unwrap_or("none"),
                portfolio
                    .auto_skip_reason
                    .as_deref()
                    .map_or_else(String::new, |reason| format!(", skip {reason}")),
            );
            for variant in &portfolio.variants {
                println!(
                    "portfolio[{}] {}: {}/{} routed, {} repair, cost {}, {} A* node(s), {} pass(es), {} GPU map(s), {} GPU search(es)/{} field(s)/{} fallback(s), {} ms, status {}",
                    variant.index,
                    variant.name,
                    variant.routed,
                    variant.connections,
                    variant.repair_recovered,
                    variant.route_cost,
                    variant.nodes,
                    variant.passes,
                    variant.gpu_maps,
                    variant.gpu_search_searches,
                    variant.gpu_search_fields,
                    variant.gpu_search_fallbacks,
                    variant.elapsed_ms,
                    variant.status,
                );
            }
        }
        if stats.present_congestion {
            println!(
                "present congestion: enabled ({} overuse history cell deposit(s))",
                stats.present_congestion_history_cells
            );
        } else if stats.present_congestion_gated {
            println!("present congestion: gated on dense-bus board (requested)");
        }
        for round in &stats.rounds {
            if round.end_routed != round.best_routed
                || round.stopped_by != router::RoundStopReason::Completed
            {
                println!(
                    "round {}: {} pass(es), ended {}/{}, best {}, stopped by {}",
                    round.round,
                    round.passes,
                    round.end_routed,
                    stats.connections,
                    round.best_routed,
                    round.stopped_by.as_str()
                );
            }
        }
        if stats.window_repair_recovered > 0 || !stats.window_repair_variants.is_empty() {
            let attempts: usize = stats
                .window_repair_variants
                .iter()
                .map(|variant| variant.attempts)
                .sum();
            println!(
                "window repair: {} connection(s) recovered ({} alternate) in {} trial(s)",
                stats.window_repair_recovered, stats.window_repair_alternate_recovered, attempts,
            );
            for variant in &stats.window_repair_variants {
                println!(
                    "window repair[{}]: {} trial(s), {} recovered",
                    variant.variant, variant.attempts, variant.recovered
                );
            }
        }
        if stats.dense_bus_recovered > 0 {
            println!(
                "dense-bus repair: {} connection(s) recovered",
                stats.dense_bus_recovered
            );
        }
        if stats.grid_refinement_attempts > 0 || stats.grid_refinement_skipped > 0 {
            println!(
                "refinement: {} attempted, {} accepted, {} skipped",
                stats.grid_refinement_attempts,
                stats.grid_refinements,
                stats.grid_refinement_skipped
            );
        }
        if stats.sequential_retry_attempts > 0 {
            println!(
                "retry: {} same-grid sequential attempt(s)",
                stats.sequential_retry_attempts
            );
        }
        if stats.style_traces > 0 {
            println!(
                "style: {} trace(s) rewritten with octilinear segments",
                stats.style_traces
            );
        }
        let neckdown = router::reduced_width_trace_count(&board, &result.traces);
        if neckdown > 0 {
            println!("neckdown: {neckdown} trace(s) keep a reduced pad-escape width");
        }
        // The default `auto` policy stays quiet when it did not attempt
        // anything (skipped small boards or unavailable GPU); explicit
        // `always` keeps the historical diagnostic line even with 0 attempts.
        let show_gpu_search = if stats.gpu_search.policy == "auto" {
            stats.gpu_search.searches > 0
        } else {
            stats.gpu_search.enabled
                || stats.gpu_search.searches > 0
                || !stats.gpu_search.reasons.is_empty()
        };
        if show_gpu_search {
            let reasons = if stats.gpu_search.reasons.is_empty() {
                String::new()
            } else {
                let list: Vec<String> = stats
                    .gpu_search
                    .reasons
                    .iter()
                    .map(|(reason, count)| format!("{reason}:{count}"))
                    .collect();
                format!(" [{}]", list.join(", "))
            };
            println!(
                "gpu search: enabled={}, policy={}, mode={}, {} attempt(s), {} field(s), {} prune(s), {} path(s), {} upload(s), {} fallback(s), {} ms{}",
                stats.gpu_search.enabled,
                stats.gpu_search.policy,
                router_options.gpu_search_mode.as_str(),
                stats.gpu_search.searches,
                stats.gpu_search.fields,
                stats.gpu_search.pruned,
                stats.gpu_search.routes,
                stats.gpu_search.uploads,
                stats.gpu_search.fallbacks,
                stats.gpu_search.ms,
                reasons
            );
        }
        if stats.gpu_maps > 0 {
            println!("gpu: {} obstacle map(s) rasterized", stats.gpu_maps);
        } else if stats.gpu_status.used {
            eprintln!(
                "note: GPU obstacle maps were used for intermediate trial/routing state, but the retained result uses CPU maps"
            );
        } else if router_options.map.effective_gpu_policy() != crate::grid::GpuPolicy::Off {
            let reason = stats
                .gpu_status
                .failure
                .as_deref()
                .or(stats.gpu_status.policy_reason.as_deref())
                .unwrap_or("feature/adapter unavailable or map exceeds GPU limits");
            eprintln!("note: GPU rasterization was not used ({reason}); used CPU");
        }
        for unrouted in result.unrouted.iter().take(20) {
            eprintln!(
                "unrouted: net {} {}-{} -> {}",
                unrouted.net, unrouted.from.component, unrouted.from.pin, unrouted.to
            );
        }
        if stats.unrouted > 0
            && router_options.angle_restriction != router::AngleRestriction::AnyAngle
        {
            eprintln!(
                "note: {} connection(s) remained unrouted under angle_restriction={}",
                stats.unrouted,
                router_options.angle_restriction.as_str()
            );
        }
        if stats.unrouted > 0 {
            exit_code = ExitCode::from(1);
        }
    }
    if let Some(report) = &placement_report {
        println!("{}", report.summary());
    }
    for diagnostic in &placement_diagnostics {
        if diagnostic.code == "placement_summary" {
            continue;
        }
        if diagnostic.severity == "info" {
            println!("placement: {}", diagnostic.message);
        } else {
            eprintln!("warning: {}", diagnostic.message);
        }
    }
    if let Some(report_path) = cli.placement_report.as_deref() {
        let Some(report) = &placement_report else {
            eprintln!("rurouting: placement report is unavailable");
            return ExitCode::from(1);
        };
        if let Err(error) =
            crate::checkpoint::write_bytes_atomic(report_path, report.to_json().as_bytes())
        {
            eprintln!("rurouting: cannot write {}: {error}", report_path.display());
            return ExitCode::from(1);
        }
        println!("placement report: {}", report_path.display());
    }
    if let Some(path) = cli.adjusted_dsn.as_deref() {
        let Some(source) = design_file_with_extension(&cli.design_files, "dsn") else {
            eprintln!("rurouting: --adjusted_dsn requires a .dsn design input");
            return ExitCode::from(2);
        };
        if let Err(error) = placement::write_adjusted_dsn(&original_board, &board, source, path) {
            eprintln!("rurouting: cannot write {}: {error}", path.display());
            return ExitCode::from(1);
        }
        println!("adjusted dsn: {}", path.display());
    }
    if let Some(path) = cli.adjusted_pcb.as_deref() {
        let Some(source) = design_file_with_extension(&cli.design_files, "kicad_pcb") else {
            eprintln!("rurouting: --adjusted_pcb requires a .kicad_pcb design input");
            return ExitCode::from(2);
        };
        if let Err(error) = placement::write_adjusted_pcb(&original_board, &board, source, path) {
            eprintln!("rurouting: cannot write {}: {error}", path.display());
            return ExitCode::from(1);
        }
        println!("adjusted pcb: {}", path.display());
    }
    let mut final_report = None;
    let ses_text = if cli.output.is_some() || verify_runs {
        Some(ses::write_ses(&board, traces, vias, &session_name))
    } else {
        None
    };
    if let Some(output) = cli.output.as_deref() {
        let text = ses_text.as_deref().unwrap_or_default();
        if let Err(error) = crate::checkpoint::write_bytes_atomic(output, text.as_bytes()) {
            eprintln!("rurouting: cannot write {}: {error}", output.display());
            return ExitCode::from(1);
        }
        println!("wrote {}", output.display());
    }
    let mut memory_report = None;
    if cli.drc.is_some() || verify_runs {
        let mut report = drc::check_board_with_options(
            &board,
            traces,
            vias,
            copper_to_edge,
            &router_options.dfm,
        );
        report.scope_ignored_classes_with_intent(
            &board,
            &router_options.ignore_net_classes,
            &router_options.routing_intent,
        );
        memory_report = Some(report);
    }
    let mut verification_diagnostics: Vec<crate::model::Diagnostic> = Vec::new();
    let mut verification_json: Option<Value> = None;
    if verify_runs {
        let Some(report) = memory_report.as_ref() else {
            eprintln!(
                "rurouting: internal error: in-memory DRC report missing for SES verification"
            );
            return ExitCode::from(1);
        };
        let ses_source = if let Some(output) = cli.output.as_deref() {
            match std::fs::read_to_string(output) {
                Ok(text) => text,
                Err(error) => {
                    eprintln!("rurouting: cannot read back {}: {error}", output.display());
                    return ExitCode::from(1);
                }
            }
        } else {
            ses_text.clone().unwrap_or_default()
        };
        let loaded_original = match engine::load_design_with_fixed_copper(
            &cli.design_files,
            &config.fixed_copper_nets,
        ) {
            Ok(loaded) => loaded,
            Err(error) => {
                eprintln!("rurouting: cannot reload original design for SES verification: {error}");
                return ExitCode::from(1);
            }
        };
        let expected = verify::ExpectedRoute {
            board: &board,
            traces,
            vias,
            report,
        };
        let verification = match verify::verify_ses(
            &loaded_original.board,
            &session_name,
            &config,
            &ses_source,
            Some(&expected),
        ) {
            Ok(verification) => verification,
            Err(error) => {
                eprintln!("rurouting: SES verification failed: {error}");
                return ExitCode::from(1);
            }
        };
        let value = verification.to_json();
        let quiet = !verification_reported;
        // A bare auto route stays silent when verification passes so default
        // pure-route output is unchanged; failures are always reported.
        if !quiet || !verification.verified() {
            for diagnostic in verification.diagnostics() {
                if diagnostic.severity == "info" {
                    println!("ses verification: {}", diagnostic.message);
                } else {
                    eprintln!("warning: {}", diagnostic.message);
                }
            }
            if let Some(items) = value["mismatches"].as_array() {
                for entry in items.iter().take(20) {
                    eprintln!(
                        "ses verification mismatch: [{}] {}: {}",
                        entry["section"].as_str().unwrap_or("?"),
                        entry["code"].as_str().unwrap_or("?"),
                        entry["message"].as_str().unwrap_or("?")
                    );
                }
            }
        }
        if let Some(path) = cli.ses_report.as_deref() {
            if let Err(error) = write_verification_report(path, &value) {
                eprintln!("rurouting: cannot write {}: {error}", path.display());
                return ExitCode::from(1);
            }
            println!("ses report: {}", path.display());
        }
        // Auto verification on a bare route does not gate on DRC findings;
        // explicit modes and report/DRC requests keep the clean-DRC gate.
        if !verification.verified() || (verification_reported && !verification.drc_clean()) {
            exit_code = ExitCode::from(1);
        }
        verification_diagnostics = verification.diagnostics().to_vec();
        verification_json = Some(value);
    }
    if let Some(report_path) = cli.drc.as_deref() {
        let Some(report) = memory_report.as_ref() else {
            eprintln!("rurouting: internal error: in-memory DRC report missing");
            return ExitCode::from(1);
        };
        let mut report_diagnostics = loaded.diagnostics.clone();
        engine::append_drc_diagnostics(&board, &config, report, &mut report_diagnostics);
        report_diagnostics.extend(verification_diagnostics.iter().cloned());
        for diagnostic in &report_diagnostics {
            if diagnostic.code == "fixed_input_via_dfm" {
                if diagnostic.severity == "warning" {
                    eprintln!("warning: {}", diagnostic.message);
                } else {
                    println!("fixed input via dfm: {}", diagnostic.message);
                }
            }
        }
        let mut value = match serde_json::from_str::<serde_json::Value>(&report.to_json()) {
            Ok(value) => value,
            Err(error) => {
                eprintln!("rurouting: serialize DRC report: {error}");
                return ExitCode::from(1);
            }
        };
        value["diagnostics"] = serde_json::json!(engine::diagnostics_json(&report_diagnostics));
        value["fixed_copper"] = engine::fixed_copper_json(&loaded.fixed_copper);
        let mut effective_options = engine::drc_effective_options_json(&board, &config);
        if let Some(object) = effective_options.as_object_mut() {
            object.insert(
                "verify_ses".to_string(),
                serde_json::json!(verify_mode.as_str()),
            );
            object.insert("verify_ses_ran".to_string(), serde_json::json!(verify_runs));
        }
        value["effective_options"] = effective_options;
        if let Some(verification) = &verification_json {
            value["ses_verification"] = verification.clone();
        }
        let json = match serde_json::to_string_pretty(&value) {
            Ok(text) => format!("{text}\n"),
            Err(error) => {
                eprintln!("rurouting: serialize DRC report: {error}");
                return ExitCode::from(1);
            }
        };
        if let Err(error) = crate::checkpoint::write_bytes_atomic(report_path, json.as_bytes()) {
            eprintln!("rurouting: cannot write {}: {error}", report_path.display());
            return ExitCode::from(1);
        }
        println!(
            "drc: {} violation(s), {} fixed-input violation(s) across {} items (report: {})",
            report.violations.len(),
            report.fixed_input_violations.len(),
            report.items_checked,
            report_path.display()
        );
        if !report.is_clean() {
            exit_code = ExitCode::from(1);
        }
        final_report = Some(report.clone());
    }
    if let (Some(writer), Some(result)) = (&checkpoint_writer, &routing) {
        let status = match result.status {
            router::RouteStatus::Completed => "completed",
            router::RouteStatus::TimeBudgetExceeded | router::RouteStatus::Stopped => "partial",
            router::RouteStatus::Cancelled => "cancelled",
        };
        let stop_reason = match result.status {
            router::RouteStatus::TimeBudgetExceeded => Some("time_budget"),
            router::RouteStatus::Stopped => Some("user_stop"),
            router::RouteStatus::Cancelled => Some("cancelled"),
            router::RouteStatus::Completed => None,
        };
        let final_round = result.stats.rounds.last().map(|round| round.round);
        let final_pass = result.stats.rounds.last().map(|round| round.passes);
        if let Some(written) = writer.finalize(
            &result.traces,
            &result.vias,
            result.stats.routed,
            result.stats.connections,
            status,
            stop_reason,
            final_round,
            final_pass,
            routing_elapsed_ms,
            final_report.as_ref(),
        ) {
            eprintln!(
                "checkpoint: final status={} routed={}/{} session={} drc_output={}",
                written.status,
                written.routed,
                written.connections,
                written.session_path,
                written.drc_path.as_deref().unwrap_or("none")
            );
        }
        if let Some(error) = writer.last_error() {
            eprintln!("checkpoint: {error}");
        }
    }
    if cli.output.is_none()
        && cli.drc.is_none()
        && checkpoint_writer.is_none()
        && !config.placement.enabled
        && !verify_runs
    {
        println!("no output requested; parsed the design only");
    }
    exit_code
}

fn write_verification_report(path: &std::path::Path, value: &Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|error| format!("serialize SES verification: {error}"))?;
    crate::checkpoint::write_bytes_atomic(path, format!("{text}\n").as_bytes())
}

struct SesVerificationPaths<'a> {
    ses: &'a std::path::Path,
    report: Option<&'a std::path::Path>,
    drc: Option<&'a std::path::Path>,
}

fn run_ses_verification(
    board: &crate::model::Board,
    session_name: &str,
    config: &RouteConfig,
    loaded_diagnostics: &[crate::model::Diagnostic],
    fixed_copper: &crate::model::FixedCopperSummary,
    paths: &SesVerificationPaths<'_>,
) -> ExitCode {
    let ses_text = match std::fs::read_to_string(paths.ses) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("rurouting: cannot read {}: {error}", paths.ses.display());
            return ExitCode::from(1);
        }
    };
    let verification = match verify::verify_ses(board, session_name, config, &ses_text, None) {
        Ok(verification) => verification,
        Err(error) => {
            eprintln!("rurouting: {error}");
            return ExitCode::from(1);
        }
    };
    let value = verification.to_json();
    for diagnostic in verification.diagnostics() {
        if diagnostic.severity == "info" {
            println!("ses verification: {}", diagnostic.message);
        } else {
            eprintln!("warning: {}", diagnostic.message);
        }
    }
    if let Some(items) = value["mismatches"].as_array() {
        for entry in items.iter().take(20) {
            eprintln!(
                "ses verification mismatch: [{}] {}: {}",
                entry["section"].as_str().unwrap_or("?"),
                entry["code"].as_str().unwrap_or("?"),
                entry["message"].as_str().unwrap_or("?")
            );
        }
    }
    if let Some(path) = paths.report {
        if let Err(error) = write_verification_report(path, &value) {
            eprintln!("rurouting: cannot write {}: {error}", path.display());
            return ExitCode::from(1);
        }
        println!("ses report: {}", path.display());
    }
    let mut exit_code = ExitCode::SUCCESS;
    if let Some(report_path) = paths.drc {
        let report = verification.report();
        let mut diagnostics = loaded_diagnostics.to_vec();
        engine::append_drc_diagnostics(board, config, report, &mut diagnostics);
        diagnostics.extend(verification.diagnostics().iter().cloned());
        for diagnostic in &diagnostics {
            if diagnostic.code == "fixed_input_via_dfm" {
                if diagnostic.severity == "warning" {
                    eprintln!("warning: {}", diagnostic.message);
                } else {
                    println!("fixed input via dfm: {}", diagnostic.message);
                }
            }
        }
        let mut report_value = match serde_json::from_str::<Value>(&report.to_json()) {
            Ok(value) => value,
            Err(error) => {
                eprintln!("rurouting: serialize DRC report: {error}");
                return ExitCode::from(1);
            }
        };
        report_value["diagnostics"] = serde_json::json!(engine::diagnostics_json(&diagnostics));
        report_value["fixed_copper"] = engine::fixed_copper_json(fixed_copper);
        let mut effective_options = engine::drc_effective_options_json(board, config);
        if let Some(object) = effective_options.as_object_mut() {
            object.insert("verify_ses".to_string(), serde_json::json!("always"));
            object.insert("verify_ses_ran".to_string(), serde_json::json!(true));
        }
        report_value["effective_options"] = effective_options;
        report_value["ses_verification"] = value.clone();
        let json = match serde_json::to_string_pretty(&report_value) {
            Ok(text) => format!("{text}\n"),
            Err(error) => {
                eprintln!("rurouting: serialize DRC report: {error}");
                return ExitCode::from(1);
            }
        };
        if let Err(error) = crate::checkpoint::write_bytes_atomic(report_path, json.as_bytes()) {
            eprintln!("rurouting: cannot write {}: {error}", report_path.display());
            return ExitCode::from(1);
        }
        println!(
            "drc: {} violation(s), {} fixed-input violation(s) across {} items (report: {})",
            report.violations.len(),
            report.fixed_input_violations.len(),
            report.items_checked,
            report_path.display()
        );
        if !report.is_clean() {
            exit_code = ExitCode::from(1);
        }
    }
    if !verification.verified() || !verification.drc_clean() {
        exit_code = ExitCode::from(1);
    }
    exit_code
}

fn profile_text<'a>(profile: &'a Value, pointer: &str) -> &'a str {
    profile
        .pointer(pointer)
        .and_then(Value::as_str)
        .unwrap_or("?")
}

fn pad_escape_summary_line(profile: &Value, connections: u64) -> String {
    profile
        .pointer("/pin_escape/pad_escape")
        .filter(|value| !value.is_null())
        .map_or_else(String::new, |escape| {
            let width = escape
                .get("width_um")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let unreachable = escape
                .get("unreachable_connections")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let reachable = escape
                .get("reachable_connections")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let recoverable = escape
                .get("recoverable_connections")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            format!(
                "\npad escape ({width:.3} um): {unreachable} unreachable of {connections} ({reachable} reachable, {recoverable} recoverable)"
            )
        })
}

fn profile_summary(profile: &Value) -> String {
    let name = profile_text(profile, "/design/name");
    let hard_ok = profile
        .pointer("/hard_gate/ok")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let hard_reasons: Vec<&str> = profile
        .pointer("/hard_gate/reasons")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |entries| {
            entries
                .iter()
                .filter_map(|entry| entry.get("code").and_then(Value::as_str))
                .collect()
        });
    let not_checked: Vec<&str> = profile
        .pointer("/hard_gate/not_checked")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |entries| {
            entries.iter().filter_map(Value::as_str).collect()
        });
    let gate = if hard_ok {
        "ok".to_string()
    } else if hard_reasons.is_empty() {
        "blocked".to_string()
    } else {
        format!("blocked ({})", hard_reasons.join(", "))
    };
    let gate_line = if not_checked.is_empty() {
        format!("hard gate: {gate}")
    } else {
        format!("hard gate: {gate}; not checked: {}", not_checked.join(", "))
    };
    let tier = profile_text(profile, "/risk/tier");
    let fine = profile_text(profile, "/risk/dimensions/fine_pitch_escape");
    let density = profile_text(profile, "/risk/dimensions/local_density");
    let crossings = profile_text(profile, "/risk/dimensions/airwire_crossings");
    let scale = profile_text(profile, "/risk/dimensions/board_scale");
    let connections = profile
        .pointer("/connectivity/connections")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let pin_connections = profile
        .pointer("/connectivity/pin_connections")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let plane_connections = profile
        .pointer("/connectivity/plane_connections")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let dangling = profile
        .pointer("/connectivity/dangling_pins")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let pin_escape_connections = profile
        .pointer("/pin_escape/connections")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let pin_escape_reachable = profile
        .pointer("/pin_escape/reachable_connections")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let pin_escape_unreachable = profile
        .pointer("/pin_escape/unreachable_connections")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let pad_escape_line = pad_escape_summary_line(profile, pin_escape_connections);
    let hpwl = profile
        .pointer("/airwire/hpwl_total_mm")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let mst = profile
        .pointer("/airwire/mst_total_mm")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let foreign_crossings = profile
        .pointer("/crossings/estimated_foreign_crossings")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let percent = profile
        .pointer("/layout_score/percent")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let band = profile_text(profile, "/layout_score/band");
    let budget = profile
        .pointer("/layout_score/time_budget_ms")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let priority = profile_text(profile, "/layout_score/optimization/priority");
    format!(
        "profile: {name}\n{gate_line}\nrisk: {tier} (fine_pitch_escape={fine}, local_density={density}, airwire_crossings={crossings}, board_scale={scale})\nconnections: {connections} (pin {pin_connections}, plane {plane_connections}), dangling pins: {dangling}\npin escape: {pin_escape_unreachable} unreachable of {pin_escape_connections} connection(s) ({pin_escape_reachable} reachable){pad_escape_line}\nairwire: HPWL {hpwl:.3} mm, MST {mst:.3} mm, estimated foreign crossings: {foreign_crossings}\nlayout score: {percent}% ({band}) at {budget} ms; optimization priority {priority}"
    )
}

#[expect(
    clippy::too_many_lines,
    reason = "the option table is intentionally one flat match"
)]
fn parse_args(args: &[String]) -> Result<Cli, String> {
    let mut cli = Cli::default();
    let mut index = 0;
    while index < args.len() {
        let argument = args[index].as_str();
        if argument == "--help" || argument == "-h" || argument == "-help" {
            cli.help = true;
            index += 1;
            continue;
        }
        if argument == "--version" || argument == "-version" {
            cli.version = true;
            index += 1;
            continue;
        }
        if let Some(value) = argument.strip_prefix("--") {
            let (name, inline) = match value.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (value, None),
            };
            match name {
                "design" => {
                    cli.design_files =
                        split_design_list(&take_value(args, &mut index, inline, name)?);
                }
                "output" => {
                    cli.output = Some(PathBuf::from(take_value(args, &mut index, inline, name)?));
                }
                "drc" => {
                    cli.drc = Some(PathBuf::from(take_value(args, &mut index, inline, name)?));
                }
                "verify_ses" | "verify-ses" => {
                    cli.verify_ses = Some(verify::VerifySesMode::parse(&take_value(
                        args, &mut index, inline, name,
                    )?)?);
                }
                "ses" => {
                    cli.ses = Some(PathBuf::from(take_value(args, &mut index, inline, name)?));
                }
                "ses_report" | "ses-report" => {
                    cli.ses_report =
                        Some(PathBuf::from(take_value(args, &mut index, inline, name)?));
                }
                "router.autorouter.max_passes" => {
                    cli.max_passes = Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.max_ripups" => {
                    cli.max_ripups = Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.pass_no_progress_limit" => {
                    cli.pass_no_progress_limit =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.pass_no_ripup_limit" => {
                    cli.pass_no_ripup_limit =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.pass_no_improvement_limit" => {
                    cli.pass_no_improvement_limit =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.cycle_detection" => {
                    cli.cycle_detection =
                        Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.oscillation_detection" => {
                    cli.oscillation_detection =
                        Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.oscillation_round_limit" => {
                    cli.oscillation_round_limit =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.keep_best_pass" => {
                    cli.keep_best_pass =
                        Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.max_threads" => {
                    cli.max_threads =
                        Some(parse_usize(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.max_threads" | "router.optimizer.max_threads" => {
                    let _ = take_value(args, &mut index, inline, name)?;
                }
                "router.optimizer.improvement_threshold" => {
                    cli.optimizer_threshold_pct =
                        Some(parse_f64(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.optimizer.max_passes" => {
                    cli.optimizer_passes =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.optimizer.enabled" => {
                    cli.optimizer = Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.enabled" => {
                    cli.routing_enabled =
                        Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.ignore_net_classes" => {
                    cli.ignore_classes = split_list(&take_value(args, &mut index, inline, name)?);
                }
                "router.grid_pitch_um" => {
                    cli.grid_pitch_um =
                        Some(parse_f64(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.max_grid_cells_per_layer" => {
                    cli.max_grid_cells_per_layer =
                        Some(parse_usize(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.max_grid_refinements" => {
                    cli.max_grid_refinements =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.pad_escape_width_um" => {
                    cli.pad_escape_width_um =
                        Some(parse_f64(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.copper_to_edge_clearance_um" => {
                    cli.copper_to_edge_um =
                        Some(parse_f64(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.plane_as_obstacle" => {
                    cli.plane_as_obstacle =
                        Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.fanout.enabled" => {
                    cli.fanout = Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.fanout.min_pins" => {
                    cli.fanout_min_pins =
                        Some(parse_usize(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.teardrops.enabled" => {
                    cli.teardrops = Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.negotiation_rounds" => {
                    cli.negotiation_rounds =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.stagnation_round_limit" => {
                    cli.stagnation_round_limit =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.window_repair_alternates" => {
                    cli.window_repair_alternates =
                        Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.max_steps" => {
                    cli.max_steps = Some(parse_u64(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.via_cost" => {
                    cli.via_cost = Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.foreign_net_penalty" => {
                    cli.foreign_net_penalty =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.history_step" => {
                    cli.history_step =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.history_band_pitches" => {
                    cli.history_band_pitches =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.present_congestion" => {
                    cli.present_congestion =
                        Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.present_congestion_weight" => {
                    cli.present_congestion_weight =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.present_congestion_history_step" => {
                    cli.present_congestion_history_step =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.reachability_budget_cells" => {
                    cli.reachability_budget_cells =
                        Some(parse_usize(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.optimizer.via_penalty_pitches" => {
                    cli.optimizer_via_penalty_pitches =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.optimizer.detour_threshold_percent" => {
                    cli.optimizer_detour_threshold_percent =
                        Some(parse_f64(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.optimizer.no_via_retry" => {
                    cli.optimizer_no_via_retry =
                        Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.adaptive_grid_pitch_divisor" => {
                    cli.adaptive_grid_pitch_divisor =
                        Some(parse_f64(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.adaptive_grid_pitch_min_um" => {
                    cli.adaptive_grid_pitch_min_um =
                        Some(parse_f64(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.adaptive_grid_pitch_max_um" => {
                    cli.adaptive_grid_pitch_max_um =
                        Some(parse_f64(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.grid_refinement_factor" => {
                    cli.grid_refinement_factor =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.sequential_retry_enabled" => {
                    cli.sequential_retry_enabled =
                        Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.refinement_threads" => {
                    cli.refinement_threads =
                        Some(parse_usize(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.bga_escape" => {
                    let value = take_value(args, &mut index, inline, name)?;
                    if crate::bga::BgaEscapeMode::parse(&value).is_none() {
                        return Err("router.bga_escape must be auto, on or off".to_string());
                    }
                    cli.bga_escape = Some(value);
                }
                "router.bga_escape_min_pads" => {
                    cli.bga_escape_min_pads =
                        Some(parse_usize(&take_value(args, &mut index, inline, name)?)?);
                }
                "diff_pairs" => {
                    cli.diff_pairs = Some(take_value(args, &mut index, inline, name)?);
                }
                "diff_pairs_file" => {
                    cli.diff_pairs_file =
                        Some(PathBuf::from(take_value(args, &mut index, inline, name)?));
                }
                "router.diff_pair_routing" => {
                    let value = take_value(args, &mut index, inline, name)?;
                    if crate::diff_pair::DiffPairMode::parse(&value).is_none() {
                        return Err("router.diff_pair_routing must be auto, on or off".to_string());
                    }
                    cli.diff_pair_routing = Some(value);
                }
                "router.diff_pair_meander" => {
                    let value = take_value(args, &mut index, inline, name)?;
                    if crate::diff_pair::DiffPairMode::parse(&value).is_none() {
                        return Err("router.diff_pair_meander must be auto, on or off".to_string());
                    }
                    cli.diff_pair_meander = Some(value);
                }
                "router.fanout.min_distance_cells" => {
                    cli.fanout_min_distance_cells =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.fanout.max_distance_cells" => {
                    cli.fanout_max_distance_cells =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.teardrops.width_ratio" => {
                    cli.teardrop_width_ratio =
                        Some(parse_f64(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.teardrops.length_ratio" => {
                    cli.teardrop_length_ratio =
                        Some(parse_f64(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.teardrops.min_length_um" => {
                    cli.teardrop_min_length_um =
                        Some(parse_f64(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.teardrops.max_length_um" => {
                    cli.teardrop_max_length_um =
                        Some(parse_f64(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.teardrops.min_width_um" => {
                    cli.teardrop_min_width_um =
                        Some(parse_f64(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.teardrops.max_width_um" => {
                    cli.teardrop_max_width_um =
                        Some(parse_f64(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.octilinear_style.max_iterations" => {
                    cli.octilinear_max_iterations =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gcell.enabled" => {
                    cli.gcell_enabled =
                        Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gcell.pitch_um" => {
                    cli.gcell_pitch_um =
                        Some(parse_f64(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gcell.max_iterations" => {
                    cli.gcell_max_iterations =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gcell.present_weight" => {
                    cli.gcell_present_weight =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gcell.history_weight" => {
                    cli.gcell_history_weight =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gcell.via_cost" => {
                    cli.gcell_via_cost =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gcell.bend_cost" => {
                    cli.gcell_bend_cost =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gcell.corridor_dilation" => {
                    cli.gcell_corridor_dilation =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gcell.off_penalty_factor" => {
                    cli.gcell_off_penalty_factor =
                        Some(parse_f64(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gcell.capacity_scale_permille" => {
                    cli.gcell_capacity_scale_permille =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.portfolio.enabled" => {
                    let value = take_value(args, &mut index, inline, name)?;
                    let lower = value.to_ascii_lowercase();
                    if lower != "auto" {
                        parse_bool(&value)?;
                    }
                    cli.portfolio_enabled = Some(lower);
                }
                "router.portfolio.auto" => {
                    cli.portfolio_auto =
                        Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.portfolio.variants" => {
                    cli.portfolio_variants =
                        split_list(&take_value(args, &mut index, inline, name)?);
                }
                "router.portfolio.max_variants" => {
                    cli.portfolio_max_variants =
                        Some(parse_usize(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gcell.target_cells" => {
                    cli.gcell_target_cells =
                        Some(parse_usize(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gcell.max_cells" => {
                    cli.gcell_max_cells =
                        Some(parse_usize(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gcell.max_expansions" => {
                    cli.gcell_max_expansions =
                        Some(parse_u64(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gcell.max_expansions_per_connection" => {
                    cli.gcell_max_expansions_per_connection =
                        Some(parse_u64(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gcell.repair_guidance" => {
                    cli.gcell_repair_guidance =
                        Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gcell.min_corridor_cells" => {
                    cli.gcell_min_corridor_cells =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gcell.layer_agnostic" => {
                    cli.gcell_layer_agnostic =
                        Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gcell.guide_bus_links" => {
                    cli.gcell_guide_bus_links =
                        Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gcell.max_guided_rounds" => {
                    cli.gcell_max_guided_rounds =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gcell.gate_wide_bus" => {
                    cli.gcell_gate_wide_bus =
                        Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gcell.min_connections" => {
                    cli.gcell_min_connections =
                        Some(parse_u64(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gcell.min_grid_cells" => {
                    cli.gcell_min_grid_cells =
                        Some(parse_u64(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gcell.max_plan_iterations" => {
                    cli.gcell_max_plan_iterations =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.autorouter.priority_net_classes" => {
                    cli.priority_net_classes =
                        split_list(&take_value(args, &mut index, inline, name)?);
                }
                "router.gpu.enabled" => {
                    cli.gpu = Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gpu.adapter" => {
                    cli.gpu_adapter = Some(take_value(args, &mut index, inline, name)?);
                }
                "router.gpu.backend" => {
                    cli.gpu_backend = Some(take_value(args, &mut index, inline, name)?);
                }
                "router.gpu.max_elements" => {
                    cli.gpu_max_elements =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gpu.max_tiles" => {
                    cli.gpu_max_tiles =
                        Some(parse_usize(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gpu.policy" => {
                    cli.gpu_policy = Some(take_value(args, &mut index, inline, name)?);
                }
                "router.gpu.min_builds" => {
                    cli.gpu_min_builds =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gpu.auto_min_elements" => {
                    cli.gpu_auto_min_elements =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gpu.auto_max_elements" => {
                    cli.gpu_auto_max_elements =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gpu.search_enabled" => {
                    cli.gpu_search_enabled =
                        Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gpu.search_policy" => {
                    cli.gpu_search_policy = Some(take_value(args, &mut index, inline, name)?);
                }
                "router.gpu.search_min_nodes" => {
                    cli.gpu_search_min_nodes =
                        Some(parse_u64(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.gpu.search_mode" => {
                    cli.gpu_search_mode = Some(take_value(args, &mut index, inline, name)?);
                }
                "router.octilinear_style.enabled" => {
                    cli.octilinear_style =
                        Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.attach.copper" => {
                    cli.copper_attach =
                        Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "angle_restriction" | "router.autorouter.angle_restriction" => {
                    cli.angle_restriction = Some(take_value(args, &mut index, inline, name)?);
                }
                "via_in_pad" => {
                    cli.via_in_pad =
                        Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "via_touching_pad" => {
                    cli.via_touching_pad =
                        Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "hole_to_hole_clearance_um" => {
                    cli.hole_to_hole_clearance_um =
                        Some(parse_f64(&take_value(args, &mut index, inline, name)?)?);
                }
                "hole_clearance_um" => {
                    cli.hole_clearance_um =
                        Some(parse_f64(&take_value(args, &mut index, inline, name)?)?);
                }
                "via_drills_um" => {
                    let value = take_value(args, &mut index, inline, name)?;
                    cli.via_drills_um = Some(parse_drill_map(&value)?);
                }
                "default_via_drill_um" => {
                    cli.default_via_drill_um =
                        Some(parse_f64(&take_value(args, &mut index, inline, name)?)?);
                }
                "via_dfm_fixed_copper" => {
                    cli.via_dfm_fixed_copper = Some(take_value(args, &mut index, inline, name)?);
                }
                "fixed_copper_nets" | "fixed-copper-nets" => {
                    let value = take_value(args, &mut index, inline, name)?;
                    cli.fixed_copper_nets = Some(parse_fixed_copper_map(&value)?);
                }
                "fixed_copper_map" | "fixed-copper-map" => {
                    cli.fixed_copper_map =
                        Some(PathBuf::from(take_value(args, &mut index, inline, name)?));
                }
                "checkpoint_on_best" => {
                    cli.checkpoint_on_best =
                        Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "checkpoint_interval_ms" => {
                    cli.checkpoint_interval_ms =
                        Some(parse_u64(&take_value(args, &mut index, inline, name)?)?);
                }
                "checkpoint_drc" => {
                    cli.checkpoint_drc =
                        Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "checkpoint_output" => {
                    cli.checkpoint_output =
                        Some(PathBuf::from(take_value(args, &mut index, inline, name)?));
                }
                "checkpoint_drc_output" => {
                    cli.checkpoint_drc_output =
                        Some(PathBuf::from(take_value(args, &mut index, inline, name)?));
                }
                "router.placement.enabled" => {
                    cli.placement = Some(parse_bool(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.placement.fixed_components" => {
                    cli.placement_fixed_components =
                        split_list(&take_value(args, &mut index, inline, name)?);
                }
                "router.placement.movable_components" => {
                    cli.placement_movable_components =
                        split_list(&take_value(args, &mut index, inline, name)?);
                }
                "router.placement.max_movable_pins" => {
                    cli.placement_max_movable_pins =
                        Some(parse_usize(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.placement.radius_um" => {
                    cli.placement_radius_um =
                        Some(parse_f64(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.placement.step_um" => {
                    cli.placement_step_um =
                        Some(parse_f64(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.placement.rotations" => {
                    cli.placement_rotations =
                        parse_f64_list(&take_value(args, &mut index, inline, name)?)?;
                }
                "router.placement.max_candidates" => {
                    cli.placement_max_candidates =
                        Some(parse_usize(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.placement.max_rounds" => {
                    cli.placement_max_rounds =
                        Some(parse_u32(&take_value(args, &mut index, inline, name)?)?);
                }
                "router.placement.evaluation" => {
                    cli.placement_evaluation = Some(take_value(args, &mut index, inline, name)?);
                }
                "router.placement.time_budget_ms" => {
                    cli.placement_time_budget_ms =
                        Some(parse_u64(&take_value(args, &mut index, inline, name)?)?);
                }
                "placement_report" => {
                    cli.placement_report =
                        Some(PathBuf::from(take_value(args, &mut index, inline, name)?));
                }
                "adjusted_dsn" => {
                    cli.adjusted_dsn =
                        Some(PathBuf::from(take_value(args, &mut index, inline, name)?));
                }
                "adjusted_pcb" => {
                    cli.adjusted_pcb =
                        Some(PathBuf::from(take_value(args, &mut index, inline, name)?));
                }
                "gui.enabled" => {
                    if parse_bool(&take_value(args, &mut index, inline, name)?)? {
                        return Err(
                            "the GUI is not supported; this build is headless-only".to_string()
                        );
                    }
                }
                "api_server.enabled" => {
                    if parse_bool(&take_value(args, &mut index, inline, name)?)? {
                        return Err(
                            "the REST API server is not supported; this build is headless-only"
                                .to_string(),
                        );
                    }
                }
                "mcp_server.enabled" => {
                    if parse_bool(&take_value(args, &mut index, inline, name)?)? {
                        return Err(
                            "start the MCP server with the 'rurouting mcp' subcommand".to_string()
                        );
                    }
                }
                _ => return Err(format!("unknown option '--{name}'")),
            }
            index += 1;
            continue;
        }
        if let Some(flag) = argument.strip_prefix('-') {
            match flag {
                "de" => {
                    cli.design_files =
                        split_design_list(&take_value(args, &mut index, None, flag)?);
                }
                "do" => {
                    cli.output = Some(PathBuf::from(take_value(args, &mut index, None, flag)?));
                }
                "drc" => {
                    cli.drc = Some(PathBuf::from(take_value(args, &mut index, None, flag)?));
                }
                "mp" => {
                    cli.max_passes = Some(parse_u32(&take_value(args, &mut index, None, flag)?)?);
                }
                "mt" => {
                    let threads = parse_i64(&take_value(args, &mut index, None, flag)?)?;
                    if threads <= 0 {
                        cli.optimizer = Some(false);
                    } else {
                        cli.max_threads = Some(usize::try_from(threads).unwrap_or(0));
                    }
                }
                "inc" => {
                    cli.ignore_classes = split_list(&take_value(args, &mut index, None, flag)?);
                }
                "oit" | "spl" | "is" | "us" | "hr" | "im" | "di" | "dr" => {
                    let _ = take_value(args, &mut index, None, flag)?;
                    eprintln!("note: '-{flag}' is accepted for compatibility and has no effect");
                }
                other => return Err(format!("unknown option '-{other}'")),
            }
            index += 1;
            continue;
        }
        return Err(format!("unexpected argument '{argument}'"));
    }
    Ok(cli)
}

fn take_value(
    args: &[String],
    index: &mut usize,
    inline: Option<&str>,
    name: &str,
) -> Result<String, String> {
    if let Some(value) = inline {
        return Ok(value.to_string());
    }
    let next = index.checked_add(1).and_then(|position| args.get(position));
    let Some(next) = next else {
        return Err(format!("option '{name}' needs a value"));
    };
    *index += 1;
    Ok(next.clone())
}

fn split_design_list(value: &str) -> Vec<PathBuf> {
    value
        .split('+')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(PathBuf::from)
        .collect()
}

fn design_file_with_extension<'a>(files: &'a [PathBuf], extension: &str) -> Option<&'a PathBuf> {
    files.iter().find(|path| {
        path.extension()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case(extension))
    })
}

fn split_list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

fn parse_f64_list(value: &str) -> Result<Vec<f64>, String> {
    split_list(value)
        .iter()
        .map(|part| {
            part.parse::<f64>()
                .map_err(|_| format!("invalid number '{part}'"))
        })
        .collect()
}

fn parse_bool(value: &str) -> Result<bool, String> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "1" | "on" | "yes" => Ok(true),
        "false" | "0" | "off" | "no" => Ok(false),
        _ => Err(format!("invalid boolean '{value}'")),
    }
}

fn parse_u32(value: &str) -> Result<u32, String> {
    value
        .parse::<u32>()
        .map_err(|_| format!("invalid unsigned integer '{value}'"))
}

fn parse_u64(value: &str) -> Result<u64, String> {
    value
        .parse::<u64>()
        .map_err(|_| format!("invalid unsigned integer '{value}'"))
}

fn parse_usize(value: &str) -> Result<usize, String> {
    value
        .parse::<usize>()
        .map_err(|_| format!("invalid integer '{value}'"))
}

fn parse_i64(value: &str) -> Result<i64, String> {
    value
        .parse::<i64>()
        .map_err(|_| format!("invalid integer '{value}'"))
}

fn parse_f64(value: &str) -> Result<f64, String> {
    value
        .parse::<f64>()
        .map_err(|_| format!("invalid number '{value}'"))
}

fn parse_drill_map(value: &str) -> Result<BTreeMap<String, f64>, String> {
    serde_json::from_str::<BTreeMap<String, f64>>(value)
        .map_err(|error| format!("invalid via_drills_um JSON object: {error}"))
}

fn parse_fixed_copper_map(value: &str) -> Result<BTreeMap<String, String>, String> {
    engine::parse_fixed_copper_map_text(value, "fixed_copper_nets")
}

/// Loads explicit diff-pair metadata from an inline JSON argument or a file.
///
/// `--diff_pairs` accepts either inline JSON (starting with `{`) or a file
/// path; `--diff_pairs_file` always reads a file. Supplying both is an error.
fn load_diff_pairs(
    inline: Option<&str>,
    file: Option<&Path>,
) -> Result<crate::diff_pair::DiffPairs, String> {
    if inline.is_some() && file.is_some() {
        return Err("--diff_pairs and --diff_pairs_file are mutually exclusive".to_string());
    }
    if let Some(path) = file {
        let text = fs::read_to_string(path)
            .map_err(|error| format!("cannot read diff_pairs_file {}: {error}", path.display()))?;
        return crate::diff_pair::DiffPairs::parse_str(
            &text,
            &format!("diff_pairs_file {}", path.display()),
        );
    }
    let Some(value) = inline else {
        return Ok(crate::diff_pair::DiffPairs::default());
    };
    let trimmed = value.trim();
    if trimmed.starts_with('{') {
        return crate::diff_pair::DiffPairs::parse_str(trimmed, "--diff_pairs");
    }
    let path = Path::new(trimmed);
    let text = fs::read_to_string(path).map_err(|error| {
        format!(
            "--diff_pairs must be inline JSON (starting with '{{') or a readable file path: {error}"
        )
    })?;
    crate::diff_pair::DiffPairs::parse_str(&text, &format!("--diff_pairs {}", path.display()))
}

const USAGE: &str = "\
rurouting — headless Specctra DSN autorouter

USAGE:
  rurouting -de <design> -do <output.ses> [options]
  rurouting -de <design> -drc <report.json> [options]
  rurouting -de <design> --ses <route.ses> [--ses_report <report.json>] [options]
                              verify an emitted SES against the design (no routing)
  rurouting profile -de <design> [options]
                              read-only BoardProfile + layout-score short summary
  rurouting mcp [--http <addr>]  MCP server (stdio or HTTP JSON-RPC)
  rurouting hello             smoke-test command

OPTIONS:
  -de <file>[+<extra>...]     input DSN or KiCad JSON, plus .rules/.kicad_dru/.kicad_pro/.kicad_pcb
  -do <file>                  output Specctra SES
  -drc <file>                 write a JSON DRC report
  --verify_ses <auto|true|false>
                              after routing, re-read the serialized SES and run the
                              independent exact DRC and in-memory comparison (default
                              auto: verify every routed run - a -drc or --ses_report
                              request reports and gates on clean DRC, while a bare -do
                              route verifies silently and gates only on verification
                              failure; true/always forces routing and gates on DRC;
                              false/never disables verification)
  --ses <file>                verify an existing SES against the design (verification-only;
                              cannot be combined with -do, placement or checkpoint outputs)
  --ses_report <file>         write the JSON SES verification report (routes and verifies
                              unless --ses is given; requires verification to be enabled)
  -mp, --router.autorouter.max_passes <n>   routing passes per round (default 10; 0 = unlimited)
  --router.autorouter.max_ripups <n>        rip-up ceiling per round (default 200; 0 = unlimited)
  --router.autorouter.pass_no_progress_limit <n>
                                            no-progress passes before ending a round (default 1; 0 = off)
  --router.autorouter.pass_no_ripup_limit <n>
                                            no-ripup passes before ending a round (default 1; 0 = off)
  --router.autorouter.pass_no_improvement_limit <n>
                                            non-improving passes before ending a round (default 0 = off)
  --router.autorouter.cycle_detection <true|false>
                                            stop a round on a repeated full state (default true)
  --router.autorouter.oscillation_detection <true|false>
                                            stop negotiation early on repeated or alternating failed sets (default true)
  --router.autorouter.oscillation_round_limit <n>
                                            repeated/alternating failed sets without improvement that stop negotiation (default 2; 0 = off)
  --router.autorouter.keep_best_pass <true|false>
                                            return the best pass of a round (default false)
  -mt, --router.max_threads <n>             worker threads (0/auto = all available)
  -inc, --router.autorouter.ignore_net_classes <a,b>
                              skip nets in these net classes
  --router.autorouter.enabled <true|false>  enable/disable routing
  --router.optimizer.enabled <true|false>   post-route optimizer (default true)
  --router.optimizer.max_passes <n>         optimizer passes (default 2)
  --router.optimizer.improvement_threshold <pct>
                                            stop below this pass improvement (default 2.5)
  --router.grid_pitch_um <um>               grid pitch (default adaptive 25-100 um)
  --router.max_grid_cells_per_layer <n>     max cells per layer before coarsening (default 4000000)
  --router.autorouter.max_grid_refinements <n>
                                            max automatic finer-grid levels (default 2)
  --router.autorouter.pad_escape_width_um <um>
                                            absolute pad-escape neckdown width
                                            (default: 90% of each affected class width)
  --router.copper_to_edge_clearance_um <um> board-edge clearance (default 250 um)
  --router.plane_as_obstacle <true|false>   treat planes as obstacles (default false)
  --router.fanout.enabled <true|false>      fanout vias for high-pin-count parts (default false)
  --router.fanout.min_pins <n>              minimum pins for fanout (default 12)
  --router.bga_escape <auto|on|off>         geometry-based BGA escape/fanout (default off)
  --router.bga_escape_min_pads <n>          minimum single-layer SMD pads for BGA detection (default 16)
  --diff_pairs <json|file>                  explicit rurouting-diff-pairs/1 metadata (inline JSON or file)
  --diff_pairs_file <file>                  explicit rurouting-diff-pairs/1 metadata file
  --router.diff_pair_routing <auto|on|off>  pair width/ordering/coupling guide (default auto)
  --router.diff_pair_meander <auto|on|off>  shorter-net length equalization (default auto)
  --router.teardrops.enabled <true|false>   add teardrop stubs at pad junctions (default false)
  --router.autorouter.negotiation_rounds <n> negotiated congestion rounds (default 4; 1 = off)
  --router.autorouter.stagnation_round_limit <n>
                                            stop after n stagnant rounds (default 2; 0 = off)
  --router.autorouter.window_repair_alternates <true|false>
                                            opt-in alternate window repair configurations after the baseline (default false)
  --router.autorouter.max_steps <n>         deterministic per-search step limit (default 10000000; 0 = unlimited)
  --router.autorouter.via_cost <n>          via step cost (default 80)
  --router.autorouter.foreign_net_penalty <n>
                                            soft-search foreign-net step penalty (default 200)
  --router.autorouter.history_step <n>      history cost per failed connection (default 10)
  --router.autorouter.history_band_pitches <n>
                                            history corridor half-width in pitches (default 8)
  --router.autorouter.present_congestion <true|false>
                                            opt-in present-congestion cost for soft/rip-up
                                            searches; gated off on dense-bus boards (default false)
  --router.autorouter.present_congestion_weight <n>
                                            step cost per present-congestion load unit (default 8)
  --router.autorouter.present_congestion_history_step <n>
                                            overuse history per failed-corridor cell (default 0 = off)
  --router.autorouter.reachability_budget_cells <n>
                                            reverse-reachability pruning budget; 0 = off (default 100000)
  --router.optimizer.via_penalty_pitches <n>
                                            optimizer via penalty in grid pitches (default 10)
  --router.optimizer.detour_threshold_percent <pct>
                                            optimizer reroute threshold over direct length (default 50)
  --router.optimizer.no_via_retry <true|false>
                                            try a no-via optimizer reroute (default true)
  --router.adaptive_grid_pitch_divisor <n>  adaptive clearance divisor (default 4)
  --router.adaptive_grid_pitch_min_um <um>  adaptive pitch lower bound (default 25 um)
  --router.adaptive_grid_pitch_max_um <um>  adaptive pitch upper bound/fallback (default 100 um)
  --router.autorouter.grid_refinement_factor <n>
                                            pitch factor between refinement levels (default 2)
  --router.autorouter.sequential_retry_enabled <true|false>
                                            same-grid sequential retry after parallel conflicts (default true)
  --router.autorouter.refinement_threads <n>
                                            refinement worker threads (default 1; 0 = all)
  --router.fanout.min_distance_cells <n>    minimum fanout ring distance (default 2)
  --router.fanout.max_distance_cells <n>    maximum fanout ring distance (default 16)
  --router.teardrops.width_ratio <n>        teardrop width / trace width (default 2)
  --router.teardrops.length_ratio <n>       teardrop length / trace width (default 2)
  --router.teardrops.min_length_um <um>     minimum teardrop length; 0 = no bound
  --router.teardrops.max_length_um <um>     maximum teardrop length; 0 = no bound
  --router.teardrops.min_width_um <um>      minimum teardrop width; 0 = no bound
  --router.teardrops.max_width_um <um>      maximum teardrop width; 0 = no bound
  --router.octilinear_style.max_iterations <n>
                                            octilinear simplification iterations (default 3)
  --router.attach.copper <true|false>       opt-in copper-cell mid-trace attach (default false)
  --router.gcell.enabled <true|false>       opt-in coarse G-Cell corridor guidance (default false)
  --router.gcell.pitch_um <um>              coarse pitch; unset = adaptive 0.5/1.0 mm
  --router.gcell.max_iterations <n>         coarse negotiation iterations (default 4)
  --router.gcell.present_weight <n>         present congestion weight per unit (default 60)
  --router.gcell.history_weight <n>         history weight per unit (default 40)
  --router.gcell.via_cost <n>               coarse via transition cost (default 20)
  --router.gcell.bend_cost <n>              coarse bend cost per turn (default 2)
  --router.gcell.corridor_dilation <n>      corridor near-ring radius in cells (default 1)
  --router.gcell.off_penalty_factor <n>     off-corridor entry penalty multiplier (default 0.5)
  --router.gcell.capacity_scale_permille <n> coarse capacity scale in permille (default 1000)
  --router.portfolio.enabled <true|false|auto>
                                            portfolio racing: true/auto = baseline first then gated G-Cell, false = off (default true/auto)
  --router.portfolio.auto <true|false>      auto-gate G-Cell when racing (default true); false races every selected variant
  --router.portfolio.variants <a,b>         ordered variants to race: baseline,gcell (default baseline,gcell)
  --router.portfolio.max_variants <n>       maximum variants run per route, 1-8 (default 4)
  --router.gcell.target_cells <n>           adaptive 0.5 mm cell budget (default 20000)
  --router.gcell.max_cells <n>              hard per-layer coarse-cell cap (default 65536)
  --router.gcell.max_expansions <n>         deterministic coarse A* expansion budget (default 20000000)
  --router.gcell.max_expansions_per_connection <n>
                                            per-connection expansion cap; 0 = unlimited (default 200000)
  --router.gcell.repair_guidance <true|false>
                                            allow coarse guidance in last-mile repairs (default false)
  --router.gcell.min_corridor_cells <n>     minimum coarse path cells to emit a guide (default 0)
  --router.gcell.layer_agnostic <true|false>
                                            ignore corridor layer masks when matching (default false)
  --router.gcell.guide_bus_links <true|false>
                                            guide dense-bus/layer-biased links (default true)
  --router.gcell.max_guided_rounds <n>      negotiation rounds that apply corridors; 0 = all (default 0)
  --router.gcell.gate_wide_bus <true|false> skip G-Cell on wide crossing dense buses (default true)
  --router.gcell.min_connections <n>        small-board gate connection threshold; 0 disables (default 24)
  --router.gcell.min_grid_cells <n>         small-board gate fine-grid cell threshold; 0 disables (default 3000000)
  --router.gcell.max_plan_iterations <n>    coarse iterations allowed before guides are dropped; 0 disables (default 2)
  --angle_restriction <45_degree|90_degree|any_angle>
                                            board-level trace angle policy (default 45_degree)
  --via_in_pad <true|false>                 allow via centers inside same-net SMD pads (default false)
  --via_touching_pad <true|false>           allow via copper touching same-net SMD pads (default false)
  --hole_to_hole_clearance_um <um>          via drill edge-to-edge spacing (default 250 um)
  --hole_clearance_um <um>                  via drill to foreign copper spacing (default 250 um)
  --via_drills_um <json>                    per-via-padstack drill diameters as a JSON object
  --default_via_drill_um <um>               fallback via drill when input has no drill data
  --via_dfm_fixed_copper <error|warn|ignore>
                                            fixed-input via DFM finding policy (default warn)
  --fixed_copper_nets <json>                map keepout/wire/via names to nets as JSON
  --fixed_copper_map <file>                 JSON file with the fixed-copper net map
  --checkpoint_on_best <true|false>         checkpoint on every global-best gain (default false)
  --checkpoint_interval_ms <n>              checkpoint throttle interval in ms; 0 = off (default 0)
  --checkpoint_drc <true|false>             run checkpoint DRC (default false)
  --checkpoint_output <file>                checkpoint SES path (default -do output)
  --checkpoint_drc_output <file>            checkpoint DRC path (default -drc output)
  --router.placement.enabled <true|false>   router-guided placement micro-adjustment (default false)
  --router.placement.fixed_components <a,b> extra immovable component references (locked parts always stay fixed)
  --router.placement.movable_components <a,b>
                                            optional movable allowlist (default automatic: non-fixed parts up to max_movable_pins pins)
  --router.placement.max_movable_pins <n>   automatic move pin guard; 0 = unlimited (default 40)
  --router.placement.radius_um <um>         maximum displacement from original position (default 200)
  --router.placement.step_um <um>           candidate translation step (default 100)
  --router.placement.rotations <deg,deg>    rotation offsets in degrees; empty = translations only
  --router.placement.max_candidates <n>     route-evaluated candidate moves per round (default 8)
  --router.placement.max_rounds <n>         greedy search rounds (default 2)
  --router.placement.evaluation <quick|full>
                                            candidate route evaluation mode (default quick)
  --router.placement.time_budget_ms <n>     candidate search budget; 0 = no extra limit (default 0)
  --placement_report <file>                 write the placement search JSON report
  --adjusted_dsn <file>                     write a DSN copy with accepted placement moves
  --adjusted_pcb <file>                     write a KiCad PCB copy with accepted placement moves
  --router.autorouter.priority_net_classes <a,b>
                                            net classes routed first
  --router.gpu.enabled <true|false>         attempt GPU obstacle-map rasterization when built with the gpu feature (default true; false forces CPU)
  --router.gpu.policy <auto|always|off>     GPU map policy: auto keeps early builds on CPU and uses GPU only for rebuilds in the size window (default auto); always attempts every build; off disables
  --router.gpu.min_builds <n>               map builds kept on CPU before the auto policy may attempt GPU (default 8; 0 = first build eligible)
  --router.gpu.auto_min_elements <n>        auto-policy lower bound in layer-cells (default 1000000)
  --router.gpu.auto_max_elements <n>        auto-policy upper bound in layer-cells (default 20000000; capped by max_elements)
  --router.gpu.adapter <name>               GPU adapter name substring or auto (default auto)
  --router.gpu.backend <auto|vulkan|dx12>   GPU backend selection (default auto)
  --router.gpu.max_elements <n>             maximum GPU layer-cells (default 40000000)
  --router.gpu.max_tiles <n>                maximum GPU work tiles per rasterization (default 4000000)
  --router.gpu.search_enabled <true|false>  master switch for GPU hybrid search (default true; false forces off; an explicit true without a policy means always; requires the gpu feature and gpu enabled)
  --router.gpu.search_policy <auto|always|off>  GPU search policy: auto (default) attempts the exact GPU reverse field only on boards with >= 2500000 layer-cells or >= 40 connections; always attempts every search above search_min_nodes; off disables it
  --router.gpu.search_min_nodes <n>         CPU A* node threshold before the GPU field may take over (default 400000)
  --router.gpu.search_mode <prune|path>     GPU search mode: prune continues CPU A* with the exact CPU path (default); path extracts a path from the field (experimental, tie order can differ)
  --gui.enabled=false         accepted; the GUI is not supported
  --api_server.enabled=false  accepted; the API server is not supported
  --mcp_server.enabled=false  accepted; start the server with 'rurouting mcp'
  -h, --help                  show this help
  --version                   show the version
";
