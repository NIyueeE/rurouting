//! Shared agent-facing contract, run manifests and route-review planning.
//!
//! This module owns the deterministic `rurouting-agent/1` envelope shared by
//! every MCP tool: input identity, options digest, manifest construction,
//! artifact records and tool-specific reason codes. It also builds the
//! `review` body, including the route decision, `route_plan`, localized issues,
//! next actions, optional DRC summary and optional route-result assessment.
//!
//! All values are deterministic: FNV-1a 64 digests, canonical sorted JSON for
//! the options digest, stable orderings and no timestamps or randomness.

use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use serde_json::{Map, Value, json};

/// Agent envelope schema identifier.
pub const AGENT_SCHEMA_VERSION: &str = "rurouting-agent/1";
/// Run manifest schema identifier.
pub const MANIFEST_SCHEMA_VERSION: &str = "rurouting-manifest/1";
/// Board profile schema identifier.
pub const PROFILE_SCHEMA_VERSION: &str = "rurouting-profile/1";

/// FNV-1a 64 offset basis.
const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a 64 prime.
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
/// Domain separator hashed before each supplemental input file.
///
/// The bytes are `b"\0rurouting:supplement\0"`. The separator makes
/// `[primary, supplement]` hashing distinct from simply concatenating files.
const SUPPLEMENT_DOMAIN_SEPARATOR: &[u8] = b"\0rurouting:supplement\0";

/// Write-only path fields excluded from `options_digest`.
const WRITE_ONLY_PATH_KEYS: &[&str] = &[
    "output",
    "drc_output",
    "placement_report_output",
    "adjusted_dsn_output",
    "adjusted_pcb_output",
    "checkpoint_output",
    "checkpoint_drc_output",
    "ses_verification_output",
    "manifest_output",
    "profile_output",
];

/// Result metadata that is not a functional argument when a prior tool result
/// is supplied as `route_result` or `drc_result`.
const RESULT_NON_FUNCTIONAL_KEYS: &[&str] = &[
    "schema_version",
    "tool",
    "reason_codes",
    "input",
    "manifest",
    "wrote",
    "session",
    "ses_verification",
];

/// Risk tiers used by the review planner.
const LOW_RISK_TIME_BUDGET_MS: u64 = 120_000;
const MODERATE_RISK_TIME_BUDGET_MS: u64 = 300_000;
const HIGH_RISK_TIME_BUDGET_MS: u64 = 900_000;

// ---------------------------------------------------------------------------
// FNV-1a 64 helpers
// ---------------------------------------------------------------------------

fn update_hash_bytes(state: &mut u64, bytes: &[u8]) {
    for byte in bytes {
        *state ^= u64::from(*byte);
        *state = state.wrapping_mul(FNV_PRIME);
    }
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut state = FNV_OFFSET_BASIS;
    update_hash_bytes(&mut state, bytes);
    state
}

fn format_digest(digest: u64) -> String {
    format!("fnv1a64:{digest:016x}")
}

fn update_hash_file(state: &mut u64, path: &Path) -> Result<(), String> {
    let mut file =
        File::open(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let mut buffer = [0_u8; 8 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        update_hash_bytes(state, &buffer[..read]);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Input identity
// ---------------------------------------------------------------------------

fn path_has_extension(path: &str, extension: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case(extension))
}

fn primary_design_index(paths: &[&str]) -> Result<usize, String> {
    paths
        .iter()
        .position(|path| path_has_extension(path, "dsn"))
        .or_else(|| {
            paths
                .iter()
                .position(|path| path_has_extension(path, "json"))
        })
        .ok_or_else(|| "no .dsn or KiCad .json design input specified".to_string())
}

fn design_name_from_path(path: &str) -> String {
    Path::new(path)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| "design".to_string())
}

fn optional_string<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.as_str())),
        Some(_) => Err(format!("'{key}' must be a string")),
    }
}

/// Derives the input identity for a tool call.
///
/// `design` (one or more paths joined by `+`) is hashed from file content, or
/// `design_text` inline text is hashed. The primary file is the first `.dsn`
/// or `KiCad` `.json` path, matching the design loader; every other path is a
/// supplement hashed in order after [`SUPPLEMENT_DOMAIN_SEPARATOR`]. The
/// resulting `content_digest` is path independent.
///
/// # Errors
///
/// Returns an error when neither input form is supplied, a path value has the
/// wrong type, no supported `.dsn`/`.json` primary path exists, or a design
/// file cannot be read.
pub fn input_identity(args: &Value) -> Result<Value, String> {
    if let Some(design) = optional_string(args, "design")? {
        let parts: Vec<&str> = design
            .split('+')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect();
        if parts.is_empty() {
            return Err("'design' must contain at least one path".to_string());
        }
        let primary_index = primary_design_index(&parts)?;
        let supplements: Vec<String> = parts
            .iter()
            .enumerate()
            .filter(|(index, _)| *index != primary_index)
            .map(|(_, path)| (*path).to_string())
            .collect();
        let mut state = FNV_OFFSET_BASIS;
        update_hash_file(&mut state, Path::new(parts[primary_index]))?;
        for supplement in &supplements {
            update_hash_bytes(&mut state, SUPPLEMENT_DOMAIN_SEPARATOR);
            update_hash_file(&mut state, Path::new(supplement))?;
        }
        return Ok(json!({
            "kind": "file",
            "design": parts.join("+"),
            "supplements": supplements,
            "name": design_name_from_path(parts[primary_index]),
            "content_digest": format_digest(state),
            "digest_algorithm": "fnv1a64",
        }));
    }

    let Some(text) = optional_string(args, "design_text")? else {
        return Err("tool requires 'design' (file path) or 'design_text'".to_string());
    };
    if text.is_empty() {
        return Err("'design_text' must not be empty".to_string());
    }
    let name = match args.get("name") {
        Some(Value::String(value)) if !value.is_empty() => value.as_str(),
        None | Some(Value::Null | Value::String(_)) => "design",
        Some(_) => return Err("'name' must be a string".to_string()),
    };
    Ok(json!({
        "kind": "inline",
        "design": null,
        "supplements": [],
        "name": name,
        "content_digest": format_digest(fnv1a64(text.as_bytes())),
        "digest_algorithm": "fnv1a64",
    }))
}

// ---------------------------------------------------------------------------
// Options digest
// ---------------------------------------------------------------------------

fn option_key_excluded(key: &str) -> bool {
    matches!(key, "design" | "design_text" | "name") || WRITE_ONLY_PATH_KEYS.contains(&key)
}

fn canonicalize_value(value: &Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut entries: Vec<(&String, &Value)> = object.iter().collect();
            entries.sort_by(|left, right| left.0.cmp(right.0));
            let mut canonical = Map::new();
            for (key, child) in entries {
                canonical.insert(key.clone(), canonicalize_value(child));
            }
            Value::Object(canonical)
        }
        Value::Array(entries) => Value::Array(entries.iter().map(canonicalize_value).collect()),
        other => other.clone(),
    }
}

fn sanitize_option_map(value: &Value) -> Value {
    let Some(object) = value.as_object() else {
        return value.clone();
    };
    let mut cleaned = Map::new();
    for (key, child) in object {
        if WRITE_ONLY_PATH_KEYS.contains(&key.as_str()) {
            continue;
        }
        cleaned.insert(key.clone(), child.clone());
    }
    Value::Object(cleaned)
}

fn sanitize_result_for_digest(value: &Value) -> Value {
    let Some(object) = value.as_object() else {
        return value.clone();
    };
    let mut sanitized = Map::new();
    for (key, child) in object {
        if RESULT_NON_FUNCTIONAL_KEYS.contains(&key.as_str()) {
            continue;
        }
        if matches!(key.as_str(), "requested_options" | "effective_options") {
            sanitized.insert(key.clone(), sanitize_option_map(child));
        } else {
            sanitized.insert(key.clone(), child.clone());
        }
    }
    Value::Object(sanitized)
}

fn options_snapshot(args: &Value) -> Value {
    let Some(object) = args.as_object() else {
        return Value::Object(Map::new());
    };
    let mut snapshot = Map::new();
    for (key, value) in object {
        if option_key_excluded(key.as_str()) || value.is_null() {
            continue;
        }
        let sanitized = match key.as_str() {
            "route_result" | "drc_result" => sanitize_result_for_digest(value),
            _ => value.clone(),
        };
        snapshot.insert(key.clone(), sanitized);
    }
    canonicalize_value(&Value::Object(snapshot))
}

/// Computes the deterministic `options_digest` for a tool call.
///
/// The canonical JSON contains the functional arguments with sorted object
/// keys, excluding `design`, `design_text`, `name`, write-only output paths,
/// top-level nulls and non-functional metadata from nested `route_result` /
/// `drc_result` objects (their `input`, `manifest`, `wrote`, `session`, write
/// paths and option output paths).
#[must_use]
pub fn options_digest(args: &Value) -> String {
    let snapshot = options_snapshot(args);
    let text = serde_json::to_string(&snapshot).unwrap_or_default();
    format_digest(fnv1a64(text.as_bytes()))
}

// ---------------------------------------------------------------------------
// Manifest and metadata attachment
// ---------------------------------------------------------------------------

fn run_id_for(tool: &str, content_digest: &str, options_digest: &str) -> String {
    let material = format!(
        "{AGENT_SCHEMA_VERSION}\0{tool}\0{}\0{content_digest}\0{options_digest}",
        env!("CARGO_PKG_VERSION")
    );
    format!("rr-{:016x}", fnv1a64(material.as_bytes()))
}

fn build_manifest(
    tool: &str,
    input: &Value,
    options_digest: &str,
    reason_codes: &[String],
    artifacts: &[Value],
) -> Value {
    let content_digest = input
        .get("content_digest")
        .and_then(Value::as_str)
        .unwrap_or_default();
    json!({
        "schema_version": MANIFEST_SCHEMA_VERSION,
        "run_id": run_id_for(tool, content_digest, options_digest),
        "tool": tool,
        "engine": {
            "name": "rurouting",
            "version": env!("CARGO_PKG_VERSION"),
            "agent_schema": AGENT_SCHEMA_VERSION,
            "profile_schema": PROFILE_SCHEMA_VERSION,
        },
        "input": input,
        "options_digest": options_digest,
        "reason_codes": reason_codes,
        "artifacts": artifacts,
    })
}

fn push_unique(codes: &mut Vec<String>, code: &str) {
    if codes.iter().any(|existing| existing.as_str() == code) {
        return;
    }
    codes.push(code.to_string());
}

fn existing_reason_codes(result: &Value) -> Option<Vec<String>> {
    let entries = result.get("reason_codes")?.as_array()?;
    let mut codes = Vec::new();
    for entry in entries {
        if let Some(code) = entry.as_str() {
            push_unique(&mut codes, code);
        }
    }
    (!codes.is_empty()).then_some(codes)
}

fn review_fallback_reason_codes(result: &Value) -> Vec<String> {
    result.get("decision").and_then(Value::as_str).map_or_else(
        || vec!["review_completed".to_string()],
        |decision| vec![format!("review_{decision}")],
    )
}

fn layout_profile_reason_codes(result: &Value) -> Vec<String> {
    let Some(profile) = result.get("profile").filter(|value| value.is_object()) else {
        return vec!["layout_profile_ok".to_string()];
    };
    let ok = profile
        .pointer("/hard_gate/ok")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let mut codes = Vec::new();
    push_unique(
        &mut codes,
        if ok {
            "layout_profile_ok"
        } else {
            "layout_profile_blocked"
        },
    );
    append_profile_reason_codes(&mut codes, profile);
    codes
}

fn derived_reason_codes(tool: &str, result: &Value) -> Vec<String> {
    match tool {
        "route" => route_reason_codes(result),
        "drc" => drc_reason_codes(result),
        "inspect" => inspect_reason_codes(result),
        "layout_profile" => layout_profile_reason_codes(result),
        "review" => review_fallback_reason_codes(result),
        other => vec![format!("{other}_completed")],
    }
}

/// Attaches the shared `rurouting-agent/1` envelope to a tool result.
///
/// Inserts `schema_version`, `tool`, `reason_codes`, `input` and `manifest`.
/// Existing string `reason_codes` are preserved (deduplicated in order);
/// otherwise tool-specific codes are derived from the result. `artifacts`
/// must contain artifact records for supporting files already written by this
/// call; the manifest and any primary result file that embeds the manifest
/// are named in `wrote` instead of being listed as artifacts.
///
/// # Errors
///
/// Returns an error when the tool name is empty, the result is not a JSON
/// object, or the input identity cannot be resolved.
pub fn attach_agent_metadata(
    tool: &str,
    args: &Value,
    result: &mut Value,
    artifacts: &[Value],
) -> Result<(), String> {
    if tool.trim().is_empty() {
        return Err("tool name must not be empty".to_string());
    }
    if !result.is_object() {
        return Err("tool result must be a JSON object".to_string());
    }
    let input = input_identity(args)?;
    let options = options_digest(args);
    let reason_codes =
        existing_reason_codes(result).unwrap_or_else(|| derived_reason_codes(tool, result));
    let manifest = build_manifest(tool, &input, &options, &reason_codes, artifacts);
    let Some(object) = result.as_object_mut() else {
        return Err("tool result must be a JSON object".to_string());
    };
    object.insert("schema_version".to_string(), json!(AGENT_SCHEMA_VERSION));
    object.insert("tool".to_string(), json!(tool));
    object.insert("reason_codes".to_string(), json!(reason_codes));
    object.insert("input".to_string(), input);
    object.insert("manifest".to_string(), manifest);
    Ok(())
}

// ---------------------------------------------------------------------------
// Artifacts
// ---------------------------------------------------------------------------

/// Returns the `manifest_output` path when one is supplied.
#[must_use]
pub fn manifest_output_path(args: &Value) -> Option<String> {
    optional_path_arg(args, "manifest_output")
}

fn optional_path_arg(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|path| !path.trim().is_empty())
        .map(str::to_string)
}

fn write_pretty_json(path: &str, value: &Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|error| format!("serialize {path}: {error}"))?;
    fs::write(path, format!("{text}\n")).map_err(|error| format!("cannot write {path}: {error}"))
}

/// Builds an artifact record for an existing file.
///
/// The record contains `kind`, the file basename as `name`, the supplied
/// `path`, the byte length and the FNV-1a 64 digest of the file content.
///
/// # Errors
///
/// Returns an error when the path has no file name or the file cannot be read.
pub fn artifact_record(kind: &str, path: &str) -> Result<Value, String> {
    let name = Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| format!("artifact path has no file name: {path}"))?;
    let bytes = fs::read(path).map_err(|error| format!("cannot read artifact {path}: {error}"))?;
    Ok(json!({
        "kind": kind,
        "name": name,
        "path": path,
        "bytes": bytes.len(),
        "digest": format_digest(fnv1a64(&bytes)),
    }))
}

/// Writes the result's `manifest` object as pretty JSON and returns its
/// artifact record.
///
/// The returned record is for the manifest file itself. Because a manifest
/// cannot contain its own content digest, the manifest written to `path` does
/// not list itself in `manifest.artifacts`; callers record `path` in
/// `wrote.manifest`. The file ends with a newline.
///
/// # Errors
///
/// Returns an error when the result has no `manifest` object, the file cannot
/// be written or the resulting artifact record cannot be built.
pub fn write_manifest_file(path: &str, result: &Value) -> Result<Value, String> {
    let manifest = result
        .get("manifest")
        .filter(|value| value.is_object())
        .ok_or_else(|| "result has no 'manifest' object to write".to_string())?;
    write_pretty_json(path, manifest)?;
    artifact_record("manifest", path)
}

