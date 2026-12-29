//! Startup configuration for the rurouting MCP server.
//!
//! Server configuration is optional. Values come from built-in defaults, an
//! optional `rurouting-server/1` JSON file and explicit CLI flags; CLI flags
//! take precedence over the file.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

const SERVER_SCHEMA: &str = "rurouting-server/1";
/// Maximum accepted size of a `rurouting-server/1` file.
pub const MAX_SERVER_CONFIG_BYTES: u64 = 64 * 1024;

/// Logging threshold configured for the MCP server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    /// Only errors.
    Error,
    /// Warnings and errors.
    Warn,
    /// Informational messages, warnings and errors.
    Info,
    /// Debug messages and above.
    Debug,
    /// Trace messages and above.
    Trace,
}

impl LogLevel {
    fn parse(value: &str) -> Result<Self, String> {
        match value.to_ascii_lowercase().as_str() {
            "error" => Ok(Self::Error),
            "warn" | "warning" => Ok(Self::Warn),
            "info" => Ok(Self::Info),
            "debug" => Ok(Self::Debug),
            "trace" => Ok(Self::Trace),
            other => Err(format!(
                "server log_level must be error, warn, info, debug or trace (got '{other}')"
            )),
        }
    }

    /// Stable lower-case name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        }
    }
}

/// Effective process-wide limits and HTTP behavior for one MCP server.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Optional HTTP listen address; `None` uses stdio.
    pub http: Option<String>,
    /// Maximum simultaneous HTTP connections.
    pub max_connections: usize,
    /// Maximum request body size in bytes.
    pub max_body_bytes: usize,
    /// Maximum request header block size in bytes.
    pub max_header_bytes: usize,
    /// Read/write timeout for an HTTP connection in seconds.
    pub socket_timeout_seconds: u64,
    /// Maximum concurrently running jobs.
    pub max_active_jobs: usize,
    /// Maximum jobs waiting behind the active slots.
    pub max_queue_length: usize,
    /// Maximum worker threads reserved across all active jobs.
    pub max_total_threads: usize,
    /// Soft memory admission budget across active jobs, in MiB.
    pub max_total_memory_mb: Option<usize>,
    /// Hard ceiling for a job's wall-clock budget, in milliseconds.
    pub max_job_time_budget_ms: Option<u64>,
    /// Default job wall-clock budget applied when a job omits one.
    pub default_job_time_budget_ms: Option<u64>,
    /// Logging threshold.
    pub log_level: LogLevel,
    /// Minimum interval between `info` routing progress heartbeats, in
    /// milliseconds; 0 disables time-based heartbeats.
    pub log_progress_interval_ms: u64,
    /// Maximum retained async jobs in memory, including finished jobs.
    pub max_retained_jobs: usize,
    /// Root directory for hosted per-job artifacts; artifact jobs are rejected
    /// when this is unset.
    pub artifact_dir: Option<PathBuf>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            http: None,
            max_connections: 32,
            max_body_bytes: 32 * 1024 * 1024,
            max_header_bytes: 64 * 1024,
            socket_timeout_seconds: 30,
            max_active_jobs: 4,
            max_queue_length: 16,
            max_total_threads: std::thread::available_parallelism()
                .map_or(1, std::num::NonZeroUsize::get),
            max_total_memory_mb: None,
            max_job_time_budget_ms: None,
            default_job_time_budget_ms: None,
            log_level: LogLevel::Info,
            log_progress_interval_ms: 60_000,
            max_retained_jobs: 256,
            artifact_dir: None,
        }
    }
}

impl ServerConfig {
    /// Loads and strictly validates an optional server configuration file.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error for I/O, JSON, schema, type, unknown-key
    /// or range failures.
    pub fn load(path: &Path) -> Result<Self, String> {
        let file = File::open(path)
            .map_err(|error| format!("cannot open server config {}: {error}", path.display()))?;
        let mut bytes = Vec::new();
        file.take(MAX_SERVER_CONFIG_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("cannot read server config {}: {error}", path.display()))?;
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_SERVER_CONFIG_BYTES {
            return Err(format!(
                "server config {} exceeds the {MAX_SERVER_CONFIG_BYTES}-byte limit",
                path.display()
            ));
        }
        let text = String::from_utf8(bytes)
            .map_err(|error| format!("server config {} is not UTF-8: {error}", path.display()))?;
        let value: Value = serde_json::from_str(&text).map_err(|error| {
            format!(
                "server config {} is not valid JSON: {error}",
                path.display()
            )
        })?;
        let mut config = Self::from_json(&value)?;
        config.http = match config.http.take() {
            Some(http) if http.trim().is_empty() => {
                return Err("server config 'http' must not be empty".to_string());
            }
            other => other,
        };
        Ok(config)
    }

