//! End-to-end CLI smoke tests.

use std::error::Error;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::json;

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_rurouting")
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn temp_path(name: &str, extension: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "rurouting-{name}-{}.{extension}",
        std::process::id()
    ))
}

#[test]
fn hello_command_prints_the_smoke_greeting() -> Result<(), Box<dyn Error>> {
    let output = Command::new(binary()).arg("hello").output()?;
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim_end(),
        "Hello, world!"
    );
    Ok(())
}

#[test]
fn version_is_reported() -> Result<(), Box<dyn Error>> {
    let output = Command::new(binary()).arg("--version").output()?;
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("rurouting"));
    Ok(())
}

#[test]
fn profile_command_prints_short_summary() -> Result<(), Box<dyn Error>> {
    let output = Command::new(binary())
        .arg("profile")
        .arg("-de")
        .arg(fixture("two_pin.dsn"))
        .output()?;
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout)?;
    for expected in [
        "profile: two_pin",
        "hard gate: ok",
        "risk: low",
        "connections: 1",
        "pin escape: 0 unreachable of 1 connection(s) (1 reachable)",
        "airwire: HPWL",
        "layout score: 100% (likely)",
        "optimization priority none",
    ] {
        assert!(
            stdout.contains(expected),
            "profile summary missing {expected:?}: {stdout}"
        );
    }
    assert!(
        !stdout.contains("\"schema_version\""),
        "profile command must print a short summary, not JSON: {stdout}"
    );
    let escape_output = Command::new(binary())
        .arg("profile")
        .arg("-de")
        .arg(fixture("two_pin.dsn"))
        .arg("--router.autorouter.pad_escape_width_um")
        .arg("100")
        .output()?;
    assert!(
        escape_output.status.success(),
        "pad escape width option failed: {}",
        String::from_utf8_lossy(&escape_output.stderr)
    );
    let escape_stdout = String::from_utf8(escape_output.stdout)?;
    assert!(
        escape_stdout.contains("pin escape: 0 unreachable of 1 connection(s) (1 reachable)"),
        "profile summary should still report nominal pin escape: {escape_stdout}"
    );
    assert!(
        escape_stdout.contains("pad escape (100.000 um):"),
        "profile summary should report the configured pad-escape preview: {escape_stdout}"
    );
    Ok(())
}

#[test]
fn routes_a_two_pin_board_and_passes_drc() -> Result<(), Box<dyn Error>> {
    let ses_path = temp_path("two-pin", "ses");
    let drc_path = temp_path("two-pin", "json");
    let output = Command::new(binary())
        .arg("-de")
        .arg(fixture("two_pin.dsn"))
        .arg("-do")
        .arg(&ses_path)
        .arg("-drc")
        .arg(&drc_path)
        .output()?;
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let ses = std::fs::read_to_string(&ses_path)?;
    assert!(ses.contains("(net SIG"));
    assert!(ses.contains("(wire"));
    let drc = std::fs::read_to_string(&drc_path)?;
    assert!(!drc.contains("\"type\""));
    let _ = std::fs::remove_file(&ses_path);
    let _ = std::fs::remove_file(&drc_path);
    Ok(())
}

#[test]
fn uses_a_via_across_layers() -> Result<(), Box<dyn Error>> {
    let ses_path = temp_path("two-layer", "ses");
    let output = Command::new(binary())
        .arg("-de")
        .arg(fixture("two_layer.dsn"))
        .arg("-do")
        .arg(&ses_path)
        .output()?;
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let ses = std::fs::read_to_string(&ses_path)?;
    assert!(ses.contains("(via Via800"));
    let _ = std::fs::remove_file(&ses_path);
    Ok(())
}

#[test]
fn cli_via_dfm_reports_drill_rule_violations() -> Result<(), Box<dyn Error>> {
    let ses_path = temp_path("via-dfm", "ses");
    let drc_path = temp_path("via-dfm", "json");
    let output = Command::new(binary())
        .arg("-de")
        .arg(fixture("via_dfm.dsn"))
        .arg("-do")
        .arg(&ses_path)
        .arg("-drc")
        .arg(&drc_path)
        .arg("--via_drills_um")
        .arg(r#"{"via_pwr":400}"#)
        .arg("--hole_to_hole_clearance_um")
        .arg("254")
        .arg("--hole_clearance_um")
        .arg("0")
        .output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(0),
        "fixed-input findings must not block the default warn policy: {stderr}"
    );
    assert!(!stderr.contains("via drill data is missing"), "{stderr}");
    let drc = std::fs::read_to_string(&drc_path)?;
    let value: serde_json::Value = serde_json::from_str(&drc)?;
    assert!(
        value["violations"].as_array().is_some_and(Vec::is_empty),
        "{value}"
    );
    assert!(
        value["fixed_input_violations"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["type"] == "hole_to_hole")),
        "{value}"
    );
    assert!(
        value["diagnostics"].as_array().is_some_and(|items| items
            .iter()
            .any(|item| item["code"] == "fixed_input_via_dfm")),
        "{value}"
    );
    let _ = std::fs::remove_file(&ses_path);
    let _ = std::fs::remove_file(&drc_path);

    let strict_ses = temp_path("via-dfm-strict", "ses");
    let strict_drc = temp_path("via-dfm-strict", "json");
    let strict = Command::new(binary())
        .arg("-de")
        .arg(fixture("via_dfm.dsn"))
        .arg("-do")
        .arg(&strict_ses)
        .arg("-drc")
        .arg(&strict_drc)
        .arg("--via_drills_um")
        .arg(r#"{"via_pwr":400}"#)
        .arg("--hole_to_hole_clearance_um")
        .arg("254")
        .arg("--hole_clearance_um")
        .arg("0")
        .arg("--via_dfm_fixed_copper")
        .arg("error")
        .output()?;
    assert_eq!(strict.status.code(), Some(1));
    let strict_value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&strict_drc)?)?;
    assert!(
        strict_value["violations"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["type"] == "hole_to_hole")),
        "{strict_value}"
    );
    assert_eq!(
        strict_value["effective_options"]["via_dfm_fixed_copper"],
        "error"
    );
    let _ = std::fs::remove_file(&strict_ses);
    let _ = std::fs::remove_file(&strict_drc);
    Ok(())
}

#[test]
fn cli_fixed_copper_map_converts_and_reports_counts() -> Result<(), Box<dyn Error>> {
    let ses_path = temp_path("fixed-copper", "ses");
    let drc_path = temp_path("fixed-copper", "json");
    let map = r#"{"kodb_pwr":"PWR","kodb_gnd":"GND","w_fixed":"GND","v_fixed":"PWR","k_poly":"GND","missing_key":"PWR"}"#;
    let output = Command::new(binary())
        .arg("-de")
        .arg(fixture("fixed_copper_map.dsn"))
        .arg("-do")
        .arg(&ses_path)
        .arg("-drc")
        .arg(&drc_path)
        .arg("--fixed_copper_nets")
        .arg(map)
        .arg("--via_drills_um")
        .arg(r#"{"pvia":304.8}"#)
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(stdout.contains("fixed copper:"), "{stdout}");
    assert!(
        stderr.contains("fixed copper mapping key(s) match no named keepout"),
        "{stderr}"
    );
    let value: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&drc_path)?)?;
    assert_eq!(value["fixed_copper"]["converted_keepout_paths"], 2);
    assert_eq!(value["fixed_copper"]["converted_wires"], 1);
    assert_eq!(value["fixed_copper"]["converted_vias"], 1);
    assert_eq!(value["fixed_copper"]["converted_by_net"]["PWR"], 2);
    assert_eq!(value["fixed_copper"]["converted_by_net"]["GND"], 2);
    assert_eq!(value["fixed_copper"]["unknown_keys"][0], "missing_key");
    assert_eq!(value["fixed_copper"]["unconverted_keys"][0], "k_poly");
    assert!(value["diagnostics"].as_array().is_some_and(|items| {
        items
            .iter()
            .any(|item| item["code"] == "fixed_copper_map_applied")
            && items
                .iter()
                .any(|item| item["code"] == "fixed_copper_map_unknown_key")
            && items
                .iter()
                .any(|item| item["code"] == "fixed_copper_map_unconverted")
    }));
    assert_eq!(value["effective_options"]["via_dfm_checked"], true);
    let _ = std::fs::remove_file(&ses_path);
    let _ = std::fs::remove_file(&drc_path);

    let map_path = temp_path("fixed-copper-map", "json");
    std::fs::write(&map_path, map)?;
    let from_file_drc = temp_path("fixed-copper-from-file", "json");
    let from_file = Command::new(binary())
        .arg("-de")
        .arg(fixture("fixed_copper_map.dsn"))
        .arg("-drc")
        .arg(&from_file_drc)
        .arg("--fixed_copper_map")
        .arg(&map_path)
        .output()?;
    let stdout = String::from_utf8_lossy(&from_file.stdout);
    assert!(
        from_file.status.success(),
        "stdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&from_file.stderr)
    );
    assert!(stdout.contains("fixed copper:"), "{stdout}");
    let _ = std::fs::remove_file(&map_path);
    let _ = std::fs::remove_file(&from_file_drc);
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end test covers tool discovery, schemas, MCP calls and route/DRC behavior"
)]
fn mcp_stdio_answers_initialize_and_tool_calls() -> Result<(), Box<dyn Error>> {
    let mut child = Command::new(binary())
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    {
        let stdin = child.stdin.as_mut().ok_or("missing stdin")?;
        let requests = [
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "rurouting-cli-test", "version": "1.0.0"},
                },
            }),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "inspect",
                    "arguments": {"design": fixture("two_pin.dsn").display().to_string()},
                },
            }),
        ];
        for request in requests {
            stdin.write_all(serde_json::to_string(&request)?.as_bytes())?;
            stdin.write_all(b"\n")?;
        }
    }
    drop(child.stdin.take());
    let output = child.wait_with_output()?;
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3);
    let initialize: serde_json::Value = serde_json::from_str(lines[0])?;
    assert_eq!(
        initialize
            .pointer("/result/serverInfo/name")
            .and_then(serde_json::Value::as_str),
        Some("rurouting")
    );
    assert_eq!(
        initialize
            .pointer("/result/protocolVersion")
            .and_then(serde_json::Value::as_str),
        Some("2025-06-18")
    );
    let listed: serde_json::Value = serde_json::from_str(lines[1])?;
    let tools = listed
        .pointer("/result/tools")
        .and_then(serde_json::Value::as_array)
        .ok_or("missing tools")?;
    assert_eq!(tools.len(), 11);
    for expected in [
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
            tools
                .iter()
                .any(|tool| tool.get("name").and_then(serde_json::Value::as_str) == Some(expected)),
            "missing tool {expected}"
        );
    }
    assert!(
        tools
            .iter()
            .all(|tool| tool.get("outputSchema").is_some() && tool.get("annotations").is_some())
    );
    let called: serde_json::Value = serde_json::from_str(lines[2])?;
    assert_eq!(
        called
            .pointer("/result/isError")
            .and_then(serde_json::Value::as_bool),
        Some(false)
    );
    let structured = called
        .pointer("/result/structuredContent")
        .ok_or("missing structuredContent")?;
    assert_eq!(
        structured.get("name").and_then(serde_json::Value::as_str),
        Some("two_pin")
    );
    Ok(())
}

