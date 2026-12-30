//! Routing intent for nets that are deliberately not routed.
//!
//! `routing-intent.json` (schema `easyeda-routing-intent/1`) separates two
//! kinds of fixed physical copper:
//!
//! * `pourNets`: nets deferred to a top/bottom copper pour (closed later by
//!   stitching vias). They must not become routing connections or be listed as
//!   unrouted, but their pads remain obstacles and take part in real DRC.
//! * `fixedObstacleNets`: fixed physical obstacles with no connection target.
//!   They create no connections and are not reported as failed, while their
//!   geometric DRC stays visible.
//!
//! The sentinel net [`NO_CONNECT_OBSTACLE_NET`] is always treated as a fixed
//! obstacle even when no intent file names it.

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::model::{Board, Diagnostic};

/// Schema identifier for the `easyeda-routing-intent/1` file format.
pub const ROUTING_INTENT_SCHEMA: &str = "easyeda-routing-intent/1";
/// Tool-native alias accepted by the parser.
pub const ROUTING_INTENT_SCHEMA_ALIAS: &str = "rurouting-routing-intent/1";
/// Net that is always a fixed no-connect physical obstacle.
pub const NO_CONNECT_OBSTACLE_NET: &str = "__ROUTING_NO_NET_OBSTACLES__";
/// The only supported `routerAction` value.
pub const DO_NOT_ROUTE_ACTION: &str = "do-not-route";
/// Conventional file name for the routing-intent sidecar.
pub const ROUTING_INTENT_FILE_NAME: &str = "routing-intent.json";

/// Returns true when `path` is a routing-intent sidecar rather than a design
/// or a `KiCad` supplemental file.
#[must_use]
pub fn is_routing_intent_path(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "routing-intent.json" | "routing_intent.json"
    ) || lower.ends_with(".routing-intent.json")
        || lower.ends_with(".routing_intent.json")
}

/// One net entry in the intent file (preserving the input metadata).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntentNet {
    /// Net name; must match a net in the board.
    pub net: String,
    /// Requested router action; only `do-not-route` is supported.
    pub router_action: String,
    /// Connection method metadata, for example a pour description.
    pub connection: Option<String>,
    /// Unrouted-status metadata, for example `deferred-intentional-pour`.
    pub unrouted_status: Option<String>,
    /// DRC policy metadata, for example `physical-copper-remains-visible`.
    pub drc: Option<String>,
}

impl IntentNet {
    /// Returns the canonical JSON object for this entry.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut object = Map::new();
        object.insert("net".to_string(), json!(self.net));
        object.insert("routerAction".to_string(), json!(self.router_action));
        if let Some(connection) = &self.connection {
            object.insert("connection".to_string(), json!(connection));
        }
        if let Some(status) = &self.unrouted_status {
            object.insert("unroutedStatus".to_string(), json!(status));
        }
        if let Some(drc) = &self.drc {
            object.insert("drc".to_string(), json!(drc));
        }
        Value::Object(object)
    }
}

/// Parsed routing intent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RoutingIntent {
    /// Input schema identifier, when an intent file or inline object was used.
    pub schema: Option<String>,
    /// Nets deferred to a copper pour.
    pub pour_nets: Vec<IntentNet>,
    /// Fixed physical obstacle nets with no connection target.
    pub fixed_obstacle_nets: Vec<IntentNet>,
}

impl RoutingIntent {
    /// Parses `routing-intent.json` text.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error for invalid JSON, an unsupported schema,
    /// malformed entries, duplicate net roles or an unsupported router action.
    pub fn parse_str(text: &str, source: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(text)
            .map_err(|error| format!("{source} is not valid JSON: {error}"))?;
        Self::parse_value(&value, source)
    }