    /// Parses one already-decoded server configuration JSON value.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error for an unsupported schema, unknown key,
    /// wrong type or out-of-range value.
    pub fn from_json(value: &Value) -> Result<Self, String> {
        let object = value
            .as_object()
            .ok_or_else(|| "server config must be a JSON object".to_string())?;
        reject_unknown_keys(
            object,
            &[
                "schema",
                "http",
                "max_connections",
                "max_body_bytes",
                "max_header_bytes",
                "socket_timeout_seconds",
                "max_active_jobs",
                "max_queue_length",
                "max_total_threads",
                "max_total_memory_mb",
                "max_job_time_budget_ms",
                "default_job_time_budget_ms",
                "log_level",
                "log_progress_interval_ms",
                "max_retained_jobs",
                "artifact_dir",
            ],
            "server config",
        )?;
        let schema = object
            .get("schema")
            .and_then(Value::as_str)
            .ok_or_else(|| "server config requires string 'schema'".to_string())?;
        if schema != SERVER_SCHEMA {
            return Err(format!(
                "unsupported server config schema '{schema}'; expected '{SERVER_SCHEMA}'"
            ));
        }
        let mut config = Self::default();
        if let Some(http) = optional_string(object, "http", "server config")? {
            if http.trim().is_empty() {
                return Err("server config 'http' must not be empty".to_string());
            }
            config.http = Some(http);
        }
        if let Some(value) = optional_usize(object, "max_connections", "server config")? {
            config.max_connections = value;
        }
        if let Some(value) = optional_usize(object, "max_body_bytes", "server config")? {
            config.max_body_bytes = value;
        }
        if let Some(value) = optional_usize(object, "max_header_bytes", "server config")? {
            config.max_header_bytes = value;
        }
        if let Some(value) = optional_u64(object, "socket_timeout_seconds", "server config")? {
            config.socket_timeout_seconds = value;
        }
        if let Some(value) = optional_usize(object, "max_active_jobs", "server config")? {
            config.max_active_jobs = value;
        }
        if let Some(value) = optional_usize(object, "max_queue_length", "server config")? {
            config.max_queue_length = value;
        }
        if let Some(value) = optional_usize(object, "max_total_threads", "server config")? {
            config.max_total_threads = value;
        }
        if let Some(value) = optional_usize(object, "max_total_memory_mb", "server config")? {
            config.max_total_memory_mb = Some(value);
        }
        if let Some(value) = optional_u64(object, "max_job_time_budget_ms", "server config")? {
            config.max_job_time_budget_ms = Some(value);
        }
        if let Some(value) = optional_u64(object, "default_job_time_budget_ms", "server config")? {
            config.default_job_time_budget_ms = Some(value);
        }
        if let Some(level) = optional_string(object, "log_level", "server config")? {
            config.log_level = LogLevel::parse(&level)?;
        }
        if let Some(value) = optional_u64(object, "log_progress_interval_ms", "server config")? {
            config.log_progress_interval_ms = value;
        }
        if let Some(value) = optional_usize(object, "max_retained_jobs", "server config")? {
            config.max_retained_jobs = value;
        }
        if let Some(value) = optional_string(object, "artifact_dir", "server config")? {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Err("server config 'artifact_dir' must not be empty".to_string());
            }
            config.artifact_dir = Some(PathBuf::from(trimmed));
        }
        config.validate()?;
        Ok(config)
    }

    /// Applies explicit CLI overrides in place and validates the result.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error when an override is out of range.
    pub fn apply_overrides(&mut self, overrides: &ServerConfigOverrides) -> Result<(), String> {
        if let Some(http) = &overrides.http {
            if http.trim().is_empty() {
                return Err("--http must not be empty".to_string());
            }
            self.http = Some(http.clone());
        }
        if let Some(value) = overrides.max_connections {
            self.max_connections = value;
        }
        if let Some(value) = overrides.max_body_bytes {
            self.max_body_bytes = value;
        }
        if let Some(value) = overrides.max_header_bytes {
            self.max_header_bytes = value;
        }
        if let Some(value) = overrides.socket_timeout_seconds {
            self.socket_timeout_seconds = value;
        }
        if let Some(value) = overrides.max_active_jobs {
            self.max_active_jobs = value;
        }
        if let Some(value) = overrides.max_queue_length {
            self.max_queue_length = value;
        }
        if let Some(value) = overrides.max_total_threads {
            self.max_total_threads = value;
        }
        if let Some(value) = overrides.max_total_memory_mb {
            self.max_total_memory_mb = Some(value);
        }
        if let Some(value) = overrides.max_job_time_budget_ms {
            self.max_job_time_budget_ms = Some(value);
        }
        if let Some(value) = overrides.default_job_time_budget_ms {
            self.default_job_time_budget_ms = Some(value);
        }
        if let Some(level) = overrides.log_level {
            self.log_level = level;
        }
        if let Some(value) = overrides.log_progress_interval_ms {
            self.log_progress_interval_ms = value;
        }
        if let Some(value) = overrides.max_retained_jobs {
            self.max_retained_jobs = value;
        }
        if let Some(value) = &overrides.artifact_dir {
            if value.as_os_str().is_empty() {
                return Err("--artifact-dir must not be empty".to_string());
            }
            self.artifact_dir = Some(value.clone());
        }
        self.validate()
    }

    /// Validates ranges and cross-field constraints.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error when a value is zero or inconsistent.
    pub fn validate(&self) -> Result<(), String> {
        for (name, value) in [
            ("max_connections", self.max_connections),
            ("max_body_bytes", self.max_body_bytes),
            ("max_header_bytes", self.max_header_bytes),
            ("max_active_jobs", self.max_active_jobs),
            ("max_total_threads", self.max_total_threads),
            ("max_retained_jobs", self.max_retained_jobs),
        ] {
            if value == 0 {
                return Err(format!("server config '{name}' must be at least 1"));
            }
        }
        if self.socket_timeout_seconds == 0 {
            return Err("server config 'socket_timeout_seconds' must be at least 1".to_string());
        }
        if self.max_total_memory_mb == Some(0) {
            return Err("server config 'max_total_memory_mb' must be at least 1".to_string());
        }
        if self.max_job_time_budget_ms == Some(0) {
            return Err("server config 'max_job_time_budget_ms' must be at least 1".to_string());
        }
        if self.default_job_time_budget_ms == Some(0) {
            return Err(
                "server config 'default_job_time_budget_ms' must be at least 1".to_string(),
            );
        }
        if let (Some(default), Some(max)) =
            (self.default_job_time_budget_ms, self.max_job_time_budget_ms)
            && default > max
        {
            return Err(format!(
                "server config default_job_time_budget_ms ({default}) exceeds max_job_time_budget_ms ({max})"
            ));
        }
        if let Some(artifact_dir) = &self.artifact_dir
            && artifact_dir.as_os_str().is_empty()
        {
            return Err("server config 'artifact_dir' must not be empty".to_string());
        }
        Ok(())
    }

    /// Returns whether a message at `level` should be logged.
    #[must_use]
    pub fn log_enabled(&self, level: LogLevel) -> bool {
        level <= self.log_level
    }
}