#[test]
fn mcp_stdio_logs_route_lifecycle_to_stderr() -> Result<(), Box<dyn Error>> {
    let mut child = Command::new(binary())
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    {
        let stdin = child.stdin.as_mut().ok_or("missing stdin")?;
        let requests = [
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "rurouting-cli-test", "version": "1.0.0"},
                },
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "route",
                    "arguments": {
                        "design": fixture("two_pin.dsn").display().to_string(),
                        "max_threads": 1,
                        "gpu_enabled": false,
                    },
                },
            }),
        ];
        for request in requests {
            stdin.write_all(serde_json::to_string(&request)?.as_bytes())?;
            stdin.write_all(b"\n")?;
        }
    }
    drop(child.stdin.take());
    let output = child.wait_with_output()?;
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    for expected in [
        "[route] started",
        "phase=grid",
        "phase=routing",
        "completed success=true",
    ] {
        assert!(
            stderr.contains(expected),
            "stderr missing '{expected}': {stderr}"
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("[route]"),
        "logs must not use stdout: {stdout}"
    );
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 2, "stdout: {stdout}");
    for line in lines {
        let _: serde_json::Value = serde_json::from_str(line)?;
    }
    Ok(())
}

#[test]
fn applies_supplemental_rules_and_kicad_files() -> Result<(), Box<dyn Error>> {
    let ses_path = temp_path("supplemental", "ses");
    let drc_path = temp_path("supplemental", "json");
    let spec = format!(
        "{}+{}+{}+{}+{}",
        fixture("two_pin.dsn").display(),
        fixture("two_pin.rules").display(),
        fixture("two_pin.kicad_dru").display(),
        fixture("two_pin.kicad_pro").display(),
        fixture("two_pin.kicad_pcb").display()
    );
    let output = Command::new(binary())
        .arg("-de")
        .arg(&spec)
        .arg("-do")
        .arg(&ses_path)
        .arg("-drc")
        .arg(&drc_path)
        .arg("--router.max_threads=1")
        .output()?;
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let ses = std::fs::read_to_string(&ses_path)?;
    assert!(ses.contains("(path F.Cu 4000"));
    let drc = std::fs::read_to_string(&drc_path)?;
    assert!(!drc.contains("\"type\""));
    let _ = std::fs::remove_file(&ses_path);
    let _ = std::fs::remove_file(&drc_path);
    Ok(())
}

#[test]
fn routes_kicad_json_board() -> Result<(), Box<dyn Error>> {
    let ses_path = temp_path("kicad-json", "ses");
    let output = Command::new(binary())
        .arg("-de")
        .arg(fixture("kicad_board.json"))
        .arg("-do")
        .arg(&ses_path)
        .arg("--router.max_threads=1")
        .output()?;
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let ses = std::fs::read_to_string(&ses_path)?;
    assert!(ses.contains("(session kicad_board"));
    assert!(ses.contains("(net SIG"));
    assert!(ses.contains("(wire"));
    let _ = std::fs::remove_file(&ses_path);
    Ok(())
}

#[test]
fn negotiated_routing_flags_are_parsed() -> Result<(), Box<dyn Error>> {
    let ses_path = temp_path("negotiated", "ses");
    let output = Command::new(binary())
        .arg("-de")
        .arg(fixture("two_pin.dsn"))
        .arg("-do")
        .arg(&ses_path)
        .arg("--router.max_threads=1")
        .arg("--router.autorouter.negotiation_rounds=2")
        .arg("--router.autorouter.stagnation_round_limit=0")
        .arg("--router.autorouter.max_passes=0")
        .arg("--router.autorouter.max_ripups=0")
        .arg("--router.autorouter.pass_no_progress_limit=0")
        .arg("--router.autorouter.pass_no_ripup_limit=0")
        .arg("--router.autorouter.pass_no_improvement_limit=3")
        .arg("--router.autorouter.cycle_detection=false")
        .arg("--router.autorouter.oscillation_detection=false")
        .arg("--router.autorouter.oscillation_round_limit=3")
        .arg("--router.autorouter.window_repair_alternates=false")
        .arg("--router.autorouter.keep_best_pass=true")
        .arg("--router.autorouter.via_cost=100")
        .arg("--router.autorouter.foreign_net_penalty=300")
        .arg("--router.autorouter.history_step=20")
        .arg("--router.autorouter.history_band_pitches=4")
        .arg("--router.autorouter.present_congestion=true")
        .arg("--router.autorouter.present_congestion_weight=24")
        .arg("--router.autorouter.present_congestion_history_step=6")
        .arg("--router.autorouter.reachability_budget_cells=0")
        .arg("--router.optimizer.via_penalty_pitches=20")
        .arg("--router.optimizer.detour_threshold_percent=25")
        .arg("--router.optimizer.no_via_retry=false")
        .arg("--router.adaptive_grid_pitch_divisor=5")
        .arg("--router.adaptive_grid_pitch_min_um=30")
        .arg("--router.adaptive_grid_pitch_max_um=90")
        .arg("--router.autorouter.grid_refinement_factor=3")
        .arg("--router.autorouter.sequential_retry_enabled=false")
        .arg("--router.autorouter.refinement_threads=2")
        .arg("--router.fanout.min_distance_cells=1")
        .arg("--router.fanout.max_distance_cells=4")
        .arg("--router.teardrops.width_ratio=3")
        .arg("--router.teardrops.length_ratio=1.5")
        .arg("--router.teardrops.min_length_um=10")
        .arg("--router.teardrops.max_length_um=500")
        .arg("--router.teardrops.min_width_um=5")
        .arg("--router.teardrops.max_width_um=400")
        .arg("--router.octilinear_style.max_iterations=1")
        .arg("--router.gpu.adapter=auto")
        .arg("--router.gpu.backend=vulkan")
        .arg("--router.gpu.max_elements=40000000")
        .arg("--router.gpu.max_tiles=4000000")
        .arg("--router.autorouter.max_grid_refinements=0")
        .arg("--router.max_grid_cells_per_layer=4000000")
        .arg("--router.autorouter.max_steps=1000000")
        .arg("--router.autorouter.priority_net_classes=default")
        .output()?;
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("routing: 1/1"));
    let _ = std::fs::remove_file(&ses_path);

    let limited_ses = temp_path("limited", "ses");
    let limited = Command::new(binary())
        .arg("-de")
        .arg(fixture("two_pin.dsn"))
        .arg("-do")
        .arg(&limited_ses)
        .arg("--router.max_threads=1")
        .arg("--router.autorouter.max_steps=1")
        .output()?;
    assert!(!limited.status.success());
    assert!(String::from_utf8_lossy(&limited.stdout).contains("routing: 0/1"));
    let _ = std::fs::remove_file(&limited_ses);

    let invalid = Command::new(binary())
        .arg("-de")
        .arg(fixture("two_pin.dsn"))
        .arg("-do")
        .arg(temp_path("invalid-policy", "ses"))
        .arg("--router.adaptive_grid_pitch_min_um=100")
        .arg("--router.adaptive_grid_pitch_max_um=50")
        .output()?;
    assert!(!invalid.status.success());
    assert!(
        String::from_utf8_lossy(&invalid.stderr)
            .contains("adaptive_grid_pitch_max_um must not be below")
    );
    Ok(())
}

#[test]
fn gpu_flag_and_policy_are_accepted_and_keep_cpu_output() -> Result<(), Box<dyn Error>> {
    let cpu_ses = temp_path("gpu-off", "ses");
    let run = |extra: &[&str], ses: &Path| -> Result<std::process::Output, Box<dyn Error>> {
        let mut command = Command::new(binary());
        command
            .arg("-de")
            .arg(fixture("two_pin.dsn"))
            .arg("-do")
            .arg(ses)
            .arg("--router.max_threads=1");
        for argument in extra {
            command.arg(argument);
        }
        Ok(command.output()?)
    };
    let cpu = run(&["--router.gpu.enabled=false"], &cpu_ses)?;
    assert!(
        cpu.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&cpu.stderr)
    );
    let cpu_text = std::fs::read_to_string(&cpu_ses)?;
    for (index, arguments) in [
        vec!["--router.gpu.enabled=true"],
        vec!["--router.gpu.enabled=true", "--router.gpu.policy=auto"],
        vec!["--router.gpu.enabled=true", "--router.gpu.policy=always"],
        vec!["--router.gpu.policy=off"],
    ]
    .into_iter()
    .enumerate()
    {
        let ses = temp_path(&format!("gpu-policy-{index}"), "ses");
        let output = run(&arguments, &ses)?;
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.status.success(), "{arguments:?} stderr: {stderr}");
        assert_eq!(
            cpu_text,
            std::fs::read_to_string(&ses)?,
            "{arguments:?} changed routing output"
        );
        if arguments.contains(&"--router.gpu.enabled=true")
            && !arguments.contains(&"--router.gpu.policy=always")
        {
            assert!(
                stderr.contains("gpu_min_builds"),
                "auto policy note missing for {arguments:?}: {stderr}"
            );
        }
        if arguments.contains(&"--router.gpu.policy=off") {
            assert!(
                !stderr.contains("note: GPU rasterization"),
                "policy off should not print a GPU note: {stderr}"
            );
        }
        let _ = std::fs::remove_file(&ses);
    }
    let invalid_ses = temp_path("gpu-policy-invalid", "ses");
    let invalid = run(&["--router.gpu.policy=sometimes"], &invalid_ses)?;
    assert!(!invalid.status.success());
    assert!(
        String::from_utf8_lossy(&invalid.stderr).contains("gpu_policy must be auto, always or off")
    );
    let _ = std::fs::remove_file(&cpu_ses);
    let _ = std::fs::remove_file(&invalid_ses);
    Ok(())
}

fn mcp_http_post(
    authority: &str,
    body: &str,
    token: Option<&str>,
) -> Result<String, Box<dyn Error>> {
    use std::io::Read;
    use std::net::TcpStream;
    use std::time::Duration;

    let mut stream = TcpStream::connect(authority)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let authorization = token.map_or_default(|token| format!("Authorization: Bearer {token}\r\n"));
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: {authority}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\n{authorization}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes())?;
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    Ok(response)
}