/// Writes a JSON value as pretty JSON (with a trailing newline) and returns
/// its artifact record.
///
/// # Errors
///
/// Returns an error when the value cannot be serialized, the file cannot be
/// written or the resulting artifact record cannot be built.
pub fn write_json_artifact(kind: &str, path: &str, value: &Value) -> Result<Value, String> {
    write_pretty_json(path, value)?;
    artifact_record(kind, path)
}

// ---------------------------------------------------------------------------
// Reason codes
// ---------------------------------------------------------------------------

fn as_count(value: Option<&Value>) -> Option<u64> {
    match value? {
        Value::Number(number) => number.as_u64(),
        Value::Array(entries) => u64::try_from(entries.len()).ok(),
        _ => None,
    }
}

fn via_dfm_checked(value: &Value) -> Option<bool> {
    value
        .pointer("/effective_options/via_dfm_checked")
        .and_then(Value::as_bool)
        .or_else(|| value.get("via_dfm_checked").and_then(Value::as_bool))
}

/// Reason codes for a `route` tool result.
///
/// A completed route with no unrouted connections and no blocking DRC
/// violations yields `["route_completed", "route_clean"]`. Partial, cancelled
/// and failed runs add `route_partial`, `route_cancelled` or `route_failed`;
/// residual problems add `route_unrouted_connections`,
/// `route_unreachable_connections`, `route_new_copper_drc`,
/// `route_fixed_input_drc` or `route_fixed_input_violations`.
#[must_use]
pub fn route_reason_codes(result: &Value) -> Vec<String> {
    let success = result.get("success").and_then(Value::as_bool);
    let status = result
        .get("status")
        .and_then(Value::as_str)
        .or(match success {
            Some(true) => Some("completed"),
            Some(false) => Some("failed"),
            None => None,
        });
    let status_code = match status {
        Some("completed") => "route_completed",
        Some("partial") => "route_partial",
        Some("cancelled") => "route_cancelled",
        Some("failed") => "route_failed",
        _ => "route_unknown_status",
    };
    let unrouted = as_count(result.pointer("/routing/unrouted"))
        .or_else(|| as_count(result.get("unrouted")))
        .unwrap_or(0);
    let violations = as_count(result.pointer("/drc/violations")).unwrap_or(0);
    let fixed_input = as_count(result.pointer("/drc/fixed_input_violations")).unwrap_or(0);
    let new_copper = as_count(result.pointer("/drc/new_copper_violations"));
    let fixed_clearance = as_count(result.pointer("/drc/fixed_input_clearance_violations"));
    let unreachable = as_count(result.pointer("/pin_escape/unreachable_connections"))
        .or_else(|| as_count(result.pointer("/routing/unreachable_connections")));
    let mut codes = vec![status_code.to_string()];
    if status == Some("completed") && success != Some(false) && unrouted == 0 && violations == 0 {
        push_unique(&mut codes, "route_clean");
    }
    if unrouted > 0 {
        push_unique(&mut codes, "route_unrouted_connections");
    }
    if unreachable.unwrap_or(0) > 0 {
        push_unique(&mut codes, "route_unreachable_connections");
    }
    match (new_copper, fixed_clearance) {
        (Some(new), Some(fixed)) => {
            if new > 0 {
                push_unique(&mut codes, "route_new_copper_drc");
            }
            if fixed > 0 {
                push_unique(&mut codes, "route_fixed_input_drc");
            }
        }
        _ if violations > 0 => {
            push_unique(&mut codes, "route_drc_violations");
        }
        _ => {}
    }
    if fixed_input > 0 {
        push_unique(&mut codes, "route_fixed_input_violations");
    }
    append_ses_verification_reason_codes(&mut codes, result);
    codes
}

/// Reason codes for a `drc` tool result.
///
/// Emits `drc_clean` or `drc_violations`, `drc_fixed_input_violations` when
/// fixed-input findings exist, and `drc_via_dfm_checked` or
/// `drc_via_dfm_unchecked` when `via_dfm_checked` is reported.
#[must_use]
pub fn drc_reason_codes(result: &Value) -> Vec<String> {
    let violations = as_count(result.get("violations")).unwrap_or(0);
    let fixed_input = as_count(result.get("fixed_input_violations")).unwrap_or(0);
    let new_copper = as_count(result.get("new_copper_violations")).unwrap_or(0);
    let fixed_clearance = as_count(result.get("fixed_input_clearance_violations")).unwrap_or(0);
    let mut codes = vec![if violations == 0 {
        "drc_clean".to_string()
    } else {
        "drc_violations".to_string()
    }];
    if fixed_input > 0 {
        push_unique(&mut codes, "drc_fixed_input_violations");
    }
    if new_copper > 0 {
        push_unique(&mut codes, "drc_new_copper_violations");
    }
    if fixed_clearance > 0 {
        push_unique(&mut codes, "drc_fixed_input_clearance_violations");
    }
    match via_dfm_checked(result) {
        Some(true) => push_unique(&mut codes, "drc_via_dfm_checked"),
        Some(false) => push_unique(&mut codes, "drc_via_dfm_unchecked"),
        None => {}
    }
    append_ses_verification_reason_codes(&mut codes, result);
    codes
}

fn append_ses_verification_reason_codes(codes: &mut Vec<String>, result: &Value) {
    let Some(verification) = result
        .get("ses_verification")
        .filter(|value| value.is_object())
    else {
        return;
    };
    let verified = verification
        .get("verified")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    push_unique(
        codes,
        if verified {
            "ses_verified"
        } else {
            "ses_verification_failed"
        },
    );
    let mismatches = verification
        .pointer("/counts/mismatches")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if mismatches > 0 {
        push_unique(codes, "ses_verification_mismatch");
    }
    if verification
        .pointer("/drc/agreement")
        .and_then(Value::as_bool)
        == Some(false)
    {
        push_unique(codes, "ses_verification_drc_mismatch");
    }
}

fn fixed_copper_converted(fixed_copper: Option<&Value>) -> u64 {
    let Some(object) = fixed_copper.and_then(Value::as_object) else {
        return 0;
    };
    [
        "converted_keepout_paths",
        "converted_wires",
        "converted_vias",
    ]
    .iter()
    .filter_map(|key| object.get(*key).and_then(Value::as_u64))
    .sum()
}

fn fixed_copper_has_issues(fixed_copper: Option<&Value>) -> bool {
    let Some(object) = fixed_copper.and_then(Value::as_object) else {
        return false;
    };
    ["unknown_keys", "unconverted_keys", "multiple_matches"]
        .iter()
        .any(|key| {
            object
                .get(*key)
                .and_then(Value::as_array)
                .is_some_and(|entries| !entries.is_empty())
        })
}

fn append_profile_reason_codes(codes: &mut Vec<String>, profile: &Value) {
    for pointer in ["/reason_codes", "/risk/reason_codes"] {
        if let Some(entries) = profile.pointer(pointer).and_then(Value::as_array) {
            for code in entries.iter().filter_map(Value::as_str) {
                push_unique(codes, code);
            }
        }
    }
}

/// Reason codes for an `inspect` tool result.
///
/// Emits `inspect_ok` or `inspect_input_errors`, optional
/// `inspect_input_warnings`, `inspect_locked_components`,
/// `inspect_fixed_copper_converted` and `inspect_fixed_copper_issues`, then
/// appends the nested `layout` profile reason codes when present.
#[must_use]
pub fn inspect_reason_codes(result: &Value) -> Vec<String> {
    let mut has_warning = false;
    let mut has_error = false;
    if let Some(diagnostics) = result.get("diagnostics").and_then(Value::as_array) {
        for diagnostic in diagnostics {
            match diagnostic.get("severity").and_then(Value::as_str) {
                Some("error") => has_error = true,
                Some("warning") => has_warning = true,
                _ => {}
            }
        }
    }
    let mut codes = Vec::new();
    push_unique(
        &mut codes,
        if has_error {
            "inspect_input_errors"
        } else {
            "inspect_ok"
        },
    );
    if has_warning {
        push_unique(&mut codes, "inspect_input_warnings");
    }
    if result
        .get("locked_components")
        .and_then(Value::as_array)
        .is_some_and(|entries| !entries.is_empty())
    {
        push_unique(&mut codes, "inspect_locked_components");
    }
    let fixed_copper = result.get("fixed_copper");
    if fixed_copper_converted(fixed_copper) > 0 {
        push_unique(&mut codes, "inspect_fixed_copper_converted");
    }
    if fixed_copper_has_issues(fixed_copper) {
        push_unique(&mut codes, "inspect_fixed_copper_issues");
    }
    if let Some(layout) = result.get("layout").filter(|value| value.is_object()) {
        append_profile_reason_codes(&mut codes, layout);
    }
    codes
}

// ---------------------------------------------------------------------------
// Review: request parsing, summaries and decision facts
// ---------------------------------------------------------------------------

struct ReviewRequest {
    time_budget_ms: Option<u64>,
    max_threads: Option<u64>,
    memory_budget_mb: Option<u64>,
}

impl ReviewRequest {
    fn from_args(args: &Value) -> Result<Self, String> {
        Ok(Self {
            time_budget_ms: parse_u64_arg(args, "time_budget_ms")?,
            max_threads: parse_u64_arg(args, "max_threads")?,
            memory_budget_mb: parse_u64_arg(args, "memory_budget_mb")?,
        })
    }
}

fn parse_u64_arg(args: &Value, key: &str) -> Result<Option<u64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("'{key}' must be a non-negative integer")),
    }
}

fn object_arg<'a>(args: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) if value.is_object() => Ok(Some(value)),
        Some(_) => Err(format!("'{key}' must be a JSON object")),
    }
}

fn parse_include_drc(args: &Value) -> Result<bool, String> {
    match args.get("include_drc") {
        None | Some(Value::Null) => Ok(true),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err("'include_drc' must be a boolean".to_string()),
    }
}

/// Normalized `drc_summary` facts.
struct DrcFacts {
    included: bool,
    source: &'static str,
    clean: bool,
    violations: u64,
    fixed_input_violations: u64,
    ignored_class_violations: u64,
    new_copper_violations: Option<u64>,
    fixed_input_clearance_violations: Option<u64>,
    same_footprint_violations: Option<u64>,
    placement_fixable_violations: Option<u64>,
    via_dfm_checked: Option<bool>,
}

impl DrcFacts {
    fn from_value(
        value: &Value,
        default_source: &'static str,
        force_source: bool,
    ) -> Result<Self, String> {
        let violations_count = as_count(value.get("violations"));
        let explicit_clean = value.get("clean").and_then(Value::as_bool);
        let violations = match (violations_count, explicit_clean) {
            (Some(count), _) => count,
            (None, Some(true)) => 0,
            (None, _) => {
                return Err("DRC summary must include a 'violations' count or array".to_string());
            }
        };
        let fixed_input_violations = as_count(value.get("fixed_input_violations")).unwrap_or(0);
        let ignored_class_violations = as_count(value.get("ignored_class_violations")).unwrap_or(0);
        let violation_entries = value.get("violations").and_then(Value::as_array);
        let new_copper_violations = as_count(value.get("new_copper_violations")).or_else(|| {
            violation_entries.and_then(|entries| count_bool_field(entries, "fixed_input", false))
        });
        let fixed_input_clearance_violations =
            as_count(value.get("fixed_input_clearance_violations")).or_else(|| {
                violation_entries.and_then(|entries| count_bool_field(entries, "fixed_input", true))
            });
        let same_footprint_violations =
            as_count(value.get("same_footprint_violations")).or_else(|| {
                violation_entries
                    .and_then(|entries| count_bool_field(entries, "same_footprint", true))
            });
        let placement_fixable_violations = as_count(value.get("placement_fixable_violations"))
            .or_else(|| {
                violation_entries
                    .and_then(|entries| count_bool_field(entries, "placement_fixable", true))
            });
        let included = value
            .get("included")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let source = if force_source {
            default_source
        } else {
            match value.get("source").and_then(Value::as_str) {
                Some("computed") => "computed",
                Some("provided") => "provided",
                _ => default_source,
            }
        };
        Ok(Self {
            included,
            source,
            clean: violations == 0,
            violations,
            fixed_input_violations,
            ignored_class_violations,
            new_copper_violations,
            fixed_input_clearance_violations,
            same_footprint_violations,
            placement_fixable_violations,
            via_dfm_checked: via_dfm_checked(value),
        })
    }

    fn to_json(&self) -> Value {
        let mut object = serde_json::Map::new();
        object.insert("included".to_string(), json!(self.included));
        object.insert("source".to_string(), json!(self.source));
        object.insert("clean".to_string(), json!(self.clean));
        object.insert("violations".to_string(), json!(self.violations));
        object.insert(
            "fixed_input_violations".to_string(),
            json!(self.fixed_input_violations),
        );
        object.insert(
            "ignored_class_violations".to_string(),
            json!(self.ignored_class_violations),
        );
        for (key, value) in [
            ("new_copper_violations", self.new_copper_violations),
            (
                "fixed_input_clearance_violations",
                self.fixed_input_clearance_violations,
            ),
            ("same_footprint_violations", self.same_footprint_violations),
            (
                "placement_fixable_violations",
                self.placement_fixable_violations,
            ),
        ] {
            if let Some(value) = value {
                object.insert(key.to_string(), json!(value));
            }
        }
        object.insert("via_dfm_checked".to_string(), json!(self.via_dfm_checked));
        Value::Object(object)
    }
}

fn count_bool_field(entries: &[Value], field: &str, expected: bool) -> Option<u64> {
    let mut known = false;
    let mut count = 0_u64;
    for entry in entries {
        if let Some(value) = entry.get(field).and_then(Value::as_bool) {
            known = true;
            if value == expected {
                count = count.saturating_add(1);
            }
        }
    }
    if entries.is_empty() {
        Some(0)
    } else if known {
        Some(count)
    } else {
        None
    }
}

fn drc_facts(args: &Value, computed: Option<&Value>) -> Result<Option<DrcFacts>, String> {
    if let Some(provided) = object_arg(args, "drc_result")? {
        let mut facts = DrcFacts::from_value(provided, "provided", true)?;
        if let Some(route) = args.get("route_result").and_then(Value::as_object) {
            if facts.via_dfm_checked.is_none() {
                facts.via_dfm_checked = args
                    .pointer("/route_result/effective_options/via_dfm_checked")
                    .and_then(Value::as_bool)
                    .or_else(|| {
                        route
                            .get("drc")
                            .and_then(|drc| drc.get("via_dfm_checked"))
                            .and_then(Value::as_bool)
                    });
            }
            if facts.ignored_class_violations == 0 {
                facts.ignored_class_violations = route
                    .get("drc")
                    .and_then(|drc| drc.get("ignored_class_violations"))
                    .and_then(|value| as_count(Some(value)))
                    .unwrap_or(0);
            }
        }
        return Ok(Some(facts));
    }
    if parse_include_drc(args)?
        && let Some(summary) = computed
    {
        if !summary.is_object() {
            return Err("computed DRC summary must be a JSON object".to_string());
        }
        return Ok(Some(DrcFacts::from_value(summary, "computed", false)?));
    }
    Ok(None)
}

/// Normalized `route_summary` facts.
struct RouteFacts {
    status: Option<String>,
    success: Option<bool>,
    connections: Option<u64>,
    routed: Option<u64>,
    unrouted: Option<u64>,
    drc_violations: Option<u64>,
    fixed_input_violations: Option<u64>,
    new_copper_violations: Option<u64>,
    fixed_input_clearance_violations: Option<u64>,
    new_copper_clean: Option<bool>,
    unreachable_connections: Option<u64>,
    stop_reason: Option<String>,
    assessment: &'static str,
}