/// Explicit CLI overrides applied after the optional config file.
#[derive(Debug, Clone, Default)]
pub struct ServerConfigOverrides {
    /// Listen address override.
    pub http: Option<String>,
    /// HTTP connection cap override.
    pub max_connections: Option<usize>,
    /// Body size cap override.
    pub max_body_bytes: Option<usize>,
    /// Header size cap override.
    pub max_header_bytes: Option<usize>,
    /// Socket timeout override.
    pub socket_timeout_seconds: Option<u64>,
    /// Active job cap override.
    pub max_active_jobs: Option<usize>,
    /// Queue length override.
    pub max_queue_length: Option<usize>,
    /// Global thread budget override.
    pub max_total_threads: Option<usize>,
    /// Global memory budget override.
    pub max_total_memory_mb: Option<usize>,
    /// Maximum job time budget override.
    pub max_job_time_budget_ms: Option<u64>,
    /// Default job time budget override.
    pub default_job_time_budget_ms: Option<u64>,
    /// Log level override.
    pub log_level: Option<LogLevel>,
    /// Log progress interval override.
    pub log_progress_interval_ms: Option<u64>,
    /// Retained job cap override.
    pub max_retained_jobs: Option<usize>,
    /// Hosted artifact root override.
    pub artifact_dir: Option<PathBuf>,
}

/// Parsed MCP subcommand arguments before combining with a config file.
#[derive(Debug, Default)]
pub struct McpArguments {
    /// Optional server configuration file.
    pub config: Option<PathBuf>,
    /// CLI overrides that take precedence over the file.
    pub overrides: ServerConfigOverrides,
}