fn mcp_http_raw(authority: &str, request: &str) -> Result<String, Box<dyn Error>> {
    use std::io::Read;
    use std::net::TcpStream;
    use std::time::Duration;

    let mut stream = TcpStream::connect(authority)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    stream.write_all(request.as_bytes())?;
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    Ok(response)
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end test covers config precedence, health and async jobs"
)]
fn mcp_http_config_overrides_health_and_async_jobs() -> Result<(), Box<dyn Error>> {
    use std::io::{BufRead, BufReader};
    use std::time::{Duration, Instant};

    let config_dir =
        std::env::temp_dir().join(format!("rurouting-http-config-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&config_dir);
    std::fs::create_dir_all(&config_dir)?;
    let config_path = config_dir.join("server.json");
    std::fs::write(
        &config_path,
        r#"{"schema":"rurouting-server/1","max_active_jobs":1,"max_queue_length":2,"max_total_threads":2,"max_job_time_budget_ms":5000}"#,
    )?;
    let mut child = Command::new(binary())
        .args(["mcp", "--http", "127.0.0.1:0", "--config"])
        .arg(&config_path)
        .args(["--max-active-jobs", "2", "--max-total-threads", "1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("missing HTTP server stdout".into());
    };
    let result = (|| -> Result<(), Box<dyn Error>> {
        let mut lines = BufReader::new(stdout).lines();
        let line = lines
            .next()
            .transpose()?
            .ok_or("missing HTTP listening line")?;
        let url = line
            .split_whitespace()
            .find(|part| part.starts_with("http://"))
            .ok_or("missing HTTP URL")?;
        let authority = url
            .strip_prefix("http://")
            .ok_or("URL must use HTTP")?
            .split('/')
            .next()
            .ok_or("missing HTTP authority")?;
        let health = mcp_http_raw(
            authority,
            &format!("GET /health HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n"),
        )?;
        let (head, body) = health
            .split_once("\r\n\r\n")
            .ok_or("malformed health response")?;
        if !head.starts_with("HTTP/1.1 200 OK") {
            return Err(format!("health failed: {head}").into());
        }
        let health: serde_json::Value = serde_json::from_str(body)?;
        if health
            .pointer("/limits/max_active_jobs")
            .and_then(serde_json::Value::as_u64)
            != Some(2)
            || health
                .pointer("/limits/max_total_threads")
                .and_then(serde_json::Value::as_u64)
                != Some(1)
            || health
                .pointer("/limits/max_job_time_budget_ms")
                .and_then(serde_json::Value::as_u64)
                != Some(5000)
        {
            return Err(format!("unexpected effective limits: {health}").into());
        }
        if !health
            .pointer("/gpu_compiled")
            .is_some_and(serde_json::Value::is_boolean)
        {
            return Err(format!("health missing gpu_compiled: {health}").into());
        }
        let body = serde_json::to_string(&json!({
            "design": fixture("two_pin.dsn").display().to_string(),
            "max_threads": 4,
            "gpu_enabled": false,
        }))?;
        let submit = mcp_http_raw(
            authority,
            &format!(
                "POST /jobs HTTP/1.1\r\nHost: {authority}\r\nContent-Type: application/json\r\nAccept: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ),
        )?;
        let (head, body) = submit
            .split_once("\r\n\r\n")
            .ok_or("malformed submit response")?;
        if !head.starts_with("HTTP/1.1 202 Accepted") {
            return Err(format!("job submit failed: {head} {body}").into());
        }
        let submitted: serde_json::Value = serde_json::from_str(body)?;
        let job_id = submitted
            .get("job_id")
            .and_then(serde_json::Value::as_str)
            .ok_or("missing job_id")?
            .to_string();
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let status = mcp_http_raw(
                authority,
                &format!(
                    "GET /jobs/{job_id} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n"
                ),
            )?;
            let (head, body) = status
                .split_once("\r\n\r\n")
                .ok_or("malformed job status response")?;
            if !head.starts_with("HTTP/1.1 200 OK") {
                return Err(format!("job status failed: {head} {body}").into());
            }
            let status: serde_json::Value = serde_json::from_str(body)?;
            let state = status
                .get("status")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            if matches!(state, "completed" | "partial" | "cancelled" | "failed") {
                if state != "completed" {
                    return Err(format!("unexpected terminal job state: {status}").into());
                }
                let result = status.get("result").ok_or("job missing result")?;
                if result.get("success").and_then(serde_json::Value::as_bool) != Some(true) {
                    return Err(format!("job result was not successful: {result}").into());
                }
                if result
                    .pointer("/requested_options/max_threads")
                    .and_then(serde_json::Value::as_u64)
                    != Some(4)
                    || result
                        .pointer("/effective_options/max_threads")
                        .and_then(serde_json::Value::as_u64)
                        != Some(1)
                {
                    return Err(format!("unexpected job options: {result}").into());
                }
                let clamped = result
                    .get("diagnostics")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|entries| {
                        entries.iter().any(|entry| {
                            entry.get("code").and_then(serde_json::Value::as_str)
                                == Some("max_threads_clamped")
                        })
                    });
                if !clamped {
                    return Err(format!("missing max_threads_clamped diagnostic: {result}").into());
                }
                if status
                    .get("progress")
                    .is_none_or(serde_json::Value::is_null)
                {
                    return Err(format!("job status missing progress: {status}").into());
                }
                break;
            }
            if Instant::now() >= deadline {
                return Err(format!("job did not finish in time: {status}").into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    })();
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&config_dir);
    result
}

#[test]
fn mcp_http_serves_stateless_mcp_with_bearer_token() -> Result<(), Box<dyn Error>> {
    use std::io::{BufRead, BufReader};

    let mut child = Command::new(binary())
        .args(["mcp", "--http", "127.0.0.1:0"])
        .env("RURUTING_MCP_TOKEN", "cli-test-token")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("missing HTTP server stdout".into());
    };
    let result = (|| -> Result<(), Box<dyn Error>> {
        let mut lines = BufReader::new(stdout).lines();
        let line = lines
            .next()
            .transpose()?
            .ok_or("missing HTTP listening line")?;
        let url = line
            .split_whitespace()
            .find(|part| part.starts_with("http://"))
            .ok_or("missing HTTP URL")?;
        let authority = url
            .strip_prefix("http://")
            .ok_or("URL must use HTTP")?
            .split('/')
            .next()
            .ok_or("missing HTTP authority")?;
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"rurouting-cli-http-test","version":"1.0.0"}}}"#;
        let unauthorized = mcp_http_post(authority, body, None)?;
        if !unauthorized.starts_with("HTTP/1.1 401 Unauthorized") {
            return Err(format!("expected 401, got {unauthorized}").into());
        }
        let authorized = mcp_http_post(authority, body, Some("cli-test-token"))?;
        if !authorized.starts_with("HTTP/1.1 200 OK") {
            return Err(format!("expected 200, got {authorized}").into());
        }
        let (_, payload) = authorized
            .split_once("\r\n\r\n")
            .ok_or("malformed HTTP response")?;
        let parsed: serde_json::Value = serde_json::from_str(payload)?;
        if parsed
            .pointer("/result/protocolVersion")
            .and_then(serde_json::Value::as_str)
            != Some("2025-06-18")
        {
            return Err(format!("unexpected response: {parsed}").into());
        }
        Ok(())
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}

#[test]
fn placement_search_writes_report_and_adjusted_dsn() -> Result<(), Box<dyn Error>> {
    let report_path = temp_path("placement", "json");
    let adjusted_path = temp_path("placement", "dsn");
    let ses_path = temp_path("placement", "ses");
    let output = Command::new(binary())
        .arg("-de")
        .arg(fixture("two_pin.dsn"))
        .arg("-do")
        .arg(&ses_path)
        .arg("--router.placement.enabled")
        .arg("true")
        .arg("--router.placement.fixed_components")
        .arg("U2")
        .arg("--router.placement.max_rounds")
        .arg("1")
        .arg("--router.placement.max_candidates")
        .arg("4")
        .arg("--placement_report")
        .arg(&report_path)
        .arg("--adjusted_dsn")
        .arg(&adjusted_path)
        .output()?;
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&report_path)?)?;
    assert_eq!(
        report.get("selected_placement").and_then(|v| v.as_str()),
        Some("adjusted")
    );
    assert_eq!(report.get("fixed_components"), Some(&json!(["U2"])));
    assert_eq!(
        report
            .pointer("/baseline_profile/schema_version")
            .and_then(|value| value.as_str()),
        Some("rurouting-profile/1")
    );
    let trial = report
        .get("trials")
        .and_then(|value| value.as_array())
        .and_then(|trials| trials.first())
        .ok_or("missing placement trial")?;
    let delta = trial.get("static_delta").ok_or("missing static_delta")?;
    for key in [
        "connections",
        "airwire_hpwl_mm",
        "airwire_mst_mm",
        "estimated_foreign_crossings",
        "peak_pins_in_10mm_window",
        "layout_score_percent",
    ] {
        assert!(
            delta.get(key).and_then(serde_json::Value::as_f64).is_some(),
            "static_delta missing numeric field {key}"
        );
    }
    assert!(
        delta
            .pointer("/risk_tier/from")
            .and_then(|value| value.as_str())
            .is_some(),
        "static_delta missing risk_tier transition"
    );
    let moved = report
        .get("moved_components")
        .and_then(|v| v.as_array())
        .ok_or("missing moved_components")?;
    assert_eq!(moved.len(), 1);
    assert_eq!(
        moved[0].get("reference").and_then(|v| v.as_str()),
        Some("U1")
    );
    let adjusted = std::fs::read_to_string(&adjusted_path)?;
    assert!(!adjusted.contains("(place U1 3000 "));
    assert!(adjusted.contains("(place U2 17000 -10000 front 0)"));
    let _ = std::fs::remove_file(&report_path);
    let _ = std::fs::remove_file(&adjusted_path);
    let _ = std::fs::remove_file(&ses_path);
    Ok(())
}