fn route_assessment(
    status: Option<&str>,
    success: Option<bool>,
    unrouted: Option<u64>,
    violations: Option<u64>,
) -> &'static str {
    if status == Some("failed") {
        return "failed";
    }
    if violations.unwrap_or(0) > 0 {
        return "drc_failed";
    }
    let completed = status == Some("completed") || (status.is_none() && success == Some(true));
    if completed && success != Some(false) && unrouted.unwrap_or(0) == 0 {
        "clean"
    } else {
        "incomplete"
    }
}

impl RouteFacts {
    fn from_args(args: &Value) -> Result<Option<Self>, String> {
        let Some(result) = object_arg(args, "route_result")? else {
            return Ok(None);
        };
        let status = result
            .get("status")
            .and_then(Value::as_str)
            .map(str::to_string);
        let success = result.get("success").and_then(Value::as_bool);
        let connections = as_count(result.pointer("/routing/connections"))
            .or_else(|| as_count(result.get("connections")));
        let routed =
            as_count(result.pointer("/routing/routed")).or_else(|| as_count(result.get("routed")));
        let unrouted = as_count(result.pointer("/routing/unrouted"))
            .or_else(|| as_count(result.get("unrouted")));
        let drc_violations = as_count(result.pointer("/drc/violations"))
            .or_else(|| as_count(result.get("drc_violations")));
        let fixed_input_violations = as_count(result.pointer("/drc/fixed_input_violations"))
            .or_else(|| as_count(result.get("fixed_input_violations")));
        let new_copper_violations = as_count(result.pointer("/drc/new_copper_violations"))
            .or_else(|| as_count(result.get("new_copper_violations")));
        let fixed_input_clearance_violations =
            as_count(result.pointer("/drc/fixed_input_clearance_violations"))
                .or_else(|| as_count(result.get("fixed_input_clearance_violations")));
        let new_copper_clean = new_copper_violations.map(|count| count == 0);
        let unreachable_connections =
            as_count(result.pointer("/pin_escape/unreachable_connections"))
                .or_else(|| as_count(result.pointer("/routing/unreachable_connections")))
                .or_else(|| as_count(result.get("unreachable_connections")));
        let stop_reason = result
            .get("stop_reason")
            .and_then(Value::as_str)
            .map(str::to_string);
        let assessment = route_assessment(status.as_deref(), success, unrouted, drc_violations);
        Ok(Some(Self {
            status,
            success,
            connections,
            routed,
            unrouted,
            drc_violations,
            fixed_input_violations,
            new_copper_violations,
            fixed_input_clearance_violations,
            new_copper_clean,
            unreachable_connections,
            stop_reason,
            assessment,
        }))
    }

    fn to_json(&self) -> Value {
        let mut object = serde_json::Map::new();
        object.insert("status".to_string(), json!(self.status.as_deref()));
        object.insert("success".to_string(), json!(self.success));
        object.insert("connections".to_string(), json!(self.connections));
        object.insert("routed".to_string(), json!(self.routed));
        object.insert("unrouted".to_string(), json!(self.unrouted));
        object.insert("drc_violations".to_string(), json!(self.drc_violations));
        object.insert(
            "fixed_input_violations".to_string(),
            json!(self.fixed_input_violations),
        );
        for (key, value) in [
            ("new_copper_violations", self.new_copper_violations),
            (
                "fixed_input_clearance_violations",
                self.fixed_input_clearance_violations,
            ),
            ("unreachable_connections", self.unreachable_connections),
        ] {
            if let Some(value) = value {
                object.insert(key.to_string(), json!(value));
            }
        }
        if let Some(value) = self.new_copper_clean {
            object.insert("new_copper_clean".to_string(), json!(value));
        }
        object.insert(
            "stop_reason".to_string(),
            json!(self.stop_reason.as_deref()),
        );
        object.insert("assessment".to_string(), json!(self.assessment));
        Value::Object(object)
    }
}

// ---------------------------------------------------------------------------
// Review: risk tier and hard gate classification
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum RiskTier {
    Low,
    Moderate,
    High,
}

impl RiskTier {
    fn from_profile(profile: &Value) -> Self {
        match profile.pointer("/risk/tier").and_then(Value::as_str) {
            Some("low") => Self::Low,
            Some("moderate") => Self::Moderate,
            Some("high") => Self::High,
            _ => Self::infer_from_dimensions(profile),
        }
    }

    fn infer_from_dimensions(profile: &Value) -> Self {
        let mut level = 0_u8;
        for dimension in [
            "hard_gate",
            "fine_pitch_escape",
            "local_density",
            "airwire_crossings",
            "board_scale",
        ] {
            let pointer = format!("/risk/dimensions/{dimension}");
            match profile.pointer(&pointer).and_then(Value::as_str) {
                Some("high" | "blocked") => level = 2,
                Some("moderate") => level = level.max(1),
                _ => {}
            }
        }
        match level {
            2 => Self::High,
            1 => Self::Moderate,
            _ => Self::Low,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Moderate => "moderate",
            Self::High => "high",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Moderate => "Moderate",
            Self::High => "High",
        }
    }

    fn recommended_time_budget_ms(self) -> u64 {
        match self {
            Self::Low => LOW_RISK_TIME_BUDGET_MS,
            Self::Moderate => MODERATE_RISK_TIME_BUDGET_MS,
            Self::High => HIGH_RISK_TIME_BUDGET_MS,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HardGateClass {
    InspectInput,
    FixLayout,
}

struct HardGateReason {
    code: String,
    severity: String,
    message: String,
}

struct HardGateFailure {
    decision: &'static str,
    reasons: Vec<HardGateReason>,
}

fn normalize_severity(value: Option<&str>) -> &'static str {
    match value {
        Some("error") => "error",
        Some("info") => "info",
        _ => "warning",
    }
}

fn collect_hard_gate_reasons(gate: &Value) -> Vec<HardGateReason> {
    let Some(entries) = gate.get("reasons").and_then(Value::as_array) else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|entry| {
            let object = entry.as_object()?;
            let code = object.get("code").and_then(Value::as_str)?.to_string();
            let severity =
                normalize_severity(object.get("severity").and_then(Value::as_str)).to_string();
            let message = object
                .get("message")
                .and_then(Value::as_str)
                .filter(|message| !message.trim().is_empty())
                .unwrap_or("Hard-gate check failed.")
                .to_string();
            Some(HardGateReason {
                code,
                severity,
                message,
            })
        })
        .collect()
}

fn classify_hard_gate_reason(reason: &HardGateReason) -> HardGateClass {
    const INSPECT_NEEDLES: &[&str] = &[
        "integrity",
        "net_pin",
        "netlist",
        "pin_integrity",
        "pad_layer",
        "pad layer",
        "layer assignment",
        "layer mismatch",
        "parse",
        "unsupported",
        "invalid",
        "duplicate",
        "drill",
        "dfm",
        "coverage",
        "missing drill",
        "unknown drill",
        "via_drill",
        "via drill",
    ];
    const FIX_NEEDLES: &[&str] = &[
        "outline",
        "board edge",
        "board_edge",
        "edge_clearance",
        "edge clearance",
        "placement",
        "footprint",
        "fixed_input_drc",
        "fixed-input drc",
        "fixed input drc",
        "fixed_input",
        "fixed-input",
        "fixed input",
        "clearance",
        "via_in_pad",
        "via-touching",
        "via_touching",
        "hole_to_hole",
        "hole clearance",
        "hole_clearance",
        "physical",
        "overlap",
        "keepout",
        "copper",
        "pad",
        "layout",
    ];
    let text = format!("{} {}", reason.code, reason.message).to_ascii_lowercase();
    if INSPECT_NEEDLES.iter().any(|needle| text.contains(needle)) {
        return HardGateClass::InspectInput;
    }
    if FIX_NEEDLES.iter().any(|needle| text.contains(needle)) {
        return HardGateClass::FixLayout;
    }
    HardGateClass::InspectInput
}

fn hard_gate_failure(profile: &Value) -> Option<HardGateFailure> {
    let gate = profile.get("hard_gate")?;
    let ok = gate.get("ok").and_then(Value::as_bool);
    let dimensions_blocked = profile
        .pointer("/risk/dimensions/hard_gate")
        .and_then(Value::as_str)
        == Some("blocked");
    let reasons = collect_hard_gate_reasons(gate);
    let failed = match ok {
        Some(value) => !value,
        None => dimensions_blocked || reasons.iter().any(|reason| reason.severity == "error"),
    };
    if !failed {
        return None;
    }
    // Only error-severity reasons block the hard gate; warnings (for example
    // incomplete via-drill DFM coverage) stay reported but must not override
    // the classification of a blocking fixed-input DRC or outline failure.
    let has_blocking_reason = reasons.iter().any(|reason| reason.severity == "error");
    let has_inspect_reason = reasons
        .iter()
        .filter(|reason| reason.severity == "error")
        .any(|reason| classify_hard_gate_reason(reason) == HardGateClass::InspectInput);
    let decision = if !has_blocking_reason || has_inspect_reason {
        "inspect_input"
    } else {
        "fix_layout"
    };
    Some(HardGateFailure { decision, reasons })
}

fn hard_gate_action(code: &str, message: &str) -> String {
    let text = format!("{code} {message}").to_ascii_lowercase();
    if text.contains("outline") {
        "Define a closed board outline that encloses every pad, then re-run review.".to_string()
    } else if text.contains("net")
        || text.contains("pin")
        || text.contains("integrity")
        || text.contains("netlist")
        || text.contains("layer")
    {
        "Inspect and fix the input netlist, pin and layer assignments, then re-run review."
            .to_string()
    } else if text.contains("dfm") || text.contains("drill") {
        "Supply via drill data (via_drills_um, default_via_drill_um or KiCad net classes), then re-run review."
            .to_string()
    } else if text.contains("drc")
        || text.contains("clearance")
        || text.contains("copper")
        || text.contains("physical")
        || text.contains("pad")
        || text.contains("via")
        || text.contains("hole")
    {
        "Fix the existing-copper clearance or DFM violations in the layout, then re-run review."
            .to_string()
    } else {
        "Resolve the hard-gate problem before routing, then re-run review.".to_string()
    }
}

fn dimension_is_at_least_moderate(profile: &Value, dimension: &str) -> bool {
    let pointer = format!("/risk/dimensions/{dimension}");
    matches!(
        profile.pointer(&pointer).and_then(Value::as_str),
        Some("moderate" | "high")
    )
}

fn profile_mentions(profile: &Value, needle: &str) -> bool {
    for pointer in ["/reason_codes", "/risk/reason_codes"] {
        if let Some(entries) = profile.pointer(pointer).and_then(Value::as_array)
            && entries
                .iter()
                .filter_map(Value::as_str)
                .any(|code| code.to_ascii_lowercase().contains(needle))
        {
            return true;
        }
    }
    profile
        .pointer("/risk/issues")
        .and_then(Value::as_array)
        .is_some_and(|issues| {
            issues.iter().any(|issue| {
                issue
                    .get("code")
                    .and_then(Value::as_str)
                    .is_some_and(|code| code.to_ascii_lowercase().contains(needle))
            })
        })
}

fn has_fine_pitch_escape_risk(profile: &Value) -> bool {
    dimension_is_at_least_moderate(profile, "fine_pitch_escape")
        || matches!(
            profile.pointer("/escape/risk").and_then(Value::as_str),
            Some("moderate" | "high")
        )
        || profile_mentions(profile, "fine_pitch")
        || profile_mentions(profile, "escape")
}

fn has_local_density_risk(profile: &Value) -> bool {
    dimension_is_at_least_moderate(profile, "local_density") || profile_mentions(profile, "density")
}

// ---------------------------------------------------------------------------
// Review: plan building
// ---------------------------------------------------------------------------

struct ReviewPlan {
    decision: &'static str,
    summary: String,
    route_plan: Value,
    issues: Vec<Value>,
    next_actions: Vec<Value>,
    reason_codes: Vec<String>,
}

struct ReviewAnalysis<'a> {
    profile: &'a Value,
    drc: Option<&'a DrcFacts>,
    route: Option<&'a RouteFacts>,
    request: &'a ReviewRequest,
    hard_gate: Option<HardGateFailure>,
    tier: RiskTier,
    fine_pitch: bool,
    local_density: bool,
    recommended_budget: u64,
    budget_below: bool,
    decision: &'static str,
    recommended_options: Value,
}

fn push_code_message(entries: &mut Vec<Value>, codes: &mut Vec<String>, code: &str, message: &str) {
    if codes.iter().any(|existing| existing.as_str() == code) {
        return;
    }
    codes.push(code.to_string());
    entries.push(json!({"code": code, "message": message}));
}

fn normalize_location(value: Option<&Value>) -> Option<Value> {
    let object = value?.as_object()?;
    let x = object.get("x")?.as_f64()?;
    let y = object.get("y")?.as_f64()?;
    Some(json!({"x": x, "y": y}))
}

fn issue_json(
    code: &str,
    severity: &str,
    component: Option<&str>,
    net: Option<&str>,
    location_mm: Option<&Value>,
    message: &str,
    action: &str,
) -> Value {
    json!({
        "code": code,
        "severity": severity,
        "component": component,
        "net": net,
        "location_mm": location_mm,
        "message": message,
        "action": action,
    })
}

fn normalize_profile_issue(issue: &Value) -> Option<Value> {
    let object = issue.as_object()?;
    let code = object
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or("risk_issue");
    let severity = normalize_severity(object.get("severity").and_then(Value::as_str));
    let message = object
        .get("message")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .unwrap_or("Profile risk issue.");
    let action = object
        .get("action")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .unwrap_or("Review the layout risk and re-run review after changing the design.");
    let component = object.get("component").and_then(Value::as_str);
    let net = object.get("net").and_then(Value::as_str);
    let location = normalize_location(object.get("location_mm"));
    Some(issue_json(
        code,
        severity,
        component,
        net,
        location.as_ref(),
        message,
        action,
    ))
}

fn hard_gate_covers_drc(failure: &HardGateFailure) -> bool {
    failure.reasons.iter().any(|reason| {
        let text = format!("{} {}", reason.code, reason.message).to_ascii_lowercase();
        text.contains("drc")
            || text.contains("fixed input")
            || text.contains("fixed_input")
            || text.contains("fixed-input")
    })
}

fn insert_input_route_options(options: &mut Map<String, Value>, args: &Value) {
    if let Some(classes) = args.get("ignore_net_classes").and_then(Value::as_array)
        && !classes.is_empty()
    {
        options.insert(
            "ignore_net_classes".to_string(),
            Value::Array(classes.clone()),
        );
    }
    if let Some(map) = args.get("fixed_copper_nets").and_then(Value::as_object)
        && !map.is_empty()
    {
        options.insert("fixed_copper_nets".to_string(), Value::Object(map.clone()));
    }
    if let Some(path) = args.get("fixed_copper_map").and_then(Value::as_str)
        && !path.trim().is_empty()
    {
        options.insert(
            "fixed_copper_map".to_string(),
            Value::String(path.to_string()),
        );
    }
    for key in [
        "routing_intent",
        "via_drills_um",
        "default_via_drill_um",
        "via_dfm_fixed_copper",
        "via_in_pad",
        "via_touching_pad",
        "hole_to_hole_clearance_um",
        "hole_clearance_um",
        "pad_escape_width_um",
    ] {
        if let Some(value) = args.get(key)
            && !value.is_null()
        {
            options.insert(key.to_string(), value.clone());
        }
    }
}

