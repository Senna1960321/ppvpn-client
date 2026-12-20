//! What a client shows of a proxy profile (`GET /me/proxy-profile`): its
//! revision, expiry, nodes with their replicas, and the default node.
//!
//! The raw bytes stay authoritative (the engine validates and runs them);
//! this lenient view ignores every field it does not read, but refuses a
//! document that is not the unified schema-1 profile.

use serde::Deserialize;

#[cfg(feature = "controlled-auto")]
pub mod auto_selection;

/// The only proxy-profile schema this view accepts (no negotiation).
pub const PROFILE_SCHEMA_VERSION: u64 = 1;

/// Ingress wire protocols supported by this client version (#1015).
pub const SUPPORTED_INGRESS_PROTOCOLS: &[&str] = &["anytls", "vless", "shadowsocks", "sail"];

/// Comma-separated `protocols` query parameter sent to `proxy-profile` and
/// `route-dispatch` (#1015).
pub const SUPPORTED_PROTOCOLS_QUERY: &str = "anytls,vless,shadowsocks,sail";

fn is_unknown_future_protocol(protocol: &str) -> bool {
    let trimmed = protocol.trim();
    !trimmed.is_empty() && !SUPPORTED_INGRESS_PROTOCOLS.contains(&trimmed)
}

/// The UI view of a proxy profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileView {
    pub revision: String,
    pub expires_at: String,
    pub nodes: Vec<NodeView>,
    /// `selection.default_node_id`, when set.
    pub default_node_id: Option<String>,
}

/// One node of a [`ProfileView`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeView {
    pub id: String,
    pub name: String,
    pub entry_key: String,
    pub entry_label: Option<String>,
    pub exit_region: Option<String>,
    pub exit_country_code: Option<String>,
    pub udp: bool,
    /// Optional automatic-selection facts; never inferred from the node id.
    #[cfg(feature = "controlled-auto")]
    pub auto_selection: auto_selection::NodeFacts,
    /// Sorted by `replica_ordinal`.
    pub replicas: Vec<ReplicaView>,
}

/// One ingress (replica) of a [`NodeView`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplicaView {
    pub endpoint_key: String,
    pub replica_ordinal: u32,
    pub protocol: String,
    /// Optional display name of the replica (≤ 32 chars).
    pub label: Option<String>,
    /// Invalid or absent optional facts disable automatic choice only.
    #[cfg(feature = "controlled-auto")]
    pub auto_selection: auto_selection::IngressFacts,
}

/// Why a document is not a usable profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProfileError {
    /// Not JSON (or not an object of the expected types).
    Json(String),
    /// JSON, but not the unified schema-1 shape; shown as
    /// `PROFILE_SHAPE: <detail>`.
    Shape(String),
}

impl std::fmt::Display for ProfileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Json(detail) => f.write_str(detail),
            Self::Shape(detail) => write!(f, "PROFILE_SHAPE: {detail}"),
        }
    }
}

#[derive(Deserialize)]
struct ProfileDoc {
    #[serde(default)]
    schema_version: Option<u64>,
    #[serde(default)]
    revision: String,
    #[serde(default)]
    expires_at: String,
    #[serde(default)]
    nodes: Vec<ProfileNode>,
    #[serde(default)]
    selection: Option<ProfileSelection>,
}

#[derive(Deserialize)]
struct ProfileSelection {
    #[serde(default)]
    default_node_id: Option<String>,
}

#[derive(Deserialize)]
struct ProfileNode {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    entry_key: String,
    #[serde(default)]
    entry_label: Option<String>,
    #[cfg(feature = "controlled-auto")]
    #[serde(default)]
    instance_id: serde_json::Value,
    #[cfg(feature = "controlled-auto")]
    #[serde(default)]
    exit_mode: serde_json::Value,
    #[serde(default)]
    exit: ProfileExit,
    #[serde(default)]
    capabilities: ProfileCapabilities,
    #[serde(default)]
    ingresses: Vec<ProfileIngress>,
}