#[test]
fn placement_outputs_require_enabled_search() -> Result<(), Box<dyn Error>> {
    let report_path = temp_path("placement-disabled", "json");
    let output = Command::new(binary())
        .arg("-de")
        .arg(fixture("two_pin.dsn"))
        .arg("-do")
        .arg(temp_path("placement-disabled", "ses"))
        .arg("--placement_report")
        .arg(&report_path)
        .output()?;
    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("require --router.placement.enabled true")
    );
    assert!(!report_path.exists());
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end test covers intent discovery, connection exclusion, real DRC counts and SES output"
)]
fn routing_intent_excludes_pour_and_fixed_nets_but_keeps_real_drc() -> Result<(), Box<dyn Error>> {
    let board = fixture("routing_intent/board.dsn");
    let drc_path = temp_path("routing-intent", "json");
    let output = Command::new(binary())
        .arg("-de")
        .arg(&board)
        .arg("-drc")
        .arg(&drc_path)
        .arg("-inc")
        .arg("SKIP")
        .output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "real fixed-input DRC must make the CLI exit non-zero: {stderr}"
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("pourNets=[GND]"),
        "routing intent diagnostic missing: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let report: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&drc_path)?)?;
    let violations = report
        .get("violations")
        .and_then(serde_json::Value::as_array)
        .ok_or("missing violations")?;
    assert_eq!(
        violations.len(),
        3,
        "GND and the fixed obstacle must stay in real DRC: {}",
        serde_json::to_string(&report)?
    );
    assert_eq!(
        report
            .get("ignored_class_violations")
            .and_then(serde_json::Value::as_array)
            .map(Vec::len),
        Some(0),
        "intent physical nets must not be hidden as ignored: {}",
        serde_json::to_string(&report)?
    );
    assert_eq!(
        report
            .get("new_copper_violations")
            .and_then(serde_json::Value::as_u64),
        Some(0)
    );
    assert_eq!(
        report
            .get("fixed_input_clearance_violations")
            .and_then(serde_json::Value::as_u64),
        Some(3)
    );
    assert_eq!(
        report
            .get("same_footprint_violations")
            .and_then(serde_json::Value::as_u64),
        Some(0)
    );
    assert_eq!(
        report
            .get("placement_fixable_violations")
            .and_then(serde_json::Value::as_u64),
        Some(3)
    );
    assert!(
        violations.iter().all(|violation| {
            violation
                .get("fixed_input")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
                && violation
                    .get("component")
                    .and_then(serde_json::Value::as_str)
                    .is_some()
        }),
        "pad violations must carry fixed_input and component references"
    );
    let nets: Vec<&str> = violations
        .iter()
        .flat_map(|violation| {
            [
                violation.get("net").and_then(serde_json::Value::as_str),
                violation.get("net2").and_then(serde_json::Value::as_str),
            ]
        })
        .flatten()
        .collect();
    assert!(nets.contains(&"GND"));
    assert!(nets.contains(&"__ROUTING_NO_NET_OBSTACLES__"));

    let profile = Command::new(binary())
        .arg("profile")
        .arg("-de")
        .arg(&board)
        .arg("-inc")
        .arg("SKIP")
        .output()?;
    assert!(
        profile.status.success(),
        "profile failed: {}",
        String::from_utf8_lossy(&profile.stderr)
    );
    let stdout = String::from_utf8(profile.stdout)?;
    assert!(
        stdout.contains("connections: 1 "),
        "pour/fixed nets must not be connection targets: {stdout}"
    );

    let ses_path = temp_path("routing-intent", "ses");
    let routed = Command::new(binary())
        .arg("-de")
        .arg(&board)
        .arg("-do")
        .arg(&ses_path)
        .arg("-drc")
        .arg(&drc_path)
        .arg("-inc")
        .arg("SKIP")
        .output()?;
    assert_eq!(
        routed.status.code(),
        Some(1),
        "routed board with real fixed DRC must exit non-zero: {}",
        String::from_utf8_lossy(&routed.stderr)
    );
    let ses = std::fs::read_to_string(&ses_path)?;
    assert!(ses.contains("(net SIG"), "SIG should still route: {ses}");
    assert!(
        !ses.contains("(net GND") && !ses.contains("(net __ROUTING_NO_NET_OBSTACLES__"),
        "pour-deferred and fixed-obstacle nets must not be routed: {ses}"
    );
    let _ = std::fs::remove_file(&ses_path);
    let _ = std::fs::remove_file(&drc_path);
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end test covers auto default, legacy opt-in/path flags and option validation"
)]
fn gpu_search_default_auto_policy_and_legacy_flags_keep_cpu_output() -> Result<(), Box<dyn Error>> {
    let run = |extra: &[&str], ses: &Path| -> Result<std::process::Output, Box<dyn Error>> {
        let mut command = Command::new(binary());
        command
            .arg("-de")
            .arg(fixture("two_pin.dsn"))
            .arg("-do")
            .arg(ses)
            .arg("--router.max_threads=1")
            .arg("--router.optimizer.enabled=false");
        for argument in extra {
            command.arg(argument);
        }
        Ok(command.output()?)
    };
    let baseline_ses = temp_path("gpu-search-baseline", "ses");
    let baseline = run(&["--router.gpu.enabled=false"], &baseline_ses)?;
    assert!(
        baseline.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&baseline.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&baseline.stdout).contains("gpu search:"),
        "the default auto policy must stay quiet when the GPU is unavailable"
    );
    let baseline_text = std::fs::read_to_string(&baseline_ses)?;

    // Default auto policy on a small board skips the GPU field silently and
    // keeps the CPU routing output byte-identical.
    let quiet_cases: [(&str, &[&str]); 4] = [
        ("default", &[]),
        (
            "auto-explicit",
            &[
                "--router.gpu.enabled=true",
                "--router.gpu.policy=auto",
                "--router.gpu.search_policy=auto",
                "--router.gpu.search_min_nodes=0",
            ],
        ),
        (
            "auto-with-enabled",
            &[
                "--router.gpu.enabled=true",
                "--router.gpu.policy=auto",
                "--router.gpu.search_enabled=true",
                "--router.gpu.search_policy=auto",
                "--router.gpu.search_min_nodes=0",
            ],
        ),
        (
            "policy-off",
            &[
                "--router.gpu.enabled=true",
                "--router.gpu.search_policy=off",
                "--router.gpu.search_min_nodes=0",
            ],
        ),
    ];
    for (name, arguments) in quiet_cases {
        let ses = temp_path(&format!("gpu-search-{name}"), "ses");
        let output = run(arguments, &ses)?;
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.status.success(), "{name}: {stderr}");
        assert!(
            !stdout.contains("gpu search:"),
            "{name}: auto/off must not print the gpu search line: {stdout}"
        );
        assert_eq!(
            baseline_text,
            std::fs::read_to_string(&ses)?,
            "{name}: skipped or off GPU search must keep two-pin routing output identical"
        );
        let _ = std::fs::remove_file(&ses);
    }

    // Explicit legacy `search_enabled=true` (without a policy) keeps the old
    // always behavior and the historical diagnostic line even with the GPU off.
    let legacy_cases: [(&str, &[&str]); 5] = [
        (
            "disabled-reason",
            &[
                "--router.gpu.enabled=false",
                "--router.gpu.search_enabled=true",
                "--router.gpu.search_min_nodes=0",
            ],
        ),
        (
            "legacy-enabled",
            &[
                "--router.gpu.enabled=true",
                "--router.gpu.policy=auto",
                "--router.gpu.search_enabled=true",
                "--router.gpu.search_min_nodes=0",
            ],
        ),
        (
            "policy-always",
            &[
                "--router.gpu.enabled=true",
                "--router.gpu.policy=auto",
                "--router.gpu.search_policy=always",
                "--router.gpu.search_min_nodes=0",
            ],
        ),
        (
            "fallback",
            &[
                "--router.gpu.enabled=true",
                "--router.gpu.policy=auto",
                "--router.gpu.adapter=no-such-adapter-cli",
                "--router.gpu.search_enabled=true",
                "--router.gpu.search_min_nodes=0",
            ],
        ),
        (
            "path-mode",
            &[
                "--router.gpu.enabled=true",
                "--router.gpu.policy=auto",
                "--router.gpu.search_enabled=true",
                "--router.gpu.search_min_nodes=0",
                "--router.gpu.search_mode=path",
            ],
        ),
    ];
    for (name, arguments) in legacy_cases {
        let ses = temp_path(&format!("gpu-search-{name}"), "ses");
        let output = run(arguments, &ses)?;
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.status.success(), "{name}: {stderr}");
        assert!(
            stdout.contains("gpu search:"),
            "{name}: missing gpu search line: {stdout}"
        );
        assert!(
            stdout.contains("policy=always"),
            "{name}: missing policy=always: {stdout}"
        );
        assert_eq!(
            baseline_text,
            std::fs::read_to_string(&ses)?,
            "{name}: enabled GPU search must keep two-pin routing output identical"
        );
        if name == "disabled-reason" {
            let expected = if cfg!(feature = "gpu") {
                "gpu_disabled"
            } else {
                "gpu_feature_missing"
            };
            assert!(
                stdout.contains(expected),
                "disabled-reason: missing reason {expected}: {stdout}"
            );
        }
        let _ = std::fs::remove_file(&ses);
    }
    let invalid_ses = temp_path("gpu-search-mode-invalid", "ses");
    let invalid = run(&["--router.gpu.search_mode=bogus"], &invalid_ses)?;
    assert_eq!(invalid.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&invalid.stderr).contains("gpu_search_mode must be prune or path")
    );
    let _ = std::fs::remove_file(&invalid_ses);

    let invalid_policy_ses = temp_path("gpu-search-policy-invalid", "ses");
    let invalid_policy = run(&["--router.gpu.search_policy=bogus"], &invalid_policy_ses)?;
    assert_eq!(invalid_policy.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&invalid_policy.stderr)
            .contains("gpu_search_policy must be auto, always or off")
    );
    let _ = std::fs::remove_file(&invalid_policy_ses);

    for (name, arguments, message) in [
        (
            "conflict-enabled-false-policy",
            &[
                "--router.gpu.search_enabled=false",
                "--router.gpu.search_policy=always",
            ][..],
            "gpu_search_enabled=false conflicts with gpu_search_policy=always",
        ),
        (
            "conflict-enabled-true-off",
            &[
                "--router.gpu.search_enabled=true",
                "--router.gpu.search_policy=off",
            ][..],
            "gpu_search_enabled=true conflicts with gpu_search_policy=off",
        ),
    ] {
        let ses = temp_path(&format!("gpu-search-{name}"), "ses");
        let output = run(arguments, &ses)?;
        assert_eq!(output.status.code(), Some(2), "{name}");
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(stderr.contains(message), "{name}: {stderr}");
        let _ = std::fs::remove_file(&ses);
    }

    let _ = std::fs::remove_file(&baseline_ses);
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "the flag-off identity test compares every G-Cell option against a default run"
)]
fn gcell_flags_are_parsed_and_default_off_is_byte_identical() -> Result<(), Box<dyn Error>> {
    let default_ses = temp_path("gcell-default", "ses");
    let default = Command::new(binary())
        .arg("-de")
        .arg(fixture("two_pin.dsn"))
        .arg("-do")
        .arg(&default_ses)
        .arg("--router.max_threads=1")
        .output()?;
    assert!(
        default.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&default.stderr)
    );
    assert!(String::from_utf8_lossy(&default.stdout).contains("routing: 1/1"));

    let disabled_ses = temp_path("gcell-disabled", "ses");
    let disabled = Command::new(binary())
        .arg("-de")
        .arg(fixture("two_pin.dsn"))
        .arg("-do")
        .arg(&disabled_ses)
        .arg("--router.max_threads=1")
        .arg("--router.gcell.enabled=false")
        .arg("--router.gcell.pitch_um=500")
        .arg("--router.gcell.max_iterations=2")
        .arg("--router.gcell.present_weight=10")
        .arg("--router.gcell.history_weight=5")
        .arg("--router.gcell.via_cost=10")
        .arg("--router.gcell.bend_cost=1")
        .arg("--router.gcell.corridor_dilation=2")
        .arg("--router.gcell.off_penalty_factor=0.5")
        .arg("--router.gcell.capacity_scale_permille=500")
        .arg("--router.gcell.target_cells=1000")
        .arg("--router.gcell.max_cells=10000")
        .arg("--router.gcell.max_expansions=100000")
        .arg("--router.gcell.max_expansions_per_connection=1000")
        .arg("--router.gcell.repair_guidance=true")
        .arg("--router.gcell.min_corridor_cells=3")
        .arg("--router.gcell.layer_agnostic=true")
        .arg("--router.gcell.guide_bus_links=false")
        .arg("--router.gcell.max_guided_rounds=1")
        .arg("--router.gcell.gate_wide_bus=false")
        .arg("--router.gcell.min_connections=0")
        .arg("--router.gcell.min_grid_cells=0")
        .arg("--router.gcell.max_plan_iterations=0")
        .output()?;
    assert!(
        disabled.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&disabled.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(&default_ses)?,
        std::fs::read_to_string(&disabled_ses)?,
        "flag-off G-Cell options must not change SES output"
    );
    let _ = std::fs::remove_file(&default_ses);
    let _ = std::fs::remove_file(&disabled_ses);

    let enabled_ses = temp_path("gcell-enabled", "ses");
    let enabled = Command::new(binary())
        .arg("-de")
        .arg(fixture("two_pin.dsn"))
        .arg("-do")
        .arg(&enabled_ses)
        .arg("--router.max_threads=1")
        .arg("--router.gcell.enabled=true")
        .arg("--router.gcell.layer_agnostic=true")
        .arg("--router.gcell.min_corridor_cells=1")
        .arg("--router.gcell.guide_bus_links=true")
        .output()?;
    assert!(
        enabled.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&enabled.stderr)
    );
    let stdout = String::from_utf8_lossy(&enabled.stdout);
    assert!(stdout.contains("routing: 1/1"));
    assert!(stdout.contains("gcell:"), "stdout: {stdout}");
    let _ = std::fs::remove_file(&enabled_ses);

    for (flag, message) in [
        (
            "--router.gcell.max_iterations=0",
            "gcell_max_iterations must be at least 1",
        ),
        (
            "--router.gcell.max_expansions=0",
            "gcell_max_expansions must be at least 1",
        ),
        (
            "--router.gcell.target_cells=0",
            "gcell_target_cells must be at least 1",
        ),
        (
            "--router.gcell.off_penalty_factor=NaN",
            "gcell_off_penalty_factor must be a finite non-negative number",
        ),
    ] {
        let invalid_ses = temp_path("gcell-invalid", "ses");
        let invalid = Command::new(binary())
            .arg("-de")
            .arg(fixture("two_pin.dsn"))
            .arg("-do")
            .arg(&invalid_ses)
            .arg(flag)
            .output()?;
        assert!(!invalid.status.success(), "flag {flag} should fail");
        assert!(
            String::from_utf8_lossy(&invalid.stderr).contains(message),
            "flag {flag}: {}",
            String::from_utf8_lossy(&invalid.stderr)
        );
        let _ = std::fs::remove_file(&invalid_ses);
    }
    Ok(())
}

