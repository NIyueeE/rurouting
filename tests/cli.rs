//! End-to-end CLI smoke tests.

use std::error::Error;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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
fn mcp_stdio_answers_initialize_and_tools_list() -> Result<(), Box<dyn Error>> {
    let mut child = Command::new(binary())
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    {
        let stdin = child.stdin.as_mut().ok_or("missing stdin")?;
        let requests = [
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        ];
        for request in requests {
            stdin.write_all(request.as_bytes())?;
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
    assert_eq!(lines.len(), 2);
    let initialize: serde_json::Value = serde_json::from_str(lines[0])?;
    assert_eq!(
        initialize
            .pointer("/result/serverInfo/name")
            .and_then(serde_json::Value::as_str),
        Some("rurouting")
    );
    let listed: serde_json::Value = serde_json::from_str(lines[1])?;
    let tools = listed
        .pointer("/result/tools")
        .and_then(serde_json::Value::as_array)
        .ok_or("missing tools")?;
    assert_eq!(tools.len(), 3);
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
    Ok(())
}