fn route_recommended_options(
    args: &Value,
    tuned: bool,
    recommended_budget: u64,
    request: &ReviewRequest,
) -> Value {
    let mut options = Map::new();
    options.insert("time_budget_ms".to_string(), json!(recommended_budget));
    options.insert(
        "max_threads".to_string(),
        json!(request.max_threads.unwrap_or(0)),
    );
    let (max_passes, max_ripups, keep_best_pass, fanout_enabled) = if tuned {
        (12, 300, true, true)
    } else {
        (10, 200, false, false)
    };
    options.insert("max_passes".to_string(), json!(max_passes));
    options.insert("max_ripups".to_string(), json!(max_ripups));
    options.insert("keep_best_pass".to_string(), json!(keep_best_pass));
    options.insert("negotiation_rounds".to_string(), json!(4));
    options.insert("stagnation_round_limit".to_string(), json!(2));
    options.insert("max_grid_refinements".to_string(), json!(2));
    options.insert("fanout_enabled".to_string(), json!(fanout_enabled));
    options.insert("fanout_min_pins".to_string(), json!(12));
    options.insert("optimizer_enabled".to_string(), json!(true));
    options.insert("optimizer_passes".to_string(), json!(2));
    options.insert("angle_restriction".to_string(), json!("45_degree"));
    options.insert("via_in_pad".to_string(), json!(false));
    options.insert("via_touching_pad".to_string(), json!(false));
    options.insert("hole_to_hole_clearance_um".to_string(), json!(250));
    options.insert("hole_clearance_um".to_string(), json!(250));
    if let Some(memory_budget_mb) = request.memory_budget_mb {
        options.insert("memory_budget_mb".to_string(), json!(memory_budget_mb));
    }
    insert_input_route_options(&mut options, args);
    Value::Object(options)
}

impl ReviewAnalysis<'_> {
    fn is_route(&self) -> bool {
        matches!(self.decision, "route_now" | "route_with_tuning")
    }

    fn budget(&self) -> Value {
        json!({
            "recommended_time_budget_ms": self.recommended_budget,
            "requested_time_budget_ms": self.request.time_budget_ms,
            "max_threads": self.request.max_threads.unwrap_or(0),
            "memory_budget_mb": self.request.memory_budget_mb,
        })
    }

    fn stages(&self) -> Vec<&'static str> {
        match self.decision {
            "route_with_tuning" => vec![
                "inspect",
                "drc",
                "route",
                "automatic_pad_escape_neckdown",
                "drc",
                "review",
            ],
            "route_now" => vec!["inspect", "drc", "route", "drc", "review"],
            "fix_layout" => vec!["inspect", "fix_layout", "drc", "review"],
            _ => vec!["inspect", "fix_input", "review"],
        }
    }

    fn first_hard_gate_message(&self) -> Option<String> {
        let failure = self.hard_gate.as_ref()?;
        // Lead with the blocking (error) reason so the summary matches the
        // classification instead of surfacing an advisory warning.
        let reason = failure
            .reasons
            .iter()
            .find(|reason| reason.severity == "error")
            .or_else(|| failure.reasons.first())?;
        let trimmed = reason.message.trim().trim_end_matches('.').trim();
        let message = if trimmed.is_empty() {
            Some(reason.code.clone())
        } else {
            Some(trimmed.to_string())
        };
        message.map(|text| self.route_aware_message(&text))
    }

    fn route_aware_message(&self, message: &str) -> String {
        if self.route.is_some() {
            // The hard gate is computed on the input board; when a route
            // result is supplied, do not imply that no copper was routed.
            message.replace(" with empty routed copper", "")
        } else {
            message.to_string()
        }
    }

    fn tuned_summary(&self) -> String {
        let tier = self.tier.label();
        if self.fine_pitch {
            format!(
                "{tier} fine-pitch/escape risk; route with fanout, refinement and repair budget."
            )
        } else if self.local_density {
            format!(
                "{tier} local-density risk; route with grid refinement, negotiation and repair budget."
            )
        } else if self.tier == RiskTier::Low {
            "Static layout risk is low, but the recommended run needs tuning and budget; route with the recommended options.".to_string()
        } else {
            format!(
                "{tier} static routing risk; route with tuned negotiation, refinement and repair budget."
            )
        }
    }

    fn summary(&self) -> String {
        let mut summary = match self.decision {
            "inspect_input" => {
                let reason = self
                    .first_hard_gate_message()
                    .unwrap_or_else(|| "input or netlist integrity problem".to_string());
                format!(
                    "Input or netlist integrity problem: {reason}; inspect and fix the input before routing."
                )
            }
            "fix_layout" => {
                let reason = self
                    .first_hard_gate_message()
                    .or_else(|| {
                        self.drc.map(|drc| {
                            format!(
                                "fixed-input DRC reports {} blocking violation(s)",
                                drc.violations
                            )
                        })
                    })
                    .unwrap_or_else(|| "board outline or fixed-input physical problem".to_string());
                format!(
                    "Hard-gate layout problem: {reason}; fix the board outline or fixed-input physical problem before routing."
                )
            }
            "route_now" => "Low static layout risk; route with safe defaults.".to_string(),
            _ => self.tuned_summary(),
        };
        if self.budget_below
            && self.decision == "route_with_tuning"
            && let Some(requested) = self.request.time_budget_ms
        {
            let _ = write!(
                summary,
                " Requested time budget {requested} ms is below the recommended {} ms.",
                self.recommended_budget
            );
        }
        if self.decision == "route_with_tuning"
            && let Some(route) = self.route
        {
            match route.assessment {
                "incomplete" => summary.push_str(
                    " The supplied route result left connections unrouted; re-run with the recommended options and budget.",
                ),
                "drc_failed" => {
                    if route.new_copper_clean == Some(true) {
                        summary.push_str(
                            " The supplied route result leaves fixed-input DRC findings but introduces no new copper violations; fix or explicitly accept the fixed input before rerouting.",
                        );
                    } else {
                        summary.push_str(
                            " The supplied route result has DRC violations; re-run with repair emphasis and the recommended options.",
                        );
                    }
                }
                "failed" => summary.push_str(
                    " The supplied route result failed; re-run with the recommended options and budget.",
                ),
                _ => {}
            }
        }
        summary
    }

    fn rationale(&self) -> Vec<Value> {
        let mut entries = Vec::new();
        let mut codes = Vec::new();
        self.push_hard_gate_rationale(&mut entries, &mut codes);
        self.push_drc_rationale(&mut entries, &mut codes);
        self.push_risk_issue_rationale(&mut entries, &mut codes);
        self.push_tuning_rationale(&mut entries, &mut codes);
        if self.decision == "route_now" && entries.is_empty() {
            push_code_message(
                &mut entries,
                &mut codes,
                "risk_low",
                "The static layout profile reports low routing risk; safe default options are sufficient.",
            );
        }
        entries
    }

    fn push_hard_gate_rationale(&self, entries: &mut Vec<Value>, codes: &mut Vec<String>) {
        let Some(failure) = &self.hard_gate else {
            return;
        };
        for reason in &failure.reasons {
            push_code_message(entries, codes, &reason.code, &reason.message);
        }
        if failure.reasons.is_empty() {
            push_code_message(
                entries,
                codes,
                "hard_gate_failed",
                "The BoardProfile hard gate reported a failure without a specific reason.",
            );
        }
    }

    fn push_drc_rationale(&self, entries: &mut Vec<Value>, codes: &mut Vec<String>) {
        let Some(drc) = self.drc else {
            return;
        };
        if drc.violations > 0 {
            push_code_message(
                entries,
                codes,
                "fixed_input_drc_violations",
                &format!(
                    "Fixed-input DRC reported {} blocking violation(s) (source: {}).",
                    drc.violations, drc.source
                ),
            );
        }
        if drc.via_dfm_checked == Some(false) {
            push_code_message(
                entries,
                codes,
                "via_dfm_unchecked",
                "Via DFM coverage is incomplete because via drill data is missing for at least one via.",
            );
        }
    }

    fn push_risk_issue_rationale(&self, entries: &mut Vec<Value>, codes: &mut Vec<String>) {
        let Some(issues) = self
            .profile
            .pointer("/risk/issues")
            .and_then(Value::as_array)
        else {
            return;
        };
        for issue in issues {
            let code = issue
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("risk_issue");
            let action = issue
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let message = if action.is_empty() {
                issue
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("Profile risk issue.")
                    .trim()
            } else {
                action
            };
            push_code_message(entries, codes, code, message);
        }
    }

    fn push_tuning_rationale(&self, entries: &mut Vec<Value>, codes: &mut Vec<String>) {
        if self.decision != "route_with_tuning" {
            return;
        }
        if self.fine_pitch {
            push_code_message(
                entries,
                codes,
                "fine_pitch_escape_risk",
                "Fine-pitch pad-exit congestion dominates the profile; budget fanout, automatic pad-escape neckdown, grid refinement and repair before extra passes.",
            );
        } else if self.local_density {
            push_code_message(
                entries,
                codes,
                "local_density_risk",
                "Local pin density is elevated; keep automatic grid refinement and negotiated repair enabled.",
            );
        } else if self.tier != RiskTier::Low {
            push_code_message(
                entries,
                codes,
                "risk_elevated",
                "The static layout profile reports elevated routing risk; use tuned negotiation, refinement and repair options.",
            );
        }
        if self.budget_below
            && let Some(requested) = self.request.time_budget_ms
        {
            push_code_message(
                entries,
                codes,
                "budget_below_recommendation",
                &format!(
                    "Requested time budget {requested} ms is below the recommended {} ms for {} risk.",
                    self.recommended_budget,
                    self.tier.as_str()
                ),
            );
        }
        if let Some(route) = self.route {
            match route.assessment {
                "incomplete" => push_code_message(
                    entries,
                    codes,
                    "route_result_incomplete",
                    "The supplied route result left connections unrouted; the recommended options and budget target a completed reroute.",
                ),
                "drc_failed" => {
                    if route.new_copper_clean == Some(true) {
                        push_code_message(
                            entries,
                            codes,
                            "route_result_fixed_input_drc",
                            "The supplied route result introduces no new copper violations; the remaining DRC findings are fixed-input geometry.",
                        );
                    } else {
                        push_code_message(
                            entries,
                            codes,
                            "route_result_drc_failed",
                            "The supplied route result has DRC violations; repair emphasis and a tuned rerun are recommended.",
                        );
                    }
                }
                "failed" => push_code_message(
                    entries,
                    codes,
                    "route_result_failed",
                    "The supplied route result failed; re-run with the recommended options and budget.",
                ),
                _ => {}
            }
        }
    }

    fn avoid(&self) -> Vec<Value> {
        let mut entries = Vec::new();
        let mut codes = Vec::new();
        if let Some(failure) = &self.hard_gate {
            if failure.decision == "inspect_input" {
                push_code_message(
                    &mut entries,
                    &mut codes,
                    "route_before_input_fix",
                    "Do not run route before resolving the input/netlist integrity problem.",
                );
            } else {
                push_code_message(
                    &mut entries,
                    &mut codes,
                    "route_before_layout_fix",
                    "Do not run route before fixing the board outline or fixed-input physical problem.",
                );
            }
        } else if self.decision == "fix_layout" {
            push_code_message(
                &mut entries,
                &mut codes,
                "route_with_blocking_drc",
                "Do not route while fixed-input DRC reports blocking violations; fix the existing copper first.",
            );
        }
        if self.decision == "route_with_tuning" {
            if self.fine_pitch {
                push_code_message(
                    &mut entries,
                    &mut codes,
                    "route_passes_before_escape",
                    "Do not spend budget on extra passes before fanout/escape and repair; the profile points at pad-exit congestion.",
                );
            } else if self.local_density {
                push_code_message(
                    &mut entries,
                    &mut codes,
                    "coarse_grid_only",
                    "Do not disable automatic grid refinement or rely on coarse-grid passes alone; the profile points at local pin density.",
                );
            } else {
                push_code_message(
                    &mut entries,
                    &mut codes,
                    "budget_without_repair",
                    "Do not spend the budget on extra passes without negotiation, grid refinement and repair enabled.",
                );
            }
            if self.budget_below {
                push_code_message(
                    &mut entries,
                    &mut codes,
                    "insufficient_budget",
                    "Do not run with the requested time budget; it is below the recommendation for the detected risk.",
                );
            }
            if let Some(route) = self.route
                && route.assessment != "clean"
            {
                push_code_message(
                    &mut entries,
                    &mut codes,
                    "repeat_default_route",
                    "Do not repeat the previous default route unchanged; use the recommended options and budget.",
                );
            }
        }
        if self.decision == "route_now" {
            push_code_message(
                &mut entries,
                &mut codes,
                "unnecessary_tuning",
                "Do not add fanout or extra route passes for a low-risk board; safe defaults are sufficient.",
            );
        }
        entries
    }

    fn issues(&self) -> Vec<Value> {
        let mut issues = Vec::new();
        let mut codes = Vec::new();
        if let Some(entries) = self
            .profile
            .pointer("/risk/issues")
            .and_then(Value::as_array)
        {
            for entry in entries {
                if let Some(mut issue) = normalize_profile_issue(entry) {
                    if let Some(message) = issue.get("message").and_then(Value::as_str) {
                        let cleaned = self.route_aware_message(message);
                        if cleaned != message {
                            issue["message"] = json!(cleaned);
                        }
                    }
                    if let Some(code) = issue.get("code").and_then(Value::as_str) {
                        push_unique(&mut codes, code);
                    }
                    issues.push(issue);
                }
            }
        }
        if let Some(failure) = &self.hard_gate {
            for reason in &failure.reasons {
                if codes.iter().any(|code| code.as_str() == reason.code) {
                    continue;
                }
                let action = hard_gate_action(&reason.code, &reason.message);
                let message = self.route_aware_message(&reason.message);
                issues.push(issue_json(
                    &reason.code,
                    &reason.severity,
                    None,
                    None,
                    None,
                    &message,
                    &action,
                ));
                push_unique(&mut codes, &reason.code);
            }
        }
        if let Some(drc) = self.drc {
            let covered_by_gate = self.hard_gate.as_ref().is_some_and(hard_gate_covers_drc);
            if drc.violations > 0
                && !covered_by_gate
                && !codes
                    .iter()
                    .any(|code| code.as_str() == "fixed_input_drc_violations")
            {
                let message = if drc.new_copper_violations == Some(0) {
                    format!(
                        "Fixed-input DRC reports {} blocking violation(s) and no new copper violations (source: {}).",
                        drc.violations, drc.source
                    )
                } else {
                    format!(
                        "Fixed-input DRC reports {} blocking violation(s) (source: {}).",
                        drc.violations, drc.source
                    )
                };
                issues.push(issue_json(
                    "fixed_input_drc_violations",
                    "error",
                    None,
                    None,
                    None,
                    &message,
                    "Fix the existing-copper clearance or DFM violations before routing.",
                ));
                push_unique(&mut codes, "fixed_input_drc_violations");
            }
            if drc.via_dfm_checked == Some(false)
                && !codes
                    .iter()
                    .any(|code| code.as_str() == "via_dfm_not_checked")
            {
                issues.push(issue_json(
                    "via_dfm_not_checked",
                    "warning",
                    None,
                    None,
                    None,
                    "Via DFM coverage is incomplete because via drill data is missing for at least one via.",
                    "Supply via drill data (via_drills_um, default_via_drill_um or KiCad net classes) before relying on via DFM results.",
                ));
                push_unique(&mut codes, "via_dfm_not_checked");
            }
        }
        issues
    }

    fn next_actions(&self) -> Vec<Value> {
        match self.decision {
            "route_now" => vec![json!({
                "code": "route_now",
                "tool": "route",
                "message": "Run route with the recommended options and reuse the same design input.",
                "reuse_input": true,
                "arguments": self.recommended_options.clone(),
            })],
            "route_with_tuning" => vec![json!({
                "code": "route_with_tuning",
                "tool": "route",
                "message": "Run route with the recommended options and reuse the same design input.",
                "reuse_input": true,
                "arguments": self.recommended_options.clone(),
            })],
            "inspect_input" => vec![json!({
                "code": "inspect_input",
                "tool": "inspect",
                "message": "Inspect the input netlist, pin and layer integrity, fix the reported problem, then re-run review.",
                "reuse_input": true,
                "arguments": {},
            })],
            _ => vec![json!({
                "code": "fix_layout",
                "tool": "drc",
                "message": "Fix the board outline or fixed-input physical problem, then run drc to confirm the fixed input is clean before routing.",
                "reuse_input": true,
                "arguments": {},
            })],
        }
    }

    fn reason_codes(&self) -> Vec<String> {
        let mut codes = Vec::new();
        push_unique(&mut codes, &format!("review_{}", self.decision));
        if let Some(failure) = &self.hard_gate {
            for reason in &failure.reasons {
                push_unique(&mut codes, &reason.code);
            }
        }
        for pointer in ["/risk/reason_codes", "/reason_codes"] {
            if let Some(entries) = self.profile.pointer(pointer).and_then(Value::as_array) {
                for code in entries.iter().filter_map(Value::as_str) {
                    if code != "profile_ok" {
                        push_unique(&mut codes, code);
                    }
                }
            }
        }
        if let Some(drc) = self.drc {
            if drc.violations > 0 {
                push_unique(&mut codes, "drc_violations");
            }
            if drc.fixed_input_violations > 0 {
                push_unique(&mut codes, "drc_fixed_input_violations");
            }
            if drc.new_copper_violations.unwrap_or(0) > 0 {
                push_unique(&mut codes, "drc_new_copper_violations");
            }
            if drc.fixed_input_clearance_violations.unwrap_or(0) > 0 {
                push_unique(&mut codes, "drc_fixed_input_clearance_violations");
            }
            if drc.via_dfm_checked == Some(false) {
                push_unique(&mut codes, "via_dfm_unchecked");
            }
        }
        if self.budget_below && self.decision == "route_with_tuning" {
            push_unique(&mut codes, "budget_below_recommendation");
        }
        if let Some(route) = self.route
            && route.assessment != "clean"
        {
            if route.assessment == "drc_failed" && route.new_copper_clean == Some(true) {
                push_unique(&mut codes, "route_result_fixed_input_drc");
            } else {
                push_unique(&mut codes, &format!("route_result_{}", route.assessment));
            }
        }
        codes
    }

    fn route_plan(&self) -> Value {
        json!({
            "route": self.is_route(),
            "recommended_options": self.recommended_options.clone(),
            "budget": self.budget(),
            "stages": self.stages(),
            "rationale": self.rationale(),
            "avoid": self.avoid(),
        })
    }
}