#[test]
fn portfolio_flags_race_variants_and_baseline_only_matches_flag_off() -> Result<(), Box<dyn Error>>
{
    let off_path = temp_path("portfolio-off", "ses");
    let baseline_path = temp_path("portfolio-baseline", "ses");
    let race_path = temp_path("portfolio-race", "ses");
    let run =
        |arguments: &[&str], output: &Path| -> Result<(bool, String, String), Box<dyn Error>> {
            let result = Command::new(binary())
                .arg("-de")
                .arg(fixture("two_pin.dsn"))
                .arg("-do")
                .arg(output)
                .arg("--router.max_threads=1")
                .arg("--router.gpu.enabled=false")
                .args(arguments)
                .output()?;
            Ok((
                result.status.success(),
                String::from_utf8(result.stdout)?,
                String::from_utf8_lossy(&result.stderr).into_owned(),
            ))
        };
    // Auto racing is on by default, so the flag-off comparison must disable it explicitly.
    let (off_ok, off_stdout, off_stderr) = run(&["--router.portfolio.enabled=false"], &off_path)?;
    assert!(off_ok, "stderr: {off_stderr}");
    assert!(!off_stdout.contains("portfolio:"), "{off_stdout}");
    let (baseline_ok, baseline_stdout, baseline_stderr) = run(
        &[
            "--router.portfolio.enabled=true",
            "--router.portfolio.auto=false",
            "--router.portfolio.variants=baseline",
            "--router.portfolio.max_variants=1",
        ],
        &baseline_path,
    )?;
    assert!(baseline_ok, "stderr: {baseline_stderr}");
    for expected in [
        "portfolio: 1/1 variant(s) run, skipped 0, truncated false, auto false",
        "winner baseline (index 0, completed true)",
        "stop none",
    ] {
        assert!(baseline_stdout.contains(expected), "{baseline_stdout}");
    }
    assert_eq!(
        std::fs::read(&off_path)?,
        std::fs::read(&baseline_path)?,
        "baseline-only SES must equal flag-off"
    );
    let (race_ok, race_stdout, race_stderr) = run(
        &[
            "--router.portfolio.enabled=true",
            "--router.portfolio.auto=false",
            "--router.portfolio.variants=baseline,gcell",
            "--router.portfolio.max_variants=2",
        ],
        &race_path,
    )?;
    assert!(race_ok, "stderr: {race_stderr}");
    for expected in [
        "portfolio: 2/2 variant(s) run, skipped 0, truncated false, auto false",
        "winner baseline (index 0, completed true)",
        "portfolio[0] baseline:",
        "portfolio[1] gcell:",
    ] {
        assert!(race_stdout.contains(expected), "{race_stdout}");
    }
    assert_eq!(
        std::fs::read(&off_path)?,
        std::fs::read(&race_path)?,
        "a losing G-Cell variant must not change the champion SES"
    );
    let _ = std::fs::remove_file(&off_path);
    let _ = std::fs::remove_file(&baseline_path);
    let _ = std::fs::remove_file(&race_path);
    Ok(())
}

#[test]
fn portfolio_flags_reject_invalid_variants() -> Result<(), Box<dyn Error>> {
    let ses_path = temp_path("portfolio-invalid", "ses");
    for (arguments, expected) in [
        (
            vec![
                "--router.portfolio.enabled=true",
                "--router.portfolio.variants=gcell",
            ],
            "must start with 'baseline'",
        ),
        (
            vec![
                "--router.portfolio.enabled=true",
                "--router.portfolio.variants=baseline,bogus",
            ],
            "unknown portfolio variant",
        ),
        (
            vec![
                "--router.portfolio.enabled=true",
                "--router.portfolio.max_variants=9",
            ],
            "between 1 and 8",
        ),
    ] {
        let output = Command::new(binary())
            .arg("-de")
            .arg(fixture("two_pin.dsn"))
            .arg("-do")
            .arg(&ses_path)
            .arg("--router.max_threads=1")
            .args(&arguments)
            .output()?;
        assert!(!output.status.success(), "{arguments:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(expected), "{arguments:?}: {stderr}");
    }
    let _ = std::fs::remove_file(&ses_path);
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end test covers baseline identity, route-time verification with and without -do, and option validation"
)]
fn route_verify_ses_reports_agreement_and_keeps_default_outputs() -> Result<(), Box<dyn Error>> {
    let baseline_ses = temp_path("verify-baseline", "ses");
    let baseline_drc = temp_path("verify-baseline", "json");
    let baseline = Command::new(binary())
        .arg("-de")
        .arg(fixture("two_pin.dsn"))
        .arg("-do")
        .arg(&baseline_ses)
        .arg("-drc")
        .arg(&baseline_drc)
        .arg("--router.gpu.enabled=false")
        .output()?;
    assert!(
        baseline.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&baseline.stderr)
    );
    let baseline_ses_bytes = std::fs::read(&baseline_ses)?;
    let baseline_stdout = String::from_utf8_lossy(&baseline.stdout);
    assert!(
        baseline_stdout.contains("ses verification:"),
        "default -drc verification must report: {baseline_stdout}"
    );
    let baseline_drc_value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&baseline_drc)?)?;
    assert_eq!(
        baseline_drc_value["effective_options"]["verify_ses"],
        json!("auto")
    );
    assert_eq!(
        baseline_drc_value["effective_options"]["verify_ses_ran"],
        json!(true)
    );
    let baseline_verification = baseline_drc_value
        .get("ses_verification")
        .ok_or("default -drc report missing ses_verification")?;
    assert_eq!(baseline_verification["verified"], json!(true));
    assert_eq!(baseline_verification["drc"]["agreement"], json!(true));
    assert_eq!(baseline_verification["counts"]["mismatches"], json!(0));

    let disabled_ses = temp_path("verify-disabled", "ses");
    let disabled_drc = temp_path("verify-disabled", "json");
    let disabled = Command::new(binary())
        .arg("-de")
        .arg(fixture("two_pin.dsn"))
        .arg("-do")
        .arg(&disabled_ses)
        .arg("-drc")
        .arg(&disabled_drc)
        .arg("--verify_ses")
        .arg("false")
        .arg("--router.gpu.enabled=false")
        .output()?;
    assert!(
        disabled.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&disabled.stderr)
    );
    assert_eq!(
        std::fs::read(&disabled_ses)?,
        baseline_ses_bytes,
        "verify_ses must not change emitted SES bytes"
    );
    assert!(
        !String::from_utf8_lossy(&disabled.stdout).contains("ses verification:"),
        "verify_ses=false must not verify"
    );
    let disabled_drc_value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&disabled_drc)?)?;
    assert!(disabled_drc_value.get("ses_verification").is_none());
    assert_eq!(
        disabled_drc_value["effective_options"]["verify_ses"],
        json!("never")
    );
    assert_eq!(
        disabled_drc_value["effective_options"]["verify_ses_ran"],
        json!(false)
    );

    let quiet_ses = temp_path("verify-quiet", "ses");
    let quiet = Command::new(binary())
        .arg("-de")
        .arg(fixture("two_pin.dsn"))
        .arg("-do")
        .arg(&quiet_ses)
        .arg("--router.gpu.enabled=false")
        .output()?;
    assert!(
        quiet.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&quiet.stderr)
    );
    assert_eq!(std::fs::read(&quiet_ses)?, baseline_ses_bytes);
    let quiet_stdout = String::from_utf8_lossy(&quiet.stdout);
    assert!(
        !quiet_stdout.contains("ses verification:"),
        "a bare auto route must verify silently: {quiet_stdout}"
    );
    assert!(
        !String::from_utf8_lossy(&quiet.stderr).contains("ses verification"),
        "a bare auto route must not print verification diagnostics"
    );

    let ses_path = temp_path("verify-on", "ses");
    let drc_path = temp_path("verify-on", "json");
    let report_path = temp_path("verify-on", "verify.json");
    let verified = Command::new(binary())
        .arg("-de")
        .arg(fixture("two_pin.dsn"))
        .arg("-do")
        .arg(&ses_path)
        .arg("-drc")
        .arg(&drc_path)
        .arg("--verify_ses")
        .arg("true")
        .arg("--ses_report")
        .arg(&report_path)
        .arg("--router.gpu.enabled=false")
        .output()?;
    assert!(
        verified.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&verified.stderr)
    );
    assert_eq!(
        std::fs::read(&ses_path)?,
        baseline_ses_bytes,
        "verify_ses must not change emitted SES bytes"
    );
    let verified_stdout = String::from_utf8_lossy(&verified.stdout);
    assert!(
        verified_stdout.contains("ses verification:"),
        "{verified_stdout}"
    );
    let drc_value: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&drc_path)?)?;
    let report: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&report_path)?)?;
    assert_eq!(
        drc_value["effective_options"]["verify_ses"],
        json!("always")
    );
    assert_eq!(
        drc_value["effective_options"]["verify_ses_ran"],
        json!(true)
    );
    assert_eq!(drc_value["ses_verification"], report);
    assert_eq!(report["schema"], "rurouting-ses-verification/1");
    assert_eq!(report["status"], "passed");
    assert_eq!(report["verified"], json!(true));
    assert_eq!(report["drc_clean"], json!(true));
    assert_eq!(report["drc"]["agreement"], json!(true));
    assert_eq!(report["counts"]["mismatches"], json!(0));
    assert_eq!(
        report["drc"]["counts"]["ses"],
        report["drc"]["counts"]["in_memory"]
    );
    assert_eq!(report["drc"]["counts"]["ses"]["items_checked"], json!(3));
    assert_eq!(report["copper"]["routed_wires"], json!(1));
    assert_eq!(report["placement"]["moved_places"], json!(0));

    let report_only_ses = temp_path("verify-no-do", "ses");
    let report_only = temp_path("verify-no-do", "json");
    let without_output = Command::new(binary())
        .arg("-de")
        .arg(fixture("two_pin.dsn"))
        .arg("--verify_ses")
        .arg("true")
        .arg("--ses_report")
        .arg(&report_only)
        .arg("--router.gpu.enabled=false")
        .output()?;
    assert!(
        without_output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&without_output.stderr)
    );
    let without_output_stdout = String::from_utf8_lossy(&without_output.stdout);
    assert!(without_output_stdout.contains("ses verification:"));
    assert!(!without_output_stdout.contains("no output requested"));
    assert!(!report_only_ses.exists());
    let report_without_output: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&report_only)?)?;
    assert_eq!(report_without_output["verified"], json!(true));
    assert_eq!(report_without_output["drc"]["agreement"], json!(true));

    let report_auto = temp_path("verify-report-auto", "json");
    let report_auto_run = Command::new(binary())
        .arg("-de")
        .arg(fixture("two_pin.dsn"))
        .arg("--ses_report")
        .arg(&report_auto)
        .arg("--router.gpu.enabled=false")
        .output()?;
    assert!(
        report_auto_run.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&report_auto_run.stderr)
    );
    assert!(
        String::from_utf8_lossy(&report_auto_run.stdout).contains("ses verification:"),
        "--ses_report alone must route and verify by default"
    );
    assert!(!String::from_utf8_lossy(&report_auto_run.stdout).contains("no output requested"));
    let report_auto_value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&report_auto)?)?;
    assert_eq!(report_auto_value["verified"], json!(true));
    assert_eq!(report_auto_value["drc"]["agreement"], json!(true));

    let invalid = Command::new(binary())
        .arg("-de")
        .arg(fixture("two_pin.dsn"))
        .arg("--ses_report")
        .arg(temp_path("verify-invalid", "json"))
        .arg("--verify_ses")
        .arg("false")
        .output()?;
    assert_eq!(invalid.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&invalid.stderr)
            .contains("--ses_report requires --ses <file> or an enabled verification")
    );

    let invalid_mode = Command::new(binary())
        .arg("-de")
        .arg(fixture("two_pin.dsn"))
        .arg("--verify_ses")
        .arg("sometimes")
        .output()?;
    assert_eq!(invalid_mode.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&invalid_mode.stderr).contains("invalid verify_ses mode"));

    for path in [
        &baseline_ses,
        &baseline_drc,
        &disabled_ses,
        &disabled_drc,
        &quiet_ses,
        &ses_path,
        &drc_path,
        &report_path,
        &report_only,
        &report_auto,
    ] {
        let _ = std::fs::remove_file(path);
    }
    Ok(())
}