#[derive(Deserialize, Default)]
struct ProfileExit {
    #[cfg(feature = "controlled-auto")]
    #[serde(default)]
    ip: serde_json::Value,
    #[serde(default)]
    region: Option<String>,
    #[serde(default)]
    country_code: Option<String>,
}

#[derive(Deserialize, Default)]
struct ProfileCapabilities {
    #[serde(default)]
    udp: bool,
}

#[derive(Deserialize)]
struct ProfileIngress {
    #[serde(default)]
    endpoint_key: String,
    #[serde(default)]
    replica_ordinal: u32,
    #[serde(default)]
    protocol: String,
    #[serde(default)]
    label: Option<String>,
    #[cfg(feature = "controlled-auto")]
    #[serde(default)]
    tier_rank: serde_json::Value,
    #[cfg(feature = "controlled-auto")]
    #[serde(default)]
    exit_ip: serde_json::Value,
    #[cfg(feature = "controlled-auto")]
    #[serde(default)]
    auto_selection_metadata: serde_json::Value,
    #[cfg(feature = "controlled-auto")]
    #[serde(default)]
    auto_selection_unavailable_reason: serde_json::Value,
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.trim().is_empty())
}

/// Rejects every document that is not the unified schema-1 profile: each
/// node needs an id, an `entry_key` and at least one ingress with an
/// `endpoint_key`. Unknown fields are ignored.
fn check_shape(doc: &ProfileDoc) -> Result<(), ProfileError> {
    let shape = ProfileError::Shape;
    match doc.schema_version {
        Some(PROFILE_SCHEMA_VERSION) => {}
        Some(other) => return Err(shape(format!("schema_version {other} unsupported"))),
        None => return Err(shape("schema_version missing".into())),
    }
    if doc.revision.trim().is_empty() {
        return Err(shape("revision missing".into()));
    }
    for (index, node) in doc.nodes.iter().enumerate() {
        if node.id.trim().is_empty() {
            return Err(shape(format!("nodes[{index}].id missing")));
        }
        if node.entry_key.trim().is_empty() {
            return Err(shape(format!("nodes[{index}].entry_key missing")));
        }
        if node.ingresses.is_empty() {
            return Err(shape(format!("nodes[{index}].ingresses missing")));
        }
        if let Some(slot) = node
            .ingresses
            .iter()
            .position(|ingress| ingress.endpoint_key.trim().is_empty())
        {
            return Err(shape(format!(
                "nodes[{index}].ingresses[{slot}].endpoint_key missing"
            )));
        }
    }
    Ok(())
}

