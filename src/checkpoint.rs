//! Durable live-best snapshot checkpoints for long-running routing jobs.
//!
//! A checkpoint writes the current global-best routed copper, an optional DRC
//! report, and a small JSON sidecar. Every file is replaced atomically in its
//! own directory; the sidecar is written last and records the snapshot
//! metadata. Checkpoints never replace a higher-routed snapshot with a
//! regressed pass: the router only calls the sink on global-best transitions
//! and this writer additionally throttles optional interval-limited writes.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::json;

use crate::dfm::DfmOptions;
use crate::drc::{self, DrcReport};
use crate::model::{Board, Trace, Via};
use crate::router::RouteSnapshot;
use crate::ses;

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// Resolved checkpoint destinations and write policy for one route.
#[derive(Debug, Clone)]
pub struct CheckpointConfig {
    /// Enable global-best triggered writes; a nonzero interval still
    /// throttles them.
    pub on_best: bool,
    /// Minimum wall-clock interval between live checkpoint writes, in
    /// milliseconds. Zero disables interval throttling.
    pub interval_ms: u64,
    /// Run and write a checkpoint DRC report.
    pub drc: bool,
    /// Path of the live-best SES file.
    pub output: PathBuf,
    /// Optional path of the live-best DRC report.
    pub drc_output: Option<PathBuf>,
    /// Async job id when the route runs under `/jobs`.
    pub job_id: Option<String>,
    /// Via manufacturing constraints used for checkpoint DRC.
    pub dfm: DfmOptions,
    /// Net classes whose fixed-input DRC findings are reported separately.
    pub ignore_net_classes: Vec<String>,
    /// Routing intent whose physical nets stay in real checkpoint DRC.
    pub routing_intent: crate::intent::RoutingIntent,
}

impl CheckpointConfig {
    /// Path of the JSON sidecar written beside the checkpoint SES.
    #[must_use]
    pub fn sidecar_path(&self) -> PathBuf {
        let file_name = self
            .output
            .file_name()
            .map_or_else(|| "checkpoint".into(), std::ffi::OsStr::to_os_string);
        let mut name = file_name;
        name.push(".status.json");
        self.output.with_file_name(name)
    }
}

/// Metadata returned for one checkpoint write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointStatus {
    /// Checkpoint SES path.
    pub session_path: String,
    /// Checkpoint DRC path when one was written.
    pub drc_path: Option<String>,
    /// `running`, `completed`, `partial`, `cancelled` or `failed`.
    pub status: String,
    /// Routed connections in the snapshot.
    pub routed: usize,
    /// Total two-pin connections.
    pub connections: usize,
    /// One-based negotiation round when known.
    pub round: Option<u32>,
    /// Passes in that round when known.
    pub pass: Option<u32>,
    /// Elapsed route time when the checkpoint was written, in milliseconds.
    pub elapsed_ms: u64,
    /// UTC epoch milliseconds of the last checkpoint write.
    pub updated_at_ms: u64,
    /// DRC violation count when checkpoint DRC ran.
    pub drc_violations: Option<usize>,
}

impl CheckpointStatus {
    /// JSON representation used by job status and diagnostics.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        json!({
            "status": self.status,
            "session": self.session_path,
            "drc": self.drc_path,
            "routed": self.routed,
            "connections": self.connections,
            "round": self.round,
            "pass": self.pass,
            "elapsed_ms": self.elapsed_ms,
            "updated_at": self.updated_at_ms,
            "drc_violations": self.drc_violations,
        })
    }
}

#[derive(Default)]
struct CheckpointState {
    last_write: Option<Instant>,
    last_status: Option<CheckpointStatus>,
    last_error: Option<String>,
    writes: usize,
}

/// Thread-safe checkpoint writer shared with the routing control callback.
pub struct CheckpointWriter {
    board: Board,
    session_name: String,
    copper_to_edge: i64,
    config: CheckpointConfig,
    state: Mutex<CheckpointState>,
}