#[test]
fn route_verify_ses_auto_keeps_pure_route_exit_and_output_semantics() -> Result<(), Box<dyn Error>>
{
    let pure_ses = temp_path("verify-auto-pure", "ses");
    let pure = Command::new(binary())
        .arg("-de")
        .arg(fixture("routing_intent/board.dsn"))
        .arg("-do")
        .arg(&pure_ses)
        .arg("-inc")
        .arg("SKIP")
        .arg("--router.gpu.enabled=false")
        .output()?;
    assert!(
        pure.status.success(),
        "auto verification must not fail a pure -do route on DRC findings: {}",
        String::from_utf8_lossy(&pure.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&pure.stdout).contains("ses verification:"),
        "pure -do auto verification stays silent: {}",
        String::from_utf8_lossy(&pure.stdout)
    );
    let pure_ses_bytes = std::fs::read(&pure_ses)?;

    let disabled_ses = temp_path("verify-auto-disabled", "ses");
    let disabled = Command::new(binary())
        .arg("-de")
        .arg(fixture("routing_intent/board.dsn"))
        .arg("-do")
        .arg(&disabled_ses)
        .arg("-inc")
        .arg("SKIP")
        .arg("--verify_ses")
        .arg("false")
        .arg("--router.gpu.enabled=false")
        .output()?;
    assert!(
        disabled.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&disabled.stderr)
    );
    assert_eq!(
        std::fs::read(&disabled_ses)?,
        pure_ses_bytes,
        "auto verification must not change emitted SES bytes"
    );
    assert!(!String::from_utf8_lossy(&disabled.stdout).contains("ses verification:"));

    let drc_path = temp_path("verify-auto-drc", "json");
    let with_drc = Command::new(binary())
        .arg("-de")
        .arg(fixture("routing_intent/board.dsn"))
        .arg("-do")
        .arg(&pure_ses)
        .arg("-drc")
        .arg(&drc_path)
        .arg("-inc")
        .arg("SKIP")
        .arg("--router.gpu.enabled=false")
        .output()?;
    assert_eq!(
        with_drc.status.code(),
        Some(1),
        "a -drc request keeps its clean-DRC gate"
    );
    assert_eq!(std::fs::read(&pure_ses)?, pure_ses_bytes);
    let drc_value: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&drc_path)?)?;
    assert_eq!(drc_value["effective_options"]["verify_ses"], json!("auto"));
    assert_eq!(
        drc_value["effective_options"]["verify_ses_ran"],
        json!(true)
    );
    assert_eq!(drc_value["ses_verification"]["verified"], json!(true));
    assert_eq!(
        drc_value["ses_verification"]["drc"]["agreement"],
        json!(true)
    );
    assert_eq!(drc_value["ses_verification"]["drc_clean"], json!(false));
    assert!(
        !drc_value["violations"].as_array().is_none_or(Vec::is_empty),
        "fixed-input DRC findings stay reported"
    );

    let forced_ses = temp_path("verify-auto-forced", "ses");
    let forced = Command::new(binary())
        .arg("-de")
        .arg(fixture("routing_intent/board.dsn"))
        .arg("-do")
        .arg(&forced_ses)
        .arg("--verify_ses")
        .arg("true")
        .arg("-inc")
        .arg("SKIP")
        .arg("--router.gpu.enabled=false")
        .output()?;
    assert_eq!(
        forced.status.code(),
        Some(1),
        "explicit true keeps the clean-DRC gate"
    );
    assert!(String::from_utf8_lossy(&forced.stdout).contains("ses verification:"));

    for path in [&pure_ses, &disabled_ses, &drc_path, &forced_ses] {
        let _ = std::fs::remove_file(path);
    }
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end test covers fixed copper, via protect, fixed width drift, malformed input and flag validation"
)]
fn standalone_ses_verification_checks_fixed_copper_vias_and_mutations() -> Result<(), Box<dyn Error>>
{
    let map = r#"{"kodb_pwr":"PWR","kodb_gnd":"GND","w_fixed":"GND","v_fixed":"PWR"}"#;
    let ses_path = temp_path("standalone-fixed", "ses");
    let route_drc = temp_path("standalone-fixed-route", "json");
    let route = Command::new(binary())
        .arg("-de")
        .arg(fixture("fixed_copper_map.dsn"))
        .arg("-do")
        .arg(&ses_path)
        .arg("-drc")
        .arg(&route_drc)
        .arg("--fixed_copper_nets")
        .arg(map)
        .arg("--router.gpu.enabled=false")
        .output()?;
    assert!(
        route.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&route.stderr)
    );
    let ses = std::fs::read_to_string(&ses_path)?;
    let report_path = temp_path("standalone-fixed", "verify.json");
    let drc_path = temp_path("standalone-fixed", "drc.json");
    let verify = Command::new(binary())
        .arg("-de")
        .arg(fixture("fixed_copper_map.dsn"))
        .arg("--ses")
        .arg(&ses_path)
        .arg("-drc")
        .arg(&drc_path)
        .arg("--ses_report")
        .arg(&report_path)
        .arg("--fixed_copper_nets")
        .arg(map)
        .output()?;
    assert!(
        verify.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&verify.stderr)
    );
    let report: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&report_path)?)?;
    assert_eq!(report["schema"], "rurouting-ses-verification/1");
    assert_eq!(report["verified"], json!(true));
    assert_eq!(report["copper"]["fixed_wires_expected"], json!(3));
    assert_eq!(report["copper"]["fixed_wires_matched"], json!(3));
    assert_eq!(report["copper"]["fixed_vias_expected"], json!(1));
    assert_eq!(report["copper"]["fixed_vias_matched"], json!(1));
    assert_eq!(report["copper"]["routed_wires"], json!(1));
    assert_eq!(report["copper"]["routed_vias"], json!(0));
    assert_eq!(report["drc"]["agreement"], json!(null));
    assert_eq!(report["drc"]["in_memory"], json!(null));
    assert_eq!(report["drc"]["counts"]["ses"]["items_checked"], json!(12));
    let drc_value: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&drc_path)?)?;
    assert_eq!(
        drc_value["effective_options"]["verify_ses"],
        json!("always")
    );
    assert_eq!(
        drc_value["effective_options"]["verify_ses_ran"],
        json!(true)
    );
    assert_eq!(drc_value["ses_verification"], report);
    assert_eq!(drc_value["violations"], json!([]));

    let via_tampered_path = temp_path("standalone-via-tampered", "ses");
    let via_tampered = ses.replace(
        "(via pvia 240000 130000 (type protect))",
        "(via pvia 240000 130000)",
    );
    assert_ne!(via_tampered, ses);
    std::fs::write(&via_tampered_path, &via_tampered)?;
    let via_report_path = temp_path("standalone-via-tampered", "verify.json");
    let via_run = Command::new(binary())
        .arg("-de")
        .arg(fixture("fixed_copper_map.dsn"))
        .arg("--ses")
        .arg(&via_tampered_path)
        .arg("--ses_report")
        .arg(&via_report_path)
        .arg("--fixed_copper_nets")
        .arg(map)
        .output()?;
    assert_eq!(via_run.status.code(), Some(1));
    let via_report: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&via_report_path)?)?;
    assert_eq!(via_report["verified"], json!(false));
    let via_codes: Vec<&str> = via_report["mismatches"].as_array().map_or_default(|items| {
        items
            .iter()
            .filter_map(|item| item["code"].as_str())
            .collect()
    });
    assert!(via_codes.contains(&"via_protect_mismatch"), "{via_codes:?}");
    assert_eq!(via_report["copper"]["fixed_vias_matched"], json!(1));
    assert_eq!(via_report["copper"]["fixed_vias_match"], json!(false));
    assert_eq!(via_report["copper"]["routed_vias"], json!(0));

    let wire_tampered_path = temp_path("standalone-wire-tampered", "ses");
    let wire_tampered = ses.replace(
        "(path TopLayer 4000 40000 40000 160000 40000)",
        "(path TopLayer 3000 40000 40000 160000 40000)",
    );
    assert_ne!(wire_tampered, ses);
    std::fs::write(&wire_tampered_path, &wire_tampered)?;
    let wire_report_path = temp_path("standalone-wire-tampered", "verify.json");
    let wire_run = Command::new(binary())
        .arg("-de")
        .arg(fixture("fixed_copper_map.dsn"))
        .arg("--ses")
        .arg(&wire_tampered_path)
        .arg("--ses_report")
        .arg(&wire_report_path)
        .arg("--fixed_copper_nets")
        .arg(map)
        .output()?;
    assert_eq!(wire_run.status.code(), Some(1));
    let wire_report: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&wire_report_path)?)?;
    let wire_codes: Vec<&str> = wire_report["mismatches"]
        .as_array()
        .map_or_default(|items| {
            items
                .iter()
                .filter_map(|item| item["code"].as_str())
                .collect()
        });
    assert!(wire_codes.contains(&"fixed_wire_missing"), "{wire_codes:?}");
    assert_eq!(wire_report["copper"]["fixed_wires_matched"], json!(2));
    assert_eq!(wire_report["copper"]["fixed_wires_match"], json!(false));
    assert_eq!(wire_report["copper"]["routed_wires"], json!(2));

    let malformed_path = temp_path("standalone-malformed", "ses");
    std::fs::write(&malformed_path, "(session broken")?;
    let malformed = Command::new(binary())
        .arg("-de")
        .arg(fixture("fixed_copper_map.dsn"))
        .arg("--ses")
        .arg(&malformed_path)
        .output()?;
    assert_eq!(malformed.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&malformed.stderr).contains("cannot parse SES"));

    let missing = Command::new(binary())
        .arg("-de")
        .arg(fixture("fixed_copper_map.dsn"))
        .arg("--ses")
        .arg(temp_path("standalone-missing", "ses"))
        .output()?;
    assert_eq!(missing.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("cannot read"));

    let rejected = Command::new(binary())
        .arg("-de")
        .arg(fixture("fixed_copper_map.dsn"))
        .arg("--ses")
        .arg(&ses_path)
        .arg("-do")
        .arg(temp_path("standalone-rejected", "ses"))
        .output()?;
    assert_eq!(rejected.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&rejected.stderr)
            .contains("--ses verifies an existing SES and cannot be combined with -do")
    );

    for path in [
        &ses_path,
        &route_drc,
        &report_path,
        &drc_path,
        &via_tampered_path,
        &via_report_path,
        &wire_tampered_path,
        &wire_report_path,
        &malformed_path,
    ] {
        let _ = std::fs::remove_file(path);
    }
    Ok(())
}