fn analyse_review(
    args: &Value,
    profile: &Value,
    drc: Option<&DrcFacts>,
    route: Option<&RouteFacts>,
    request: &ReviewRequest,
) -> ReviewPlan {
    let hard_gate = hard_gate_failure(profile);
    let tier = RiskTier::from_profile(profile);
    let fine_pitch = has_fine_pitch_escape_risk(profile);
    let local_density = has_local_density_risk(profile);
    let recommended_budget = tier.recommended_time_budget_ms();
    let budget_below = request
        .time_budget_ms
        .is_some_and(|requested| requested < recommended_budget);
    let drc_blocking = drc.is_some_and(|facts| facts.violations > 0);
    let route_assessment = route.map(|facts| facts.assessment);
    let decision = if let Some(failure) = &hard_gate {
        failure.decision
    } else if drc_blocking {
        "fix_layout"
    } else if tier != RiskTier::Low
        || route_assessment.is_some_and(|assessment| assessment != "clean")
        || budget_below
    {
        "route_with_tuning"
    } else {
        "route_now"
    };
    let tuned = decision == "route_with_tuning";
    let recommended_options = if matches!(decision, "route_now" | "route_with_tuning") {
        route_recommended_options(args, tuned, recommended_budget, request)
    } else {
        Value::Object(Map::new())
    };
    let analysis = ReviewAnalysis {
        profile,
        drc,
        route,
        request,
        hard_gate,
        tier,
        fine_pitch,
        local_density,
        recommended_budget,
        budget_below,
        decision,
        recommended_options,
    };
    ReviewPlan {
        decision,
        summary: analysis.summary(),
        route_plan: analysis.route_plan(),
        issues: analysis.issues(),
        next_actions: analysis.next_actions(),
        reason_codes: analysis.reason_codes(),
    }
}