impl CheckpointWriter {
    /// Creates a writer for one board route.
    #[must_use]
    pub fn new(
        board: &Board,
        session_name: String,
        copper_to_edge: i64,
        config: CheckpointConfig,
    ) -> Self {
        Self {
            board: board.clone(),
            session_name,
            copper_to_edge,
            config,
            state: Mutex::new(CheckpointState::default()),
        }
    }

    /// Resolved checkpoint configuration.
    #[must_use]
    pub fn config(&self) -> &CheckpointConfig {
        &self.config
    }

    /// Last checkpoint write error, if any.
    #[must_use]
    pub fn last_error(&self) -> Option<String> {
        self.lock_state().last_error.clone()
    }

    /// Number of successful checkpoint writes.
    #[must_use]
    pub fn writes(&self) -> usize {
        self.lock_state().writes
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, CheckpointState> {
        match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Writes a global-best snapshot unless the configured interval has not
    /// elapsed yet.
    #[must_use]
    pub fn write_best(&self, snapshot: &RouteSnapshot) -> Option<CheckpointStatus> {
        if !self.config.on_best && self.config.interval_ms == 0 {
            return None;
        }
        if self.config.interval_ms > 0 {
            let interval = Duration::from_millis(self.config.interval_ms);
            let too_soon = {
                let state = self.lock_state();
                state
                    .last_write
                    .is_some_and(|last| last.elapsed() < interval)
            };
            if too_soon {
                return None;
            }
        }
        self.write_snapshot(
            &snapshot.traces,
            &snapshot.vias,
            snapshot.routed,
            snapshot.connections,
            snapshot.round,
            snapshot.pass,
            "running",
            None,
            snapshot.elapsed_ms,
            None,
        )
    }

    /// Writes the terminal snapshot and sidecar. Hard cancellation keeps the
    /// previous checkpoint files untouched and only updates the sidecar when a
    /// checkpoint exists.
    #[expect(
        clippy::too_many_arguments,
        reason = "the terminal write combines retained geometry, status and DRC"
    )]
    #[must_use]
    pub fn finalize(
        &self,
        traces: &[Trace],
        vias: &[Via],
        routed: usize,
        connections: usize,
        status: &str,
        stop_reason: Option<&str>,
        round: Option<u32>,
        pass: Option<u32>,
        elapsed_ms: u64,
        report: Option<&DrcReport>,
    ) -> Option<CheckpointStatus> {
        if status == "cancelled" {
            let state = self.lock_state();
            let mut previous = state.last_status.clone()?;
            drop(state);
            previous.status = status.to_string();
            previous.updated_at_ms = unix_millis();
            if let Err(error) = write_sidecar(&self.config, &previous, stop_reason) {
                self.lock_state().last_error = Some(error);
                return None;
            }
            let mut state = self.lock_state();
            state.last_status = Some(previous.clone());
            return Some(previous);
        }
        self.write_snapshot(
            traces,
            vias,
            routed,
            connections,
            round,
            pass,
            status,
            stop_reason,
            elapsed_ms,
            report,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "one snapshot write records both geometry and sidecar metadata"
    )]
    fn write_snapshot(
        &self,
        traces: &[Trace],
        vias: &[Via],
        routed: usize,
        connections: usize,
        round: Option<u32>,
        pass: Option<u32>,
        status: &str,
        stop_reason: Option<&str>,
        elapsed_ms: u64,
        report: Option<&DrcReport>,
    ) -> Option<CheckpointStatus> {
        let ses_text = ses::write_ses(&self.board, traces, vias, &self.session_name);
        let checkpoint_report = if self.config.drc {
            Some(report.cloned().unwrap_or_else(|| {
                let mut report = drc::check_board_with_options(
                    &self.board,
                    traces,
                    vias,
                    self.copper_to_edge,
                    &self.config.dfm,
                );
                report.scope_ignored_classes_with_intent(
                    &self.board,
                    &self.config.ignore_net_classes,
                    &self.config.routing_intent,
                );
                report
            }))
        } else {
            None
        };
        let drc_violations = checkpoint_report
            .as_ref()
            .map(|report| report.violations.len());
        let result = (|| -> Result<CheckpointStatus, String> {
            write_bytes_atomic(&self.config.output, ses_text.as_bytes())?;
            if let (Some(path), Some(report)) = (
                self.config.drc_output.as_deref(),
                checkpoint_report.as_ref(),
            ) {
                write_bytes_atomic(path, report.to_json().as_bytes())?;
            }
            let checkpoint_status = CheckpointStatus {
                session_path: self.config.output.display().to_string(),
                drc_path: self
                    .config
                    .drc_output
                    .as_ref()
                    .filter(|_| checkpoint_report.is_some())
                    .map(|path| path.display().to_string()),
                status: status.to_string(),
                routed,
                connections,
                round,
                pass,
                elapsed_ms,
                updated_at_ms: unix_millis(),
                drc_violations,
            };
            write_sidecar(&self.config, &checkpoint_status, stop_reason)?;
            Ok(checkpoint_status)
        })();
        match result {
            Ok(checkpoint_status) => {
                let mut state = self.lock_state();
                state.last_write = Some(Instant::now());
                state.last_status = Some(checkpoint_status.clone());
                state.last_error = None;
                state.writes = state.writes.saturating_add(1);
                Some(checkpoint_status)
            }
            Err(error) => {
                self.lock_state().last_error = Some(error);
                None
            }
        }
    }
}