#[test]
fn route_verify_ses_reconstructs_placement_and_adjusted_designs() -> Result<(), Box<dyn Error>> {
    let ses_path = temp_path("verify-placement", "ses");
    let drc_path = temp_path("verify-placement", "json");
    let report_path = temp_path("verify-placement", "verify.json");
    let adjusted_path = temp_path("verify-placement", "adjusted.dsn");
    let placement = Command::new(binary())
        .arg("-de")
        .arg(fixture("two_pin.dsn"))
        .arg("-do")
        .arg(&ses_path)
        .arg("-drc")
        .arg(&drc_path)
        .arg("--router.placement.enabled")
        .arg("true")
        .arg("--router.placement.fixed_components")
        .arg("U2")
        .arg("--router.placement.max_rounds")
        .arg("1")
        .arg("--router.placement.max_candidates")
        .arg("4")
        .arg("--adjusted_dsn")
        .arg(&adjusted_path)
        .arg("--verify_ses")
        .arg("true")
        .arg("--ses_report")
        .arg(&report_path)
        .arg("--router.gpu.enabled=false")
        .output()?;
    assert!(
        placement.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&placement.stderr)
    );
    let report: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&report_path)?)?;
    assert_eq!(report["verified"], json!(true));
    assert_eq!(report["drc"]["agreement"], json!(true));
    assert_eq!(report["placement"]["mismatches"], json!(0));
    assert_eq!(report["placement"]["moved_places"], json!(1));
    assert_eq!(report["placement"]["moved"][0]["reference"], json!("U1"));
    assert_eq!(report["placement"]["design_places"], json!(2));
    assert_eq!(report["placement"]["in_memory_places"], json!(2));

    let adjusted_ses = temp_path("verify-adjusted", "ses");
    let adjusted_report_path = temp_path("verify-adjusted", "verify.json");
    let adjusted = Command::new(binary())
        .arg("-de")
        .arg(&adjusted_path)
        .arg("-do")
        .arg(&adjusted_ses)
        .arg("--verify_ses")
        .arg("true")
        .arg("--ses_report")
        .arg(&adjusted_report_path)
        .arg("--router.gpu.enabled=false")
        .output()?;
    assert!(
        adjusted.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&adjusted.stderr)
    );
    let adjusted_report: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&adjusted_report_path)?)?;
    assert_eq!(adjusted_report["verified"], json!(true));
    assert_eq!(adjusted_report["drc"]["agreement"], json!(true));
    assert_eq!(adjusted_report["placement"]["moved_places"], json!(0));
    assert_eq!(adjusted_report["placement"]["mismatches"], json!(0));

    for path in [
        &ses_path,
        &drc_path,
        &report_path,
        &adjusted_path,
        &adjusted_ses,
        &adjusted_report_path,
    ] {
        let _ = std::fs::remove_file(path);
    }
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one test compares ignored-class scoping with and without routing intent while verifying fixed copper categories"
)]
fn route_verify_ses_matches_ignored_class_and_intent_categories() -> Result<(), Box<dyn Error>> {
    let ses_path = temp_path("verify-intent", "ses");
    let report_path = temp_path("verify-intent", "verify.json");
    let drc_path = temp_path("verify-intent", "json");
    let intent = Command::new(binary())
        .arg("-de")
        .arg(fixture("routing_intent/board.dsn"))
        .arg("-do")
        .arg(&ses_path)
        .arg("-drc")
        .arg(&drc_path)
        .arg("-inc")
        .arg("SKIP")
        .arg("--verify_ses")
        .arg("true")
        .arg("--ses_report")
        .arg(&report_path)
        .arg("--router.gpu.enabled=false")
        .output()?;
    assert_eq!(
        intent.status.code(),
        Some(1),
        "real fixed-input DRC must fail the verification gate: {}",
        String::from_utf8_lossy(&intent.stderr)
    );
    let report: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&report_path)?)?;
    assert_eq!(report["verified"], json!(true));
    assert_eq!(report["drc"]["agreement"], json!(true));
    assert_eq!(report["drc"]["counts"]["ses"]["violations"], json!(3));
    assert_eq!(
        report["drc"]["counts"]["ses"]["fixed_input_clearance_violations"],
        json!(3)
    );
    assert_eq!(
        report["drc"]["counts"]["ses"]["ignored_class_violations"],
        json!(0)
    );
    assert_eq!(
        report["drc"]["counts"]["ses"]["new_copper_violations"],
        json!(0)
    );
    assert_eq!(
        report["drc"]["counts"]["ses"],
        report["drc"]["counts"]["in_memory"]
    );
    let drc_value: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&drc_path)?)?;
    assert_eq!(drc_value["ses_verification"], report);
    let ses = std::fs::read_to_string(&ses_path)?;
    assert!(ses.contains("(net SIG"));
    assert!(!ses.contains("(net GND"));
    assert!(!ses.contains("(net __ROUTING_NO_NET_OBSTACLES__"));

    let directory = temp_path("verify-no-intent-dir", "");
    let directory = directory.with_extension("");
    std::fs::create_dir_all(&directory)?;
    let board_path = directory.join("board.dsn");
    std::fs::copy(fixture("routing_intent/board.dsn"), &board_path)?;
    let no_intent_report_path = temp_path("verify-no-intent", "verify.json");
    let no_intent = Command::new(binary())
        .arg("-de")
        .arg(&board_path)
        .arg("-inc")
        .arg("SKIP")
        .arg("--verify_ses")
        .arg("true")
        .arg("--ses_report")
        .arg(&no_intent_report_path)
        .arg("--router.gpu.enabled=false")
        .output()?;
    assert_eq!(
        no_intent.status.code(),
        Some(1),
        "fixed-input DRC without intent must still fail the verification gate: {}",
        String::from_utf8_lossy(&no_intent.stderr)
    );
    let no_intent_report: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&no_intent_report_path)?)?;
    assert_eq!(no_intent_report["verified"], json!(true));
    assert_eq!(no_intent_report["drc"]["agreement"], json!(true));
    assert_eq!(
        no_intent_report["drc"]["counts"]["ses"],
        no_intent_report["drc"]["counts"]["in_memory"]
    );
    let ignored = no_intent_report["drc"]["counts"]["ses"]["ignored_class_violations"]
        .as_u64()
        .ok_or("missing ignored_class_violations")?;
    let violations = no_intent_report["drc"]["counts"]["ses"]["violations"]
        .as_u64()
        .ok_or("missing violations")?;
    assert!(
        ignored > 0,
        "GND fixed-input findings should be scoped as ignored: {no_intent_report}"
    );
    assert!(
        violations > 0,
        "the sentinel obstacle stays in real DRC: {no_intent_report}"
    );

    for path in [
        &ses_path,
        &report_path,
        &drc_path,
        &no_intent_report_path,
        &board_path,
    ] {
        let _ = std::fs::remove_file(path);
    }
    let _ = std::fs::remove_dir_all(&directory);
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end test covers default auto gating, explicit auto/always policies, conflicts and invalid values"
)]
fn portfolio_auto_policy_gates_gcell_and_parses_policy_values() -> Result<(), Box<dyn Error>> {
    let off_path = temp_path("portfolio-auto-off", "ses");
    let default_path = temp_path("portfolio-auto-default", "ses");
    let auto_path = temp_path("portfolio-auto", "ses");
    let always_path = temp_path("portfolio-auto-always", "ses");
    let run =
        |arguments: &[&str], output: &Path| -> Result<(bool, String, String), Box<dyn Error>> {
            let result = Command::new(binary())
                .arg("-de")
                .arg(fixture("two_pin.dsn"))
                .arg("-do")
                .arg(output)
                .arg("--router.max_threads=1")
                .arg("--router.gpu.enabled=false")
                .args(arguments)
                .output()?;
            Ok((
                result.status.success(),
                String::from_utf8(result.stdout)?,
                String::from_utf8_lossy(&result.stderr).into_owned(),
            ))
        };
    let (off_ok, off_stdout, off_stderr) = run(&["--router.portfolio.enabled=false"], &off_path)?;
    assert!(off_ok, "stderr: {off_stderr}");
    assert!(!off_stdout.contains("portfolio:"), "{off_stdout}");
    // Default run: racing is on with the auto policy, and G-Cell is gated.
    let (default_ok, default_stdout, default_stderr) = run(&[], &default_path)?;
    assert!(default_ok, "stderr: {default_stderr}");
    for expected in [
        "portfolio: 1/2 variant(s) run, skipped 1, truncated false, auto true",
        "winner baseline (index 0, completed true)",
        "stop none, skip small board with few connections",
    ] {
        assert!(default_stdout.contains(expected), "{default_stdout}");
    }
    assert_eq!(
        std::fs::read(&off_path)?,
        std::fs::read(&default_path)?,
        "default auto-skipped race must keep the baseline SES"
    );
    // The explicit auto alias and policy flags select the same auto policy.
    let (auto_ok, auto_stdout, auto_stderr) = run(
        &[
            "--router.portfolio.enabled=auto",
            "--router.portfolio.variants=baseline,gcell",
            "--router.portfolio.max_variants=2",
        ],
        &auto_path,
    )?;
    assert!(auto_ok, "stderr: {auto_stderr}");
    for expected in [
        "portfolio: 1/2 variant(s) run, skipped 1, truncated false, auto true",
        "winner baseline (index 0, completed true)",
        "stop none, skip small board with few connections",
    ] {
        assert!(auto_stdout.contains(expected), "{auto_stdout}");
    }
    assert_eq!(
        std::fs::read(&off_path)?,
        std::fs::read(&auto_path)?,
        "auto-skipped race must keep the baseline SES"
    );
    // enabled=true keeps the default auto policy; auto=false is the always mode.
    let (enabled_ok, enabled_stdout, enabled_stderr) = run(
        &[
            "--router.portfolio.enabled=true",
            "--router.portfolio.variants=baseline,gcell",
            "--router.portfolio.max_variants=2",
        ],
        &auto_path,
    )?;
    assert!(enabled_ok, "stderr: {enabled_stderr}");
    assert!(
        enabled_stdout
            .contains("portfolio: 1/2 variant(s) run, skipped 1, truncated false, auto true"),
        "{enabled_stdout}"
    );
    let (always_ok, always_stdout, always_stderr) = run(
        &[
            "--router.portfolio.enabled=true",
            "--router.portfolio.auto=false",
            "--router.portfolio.variants=baseline,gcell",
            "--router.portfolio.max_variants=2",
        ],
        &always_path,
    )?;
    assert!(always_ok, "stderr: {always_stderr}");
    assert!(
        always_stdout
            .contains("portfolio: 2/2 variant(s) run, skipped 0, truncated false, auto false"),
        "{always_stdout}"
    );
    assert_eq!(
        std::fs::read(&off_path)?,
        std::fs::read(&always_path)?,
        "a losing G-Cell variant must keep the baseline SES"
    );
    let conflict = run(
        &[
            "--router.portfolio.enabled=false",
            "--router.portfolio.auto=true",
        ],
        &always_path,
    )?;
    assert!(!conflict.0);
    assert!(
        conflict
            .2
            .contains("conflicts with router.portfolio.enabled=false"),
        "{}",
        conflict.2
    );
    let invalid = run(&["--router.portfolio.enabled=sometimes"], &always_path)?;
    assert!(!invalid.0);
    assert!(invalid.2.contains("invalid boolean"), "{}", invalid.2);
    let _ = std::fs::remove_file(&off_path);
    let _ = std::fs::remove_file(&default_path);
    let _ = std::fs::remove_file(&auto_path);
    let _ = std::fs::remove_file(&always_path);
    Ok(())
}