/// Builds the complete `review` tool body.
///
/// `profile` is the `rurouting-profile/1` `BoardProfile`, `computed_drc_summary`
/// carries a DRC summary computed by the caller when `include_drc` is true and
/// `drc_result` was not supplied, and `args` are the validated review
/// arguments. `drc_summary` is `null` when `include_drc` is false, no DRC
/// result or computed summary is available, or `drc_result` is absent;
/// `route_summary` is `null` when `route_result` is absent.
///
/// The body is complete enough to use on its own: it carries the agent
/// envelope and a manifest with no artifacts. When files are written after
/// building, callers refresh the manifest with
/// [`attach_agent_metadata`] using the supporting artifact records, then write
/// the manifest and result files.
///
/// # Errors
///
/// Returns an error for malformed arguments or profile, an unsupported profile
/// `schema_version`, an invalid `route_result`/`drc_result` or DRC summary, or
/// an input identity that cannot be resolved.
pub fn build_review_body(
    args: &Value,
    profile: &Value,
    computed_drc_summary: Option<&Value>,
) -> Result<Value, String> {
    if !args.is_object() {
        return Err("review arguments must be a JSON object".to_string());
    }
    let profile_object = profile
        .as_object()
        .ok_or_else(|| "profile must be a BoardProfile object".to_string())?;
    if let Some(schema_value) = profile_object.get("schema_version") {
        let Some(schema) = schema_value.as_str() else {
            return Err("profile schema_version must be a string".to_string());
        };
        if schema != PROFILE_SCHEMA_VERSION {
            return Err(format!(
                "profile schema_version must be '{PROFILE_SCHEMA_VERSION}' (got '{schema}')"
            ));
        }
    }
    let request = ReviewRequest::from_args(args)?;
    let drc = drc_facts(args, computed_drc_summary)?;
    let route = RouteFacts::from_args(args)?;
    let input = input_identity(args)?;
    let options = options_digest(args);
    let plan = analyse_review(args, profile, drc.as_ref(), route.as_ref(), &request);
    let manifest = build_manifest("review", &input, &options, &plan.reason_codes, &[]);
    let wrote = json!({
        "output": optional_path_arg(args, "output"),
        "profile": optional_path_arg(args, "profile_output"),
        "manifest": manifest_output_path(args),
    });
    Ok(json!({
        "schema_version": AGENT_SCHEMA_VERSION,
        "tool": "review",
        "reason_codes": plan.reason_codes,
        "input": input,
        "manifest": manifest,
        "decision": plan.decision,
        "summary": plan.summary,
        "profile": profile,
        "route_plan": plan.route_plan,
        "issues": plan.issues,
        "next_actions": plan.next_actions,
        "drc_summary": drc.as_ref().map(DrcFacts::to_json),
        "route_summary": route.as_ref().map(RouteFacts::to_json),
        "wrote": wrote,
    }))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(name: &str) -> Result<Self, String> {
            let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "rurouting-agent-test-{}-{id}-{name}",
                std::process::id()
            ));
            if path.exists() {
                fs::remove_dir_all(&path)
                    .map_err(|error| format!("cleanup {}: {error}", path.display()))?;
            }
            fs::create_dir_all(&path)
                .map_err(|error| format!("create {}: {error}", path.display()))?;
            Ok(Self { path })
        }

        fn path(&self) -> &Path {
            &self.path
        }

        fn write(&self, name: &str, content: &str) -> Result<PathBuf, String> {
            let path = self.path.join(name);
            fs::write(&path, content)
                .map_err(|error| format!("write {}: {error}", path.display()))?;
            Ok(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            if let Err(error) = fs::remove_dir_all(&self.path) {
                eprintln!("cannot remove {}: {error}", self.path.display());
            }
        }
    }

    fn text<'a>(value: &'a Value, pointer: &str) -> Result<&'a str, String> {
        value
            .pointer(pointer)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("missing string at {pointer}"))
    }

    fn flag(value: &Value, pointer: &str) -> Result<bool, String> {
        value
            .pointer(pointer)
            .and_then(Value::as_bool)
            .ok_or_else(|| format!("missing boolean at {pointer}"))
    }

    fn integer(value: &Value, pointer: &str) -> Result<u64, String> {
        value
            .pointer(pointer)
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("missing integer at {pointer}"))
    }

    fn issue(code: &str, severity: &str, message: &str) -> Value {
        json!({
            "code": code,
            "severity": severity,
            "component": "U1",
            "net": null,
            "location_mm": {"x": 58.0, "y": -98.5},
            "message": message,
            "action": "Budget fanout/escape and the automatic pad-escape neckdown retry; do not increase route passes first.",
        })
    }

    #[expect(
        clippy::too_many_lines,
        reason = "synthetic BoardProfile fixture mirrors the full public profile shape"
    )]
    fn review_profile(
        tier: &str,
        hard_gate_ok: bool,
        hard_gate_reasons: &[Value],
        risk_codes: &[&str],
        risk_issues: &[Value],
    ) -> Value {
        let dimension = if hard_gate_ok { "ok" } else { "blocked" };
        let fine_pitch = if tier == "low" { "low" } else { "high" };
        let local_density = if tier == "low" { "low" } else { "moderate" };
        let mut profile_codes = vec!["profile_ok".to_string()];
        profile_codes.extend(risk_codes.iter().map(|code| (*code).to_string()));
        json!({
            "schema_version": PROFILE_SCHEMA_VERSION,
            "reason_codes": profile_codes,
            "design": {
                "name": "synthetic",
                "layers": 2,
                "signal_layers": 2,
                "nets": 3,
                "components": 2,
                "placements": 2,
                "physical_pads": 4,
                "connections": 2,
                "existing_traces": 0,
                "existing_vias": 0,
                "planes": 0,
                "keepouts": 0,
                "outline_present": true,
                "board_area_mm2": 100.0,
            },
            "hard_gate": {
                "ok": hard_gate_ok,
                "reasons": hard_gate_reasons,
                "checked": [
                    "board_outline",
                    "net_pin_integrity",
                    "pad_layer_integrity",
                    "fixed_input_drc",
                    "dfm_coverage",
                ],
                "not_checked": [
                    "plane_topology",
                    "footprint_body_keepout",
                    "thermal_emi",
                    "manufacturing_signoff",
                ],
            },
            "connectivity": {
                "connections": 2,
                "pin_connections": 2,
                "plane_connections": 0,
                "nets_with_connections": 2,
                "dangling_pins": 0,
                "nets_with_dangling_pins": [],
                "existing_copper_nets": 0,
                "ignored_classes": [],
                "note": "synthetic",
            },
            "airwire": {
                "unit": "mm",
                "connections_measured": 2,
                "connections_without_airwire": 0,
                "hpwl_total_mm": 3.0,
                "hpwl_p50_mm": 1.5,
                "hpwl_p95_mm": 2.9,
                "hpwl_max_mm": 2.0,
                "mst_total_mm": 3.0,
                "by_class": [],
                "longest": [],
            },
            "density": {
                "pin_pads": 4,
                "pins_per_100mm2": 4.0,
                "connections_per_100mm2": 2.0,
                "peak_pins_in_10mm_window": 4,
                "peak_window_center_mm": {"x": 1.0, "y": 2.0},
                "pins_per_component_max": 2,
                "min_pin_pitch_mm": 1.0,
                "min_pad_to_edge_mm": 1.0,
                "largest_components": [],
            },
            "escape": {
                "risk": fine_pitch,
                "fine_pitch_components": [],
                "fine_pitch_component_count": 0,
                "high_risk_component_count": 0,
            },
            "crossings": {
                "estimated_foreign_crossings": 0,
                "connections_measured": 2,
                "crossings_per_connection": 0.0,
                "method": "synthetic",
            },
            "risk": {
                "tier": tier,
                "dimensions": {
                    "hard_gate": dimension,
                    "fine_pitch_escape": fine_pitch,
                    "local_density": local_density,
                    "airwire_crossings": "low",
                    "board_scale": "low",
                },
                "reason_codes": risk_codes,
                "issues": risk_issues,
                "note": "synthetic",
            },
        })
    }

    fn clean_drc_summary(via_dfm_checked: bool) -> Value {
        json!({
            "included": true,
            "source": "computed",
            "clean": true,
            "violations": 0,
            "fixed_input_violations": 0,
            "ignored_class_violations": 0,
            "via_dfm_checked": via_dfm_checked,
        })
    }

    fn review_args() -> Value {
        json!({"design_text": "(pcb synthetic)", "include_drc": false})
    }

    fn assert_no_placement_recommendation(body: &Value) {
        let mut recommendation = String::new();
        recommendation.push_str(&body["route_plan"].to_string());
        recommendation.push_str(&body["next_actions"].to_string());
        recommendation.push_str(&body["issues"].to_string());
        recommendation.push_str(&body["summary"].to_string());
        let lowered = recommendation.to_ascii_lowercase();
        assert!(
            !lowered.contains("placement"),
            "recommendation mentions placement: {recommendation}"
        );
        assert!(
            !lowered.contains("schematic"),
            "recommendation mentions schematic: {recommendation}"
        );
        if let Some(options) = body
            .pointer("/route_plan/recommended_options")
            .and_then(Value::as_object)
        {
            for key in options.keys() {
                assert!(
                    !key.to_ascii_lowercase().contains("placement"),
                    "recommended_options contains placement key {key}"
                );
            }
        }
    }

    #[test]
    fn fnv1a64_matches_known_vectors() {
        assert_eq!(fnv1a64(b""), FNV_OFFSET_BASIS);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a64(b"hello"), 0xa430_d846_80aa_bd0b);
        assert_eq!(format_digest(0), "fnv1a64:0000000000000000");
        assert_eq!(format_digest(FNV_OFFSET_BASIS), "fnv1a64:cbf29ce484222325");
    }

    #[test]
    fn input_identity_inline_is_deterministic() -> Result<(), String> {
        let first = input_identity(&json!({
            "design_text": "(pcb synthetic)",
            "name": "demo",
        }))?;
        let second = input_identity(&json!({
            "name": "demo",
            "design_text": "(pcb synthetic)",
        }))?;
        assert_eq!(first, second);
        assert_eq!(text(&first, "/kind")?, "inline");
        assert_eq!(first.get("design"), Some(&Value::Null));
        assert_eq!(first.get("supplements"), Some(&json!([])));
        assert_eq!(text(&first, "/name")?, "demo");
        assert_eq!(text(&first, "/digest_algorithm")?, "fnv1a64");
        assert_eq!(
            text(&first, "/content_digest")?,
            format_digest(fnv1a64(b"(pcb synthetic)"))
        );
        let default_name = input_identity(&json!({"design_text": "(pcb synthetic)"}))?;
        assert_eq!(text(&default_name, "/name")?, "design");
        assert_eq!(
            text(&default_name, "/content_digest")?,
            text(&first, "/content_digest")?
        );
        assert!(input_identity(&json!({})).is_err());
        assert!(input_identity(&json!({"design_text": ""})).is_err());
        assert!(input_identity(&json!({"design": 5})).is_err());
        Ok(())
    }

    #[test]
    fn input_identity_file_hashes_primary_and_supplements() -> Result<(), String> {
        let dir = TempDir::new("file_identity")?;
        let dsn = dir.write("a.dsn", "PRIMARY")?;
        let rules = dir.write("a.rules", "RULES")?;
        let design = format!("{}+{}", dsn.display(), rules.display());
        let identity = input_identity(&json!({"design": design}))?;
        assert_eq!(text(&identity, "/kind")?, "file");
        assert_eq!(text(&identity, "/name")?, "a");
        assert_eq!(
            identity.get("supplements"),
            Some(&json!([rules.display().to_string()]))
        );
        let mut expected_bytes = b"PRIMARY".to_vec();
        expected_bytes.extend_from_slice(SUPPLEMENT_DOMAIN_SEPARATOR);
        expected_bytes.extend_from_slice(b"RULES");
        assert_eq!(
            text(&identity, "/content_digest")?,
            format_digest(fnv1a64(&expected_bytes))
        );

        let other_dir = TempDir::new("file_identity_copy")?;
        let other_dsn = other_dir.write("copy.dsn", "PRIMARY")?;
        let other_rules = other_dir.write("copy.rules", "RULES")?;
        let other_design = format!("{}+{}", other_dsn.display(), other_rules.display());
        let other = input_identity(&json!({"design": other_design}))?;
        assert_eq!(
            text(&other, "/content_digest")?,
            text(&identity, "/content_digest")?
        );
        assert_ne!(text(&other, "/design")?, text(&identity, "/design")?);

        let reordered = input_identity(&json!({
            "design": format!("{}+{}", rules.display(), dsn.display()),
        }))?;
        assert_eq!(
            text(&reordered, "/content_digest")?,
            text(&identity, "/content_digest")?
        );
        assert_eq!(
            reordered.get("supplements"),
            Some(&json!([rules.display().to_string()]))
        );

        let changed_rules = dir.write("a.rules", "RULES CHANGED")?;
        let changed = input_identity(&json!({
            "design": format!("{}+{}", dsn.display(), changed_rules.display()),
        }))?;
        assert_ne!(
            text(&changed, "/content_digest")?,
            text(&identity, "/content_digest")?
        );

        assert!(
            input_identity(&json!({
                "design": format!("{}/missing.dsn", dir.path().display()),
            }))
            .is_err()
        );
        let unsupported = dir.write("a.txt", "PRIMARY")?;
        assert!(input_identity(&json!({"design": unsupported.display().to_string()})).is_err());
        Ok(())
    }

    #[test]
    fn options_digest_is_stable_and_ignores_outputs() {
        let base = json!({
            "design": "/first/a.dsn",
            "name": "a",
            "time_budget_ms": 1000,
            "max_threads": 2,
            "output": "/first/a.ses",
            "drc_output": "/first/a.drc.json",
            "manifest_output": "/first/a.manifest.json",
            "checkpoint_output": "/first/cp.ses",
        });
        let reordered = json!({
            "checkpoint_output": "/second/cp.ses",
            "manifest_output": "/second/a.manifest.json",
            "drc_output": "/second/a.drc.json",
            "output": "/second/a.ses",
            "max_threads": 2,
            "time_budget_ms": 1000,
            "name": "b",
            "design": "/second/b.dsn",
        });
        assert_eq!(options_digest(&base), options_digest(&reordered));
        assert_eq!(
            options_digest(&json!({"design": "x", "time_budget_ms": null})),
            options_digest(&json!({"design": "y"}))
        );
        assert_ne!(
            options_digest(&base),
            options_digest(&json!({
                "design": "/first/a.dsn",
                "time_budget_ms": 2000,
                "max_threads": 2,
            }))
        );

        let route_a = json!({
            "schema_version": AGENT_SCHEMA_VERSION,
            "tool": "route",
            "input": {"design": "/first/a.dsn"},
            "manifest": {"artifacts": [{"path": "/first/a.ses"}]},
            "wrote": {"session": "/first/a.ses"},
            "status": "completed",
            "success": true,
            "routing": {"connections": 2, "routed": 2, "unrouted": 0},
            "drc": {"violations": [], "fixed_input_violations": []},
            "effective_options": {"checkpoint_output": "/first/cp.ses", "max_passes": 10},
        });
        let mut route_b = route_a.clone();
        route_b["input"] = json!({"design": "/second/b.dsn"});
        route_b["manifest"] = json!({"artifacts": [{"path": "/second/b.ses"}]});
        route_b["wrote"] = json!({"session": "/second/b.ses"});
        route_b["effective_options"]["checkpoint_output"] = json!("/second/cp.ses");
        assert_eq!(
            options_digest(&json!({"design_text": "x", "route_result": route_a})),
            options_digest(&json!({"design_text": "x", "route_result": route_b}))
        );
        route_b["routing"]["routed"] = json!(1);
        assert_ne!(
            options_digest(&json!({"design_text": "x", "route_result": route_a})),
            options_digest(&json!({"design_text": "x", "route_result": route_b}))
        );
    }

    #[test]
    fn attach_agent_metadata_builds_manifest_and_is_deterministic() -> Result<(), String> {
        let args = json!({"design_text": "(pcb synthetic)", "name": "board"});
        let mut first = json!({
            "status": "completed",
            "success": true,
            "routing": {"connections": 2, "routed": 2, "unrouted": 0},
            "unrouted": [],
            "drc": {"violations": [], "fixed_input_violations": []},
        });
        attach_agent_metadata("route", &args, &mut first, &[])?;
        assert_eq!(text(&first, "/schema_version")?, AGENT_SCHEMA_VERSION);
        assert_eq!(text(&first, "/tool")?, "route");
        assert_eq!(
            first.get("reason_codes"),
            Some(&json!(["route_completed", "route_clean"]))
        );
        assert_eq!(
            text(&first, "/manifest/schema_version")?,
            MANIFEST_SCHEMA_VERSION
        );
        assert_eq!(text(&first, "/manifest/tool")?, "route");
        assert_eq!(text(&first, "/manifest/engine/name")?, "rurouting");
        assert_eq!(
            text(&first, "/manifest/engine/version")?,
            env!("CARGO_PKG_VERSION")
        );
        assert_eq!(
            text(&first, "/manifest/engine/agent_schema")?,
            AGENT_SCHEMA_VERSION
        );
        assert_eq!(
            text(&first, "/manifest/engine/profile_schema")?,
            PROFILE_SCHEMA_VERSION
        );
        assert_eq!(
            first.get("manifest").map(|m| m.get("input")),
            Some(first.get("input"))
        );
        assert_eq!(
            text(&first, "/manifest/options_digest")?,
            options_digest(&args)
        );
        assert_eq!(
            first.pointer("/manifest/reason_codes"),
            first.get("reason_codes")
        );
        assert_eq!(first.pointer("/manifest/artifacts"), Some(&json!([])));
        let run_id = text(&first, "/manifest/run_id")?.to_string();
        assert!(run_id.starts_with("rr-"), "unexpected run_id {run_id}");
        assert_eq!(run_id.len(), 19);
        assert!(
            run_id[3..]
                .chars()
                .all(|character| character.is_ascii_hexdigit())
        );
        assert_eq!(
            run_id,
            run_id_for(
                "route",
                text(&first, "/input/content_digest")?,
                text(&first, "/manifest/options_digest")?
            )
        );

        let same_content = json!({"design_text": "(pcb synthetic)", "name": "renamed"});
        let mut second = first.clone();
        second["manifest"] = json!(null);
        attach_agent_metadata("route", &same_content, &mut second, &[])?;
        assert_eq!(
            text(&second, "/manifest/run_id")?,
            run_id,
            "run_id depends on content and options, not name"
        );
        assert_ne!(second.pointer("/input/name"), first.pointer("/input/name"));

        let dir = TempDir::new("attach_artifacts")?;
        let ses = dir.write("a.ses", "SES")?;
        let record = artifact_record("ses", &ses.display().to_string())?;
        let mut third = first.clone();
        attach_agent_metadata("route", &args, &mut third, std::slice::from_ref(&record))?;
        assert_eq!(third.pointer("/manifest/artifacts"), Some(&json!([record])));
        assert_eq!(text(&third, "/manifest/run_id")?, run_id);

        let mut custom = json!({"status": "completed", "reason_codes": ["custom_code"]});
        attach_agent_metadata("route", &args, &mut custom, &[])?;
        assert_eq!(custom.get("reason_codes"), Some(&json!(["custom_code"])));
        assert_eq!(
            custom.pointer("/manifest/reason_codes"),
            Some(&json!(["custom_code"]))
        );

        assert!(attach_agent_metadata("", &args, &mut first, &[]).is_err());
        assert!(attach_agent_metadata("route", &args, &mut json!(null), &[]).is_err());
        Ok(())
    }

    #[test]
    fn artifact_record_and_manifest_files() -> Result<(), String> {
        let dir = TempDir::new("artifacts")?;
        let ses_path = dir.write("a.ses", "SES")?;
        let ses_string = ses_path.display().to_string();
        let record = artifact_record("ses", &ses_string)?;
        assert_eq!(text(&record, "/kind")?, "ses");
        assert_eq!(text(&record, "/name")?, "a.ses");
        assert_eq!(text(&record, "/path")?, ses_string);
        assert_eq!(integer(&record, "/bytes")?, 3);
        assert_eq!(text(&record, "/digest")?, format_digest(fnv1a64(b"SES")));

        assert!(artifact_record("ses", &dir.path().display().to_string()).is_err());
        assert!(artifact_record("ses", &ses_string.replace("a.ses", "missing.ses")).is_err());

        let profile_path = dir.path().join("profile.json");
        let profile_string = profile_path.display().to_string();
        let profile = json!({"schema_version": PROFILE_SCHEMA_VERSION});
        let profile_record = write_json_artifact("profile", &profile_string, &profile)?;
        let profile_bytes =
            fs::read(&profile_path).map_err(|error| format!("read profile: {error}"))?;
        assert_eq!(
            String::from_utf8(profile_bytes),
            Ok("{\n  \"schema_version\": \"rurouting-profile/1\"\n}\n".to_string())
        );
        assert_eq!(text(&profile_record, "/kind")?, "profile");

        let args = json!({
            "design_text": "(pcb synthetic)",
            "manifest_output": dir.path().join("manifest.json").display().to_string(),
        });
        let manifest_path = enum_manifest_path(&args)?;
        assert_eq!(manifest_output_path(&args), Some(manifest_path.clone()));
        assert_eq!(manifest_output_path(&json!({})), None);
        assert_eq!(
            manifest_output_path(&json!({"manifest_output": "   "})),
            None
        );
        let mut result = json!({"status": "completed"});
        attach_agent_metadata("route", &args, &mut result, &[])?;
        let manifest_record = write_manifest_file(&manifest_path, &result)?;
        assert_eq!(text(&manifest_record, "/kind")?, "manifest");
        assert_eq!(text(&manifest_record, "/name")?, "manifest.json");
        let written =
            fs::read(&manifest_path).map_err(|error| format!("read manifest: {error}"))?;
        let parsed: Value =
            serde_json::from_slice(&written).map_err(|error| format!("parse manifest: {error}"))?;
        assert_eq!(Some(&parsed), result.get("manifest"));
        assert_eq!(
            text(&manifest_record, "/digest")?,
            format_digest(fnv1a64(&written))
        );
        assert_eq!(integer(&manifest_record, "/bytes")?, written.len() as u64);
        assert!(write_manifest_file(&manifest_path, &json!({"status": "completed"})).is_err());
        Ok(())
    }

    fn enum_manifest_path(args: &Value) -> Result<String, String> {
        manifest_output_path(args).ok_or_else(|| "manifest_output was not recognized".to_string())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one table-driven test covers clean, partial, fixed-input, new-copper and DRC reason codes"
    )]
    fn route_and_drc_reason_codes() {
        let clean = json!({
            "status": "completed",
            "success": true,
            "routing": {"connections": 2, "routed": 2, "unrouted": 0},
            "unrouted": [],
            "drc": {"violations": [], "fixed_input_violations": []},
        });
        assert_eq!(
            route_reason_codes(&clean),
            vec!["route_completed".to_string(), "route_clean".to_string()]
        );
        let partial = json!({
            "status": "partial",
            "success": false,
            "routing": {"connections": 4, "routed": 1, "unrouted": 3},
            "unrouted": [{"net": "N1", "from": "U1-1", "to": "U2-1"}],
            "drc": {"violations": [{"type": "clearance"}], "fixed_input_violations": []},
        });
        assert_eq!(
            route_reason_codes(&partial),
            vec![
                "route_partial".to_string(),
                "route_unrouted_connections".to_string(),
                "route_drc_violations".to_string(),
            ]
        );
        let intent_fixed = json!({
            "status": "partial",
            "success": false,
            "routing": {"connections": 4, "routed": 1, "unrouted": 3},
            "pin_escape": {"unreachable_connections": 2},
            "unrouted": [{"net": "N1", "from": "U1-1", "to": "U2-1"}],
            "drc": {
                "violations": [{"type": "clearance"}],
                "fixed_input_violations": [],
                "new_copper_violations": 0,
                "fixed_input_clearance_violations": 1,
            },
        });
        assert_eq!(
            route_reason_codes(&intent_fixed),
            vec![
                "route_partial".to_string(),
                "route_unrouted_connections".to_string(),
                "route_unreachable_connections".to_string(),
                "route_fixed_input_drc".to_string(),
            ]
        );
        let new_copper = json!({
            "status": "completed",
            "success": false,
            "routing": {"connections": 1, "routed": 1, "unrouted": 0},
            "unrouted": [],
            "drc": {
                "violations": [{"type": "clearance"}],
                "fixed_input_violations": [],
                "new_copper_violations": 1,
                "fixed_input_clearance_violations": 0,
            },
        });
        assert_eq!(
            route_reason_codes(&new_copper),
            vec![
                "route_completed".to_string(),
                "route_new_copper_drc".to_string(),
            ]
        );
        let fixed = json!({
            "status": "completed",
            "success": true,
            "routing": {"connections": 2, "routed": 2, "unrouted": 0},
            "unrouted": [],
            "drc": {
                "violations": [],
                "fixed_input_violations": [{"type": "via_in_pad"}],
            },
        });
        assert_eq!(
            route_reason_codes(&fixed),
            vec![
                "route_completed".to_string(),
                "route_clean".to_string(),
                "route_fixed_input_violations".to_string(),
            ]
        );
        assert_eq!(
            route_reason_codes(&json!({"status": "cancelled"})),
            vec!["route_cancelled".to_string()]
        );

        let drc_clean = json!({
            "violations": [],
            "fixed_input_violations": [],
            "effective_options": {"via_dfm_checked": true},
        });
        assert_eq!(
            drc_reason_codes(&drc_clean),
            vec!["drc_clean".to_string(), "drc_via_dfm_checked".to_string()]
        );
        let drc_bad = json!({
            "violations": [{"type": "clearance"}],
            "fixed_input_violations": [{"type": "via_in_pad"}],
            "effective_options": {"via_dfm_checked": false},
        });
        assert_eq!(
            drc_reason_codes(&drc_bad),
            vec![
                "drc_violations".to_string(),
                "drc_fixed_input_violations".to_string(),
                "drc_via_dfm_unchecked".to_string(),
            ]
        );
        let drc_intent = json!({
            "violations": [{"type": "clearance"}],
            "fixed_input_violations": [],
            "new_copper_violations": 0,
            "fixed_input_clearance_violations": 1,
        });
        assert_eq!(
            drc_reason_codes(&drc_intent),
            vec![
                "drc_violations".to_string(),
                "drc_fixed_input_clearance_violations".to_string(),
            ]
        );
        assert_eq!(
            drc_reason_codes(&json!({"violations": [], "fixed_input_violations": []})),
            vec!["drc_clean".to_string()]
        );
    }

    #[test]
    fn inspect_reason_codes_include_layout_profile() {
        let profile = review_profile("high", true, &[], &["risk_high_fine_pitch_escape"], &[]);
        let result = json!({
            "diagnostics": [{"code": "warn", "severity": "warning", "message": "w"}],
            "locked_components": ["U1"],
            "fixed_copper": {"converted_keepout_paths": 1, "converted_wires": 0, "converted_vias": 0},
            "layout": profile,
        });
        assert_eq!(
            inspect_reason_codes(&result),
            vec![
                "inspect_ok".to_string(),
                "inspect_input_warnings".to_string(),
                "inspect_locked_components".to_string(),
                "inspect_fixed_copper_converted".to_string(),
                "profile_ok".to_string(),
                "risk_high_fine_pitch_escape".to_string(),
            ]
        );
        let errors = json!({
            "diagnostics": [{"code": "bad", "severity": "error", "message": "e"}],
            "fixed_copper": {"unknown_keys": ["K"]},
        });
        assert_eq!(
            inspect_reason_codes(&errors),
            vec![
                "inspect_input_errors".to_string(),
                "inspect_fixed_copper_issues".to_string(),
            ]
        );
        let empty = json!({"diagnostics": []});
        assert_eq!(inspect_reason_codes(&empty), vec!["inspect_ok".to_string()]);
    }

    #[test]
    fn review_clean_board_routes_now() -> Result<(), String> {
        let profile = review_profile("low", true, &[], &[], &[]);
        let args = review_args();
        let body = build_review_body(&args, &profile, None)?;
        assert_eq!(text(&body, "/schema_version")?, AGENT_SCHEMA_VERSION);
        assert_eq!(text(&body, "/tool")?, "review");
        assert_eq!(body.get("profile"), Some(&profile));
        assert_eq!(text(&body, "/decision")?, "route_now");
        assert_eq!(
            text(&body, "/summary")?,
            "Low static layout risk; route with safe defaults."
        );
        assert_eq!(body.get("reason_codes"), Some(&json!(["review_route_now"])));
        assert_eq!(body.get("drc_summary"), Some(&Value::Null));
        assert_eq!(body.get("route_summary"), Some(&Value::Null));
        assert_eq!(
            body.get("wrote"),
            Some(&json!({"output": null, "profile": null, "manifest": null}))
        );
        assert!(flag(&body, "/route_plan/route")?);
        assert_eq!(
            integer(&body, "/route_plan/budget/recommended_time_budget_ms")?,
            120_000
        );
        assert_eq!(
            body.pointer("/route_plan/budget/requested_time_budget_ms"),
            Some(&Value::Null)
        );
        assert_eq!(integer(&body, "/route_plan/budget/max_threads")?, 0);
        assert_eq!(
            body.pointer("/route_plan/budget/memory_budget_mb"),
            Some(&Value::Null)
        );
        assert!(!flag(
            &body,
            "/route_plan/recommended_options/fanout_enabled"
        )?);
        assert_eq!(
            integer(&body, "/route_plan/recommended_options/max_passes")?,
            10
        );
        assert_eq!(
            body.pointer("/route_plan/stages"),
            Some(&json!(["inspect", "drc", "route", "drc", "review"]))
        );
        assert_eq!(
            body.pointer("/next_actions/0/code"),
            Some(&json!("route_now"))
        );
        assert_eq!(text(&body, "/next_actions/0/tool")?, "route");
        assert!(flag(&body, "/next_actions/0/reuse_input")?);
        assert_eq!(
            body.pointer("/next_actions/0/arguments"),
            body.pointer("/route_plan/recommended_options")
        );
        assert_eq!(body.get("issues"), Some(&json!([])));
        assert_eq!(
            body.pointer("/route_plan/rationale"),
            Some(&json!([{
                "code": "risk_low",
                "message": "The static layout profile reports low routing risk; safe default options are sufficient.",
            }]))
        );
        assert_eq!(
            body.pointer("/route_plan/avoid/0/code"),
            Some(&json!("unnecessary_tuning"))
        );
        assert_eq!(text(&body, "/manifest/tool")?, "review");
        assert_eq!(text(&body, "/input/kind")?, "inline");
        assert_no_placement_recommendation(&body);

        let expected_keys = vec![
            "decision",
            "drc_summary",
            "input",
            "issues",
            "manifest",
            "next_actions",
            "profile",
            "reason_codes",
            "route_plan",
            "route_summary",
            "schema_version",
            "summary",
            "tool",
            "wrote",
        ];
        let actual_keys: Vec<&str> = body
            .as_object()
            .ok_or_else(|| "review body is not an object".to_string())?
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(actual_keys, expected_keys);
        Ok(())
    }

    #[test]
    fn review_recommended_options_carry_routing_intent_and_via_dfm() -> Result<(), String> {
        let profile = review_profile("low", true, &[], &[], &[]);
        let intent = json!({
            "schema": "easyeda-routing-intent/1",
            "pourNets": [{"net": "GND"}],
            "fixedObstacleNets": []
        });
        let args = json!({
            "design_text": "(pcb 0496-like)",
            "include_drc": false,
            "routing_intent": intent,
            "via_drills_um": {"via0": 400.0},
            "via_dfm_fixed_copper": "warn",
            "pad_escape_width_um": 100.0
        });
        let body = build_review_body(&args, &profile, None)?;
        assert_eq!(
            body.pointer("/route_plan/recommended_options/routing_intent"),
            Some(&intent),
            "inline routing intent must survive into the reviewed route options"
        );
        assert_eq!(
            body.pointer("/route_plan/recommended_options/via_drills_um"),
            Some(&json!({"via0": 400.0}))
        );
        assert_eq!(
            text(
                &body,
                "/route_plan/recommended_options/via_dfm_fixed_copper"
            )?,
            "warn"
        );
        assert_eq!(
            body.pointer("/route_plan/recommended_options/pad_escape_width_um"),
            Some(&json!(100.0)),
            "a supplied pad-escape width must survive into reviewed route options"
        );
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "the 0496 acceptance test asserts decision, budget and DRC fields together"
    )]
    fn review_0496_like_high_fine_pitch_uses_tuning_without_placement() -> Result<(), String> {
        let profile = review_profile(
            "high",
            true,
            &[],
            &["risk_high_fine_pitch_escape"],
            &[issue(
                "fine_pitch_escape_risk",
                "warning",
                "U1 has 64 pins at 0.500 mm minimum pitch; expect pad-exit congestion.",
            )],
        );
        let args = json!({"design_text": "(pcb 0496-like)", "include_drc": true});
        let computed = clean_drc_summary(true);
        let body = build_review_body(&args, &profile, Some(&computed))?;
        assert_eq!(text(&body, "/decision")?, "route_with_tuning");
        assert_eq!(
            body.get("reason_codes"),
            Some(&json!([
                "review_route_with_tuning",
                "risk_high_fine_pitch_escape",
            ]))
        );
        assert_eq!(
            text(&body, "/summary")?,
            "High fine-pitch/escape risk; route with fanout, refinement and repair budget."
        );
        assert_eq!(
            body.get("drc_summary"),
            Some(&json!({
                "included": true,
                "source": "computed",
                "clean": true,
                "violations": 0,
                "fixed_input_violations": 0,
                "ignored_class_violations": 0,
                "via_dfm_checked": true,
            }))
        );
        assert_eq!(body.get("route_summary"), Some(&Value::Null));
        assert!(flag(&body, "/route_plan/route")?);
        let expected_options = json!({
            "time_budget_ms": 900_000,
            "max_threads": 0,
            "max_passes": 12,
            "max_ripups": 300,
            "keep_best_pass": true,
            "negotiation_rounds": 4,
            "stagnation_round_limit": 2,
            "max_grid_refinements": 2,
            "fanout_enabled": true,
            "fanout_min_pins": 12,
            "optimizer_enabled": true,
            "optimizer_passes": 2,
            "angle_restriction": "45_degree",
            "via_in_pad": false,
            "via_touching_pad": false,
            "hole_to_hole_clearance_um": 250,
            "hole_clearance_um": 250,
        });
        assert_eq!(
            body.pointer("/route_plan/recommended_options"),
            Some(&expected_options)
        );
        assert_eq!(
            body.pointer("/route_plan/budget"),
            Some(&json!({
                "recommended_time_budget_ms": 900_000,
                "requested_time_budget_ms": null,
                "max_threads": 0,
                "memory_budget_mb": null,
            }))
        );
        assert_eq!(
            body.pointer("/route_plan/stages"),
            Some(&json!([
                "inspect",
                "drc",
                "route",
                "automatic_pad_escape_neckdown",
                "drc",
                "review",
            ]))
        );
        assert_eq!(
            body.pointer("/route_plan/rationale/0/code"),
            Some(&json!("fine_pitch_escape_risk"))
        );
        assert_eq!(
            body.pointer("/route_plan/avoid/0"),
            Some(&json!({
                "code": "route_passes_before_escape",
                "message": "Do not spend budget on extra passes before fanout/escape and repair; the profile points at pad-exit congestion.",
            }))
        );
        assert_eq!(
            body.pointer("/next_actions/0/arguments"),
            Some(&expected_options)
        );
        assert_eq!(text(&body, "/next_actions/0/tool")?, "route");
        assert_no_placement_recommendation(&body);
        Ok(())
    }

    #[test]
    fn review_hard_gate_failures_do_not_route() -> Result<(), String> {
        let outline_profile = review_profile(
            "low",
            false,
            &[json!({
                "code": "hard_gate_outline_missing",
                "severity": "error",
                "message": "board outline is missing",
            })],
            &[],
            &[],
        );
        let body = build_review_body(&review_args(), &outline_profile, None)?;
        assert_eq!(text(&body, "/decision")?, "fix_layout");
        assert!(!flag(&body, "/route_plan/route")?);
        assert_eq!(
            body.pointer("/route_plan/recommended_options"),
            Some(&json!({}))
        );
        assert_eq!(
            body.get("reason_codes"),
            Some(&json!(["review_fix_layout", "hard_gate_outline_missing"]))
        );
        assert_eq!(text(&body, "/next_actions/0/code")?, "fix_layout");
        assert_eq!(text(&body, "/next_actions/0/tool")?, "drc");
        assert_eq!(
            body.pointer("/route_plan/avoid/0/code"),
            Some(&json!("route_before_layout_fix"))
        );
        assert_eq!(
            body.pointer("/issues/0/code"),
            Some(&json!("hard_gate_outline_missing"))
        );
        assert_eq!(text(&body, "/issues/0/severity")?, "error");
        assert!(
            text(&body, "/summary")?
                .starts_with("Hard-gate layout problem: board outline is missing"),
            "unexpected summary {}",
            text(&body, "/summary")?
        );
        assert_no_placement_recommendation(&body);

        let integrity_profile = review_profile(
            "low",
            false,
            &[json!({
                "code": "hard_gate_net_pin_integrity",
                "severity": "error",
                "message": "net /N1 references a missing pin",
            })],
            &[],
            &[],
        );
        let body = build_review_body(&review_args(), &integrity_profile, None)?;
        assert_eq!(text(&body, "/decision")?, "inspect_input");
        assert!(!flag(&body, "/route_plan/route")?);
        assert_eq!(
            body.get("reason_codes"),
            Some(&json!([
                "review_inspect_input",
                "hard_gate_net_pin_integrity"
            ]))
        );
        assert_eq!(text(&body, "/next_actions/0/tool")?, "inspect");
        assert_eq!(
            body.pointer("/route_plan/avoid/0/code"),
            Some(&json!("route_before_input_fix"))
        );
        assert!(
            text(&body, "/summary")?.starts_with("Input or netlist integrity problem:"),
            "unexpected summary {}",
            text(&body, "/summary")?
        );

        let empty_profile = review_profile("low", false, &[], &[], &[]);
        let body = build_review_body(&review_args(), &empty_profile, None)?;
        assert_eq!(text(&body, "/decision")?, "inspect_input");
        Ok(())
    }

    #[test]
    fn review_hard_gate_warning_does_not_override_blocking_error() -> Result<(), String> {
        // Mirrors a real profile where fixed-input DRC is the only blocking
        // error and incomplete via-drill DFM coverage is an advisory warning.
        let profile = review_profile(
            "high",
            false,
            &[
                json!({
                    "code": "hard_gate_dfm_coverage",
                    "severity": "warning",
                    "message": "Via drill data covers 0/4 via padstack(s); missing: via0, via1, via_pwr, via_sig.",
                }),
                json!({
                    "code": "hard_gate_fixed_input_drc",
                    "severity": "error",
                    "message": "1810 fixed-input DRC violation(s) with empty routed copper; first: clearance on TopLayer between pad (VIN) and pad (GND) at (8.000, 186.290) mm, required 1.524 mm",
                }),
            ],
            &[],
            &[],
        );
        let body = build_review_body(&review_args(), &profile, None)?;
        assert_eq!(text(&body, "/decision")?, "fix_layout");
        assert!(!flag(&body, "/route_plan/route")?);
        assert_eq!(
            body.pointer("/next_actions/0/code"),
            Some(&json!("fix_layout"))
        );
        assert_eq!(text(&body, "/next_actions/0/tool")?, "drc");
        assert_eq!(
            body.pointer("/route_plan/avoid/0/code"),
            Some(&json!("route_before_layout_fix"))
        );
        let codes = body
            .get("reason_codes")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing reason_codes".to_string())?;
        for expected in [
            "review_fix_layout",
            "hard_gate_fixed_input_drc",
            "hard_gate_dfm_coverage",
        ] {
            assert!(
                codes.iter().any(|code| code.as_str() == Some(expected)),
                "missing reason code {expected} in {codes:?}"
            );
        }
        let issues = body
            .get("issues")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing issues".to_string())?;
        for (code, severity) in [
            ("hard_gate_fixed_input_drc", "error"),
            ("hard_gate_dfm_coverage", "warning"),
        ] {
            let issue = issues
                .iter()
                .find(|issue| issue.get("code").and_then(Value::as_str) == Some(code))
                .ok_or_else(|| format!("missing issue {code}"))?;
            assert_eq!(
                issue.get("severity").and_then(Value::as_str),
                Some(severity)
            );
        }
        assert!(
            text(&body, "/summary")?
                .starts_with("Hard-gate layout problem: 1810 fixed-input DRC violation(s)"),
            "unexpected summary {}",
            text(&body, "/summary")?
        );
        assert_no_placement_recommendation(&body);
        Ok(())
    }

    #[test]
    fn review_budget_below_recommendation_tunes() -> Result<(), String> {
        let profile = review_profile("low", true, &[], &[], &[]);
        let args = json!({
            "design_text": "(pcb synthetic)",
            "include_drc": false,
            "time_budget_ms": 1_000,
            "max_threads": 3,
            "memory_budget_mb": 512,
        });
        let body = build_review_body(&args, &profile, None)?;
        assert_eq!(text(&body, "/decision")?, "route_with_tuning");
        assert!(flag(&body, "/route_plan/route")?);
        assert_eq!(
            body.get("reason_codes"),
            Some(&json!([
                "review_route_with_tuning",
                "budget_below_recommendation",
            ]))
        );
        assert_eq!(
            body.pointer("/route_plan/budget"),
            Some(&json!({
                "recommended_time_budget_ms": 120_000,
                "requested_time_budget_ms": 1_000,
                "max_threads": 3,
                "memory_budget_mb": 512,
            }))
        );
        assert_eq!(
            integer(&body, "/route_plan/recommended_options/time_budget_ms")?,
            120_000
        );
        assert_eq!(
            integer(&body, "/route_plan/recommended_options/max_threads")?,
            3
        );
        assert_eq!(
            integer(&body, "/route_plan/recommended_options/memory_budget_mb")?,
            512
        );
        assert!(flag(
            &body,
            "/route_plan/recommended_options/fanout_enabled"
        )?);
        assert!(
            body.pointer("/route_plan/rationale")
                .and_then(Value::as_array)
                .is_some_and(|entries| entries.iter().any(|entry| {
                    entry.get("code").and_then(Value::as_str) == Some("budget_below_recommendation")
                }))
        );
        assert_eq!(
            body.pointer("/route_plan/avoid/1/code"),
            Some(&json!("insufficient_budget"))
        );
        assert!(
            text(&body, "/summary")?.contains("below the recommended 120000 ms"),
            "unexpected summary {}",
            text(&body, "/summary")?
        );
        assert_no_placement_recommendation(&body);
        Ok(())
    }

    #[test]
    fn review_drc_summary_sources_and_via_dfm() -> Result<(), String> {
        let profile = review_profile("low", true, &[], &[], &[]);
        let provided_args = json!({
            "design_text": "(pcb synthetic)",
            "include_drc": false,
            "drc_result": {
                "violations": [{"type": "clearance"}],
                "fixed_input_violations": [],
                "effective_options": {"via_dfm_checked": true},
            },
        });
        let body = build_review_body(&provided_args, &profile, None)?;
        assert_eq!(
            body.get("drc_summary"),
            Some(&json!({
                "included": true,
                "source": "provided",
                "clean": false,
                "violations": 1,
                "fixed_input_violations": 0,
                "ignored_class_violations": 0,
                "via_dfm_checked": true,
            }))
        );
        assert_eq!(text(&body, "/decision")?, "fix_layout");
        assert!(!flag(&body, "/route_plan/route")?);
        assert!(
            body.get("reason_codes")
                .and_then(Value::as_array)
                .is_some_and(|codes| codes.contains(&json!("drc_violations")))
        );
        assert!(
            body.get("issues")
                .and_then(Value::as_array)
                .is_some_and(|issues| issues.iter().any(|entry| {
                    entry.get("code").and_then(Value::as_str) == Some("fixed_input_drc_violations")
                }))
        );
        assert_eq!(
            body.pointer("/route_plan/avoid/0/code"),
            Some(&json!("route_with_blocking_drc"))
        );

        let clean_provided = json!({
            "design_text": "(pcb synthetic)",
            "include_drc": true,
            "drc_result": {
                "clean": true,
                "violations": 0,
                "fixed_input_violations": 2,
                "via_dfm_checked": false,
            },
        });
        let body = build_review_body(&clean_provided, &profile, None)?;
        assert_eq!(
            body.get("drc_summary"),
            Some(&json!({
                "included": true,
                "source": "provided",
                "clean": true,
                "violations": 0,
                "fixed_input_violations": 2,
                "ignored_class_violations": 0,
                "via_dfm_checked": false,
            }))
        );
        assert_eq!(text(&body, "/decision")?, "route_now");
        assert_eq!(
            body.get("reason_codes"),
            Some(&json!([
                "review_route_now",
                "drc_fixed_input_violations",
                "via_dfm_unchecked",
            ]))
        );
        assert!(
            body.get("issues")
                .and_then(Value::as_array)
                .is_some_and(|issues| issues.iter().any(|entry| {
                    entry.get("code").and_then(Value::as_str) == Some("via_dfm_not_checked")
                }))
        );

        let computed_args = json!({"design_text": "(pcb synthetic)", "include_drc": true});
        let computed = clean_drc_summary(false);
        let body = build_review_body(&computed_args, &profile, Some(&computed))?;
        assert_eq!(text(&body, "/drc_summary/source")?, "computed");
        assert!(!flag(&body, "/drc_summary/via_dfm_checked")?);
        assert_eq!(text(&body, "/decision")?, "route_now");
        assert!(
            body.get("reason_codes")
                .and_then(Value::as_array)
                .is_some_and(|codes| codes.contains(&json!("via_dfm_unchecked")))
        );
        Ok(())
    }

    #[test]
    fn review_route_summary_assessments() -> Result<(), String> {
        let profile = review_profile("low", true, &[], &[], &[]);
        let partial_args = json!({
            "design_text": "(pcb synthetic)",
            "include_drc": false,
            "route_result": {
                "status": "partial",
                "success": false,
                "routing": {"connections": 3, "routed": 1, "unrouted": 2},
                "unrouted": [{"net": "N1", "from": "U1-1", "to": "U2-1"}],
                "drc": {"violations": [], "fixed_input_violations": []},
                "stop_reason": "time_budget",
            },
        });
        let body = build_review_body(&partial_args, &profile, None)?;
        assert_eq!(
            body.get("route_summary"),
            Some(&json!({
                "status": "partial",
                "success": false,
                "connections": 3,
                "routed": 1,
                "unrouted": 2,
                "drc_violations": 0,
                "fixed_input_violations": 0,
                "stop_reason": "time_budget",
                "assessment": "incomplete",
            }))
        );
        assert_eq!(text(&body, "/decision")?, "route_with_tuning");
        assert!(
            body.get("reason_codes")
                .and_then(Value::as_array)
                .is_some_and(|codes| codes.contains(&json!("route_result_incomplete")))
        );
        assert_eq!(text(&body, "/next_actions/0/tool")?, "route");
        assert!(
            text(&body, "/summary")?.contains("left connections unrouted"),
            "unexpected summary {}",
            text(&body, "/summary")?
        );
        assert_no_placement_recommendation(&body);

        let flat_drc_failed = json!({
            "design_text": "(pcb synthetic)",
            "include_drc": false,
            "route_result": {
                "status": "completed",
                "success": false,
                "connections": 4,
                "routed": 4,
                "unrouted": 0,
                "drc_violations": 2,
                "fixed_input_violations": 1,
            },
        });
        let body = build_review_body(&flat_drc_failed, &profile, None)?;
        assert_eq!(text(&body, "/route_summary/assessment")?, "drc_failed");
        assert_eq!(integer(&body, "/route_summary/drc_violations")?, 2);
        assert_eq!(integer(&body, "/route_summary/fixed_input_violations")?, 1);
        assert_eq!(text(&body, "/decision")?, "route_with_tuning");

        let failed_args = json!({
            "design_text": "(pcb synthetic)",
            "include_drc": false,
            "route_result": {"status": "failed", "success": false},
        });
        let body = build_review_body(&failed_args, &profile, None)?;
        assert_eq!(
            body.get("route_summary"),
            Some(&json!({
                "status": "failed",
                "success": false,
                "connections": null,
                "routed": null,
                "unrouted": null,
                "drc_violations": null,
                "fixed_input_violations": null,
                "stop_reason": null,
                "assessment": "failed",
            }))
        );
        assert_eq!(text(&body, "/decision")?, "route_with_tuning");

        let clean_args = json!({
            "design_text": "(pcb synthetic)",
            "include_drc": false,
            "route_result": {
                "status": "completed",
                "success": true,
                "routing": {"connections": 2, "routed": 2, "unrouted": 0},
                "unrouted": [],
                "drc": {"violations": [], "fixed_input_violations": []},
            },
        });
        let body = build_review_body(&clean_args, &profile, None)?;
        assert_eq!(text(&body, "/route_summary/assessment")?, "clean");
        assert_eq!(text(&body, "/decision")?, "route_now");
        assert_eq!(body.get("reason_codes"), Some(&json!(["review_route_now"])));
        Ok(())
    }

    #[test]
    fn review_separates_new_copper_and_fixed_input_drc() -> Result<(), String> {
        let profile = review_profile("low", true, &[], &[], &[]);
        let args = json!({
            "design_text": "(pcb synthetic)",
            "include_drc": false,
            "route_result": {
                "status": "partial",
                "success": false,
                "routing": {"connections": 4, "routed": 1, "unrouted": 3},
                "pin_escape": {"unreachable_connections": 2},
                "unrouted": [{"net": "GND", "from": "U1-1", "to": "U2-1"}],
                "drc": {
                    "violations": 5,
                    "fixed_input_violations": 0,
                    "new_copper_violations": 0,
                    "fixed_input_clearance_violations": 5,
                },
            },
        });
        let body = build_review_body(&args, &profile, None)?;
        assert_eq!(text(&body, "/route_summary/assessment")?, "drc_failed");
        assert_eq!(
            body.pointer("/route_summary/new_copper_violations"),
            Some(&json!(0))
        );
        assert_eq!(
            body.pointer("/route_summary/fixed_input_clearance_violations"),
            Some(&json!(5))
        );
        assert_eq!(
            body.pointer("/route_summary/new_copper_clean"),
            Some(&json!(true))
        );
        assert_eq!(
            body.pointer("/route_summary/unreachable_connections"),
            Some(&json!(2))
        );
        assert!(
            text(&body, "/summary")?.contains("no new copper violations"),
            "unexpected summary {}",
            text(&body, "/summary")?
        );
        assert!(
            body.get("reason_codes")
                .and_then(Value::as_array)
                .is_some_and(|codes| codes.contains(&json!("route_result_fixed_input_drc")))
        );

        let facts = DrcFacts::from_value(
            &json!({
                "violations": 5,
                "fixed_input_violations": 0,
                "ignored_class_violations": 0,
                "new_copper_violations": 0,
                "fixed_input_clearance_violations": 5,
                "same_footprint_violations": 4,
                "placement_fixable_violations": 1,
            }),
            "provided",
            true,
        )?;
        assert_eq!(facts.new_copper_violations, Some(0));
        assert_eq!(facts.fixed_input_clearance_violations, Some(5));
        assert_eq!(facts.same_footprint_violations, Some(4));
        assert_eq!(facts.placement_fixable_violations, Some(1));
        let facts_json = facts.to_json();
        assert_eq!(facts_json.get("new_copper_violations"), Some(&json!(0)));
        assert_eq!(facts_json.get("same_footprint_violations"), Some(&json!(4)));
        Ok(())
    }

    #[test]
    fn review_route_result_drops_empty_routed_copper_claim() -> Result<(), String> {
        let reason = json!({
            "code": "hard_gate_fixed_input_drc",
            "severity": "error",
            "message": "3 fixed-input DRC violation(s) with empty routed copper; first: clearance",
        });
        let issue = json!({
            "code": "hard_gate_fixed_input_drc",
            "severity": "error",
            "component": null,
            "net": "GND",
            "location_mm": [1.0, 2.0],
            "message": reason["message"].clone(),
            "action": "Fix fixed-input clearance.",
        });
        let profile = review_profile(
            "low",
            false,
            std::slice::from_ref(&reason),
            &["hard_gate_fixed_input_drc"],
            std::slice::from_ref(&issue),
        );
        let args = json!({
            "design_text": "(pcb synthetic)",
            "include_drc": false,
            "route_result": {
                "status": "partial",
                "success": false,
                "routing": {"connections": 2, "routed": 1, "unrouted": 1},
                "unrouted": [{"net": "N", "from": "U1-1", "to": "U2-1"}],
                "drc": {
                    "violations": 3,
                    "fixed_input_violations": 0,
                    "new_copper_violations": 0,
                    "fixed_input_clearance_violations": 3,
                },
            },
        });
        let body = build_review_body(&args, &profile, None)?;
        let issue_messages: Vec<&str> = body["issues"].as_array().map_or_default(|issues| {
            issues
                .iter()
                .filter_map(|entry| entry.get("message").and_then(Value::as_str))
                .collect()
        });
        assert!(
            issue_messages
                .iter()
                .all(|message| !message.contains("empty routed copper")),
            "post-route review must not claim empty routed copper: {issue_messages:?}"
        );
        assert!(
            issue_messages
                .iter()
                .any(|message| message.contains("fixed-input DRC violation(s)")),
            "the fixed-input finding must stay visible: {issue_messages:?}"
        );
        let input_args = json!({"design_text": "(pcb synthetic)", "include_drc": false});
        let input_body = build_review_body(&input_args, &profile, None)?;
        let input_messages: Vec<&str> = input_body["issues"].as_array().map_or_default(|issues| {
            issues
                .iter()
                .filter_map(|entry| entry.get("message").and_then(Value::as_str))
                .collect()
        });
        assert!(
            input_messages
                .iter()
                .any(|message| message.contains("with empty routed copper")),
            "input-board review keeps the empty-copper wording: {input_messages:?}"
        );
        Ok(())
    }

    #[test]
    fn review_attaches_supporting_artifacts_and_ignores_output_paths() -> Result<(), String> {
        let profile = review_profile("low", true, &[], &[], &[]);
        let dir = TempDir::new("review_artifacts")?;
        let base_args = json!({
            "design_text": "(pcb synthetic)",
            "include_drc": false,
            "time_budget_ms": 200_000,
        });
        let body = build_review_body(&base_args, &profile, None)?;
        let run_id = text(&body, "/manifest/run_id")?.to_string();
        let report_path = dir.path().join("profile.json");
        let report_string = report_path.display().to_string();
        let report = write_json_artifact("profile", &report_string, &profile)?;
        let mut refreshed = body.clone();
        attach_agent_metadata(
            "review",
            &base_args,
            &mut refreshed,
            std::slice::from_ref(&report),
        )?;
        assert_eq!(
            refreshed.pointer("/manifest/artifacts"),
            Some(&json!([report]))
        );
        assert_eq!(text(&refreshed, "/manifest/run_id")?, run_id);
        assert_eq!(refreshed.get("reason_codes"), body.get("reason_codes"));
        assert_eq!(refreshed.get("input"), body.get("input"));
        assert_eq!(refreshed.get("decision"), body.get("decision"));

        let mut output_args = base_args.clone();
        output_args["output"] = json!(dir.path().join("review.json").display().to_string());
        output_args["profile_output"] = json!(report_string);
        output_args["manifest_output"] =
            json!(dir.path().join("manifest.json").display().to_string());
        let with_paths = build_review_body(&output_args, &profile, None)?;
        assert_eq!(
            text(&with_paths, "/manifest/run_id")?,
            run_id,
            "output paths must not change the run id"
        );
        assert_eq!(
            text(&with_paths, "/manifest/options_digest")?,
            text(&body, "/manifest/options_digest")?
        );
        assert_eq!(
            with_paths.get("wrote"),
            Some(&json!({
                "output": output_args["output"],
                "profile": output_args["profile_output"],
                "manifest": output_args["manifest_output"],
            }))
        );

        let mut changed_args = base_args.clone();
        changed_args["max_threads"] = json!(4);
        let changed = build_review_body(&changed_args, &profile, None)?;
        assert_ne!(
            text(&changed, "/manifest/run_id")?,
            run_id,
            "functional options must change the run id"
        );

        let bad_schema = json!({"schema_version": "rurouting-profile/0"});
        assert!(build_review_body(&base_args, &bad_schema, None).is_err());
        assert!(build_review_body(&base_args, &json!([]), None).is_err());
        assert!(build_review_body(&json!({"include_drc": false}), &profile, None).is_err());
        Ok(())
    }

    #[test]
    fn review_invalid_optional_objects_are_rejected() {
        let profile = review_profile("low", true, &[], &[], &[]);
        let bad_route = json!({
            "design_text": "(pcb synthetic)",
            "include_drc": false,
            "route_result": "not an object",
        });
        assert!(build_review_body(&bad_route, &profile, None).is_err());
        let bad_drc = json!({
            "design_text": "(pcb synthetic)",
            "include_drc": false,
            "drc_result": "not an object",
        });
        assert!(build_review_body(&bad_drc, &profile, None).is_err());
        let bad_summary = json!({
            "design_text": "(pcb synthetic)",
            "include_drc": true,
        });
        assert!(build_review_body(&bad_summary, &profile, Some(&json!({"clean": false}))).is_err());
    }
}