fn unix_millis() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

fn write_sidecar(
    config: &CheckpointConfig,
    status: &CheckpointStatus,
    stop_reason: Option<&str>,
) -> Result<(), String> {
    let value = json!({
        "job_id": config.job_id,
        "status": status.status,
        "round": status.round,
        "pass": status.pass,
        "routed": status.routed,
        "connections": status.connections,
        "elapsed_ms": status.elapsed_ms,
        "updated_at": status.updated_at_ms,
        "stop_reason": stop_reason,
        "drc_violations": status.drc_violations,
        "session": status.session_path,
        "drc": status.drc_path,
    });
    let text = serde_json::to_vec_pretty(&value)
        .map_err(|error| format!("serialize checkpoint sidecar: {error}"))?;
    write_bytes_atomic(&config.sidecar_path(), &text)
}

/// Replaces a file atomically by writing a sibling temporary file, syncing it
/// and renaming it over the destination.
///
/// # Errors
///
/// Returns a human-readable I/O error when the temporary file cannot be
/// written, synced or renamed.
pub fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    let file_name = path
        .file_name()
        .ok_or_else(|| format!("invalid output path {}", path.display()))?;
    let mut temp_name = file_name.to_os_string();
    temp_name.push(format!(
        ".tmp-{}-{}",
        std::process::id(),
        TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let temp_path = parent.map_or_else(|| PathBuf::from(&temp_name), |dir| dir.join(&temp_name));
    let write_result = (|| -> Result<(), String> {
        let mut file = File::create(&temp_path)
            .map_err(|error| format!("cannot create {}: {error}", temp_path.display()))?;
        file.write_all(bytes)
            .map_err(|error| format!("cannot write {}: {error}", temp_path.display()))?;
        file.sync_all()
            .map_err(|error| format!("cannot sync {}: {error}", temp_path.display()))?;
        drop(file);
        fs::rename(&temp_path, path)
            .map_err(|error| format!("cannot replace {}: {error}", path.display()))
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    write_result
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{Duration, Instant};

    use crate::dfm::DfmOptions;
    use crate::geom::Point;
    use crate::model::{Board, Layer, NetClass, Resolution, Unit};

    use super::{CheckpointConfig, CheckpointWriter, RouteSnapshot};

    fn empty_board() -> Board {
        Board {
            name: "checkpoint-test".to_string(),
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
            classes: vec![NetClass {
                name: "default".to_string(),
                width: 100,
                clearance: 100,
                nets: Vec::new(),
                explicit_clearance: false,
                use_via: None,
                via_drill: None,
            }],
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

    fn temp_dir(name: &str) -> Result<std::path::PathBuf, String> {
        let dir = std::env::temp_dir().join(format!(
            "rurouting-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
        Ok(dir)
    }

    fn snapshot(routed: usize, round: u32, pass: u32) -> RouteSnapshot {
        RouteSnapshot {
            traces: Vec::new(),
            vias: Vec::new(),
            connections: 3,
            routed,
            round: Some(round),
            pass: Some(pass),
            elapsed_ms: 12,
        }
    }

    #[test]
    fn interval_throttles_on_best_writes_across_passes() -> Result<(), String> {
        let dir = temp_dir("checkpoint-interval")?;
        let output = dir.join("live.ses");
        let writer = CheckpointWriter::new(
            &empty_board(),
            "demo".to_string(),
            0,
            CheckpointConfig {
                on_best: true,
                interval_ms: 1_000,
                drc: false,
                output: output.clone(),
                drc_output: None,
                job_id: None,
                dfm: DfmOptions::default(),
                ignore_net_classes: Vec::new(),
                routing_intent: crate::intent::RoutingIntent::default(),
            },
        );
        assert!(writer.write_best(&snapshot(1, 1, 1)).is_some());
        assert!(
            writer.write_best(&snapshot(2, 1, 2)).is_none(),
            "a second best gain inside the interval must be throttled"
        );
        {
            let mut state = writer.lock_state();
            let now = Instant::now();
            state.last_write = Some(now.checked_sub(Duration::from_secs(2)).unwrap_or(now));
        }
        assert!(
            writer.write_best(&snapshot(2, 1, 2)).is_some(),
            "a best gain after the interval must be written"
        );
        let status = writer
            .lock_state()
            .last_status
            .clone()
            .ok_or_else(|| "last checkpoint status missing".to_string())?;
        assert_eq!(status.round, Some(1));
        assert_eq!(status.pass, Some(2));
        assert_eq!(status.routed, 2);
        fs::remove_dir_all(&dir).map_err(|error| error.to_string())?;
        Ok(())
    }

    #[test]
    fn finalize_uses_explicit_round_and_pass_without_a_prior_checkpoint() -> Result<(), String> {
        let dir = temp_dir("checkpoint-finalize")?;
        let output = dir.join("live.ses");
        let writer = CheckpointWriter::new(
            &empty_board(),
            "demo".to_string(),
            0,
            CheckpointConfig {
                on_best: false,
                interval_ms: 0,
                drc: false,
                output: output.clone(),
                drc_output: None,
                job_id: Some("job-1".to_string()),
                dfm: DfmOptions::default(),
                ignore_net_classes: Vec::new(),
                routing_intent: crate::intent::RoutingIntent::default(),
            },
        );
        assert!(
            writer.write_best(&snapshot(1, 1, 1)).is_none(),
            "disabled checkpoint triggers must not write"
        );
        let status = writer
            .finalize(
                &[],
                &[],
                2,
                3,
                "completed",
                None,
                Some(4),
                Some(2),
                99,
                None,
            )
            .ok_or_else(|| "terminal checkpoint missing".to_string())?;
        assert_eq!(status.round, Some(4));
        assert_eq!(status.pass, Some(2));
        let sidecar_text = fs::read_to_string(output.with_file_name("live.ses.status.json"))
            .map_err(|error| error.to_string())?;
        let sidecar: serde_json::Value =
            serde_json::from_str(&sidecar_text).map_err(|error| error.to_string())?;
        assert_eq!(sidecar.get("round"), Some(&serde_json::json!(4)));
        assert_eq!(sidecar.get("pass"), Some(&serde_json::json!(2)));
        assert_eq!(sidecar.get("routed"), Some(&serde_json::json!(2)));
        assert_eq!(sidecar.get("connections"), Some(&serde_json::json!(3)));
        fs::remove_dir_all(&dir).map_err(|error| error.to_string())?;
        Ok(())
    }
}