/// Parses `rurouting mcp` arguments except `--help`.
///
/// # Errors
///
/// Returns a human-readable error for an unknown option or malformed value.
pub fn parse_mcp_arguments(args: &[String]) -> Result<McpArguments, String> {
    let mut parsed = McpArguments::default();
    let mut index = 0_usize;
    while index < args.len() {
        let argument = args[index].as_str();
        let (name, inline) = if let Some(value) = argument.strip_prefix("--") {
            match value.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (value, None),
            }
        } else {
            return Err(format!("unknown argument '{argument}'"));
        };
        let mut value = |name: &str| -> Result<String, String> {
            if let Some(value) = inline {
                Ok(value.to_string())
            } else {
                let Some(value) = args.get(index + 1) else {
                    return Err(format!("--{name} needs a value"));
                };
                index += 1;
                Ok(value.clone())
            }
        };
        match name {
            "http" | "listen" => parsed.overrides.http = Some(value(name)?),
            "config" => parsed.config = Some(PathBuf::from(value(name)?)),
            "max-connections" => {
                parsed.overrides.max_connections = Some(parse_usize(&value(name)?, name)?);
            }
            "max-body-bytes" => {
                parsed.overrides.max_body_bytes = Some(parse_usize(&value(name)?, name)?);
            }
            "max-header-bytes" => {
                parsed.overrides.max_header_bytes = Some(parse_usize(&value(name)?, name)?);
            }
            "socket-timeout-seconds" => {
                parsed.overrides.socket_timeout_seconds = Some(parse_u64(&value(name)?, name)?);
            }
            "max-active-jobs" => {
                parsed.overrides.max_active_jobs = Some(parse_usize(&value(name)?, name)?);
            }
            "max-queue-length" => {
                parsed.overrides.max_queue_length = Some(parse_usize(&value(name)?, name)?);
            }
            "max-total-threads" => {
                parsed.overrides.max_total_threads = Some(parse_usize(&value(name)?, name)?);
            }
            "max-total-memory-mb" => {
                parsed.overrides.max_total_memory_mb = Some(parse_usize(&value(name)?, name)?);
            }
            "max-job-time-budget-ms" => {
                parsed.overrides.max_job_time_budget_ms = Some(parse_u64(&value(name)?, name)?);
            }
            "default-job-time-budget-ms" => {
                parsed.overrides.default_job_time_budget_ms = Some(parse_u64(&value(name)?, name)?);
            }
            "log-level" => {
                parsed.overrides.log_level = Some(LogLevel::parse(&value(name)?)?);
            }
            "log-progress-interval-ms" => {
                parsed.overrides.log_progress_interval_ms = Some(parse_u64(&value(name)?, name)?);
            }
            "max-retained-jobs" => {
                parsed.overrides.max_retained_jobs = Some(parse_usize(&value(name)?, name)?);
            }
            "artifact-dir" => {
                let raw = value(name)?;
                if raw.trim().is_empty() {
                    return Err("--artifact-dir must not be empty".to_string());
                }
                parsed.overrides.artifact_dir = Some(PathBuf::from(raw));
            }
            other => return Err(format!("unknown argument '--{other}'")),
        }
        index += 1;
    }
    Ok(parsed)
}

fn parse_usize(value: &str, name: &str) -> Result<usize, String> {
    value
        .parse::<usize>()
        .map_err(|_| format!("--{name} must be a non-negative integer"))
}

fn parse_u64(value: &str, name: &str) -> Result<u64, String> {
    value
        .parse::<u64>()
        .map_err(|_| format!("--{name} must be a non-negative integer"))
}

fn reject_unknown_keys(
    object: &Map<String, Value>,
    allowed: &[&str],
    context: &str,
) -> Result<(), String> {
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("unknown {context} field '{key}'"));
        }
    }
    Ok(())
}

fn optional_string(
    object: &Map<String, Value>,
    key: &str,
    context: &str,
) -> Result<Option<String>, String> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(format!("{context} '{key}' must be a string")),
    }
}

fn optional_usize(
    object: &Map<String, Value>,
    key: &str,
    context: &str,
) -> Result<Option<usize>, String> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .and_then(|number| usize::try_from(number).ok())
            .map(Some)
            .ok_or_else(|| format!("{context} '{key}' must be a non-negative integer")),
    }
}

