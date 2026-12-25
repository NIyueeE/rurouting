//! End-to-end CLI smoke tests.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::Command;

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
fn mcp_entry_point_is_reserved() -> Result<(), Box<dyn Error>> {
    let output = Command::new(binary()).arg("mcp").output()?;
    assert_eq!(output.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&output.stderr).contains("not implemented"));
    Ok(())
}