    /// Parses an already-decoded intent object (for example from an inline MCP
    /// argument).
    ///
    /// # Errors
    ///
    /// Returns a human-readable error for a missing or unsupported schema,
    /// malformed entries, duplicate net roles or an unsupported router action.
    pub fn parse_value(value: &Value, source: &str) -> Result<Self, String> {
        let object = value
            .as_object()
            .ok_or_else(|| format!("{source} must be a JSON object"))?;
        let schema = object
            .get("schema")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{source} is missing a string 'schema'"))?;
        if schema != ROUTING_INTENT_SCHEMA && schema != ROUTING_INTENT_SCHEMA_ALIAS {
            return Err(format!(
                "{source} has unsupported schema {schema:?}; expected {ROUTING_INTENT_SCHEMA:?}"
            ));
        }
        let pour_nets = parse_net_list(object.get("pourNets"), "pourNets", source)?;
        let fixed_obstacle_nets =
            parse_net_list(object.get("fixedObstacleNets"), "fixedObstacleNets", source)?;
        let intent = Self {
            schema: Some(schema.to_string()),
            pour_nets,
            fixed_obstacle_nets,
        };
        intent.validate_unique(source)?;
        Ok(intent)
    }

    fn validate_unique(&self, source: &str) -> Result<(), String> {
        let mut seen = BTreeSet::new();
        for (field, entries) in [
            ("pourNets", &self.pour_nets),
            ("fixedObstacleNets", &self.fixed_obstacle_nets),
        ] {
            for entry in entries {
                if !seen.insert(entry.net.as_str()) {
                    return Err(format!(
                        "{source}: net '{}' appears more than once in routing intent ({field})",
                        entry.net,
                    ));
                }
            }
        }
        Ok(())
    }

    /// Returns true when an intent file or inline object was supplied.
    #[must_use]
    pub fn is_declared(&self) -> bool {
        self.schema.is_some()
    }

    /// Returns true when `net` is declared as a pour-deferred net.
    #[must_use]
    pub fn is_pour_deferred(&self, net: &str) -> bool {
        self.pour_nets.iter().any(|entry| entry.net == net)
    }

    /// Returns true when `net` is a fixed physical obstacle with no connection
    /// target. The sentinel [`NO_CONNECT_OBSTACLE_NET`] is always included.
    #[must_use]
    pub fn is_fixed_obstacle(&self, net: &str) -> bool {
        net == NO_CONNECT_OBSTACLE_NET
            || self
                .fixed_obstacle_nets
                .iter()
                .any(|entry| entry.net == net)
    }

    /// Returns true when `net` must not be an automatic routing target.
    #[must_use]
    pub fn is_do_not_route(&self, net: &str) -> bool {
        self.is_pour_deferred(net) || self.is_fixed_obstacle(net)
    }

    /// Returns every net name that must stay in real DRC even when its class
    /// is also listed in `ignore_net_classes`. The sentinel is included
    /// unconditionally; passing an absent name to DRC scoping is harmless.
    #[must_use]
    pub fn physical_net_names(&self) -> Vec<String> {
        let mut names = BTreeSet::new();
        for entry in &self.pour_nets {
            names.insert(entry.net.clone());
        }
        for entry in &self.fixed_obstacle_nets {
            names.insert(entry.net.clone());
        }
        names.insert(NO_CONNECT_OBSTACLE_NET.to_string());
        names.into_iter().collect()
    }