fn optional_u64(
    object: &Map<String, Value>,
    key: &str,
    context: &str,
) -> Result<Option<u64>, String> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("{context} '{key}' must be a non-negative integer")),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{LogLevel, ServerConfig, ServerConfigOverrides, parse_mcp_arguments};

    #[test]
    fn parses_defaults_and_cli_overrides() -> Result<(), String> {
        let mut config = ServerConfig::from_json(&json!({
            "schema": "rurouting-server/1",
            "http": "127.0.0.1:8765",
            "max_active_jobs": 2,
            "max_queue_length": 4,
            "max_total_threads": 16,
            "max_total_memory_mb": 8192,
            "max_job_time_budget_ms": 600_000,
            "default_job_time_budget_ms": 300_000,
            "log_level": "debug",
            "log_progress_interval_ms": 15_000,
            "max_retained_jobs": 32,
            "artifact_dir": "/tmp/rurouting-artifacts",
        }))?;
        assert_eq!(config.http.as_deref(), Some("127.0.0.1:8765"));
        assert_eq!(config.max_active_jobs, 2);
        assert_eq!(config.max_queue_length, 4);
        assert_eq!(config.log_level, LogLevel::Debug);
        assert_eq!(config.log_progress_interval_ms, 15_000);
        assert_eq!(config.max_retained_jobs, 32);
        assert_eq!(
            config.artifact_dir.as_deref(),
            Some(std::path::Path::new("/tmp/rurouting-artifacts"))
        );
        let parsed = parse_mcp_arguments(&[
            "--config".to_string(),
            "server.json".to_string(),
            "--max-active-jobs=3".to_string(),
            "--log-level".to_string(),
            "warn".to_string(),
            "--max-total-memory-mb".to_string(),
            "4096".to_string(),
            "--log-progress-interval-ms".to_string(),
            "5000".to_string(),
            "--max-retained-jobs".to_string(),
            "64".to_string(),
            "--artifact-dir".to_string(),
            "/tmp/artifacts".to_string(),
        ])?;
        assert_eq!(
            parsed.config.as_deref(),
            Some(std::path::Path::new("server.json"))
        );
        assert_eq!(parsed.overrides.max_active_jobs, Some(3));
        assert_eq!(parsed.overrides.log_level, Some(LogLevel::Warn));
        assert_eq!(parsed.overrides.max_total_memory_mb, Some(4096));
        assert_eq!(parsed.overrides.log_progress_interval_ms, Some(5000));
        assert_eq!(parsed.overrides.max_retained_jobs, Some(64));
        assert_eq!(
            parsed.overrides.artifact_dir.as_deref(),
            Some(std::path::Path::new("/tmp/artifacts"))
        );
        config.apply_overrides(&ServerConfigOverrides {
            max_active_jobs: Some(3),
            log_level: Some(LogLevel::Warn),
            log_progress_interval_ms: Some(5000),
            max_retained_jobs: Some(64),
            artifact_dir: Some(std::path::PathBuf::from("/tmp/artifacts")),
            ..ServerConfigOverrides::default()
        })?;
        assert_eq!(config.max_active_jobs, 3);
        assert_eq!(config.log_level, LogLevel::Warn);
        assert_eq!(config.log_progress_interval_ms, 5000);
        assert_eq!(config.max_retained_jobs, 64);
        assert_eq!(
            config.artifact_dir.as_deref(),
            Some(std::path::Path::new("/tmp/artifacts"))
        );
        Ok(())
    }

    #[test]
    fn rejects_unknown_schema_types_and_ranges() {
        for value in [
            json!({"schema": "rurouting-server/2"}),
            json!({"schema": "rurouting-server/1", "token": "secret"}),
            json!({"schema": "rurouting-server/1", "max_active_jobs": 0}),
            json!({"schema": "rurouting-server/1", "max_queue_length": -1}),
            json!({"schema": "rurouting-server/1", "max_connections": "8"}),
            json!({
                "schema": "rurouting-server/1",
                "max_job_time_budget_ms": 1000,
                "default_job_time_budget_ms": 2000
            }),
            json!({"schema": "rurouting-server/1", "log_level": "verbose"}),
            json!({"schema": "rurouting-server/1", "max_total_threads": 1.5}),
            json!({"schema": "rurouting-server/1", "artifact_dir": "  "}),
        ] {
            assert!(
                ServerConfig::from_json(&value).is_err(),
                "expected rejection: {value}"
            );
        }
    }

    #[test]
    fn rejects_bad_cli_arguments() {
        for arguments in [
            vec!["--unknown".to_string()],
            vec!["--max-active-jobs".to_string()],
            vec!["--max-active-jobs=abc".to_string()],
            vec!["--artifact-dir".to_string()],
            vec!["--artifact-dir=".to_string()],
        ] {
            assert!(parse_mcp_arguments(&arguments).is_err());
        }
        let mut config = ServerConfig::default();
        assert!(
            config
                .apply_overrides(&ServerConfigOverrides {
                    max_total_memory_mb: Some(0),
                    ..ServerConfigOverrides::default()
                })
                .is_err()
        );
    }
}