#[test]
fn diff_pair_metadata_couples_routes_equalizes_skew_and_stays_clean() -> Result<(), Box<dyn Error>>
{
    let ses_path = temp_path("diff-pair", "ses");
    let drc_path = temp_path("diff-pair", "json");
    let output = Command::new(binary())
        .arg("-de")
        .arg(fixture("diff_pair.dsn"))
        .arg("-do")
        .arg(&ses_path)
        .arg("-drc")
        .arg(&drc_path)
        .arg("--diff_pairs")
        .arg(fixture("diff_pair.json"))
        .arg("--router.autorouter.max_grid_refinements")
        .arg("0")
        .arg("--router.gpu.enabled")
        .arg("false")
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(stdout.contains("diff_pair TX: TXP -> TXN"), "{stdout}");
    assert!(stdout.contains("(target 50.000 um, ok true)"), "{stdout}");
    assert!(stdout.contains("gap 200.000 um (min "), "{stdout}");
    assert!(stdout.contains("ok true), coupling"), "{stdout}");
    assert!(stdout.contains("meander equalized"), "{stdout}");
    let ses = std::fs::read_to_string(&ses_path)?;
    assert!(ses.contains("(net TXP"), "{ses}");
    assert!(ses.contains("(net TXN"), "{ses}");
    let drc = std::fs::read_to_string(&drc_path)?;
    let value: serde_json::Value = serde_json::from_str(&drc)?;
    assert!(
        value["violations"].as_array().is_some_and(Vec::is_empty),
        "routed pair must be DRC clean: {value}"
    );

    // Meander off keeps the natural skew: the pair is still coupled and clean,
    // but the target is missed and the report says so.
    let off_ses = temp_path("diff-pair-off", "ses");
    let off_output = Command::new(binary())
        .arg("-de")
        .arg(fixture("diff_pair.dsn"))
        .arg("-do")
        .arg(&off_ses)
        .arg("--diff_pairs")
        .arg(fixture("diff_pair.json"))
        .arg("--router.diff_pair_meander")
        .arg("off")
        .arg("--router.autorouter.max_grid_refinements")
        .arg("0")
        .arg("--router.gpu.enabled")
        .arg("false")
        .output()?;
    let off_stdout = String::from_utf8_lossy(&off_output.stdout);
    assert!(off_output.status.success(), "{off_stdout}");
    assert!(
        off_stdout.contains("(target 50.000 um, ok false)"),
        "{off_stdout}"
    );
    assert!(off_stdout.contains("meander disabled"), "{off_stdout}");

    let _ = std::fs::remove_file(&ses_path);
    let _ = std::fs::remove_file(&drc_path);
    let _ = std::fs::remove_file(&off_ses);
    Ok(())
}

#[test]
fn diff_pair_metadata_errors_are_rejected_before_routing() -> Result<(), Box<dyn Error>> {
    // A declared gap above the pairwise class clearance cannot be enforced by
    // the exact map, so it is rejected instead of being silently violated.
    let gap_output = Command::new(binary())
        .arg("-de")
        .arg(fixture("diff_pair.dsn"))
        .arg("-do")
        .arg(temp_path("diff-pair-gap", "ses"))
        .arg("--diff_pairs")
        .arg(r#"{"schema":"rurouting-diff-pairs/1","pairs":[{"a":"TXP","b":"TXN","gap":500}]}"#)
        .output()?;
    assert_eq!(gap_output.status.code(), Some(2));
    let gap_stderr = String::from_utf8_lossy(&gap_output.stderr);
    assert!(
        gap_stderr.contains("exceeds the pairwise class clearance"),
        "{gap_stderr}"
    );

    // Forced modes need metadata.
    let on_output = Command::new(binary())
        .arg("-de")
        .arg(fixture("diff_pair.dsn"))
        .arg("-do")
        .arg(temp_path("diff-pair-on", "ses"))
        .arg("--router.diff_pair_routing")
        .arg("on")
        .output()?;
    assert_eq!(on_output.status.code(), Some(2));
    let on_stderr = String::from_utf8_lossy(&on_output.stderr);
    assert!(
        on_stderr.contains("requires explicit diff-pair metadata"),
        "{on_stderr}"
    );

    // Inline JSON and a metadata file are mutually exclusive and malformed
    // metadata is a user error.
    let mutex_output = Command::new(binary())
        .arg("-de")
        .arg(fixture("diff_pair.dsn"))
        .arg("-do")
        .arg(temp_path("diff-pair-mutex", "ses"))
        .arg("--diff_pairs")
        .arg(fixture("diff_pair.json"))
        .arg("--diff_pairs_file")
        .arg(fixture("diff_pair.json"))
        .output()?;
    assert_eq!(mutex_output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&mutex_output.stderr).contains("mutually exclusive"),
        "{}",
        String::from_utf8_lossy(&mutex_output.stderr)
    );
    let bad_output = Command::new(binary())
        .arg("-de")
        .arg(fixture("diff_pair.dsn"))
        .arg("-do")
        .arg(temp_path("diff-pair-bad", "ses"))
        .arg("--diff_pairs")
        .arg(r#"{"schema":"rurouting-diff-pairs/1","pairs":[{"a":"TXP","b":"TXP"}]}"#)
        .output()?;
    assert_eq!(bad_output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&bad_output.stderr).contains("must be different nets"),
        "{}",
        String::from_utf8_lossy(&bad_output.stderr)
    );
    Ok(())
}

#[test]
fn bga_escape_runs_geometric_stage_and_can_be_disabled() -> Result<(), Box<dyn Error>> {
    let ses_path = temp_path("bga-escape", "ses");
    let drc_path = temp_path("bga-escape", "json");
    let output = Command::new(binary())
        .arg("-de")
        .arg(fixture("bga_escape.dsn"))
        .arg("-do")
        .arg(&ses_path)
        .arg("-drc")
        .arg(&drc_path)
        .arg("--router.gpu.enabled")
        .arg("false")
        .arg("--router.autorouter.max_grid_refinements")
        .arg("0")
        .arg("--router.autorouter.negotiation_rounds")
        .arg("1")
        .arg("--router.bga_escape")
        .arg("auto")
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains(
            "bga_escape: mode auto, 1 array(s), 16 via(s) from 16 candidate(s), 0 skipped"
        ),
        "{stdout}"
    );
    let drc = std::fs::read_to_string(&drc_path)?;
    let value: serde_json::Value = serde_json::from_str(&drc)?;
    assert!(
        value["violations"].as_array().is_some_and(Vec::is_empty),
        "BGA escape copper must be DRC clean: {value}"
    );

    let off_ses = temp_path("bga-escape-off", "ses");
    let off_output = Command::new(binary())
        .arg("-de")
        .arg(fixture("bga_escape.dsn"))
        .arg("-do")
        .arg(&off_ses)
        .arg("--router.bga_escape")
        .arg("off")
        .arg("--router.gpu.enabled")
        .arg("false")
        .arg("--router.autorouter.max_grid_refinements")
        .arg("0")
        .arg("--router.autorouter.negotiation_rounds")
        .arg("1")
        .output()?;
    let off_stdout = String::from_utf8_lossy(&off_output.stdout);
    assert!(off_output.status.success(), "{off_stdout}");
    assert!(!off_stdout.contains("bga_escape:"), "{off_stdout}");

    let bad_output = Command::new(binary())
        .arg("-de")
        .arg(fixture("bga_escape.dsn"))
        .arg("-do")
        .arg(temp_path("bga-escape-bad", "ses"))
        .arg("--router.bga_escape")
        .arg("sometimes")
        .output()?;
    assert_eq!(bad_output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&bad_output.stderr).contains("must be auto, on or off"),
        "{}",
        String::from_utf8_lossy(&bad_output.stderr)
    );

    let _ = std::fs::remove_file(&ses_path);
    let _ = std::fs::remove_file(&drc_path);
    let _ = std::fs::remove_file(&off_ses);
    Ok(())
}