    /// Returns the declared pour-deferred net names in deterministic order.
    #[must_use]
    pub fn pour_net_names(&self) -> Vec<String> {
        self.pour_nets
            .iter()
            .map(|entry| entry.net.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// Returns the effective fixed-obstacle net names: the declared list plus
    /// the built-in sentinel when the board defines it.
    #[must_use]
    pub fn fixed_obstacle_net_names(&self, board: &Board) -> Vec<String> {
        let mut names: BTreeSet<String> = self
            .fixed_obstacle_nets
            .iter()
            .map(|entry| entry.net.clone())
            .collect();
        if board
            .nets
            .iter()
            .any(|net| net.name == NO_CONNECT_OBSTACLE_NET)
        {
            names.insert(NO_CONNECT_OBSTACLE_NET.to_string());
        }
        names.into_iter().collect()
    }

    /// Returns the effective do-not-route net names for a board, including the
    /// built-in no-connect obstacle.
    #[must_use]
    pub fn do_not_route_net_names(&self, board: &Board) -> Vec<String> {
        let mut names: BTreeSet<String> = self.pour_net_names().into_iter().collect();
        names.extend(self.fixed_obstacle_net_names(board));
        names.into_iter().collect()
    }

    /// Returns the canonical intent JSON, preserving the input metadata.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "schema": self.schema,
            "pourNets": self.pour_nets.iter().map(IntentNet::to_json).collect::<Vec<_>>(),
            "fixedObstacleNets": self.fixed_obstacle_nets.iter().map(IntentNet::to_json).collect::<Vec<_>>(),
        })
    }

    /// Returns diagnostics for unknown nets and for the built-in sentinel.
    #[must_use]
    pub fn diagnostics_for_board(&self, board: &Board) -> Vec<Diagnostic> {
        let known: BTreeSet<&str> = board.nets.iter().map(|net| net.name.as_str()).collect();
        let mut diagnostics = Vec::new();
        for (field, entries) in [
            ("pourNets", &self.pour_nets),
            ("fixedObstacleNets", &self.fixed_obstacle_nets),
        ] {
            for entry in entries {
                if !known.contains(entry.net.as_str()) {
                    diagnostics.push(Diagnostic::warning(
                        "routing_intent_net_unknown",
                        format!(
                            "routing intent {field} net '{}' is not defined in the design; it was ignored",
                            entry.net
                        ),
                    ));
                }
            }
        }
        if known.contains(NO_CONNECT_OBSTACLE_NET)
            && !self
                .fixed_obstacle_nets
                .iter()
                .any(|entry| entry.net == NO_CONNECT_OBSTACLE_NET)
        {
            diagnostics.push(Diagnostic {
                code: "routing_intent_builtin_no_connect".to_string(),
                severity: "info".to_string(),
                message: format!(
                    "net '{NO_CONNECT_OBSTACLE_NET}' is treated as a fixed no-connect physical obstacle by name"
                ),
            });
        }
        diagnostics
    }

    /// Returns the informational diagnostic emitted when the intent is loaded.
    #[must_use]
    pub fn loaded_diagnostic(&self, source: &str) -> Diagnostic {
        Diagnostic {
            code: "routing_intent_loaded".to_string(),
            severity: "info".to_string(),
            message: format!(
                "routing intent loaded from {source}: pourNets=[{}], fixedObstacleNets=[{}]",
                self.pour_net_names().join(", "),
                self.fixed_obstacle_nets
                    .iter()
                    .map(|entry| entry.net.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

fn parse_net_list(
    value: Option<&Value>,
    field: &str,
    source: &str,
) -> Result<Vec<IntentNet>, String> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    let entries = value
        .as_array()
        .ok_or_else(|| format!("{source}: '{field}' must be an array"))?;
    let mut result = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        result.push(parse_net_entry(entry, field, index, source)?);
    }
    Ok(result)
}

fn parse_net_entry(
    entry: &Value,
    field: &str,
    index: usize,
    source: &str,
) -> Result<IntentNet, String> {
    if let Some(net) = entry.as_str() {
        return Ok(IntentNet {
            net: normalize_net(net, field, index, source)?,
            router_action: DO_NOT_ROUTE_ACTION.to_string(),
            connection: None,
            unrouted_status: None,
            drc: None,
        });
    }
    let object = entry.as_object().ok_or_else(|| {
        format!("{source}: '{field}' entry {index} must be an object or a net name")
    })?;
    let net = object
        .get("net")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{source}: '{field}' entry {index} is missing string 'net'"))?;
    let net = normalize_net(net, field, index, source)?;
    let router_action = optional_string(object, "routerAction", field, index, source)?
        .unwrap_or_else(|| DO_NOT_ROUTE_ACTION.to_string());
    if router_action != DO_NOT_ROUTE_ACTION {
        return Err(format!(
            "{source}: '{field}' entry {index} net '{net}' has unsupported routerAction {router_action:?}; only '{DO_NOT_ROUTE_ACTION}' is supported"
        ));
    }
    Ok(IntentNet {
        net,
        router_action,
        connection: optional_string(object, "connection", field, index, source)?,
        unrouted_status: optional_string(object, "unroutedStatus", field, index, source)?,
        drc: optional_string(object, "drc", field, index, source)?,
    })
}

fn normalize_net(net: &str, field: &str, index: usize, source: &str) -> Result<String, String> {
    let net = net.trim();
    if net.is_empty() {
        return Err(format!(
            "{source}: '{field}' entry {index} has an empty 'net'"
        ));
    }
    Ok(net.to_string())
}

fn optional_string(
    object: &Map<String, Value>,
    key: &str,
    field: &str,
    index: usize,
    source: &str,
) -> Result<Option<String>, String> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.trim().to_string())),
        Some(_) => Err(format!(
            "{source}: '{field}' entry {index} field '{key}' must be a string"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EASYEDA: &str = r#"{
      "schema": "easyeda-routing-intent/1",
      "pourNets": [
        {
          "net": "GND",
          "routerAction": "do-not-route",
          "connection": "top-and-bottom-copper-pour-with-stitching-vias",
          "unroutedStatus": "deferred-intentional-pour"
        }
      ],
      "fixedObstacleNets": [
        {
          "net": "__ROUTING_NO_NET_OBSTACLES__",
          "routerAction": "do-not-route",
          "connection": "none",
          "drc": "physical-copper-remains-visible"
        }
      ]
    }"#;

    #[test]
    fn parses_easyeda_schema_and_roles() -> Result<(), String> {
        let intent = RoutingIntent::parse_str(EASYEDA, "test")?;
        assert_eq!(intent.schema.as_deref(), Some(ROUTING_INTENT_SCHEMA));
        assert_eq!(intent.pour_net_names(), vec!["GND".to_string()]);
        assert!(intent.is_pour_deferred("GND"));
        assert!(intent.is_do_not_route("GND"));
        assert!(intent.is_fixed_obstacle(NO_CONNECT_OBSTACLE_NET));
        assert!(intent.is_do_not_route(NO_CONNECT_OBSTACLE_NET));
        assert!(!intent.is_do_not_route("SIG"));
        let json = intent.to_json();
        assert_eq!(json["pourNets"][0]["net"], "GND");
        assert_eq!(
            json["pourNets"][0]["unroutedStatus"],
            "deferred-intentional-pour"
        );
        assert_eq!(
            json["fixedObstacleNets"][0]["drc"],
            "physical-copper-remains-visible"
        );
        assert_eq!(
            intent.physical_net_names(),
            vec!["GND".to_string(), NO_CONNECT_OBSTACLE_NET.to_string()]
        );
        Ok(())
    }

    #[test]
    fn sentinel_is_a_fixed_obstacle_without_an_intent_file() {
        let intent = RoutingIntent::default();
        assert!(!intent.is_declared());
        assert!(intent.is_do_not_route(NO_CONNECT_OBSTACLE_NET));
        assert!(intent.is_fixed_obstacle(NO_CONNECT_OBSTACLE_NET));
        assert!(!intent.is_do_not_route("GND"));
    }

    #[test]
    fn rejects_duplicate_roles_and_unsupported_actions() {
        let duplicate = r#"{
          "schema": "easyeda-routing-intent/1",
          "pourNets": [{"net": "GND"}],
          "fixedObstacleNets": [{"net": "GND"}]
        }"#;
        assert!(
            RoutingIntent::parse_str(duplicate, "test")
                .err()
                .is_some_and(|error| error.contains("appears more than once"))
        );
        let unsupported = r#"{
          "schema": "easyeda-routing-intent/1",
          "pourNets": [{"net": "GND", "routerAction": "route"}]
        }"#;
        assert!(
            RoutingIntent::parse_str(unsupported, "test")
                .err()
                .is_some_and(|error| error.contains("unsupported routerAction"))
        );
    }

    #[test]
    fn accepts_alias_schema_and_string_entries() -> Result<(), String> {
        let text = r#"{
          "schema": "rurouting-routing-intent/1",
          "pourNets": ["GND"],
          "fixedObstacleNets": ["__ROUTING_NO_NET_OBSTACLES__"]
        }"#;
        let intent = RoutingIntent::parse_str(text, "test")?;
        assert!(intent.is_pour_deferred("GND"));
        assert!(intent.is_fixed_obstacle(NO_CONNECT_OBSTACLE_NET));
        Ok(())
    }
}