/// Parse the UI view out of raw proxy-profile bytes.
///
/// Unrecognized non-empty `ingress.protocol` entries are skipped (#1015),
/// matching `ppvpn-core::profile::parse`: nodes retaining at least one
/// supported ingress stay visible, and nodes whose ingresses are all
/// unrecognized are omitted.
pub fn parse_profile(raw: &[u8]) -> Result<ProfileView, ProfileError> {
    let doc: ProfileDoc =
        serde_json::from_slice(raw).map_err(|error| ProfileError::Json(error.to_string()))?;
    check_shape(&doc)?;
    let had_nodes = !doc.nodes.is_empty();
    let mut skipped_node_ids = std::collections::HashSet::new();
    let mut nodes = Vec::with_capacity(doc.nodes.len());
    for node in doc.nodes {
        #[cfg(feature = "controlled-auto")]
        let auto_selection =
            auto_selection::node_facts(&node.instance_id, &node.exit_mode, &node.exit.ip);
        let mut replicas: Vec<ReplicaView> = node
            .ingresses
            .into_iter()
            .filter(|ingress| !is_unknown_future_protocol(&ingress.protocol))
            .map(|ingress| {
                #[cfg(feature = "controlled-auto")]
                let facts = auto_selection::ingress_facts(
                    &auto_selection,
                    &ingress.tier_rank,
                    &ingress.exit_ip,
                    &ingress.auto_selection_metadata,
                    &ingress.auto_selection_unavailable_reason,
                );
                ReplicaView {
                    endpoint_key: ingress.endpoint_key,
                    replica_ordinal: ingress.replica_ordinal,
                    protocol: ingress.protocol,
                    label: non_empty(ingress.label),
                    #[cfg(feature = "controlled-auto")]
                    auto_selection: facts,
                }
            })
            .collect();
        if replicas.is_empty() {
            skipped_node_ids.insert(node.id);
            continue;
        }
        replicas.sort_by_key(|replica| replica.replica_ordinal);
        nodes.push(NodeView {
            id: node.id,
            name: node.name,
            entry_key: node.entry_key,
            entry_label: non_empty(node.entry_label),
            exit_region: non_empty(node.exit.region),
            exit_country_code: non_empty(node.exit.country_code),
            udp: node.capabilities.udp,
            #[cfg(feature = "controlled-auto")]
            auto_selection,
            replicas,
        });
    }
    if had_nodes && nodes.is_empty() {
        return Err(ProfileError::Shape(
            "no node has a supported ingress protocol".into(),
        ));
    }
    let mut default_node_id = non_empty(
        doc.selection
            .and_then(|selection| selection.default_node_id),
    );
    if let Some(ref id) = default_node_id {
        if skipped_node_ids.contains(id) {
            default_node_id = nodes.first().map(|node| node.id.clone());
        }
    }
    Ok(ProfileView {
        revision: doc.revision,
        expires_at: doc.expires_at,
        nodes,
        default_node_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &[u8] = include_bytes!("../tests/fixtures/proxy-profile.json");

    #[test]
    fn parses_fixture_profile_summary_and_nodes() {
        let parsed = parse_profile(FIXTURE).expect("fixture parses");
        assert_eq!(
            parsed.revision,
            "49e28b20a5732f48c1f9411e072d97691b4cfc8e1f1e79485f5869ad45915ff5"
        );
        assert_eq!(parsed.expires_at, "2099-01-01T00:00:00Z");
        assert_eq!(parsed.nodes.len(), 3);
        assert_eq!(
            parsed.default_node_id.as_deref(),
            Some("7d7c34e4-7f38-4c0c-9a53-1f0c0c9e2b11-101")
        );

        let first = &parsed.nodes[0];
        assert_eq!(first.id, "7d7c34e4-7f38-4c0c-9a53-1f0c0c9e2b11-101");
        // As the server sends it: the flag stays in the name here.
        assert_eq!(first.name, "🇺🇸洛杉矶家宽 203.0.113.10 cn-optimized");
        assert_eq!(first.entry_key, "cn-optimized");
        assert_eq!(first.entry_label.as_deref(), Some("三网优化"));
        assert_eq!(first.exit_region.as_deref(), Some("洛杉矶"));
        assert_eq!(first.exit_country_code.as_deref(), Some("US"));
        assert!(first.udp);
        let replicas: Vec<_> = first
            .replicas
            .iter()
            .map(|r| {
                (
                    r.endpoint_key.as_str(),
                    r.replica_ordinal,
                    r.protocol.as_str(),
                )
            })
            .collect();
        assert_eq!(replicas, [("11", 0, "shadowsocks"), ("12", 1, "vless")]);

        assert_eq!(parsed.nodes[1].entry_key, "standard");
        assert_eq!(parsed.nodes[2].exit_region.as_deref(), Some("东京"));
    }

    #[test]
    fn parses_optional_fields_and_sorts_replicas() {
        let raw = br#"{
            "schema_version": 1, "revision": "r1", "expires_at": "2030-01-01T00:00:00Z",
            "future_field": {"x": 1},
            "nodes": [{
                "id": "n1", "name": "Node", "entry_key": "standard",
                "entry_label": "Standard", "unknown": true,
                "exit": {"region": "Tokyo", "country_code": "JP"},
                "capabilities": {"tcp": true, "udp": false},
                "ingresses": [
                    {"endpoint_key": "b", "replica_ordinal": 2, "protocol": "anytls", "label": "Backup B"},
                    {"endpoint_key": "a", "replica_ordinal": 0, "protocol": "vless"}
                ]
            }]
        }"#;
        let parsed = parse_profile(raw).unwrap();
        let node = &parsed.nodes[0];
        assert_eq!(node.entry_label.as_deref(), Some("Standard"));
        assert_eq!(node.exit_country_code.as_deref(), Some("JP"));
        assert!(!node.udp);
        assert_eq!(node.replicas[0].endpoint_key, "a");
        assert_eq!(node.replicas[1].endpoint_key, "b");
        assert_eq!(node.replicas[1].label.as_deref(), Some("Backup B"));
        assert_eq!(node.replicas[0].label, None);
        assert_eq!(parsed.default_node_id, None);
    }

    #[test]
    fn rejects_the_old_profile_format() {
        let old = r#"{"schema_version":1,"revision":"r","expires_at":"2099-01-01T00:00:00Z","nodes":[{"id":"a-1","name":"x","exit":{"region":"东京"}}]}"#;
        let detail = |raw: &[u8]| match parse_profile(raw).unwrap_err() {
            error @ ProfileError::Shape(_) => error.to_string(),
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(
            detail(old.as_bytes()),
            "PROFILE_SHAPE: nodes[0].entry_key missing"
        );
        assert_eq!(
            detail(br#"{"schema_version":1,"revision":"r","nodes":[{"id":"a","entry_key":"k"}]}"#),
            "PROFILE_SHAPE: nodes[0].ingresses missing"
        );
        assert_eq!(
            detail(br#"{"schema_version":1,"revision":"r","nodes":[{"id":"a","entry_key":"k","ingresses":[{"protocol":"vless"}]}]}"#),
            "PROFILE_SHAPE: nodes[0].ingresses[0].endpoint_key missing"
        );
        assert_eq!(
            detail(br#"{"schema_version":2,"revision":"r","nodes":[]}"#),
            "PROFILE_SHAPE: schema_version 2 unsupported"
        );
        assert_eq!(
            detail(br#"{"revision":"r","nodes":[]}"#),
            "PROFILE_SHAPE: schema_version missing"
        );
    }

    #[test]
    fn rejects_non_json_profile() {
        assert!(matches!(
            parse_profile(b"<html>"),
            Err(ProfileError::Json(_))
        ));
    }

    #[test]
    fn skips_unknown_ingress_protocols_and_omits_unknown_only_nodes() {
        let raw = br#"{
            "schema_version": 1, "revision": "r1",
            "selection": {"default_node_id": "n-future"},
            "nodes": [
                {
                    "id": "n-future", "name": "Future Only", "entry_key": "standard",
                    "ingresses": [{"endpoint_key": "f1", "replica_ordinal": 0, "protocol": "future_v2"}]
                },
                {
                    "id": "n-mixed", "name": "Mixed", "entry_key": "standard",
                    "ingresses": [
                        {"endpoint_key": "f2", "replica_ordinal": 0, "protocol": "trojan"},
                        {"endpoint_key": "s1", "replica_ordinal": 1, "protocol": "sail"}
                    ]
                }
            ]
        }"#;
        let parsed = parse_profile(raw).expect("mixed profile parses");
        assert_eq!(parsed.nodes.len(), 1);
        assert_eq!(parsed.nodes[0].id, "n-mixed");
        assert_eq!(parsed.nodes[0].replicas.len(), 1);
        assert_eq!(parsed.nodes[0].replicas[0].endpoint_key, "s1");
        assert_eq!(parsed.default_node_id.as_deref(), Some("n-mixed"));

        let all_unknown = br#"{
            "schema_version": 1, "revision": "r1",
            "nodes": [{
                "id": "n-future", "name": "Future Only", "entry_key": "standard",
                "ingresses": [{"endpoint_key": "f1", "replica_ordinal": 0, "protocol": "future_v2"}]
            }]
        }"#;
        assert!(matches!(
            parse_profile(all_unknown),
            Err(ProfileError::Shape(_))
        ));
    }
}
