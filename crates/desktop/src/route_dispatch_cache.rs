//! Local persistent cache for automatic ingress route dispatch plans.
//!
//! Stored atomically with `0600` permissions in `data_dir/entry-route-cache.json`
//! and scoped to `(api_base, team_id)`. Expired entries stay readable so an
//! offline client keeps the last known primary/backup ordering until a fresh
//! dispatch can be fetched.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(test)]
use ppvpn_account::profile::NodeView;
use ppvpn_account::route_dispatch::RouteDispatchResponse;
use serde::{Deserialize, Serialize};

use crate::storage::ENTRY_ROUTE_CACHE_FILE;

const CACHE_FILE_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CachedRouteDispatch {
    pub(crate) version: u32,
    pub(crate) api_base: String,
    pub(crate) team_id: String,
    pub(crate) saved_at_unix_secs: u64,
    pub(crate) dispatch: RouteDispatchResponse,
}

/// Result of projecting a cached route dispatch plan onto the current profile's
/// nodes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct OrderedIngressPlan {
    /// `node_id` -> deduplicated known `endpoint_key` values in `[primary, ...backups]`
    /// order. Nodes with no matched known ingress are omitted.
    pub(crate) ingress_order: HashMap<String, Vec<String>>,
    /// True when the dispatch references a node or `endpoint_key` absent from
    /// `profile_nodes`, signalling callers to refresh `proxy-profile`.
    pub(crate) has_unknown_endpoint: bool,
}

fn unix_secs(now: SystemTime) -> u64 {
    now.duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

impl CachedRouteDispatch {
    /// Returns true while `now` is within `dispatch.ttl_seconds` of when this
    /// entry was saved. Stale entries remain usable for offline fallback.
    pub(crate) fn is_fresh(&self, now: SystemTime) -> bool {
        let now_secs = unix_secs(now);
        self.dispatch.ttl_seconds > 0
            && now_secs >= self.saved_at_unix_secs
            && now_secs - self.saved_at_unix_secs < self.dispatch.ttl_seconds
    }

    /// Projects `[primary, ...backups]` onto `profile_nodes`, keeping only
    /// known `endpoint_key` values in deduplicated order and flagging any
    /// unknown node or endpoint so the caller can refresh `proxy-profile`.
    #[cfg(test)]
    pub(crate) fn ordered_ingress_keys(&self, profile_nodes: &[NodeView]) -> OrderedIngressPlan {
        let known: HashMap<&str, HashSet<&str>> = profile_nodes
            .iter()
            .map(|node| {
                let keys = node
                    .replicas
                    .iter()
                    .map(|replica| replica.endpoint_key.as_str())
                    .collect();
                (node.id.as_str(), keys)
            })
            .collect();
        self.project_onto(&known)
    }

    /// Projects `[primary, ...backups]` onto desktop [`crate::Node`] entries.
    pub(crate) fn ordered_ingress_keys_for_nodes(
        &self,
        nodes: &[crate::Node],
    ) -> OrderedIngressPlan {
        let known: HashMap<&str, HashSet<&str>> = nodes
            .iter()
            .map(|node| {
                let keys = node
                    .replicas
                    .iter()
                    .map(|replica| replica.endpoint_key.as_str())
                    .collect();
                (node.id.as_str(), keys)
            })
            .collect();
        self.project_onto(&known)
    }

    fn project_onto(&self, known_by_node: &HashMap<&str, HashSet<&str>>) -> OrderedIngressPlan {
        let mut plan = OrderedIngressPlan::default();

        for instance in &self.dispatch.instances {
            let Some(known_keys) = known_by_node.get(instance.node_id.as_str()) else {
                plan.has_unknown_endpoint = true;
                continue;
            };
            let mut seen = HashSet::new();
            let mut ordered = Vec::new();
            let candidates = std::iter::once(instance.primary.endpoint_key.as_str()).chain(
                instance
                    .backups
                    .iter()
                    .map(|entry| entry.endpoint_key.as_str()),
            );
            for key in candidates {
                if !known_keys.contains(key) {
                    plan.has_unknown_endpoint = true;
                    continue;
                }
                if seen.insert(key) {
                    ordered.push(key.to_string());
                }
            }
            if !ordered.is_empty() {
                plan.ingress_order.insert(instance.node_id.clone(), ordered);
            }
        }
        plan
    }
}

/// Loads the cached route dispatch for `(api_base, team_id)`.
///
/// Expired entries are still returned so callers can degrade to stale ordering
/// while offline; check [`CachedRouteDispatch::is_fresh`] to decide whether to
/// refresh. Entries belonging to another `(api_base, team_id)` or unreadable
/// files are removed and return `None`.
pub(crate) fn load(data_dir: &str, api_base: &str, team_id: &str) -> Option<CachedRouteDispatch> {
    let path = Path::new(data_dir).join(ENTRY_ROUTE_CACHE_FILE);
    let raw = std::fs::read(&path).ok()?;
    let file = match serde_json::from_slice::<CachedRouteDispatch>(&raw) {
        Ok(file) if file.version == CACHE_FILE_VERSION => file,
        _ => {
            tracing::warn!("entry route cache: unreadable, removed");
            remove(data_dir);
            return None;
        }
    };
    if file.api_base != api_base || file.team_id != team_id {
        tracing::info!("entry route cache: from another backend or team, removed");
        remove(data_dir);
        return None;
    }
    Some(file)
}

/// Atomically persists `dispatch` for `(api_base, team_id)` with `0600`
/// permissions.
pub(crate) fn save(
    data_dir: &str,
    api_base: &str,
    team_id: &str,
    dispatch: &RouteDispatchResponse,
    now: SystemTime,
) {
    let file = CachedRouteDispatch {
        version: CACHE_FILE_VERSION,
        api_base: api_base.to_string(),
        team_id: team_id.to_string(),
        saved_at_unix_secs: unix_secs(now),
        dispatch: dispatch.clone(),
    };
    let result = serde_json::to_vec(&file)
        .map_err(|error| error.to_string())
        .and_then(|raw| {
            crate::device::write_private(&Path::new(data_dir).join(ENTRY_ROUTE_CACHE_FILE), &raw)
        });
    match result {
        Ok(()) => tracing::debug!(
            instances = dispatch.instances.len(),
            ttl_seconds = dispatch.ttl_seconds,
            "entry route cache: saved"
        ),
        Err(detail) => tracing::warn!("entry route cache: {detail}"),
    }
}

/// Removes the cached route dispatch file if present.
pub(crate) fn remove(data_dir: &str) {
    match std::fs::remove_file(Path::new(data_dir).join(ENTRY_ROUTE_CACHE_FILE)) {
        Ok(()) => tracing::info!("entry route cache: removed"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => tracing::warn!("entry route cache: remove: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ppvpn_account::profile::ReplicaView;
    use ppvpn_account::route_dispatch::{
        RouteDispatchEntry, RouteDispatchInstance, RouteDispatchPolicy, RouteHealthState,
    };

    use super::*;

    fn entry(endpoint_key: &str, tier_rank: u32) -> RouteDispatchEntry {
        RouteDispatchEntry {
            endpoint_key: endpoint_key.to_string(),
            tier_rank,
            entry_latency_threshold_ms: 120,
            health_state: RouteHealthState::Healthy,
        }
    }

    fn sample_dispatch(
        ttl_seconds: u64,
        instances: Vec<RouteDispatchInstance>,
    ) -> RouteDispatchResponse {
        RouteDispatchResponse {
            schema_version: 1,
            generated_at: "2026-12-17T12:00:00Z".into(),
            carrier: "ct".into(),
            period: "day".into(),
            ttl_seconds,
            policy: RouteDispatchPolicy {
                min_dwell_seconds: 60,
                recovery_hysteresis_seconds: 120,
                handshake_timeout_ms: 2000,
                stall_window_seconds: 10,
                stall_min_bps: 65536,
            },
            instances,
        }
    }

    fn node_view(id: &str, keys: &[&str]) -> NodeView {
        NodeView {
            id: id.to_string(),
            name: id.to_string(),
            entry_key: "entry-1".to_string(),
            entry_label: None,
            exit_region: None,
            exit_country_code: None,
            udp: true,
            #[cfg(feature = "controlled-auto")]
            auto_selection: ppvpn_account::profile::auto_selection::NodeFacts {
                instance_id: None,
                exit_mode: None,
                primary_exit_ip: None,
                unavailable_reason: None,
            },
            replicas: keys
                .iter()
                .enumerate()
                .map(|(i, key)| ReplicaView {
                    endpoint_key: (*key).to_string(),
                    replica_ordinal: i as u32,
                    protocol: "shadowsocks".to_string(),
                    label: None,
                    #[cfg(feature = "controlled-auto")]
                    auto_selection: ppvpn_account::profile::auto_selection::IngressFacts {
                        metadata: None,
                        exit_ip: None,
                        unavailable_reason: None,
                    },
                })
                .collect(),
        }
    }

    #[test]
    fn cache_round_trips_with_0600_perms_and_isolates_backend_and_team() {
        let dir = crate::test_backend::temp_dir("ppvpn-route-dispatch-cache");
        let t0 = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let dispatch = sample_dispatch(
            300,
            vec![RouteDispatchInstance {
                instance_id: "inst-1".into(),
                node_id: "node-1".into(),
                entry_key: "hk-1".into(),
                ttl_seconds: 300,
                primary: entry("ep-b", 1),
                backups: vec![entry("ep-a", 2)],
            }],
        );

        save(&dir, "https://api.example.com", "team-1", &dispatch, t0);
        let loaded = load(&dir, "https://api.example.com", "team-1").unwrap();
        assert_eq!(loaded.dispatch, dispatch);
        assert!(loaded.is_fresh(t0 + Duration::from_secs(299)));
        assert!(!loaded.is_fresh(t0 + Duration::from_secs(300)));

        // Expired entry is still returned for offline fallback.
        let stale = load(&dir, "https://api.example.com", "team-1").unwrap();
        assert!(!stale.is_fresh(t0 + Duration::from_secs(600)));
        assert_eq!(stale.dispatch.instances[0].primary.endpoint_key, "ep-b");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(Path::new(&dir).join(ENTRY_ROUTE_CACHE_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        // Different team removes stale cache and returns None.
        assert_eq!(load(&dir, "https://api.example.com", "team-2"), None);
        assert!(!Path::new(&dir).join(ENTRY_ROUTE_CACHE_FILE).exists());

        // Different api_base removes stale cache and returns None.
        save(&dir, "https://api.example.com", "team-1", &dispatch, t0);
        assert_eq!(load(&dir, "https://other.example.com", "team-1"), None);
        assert!(!Path::new(&dir).join(ENTRY_ROUTE_CACHE_FILE).exists());

        // Remove is idempotent.
        save(&dir, "https://api.example.com", "team-1", &dispatch, t0);
        remove(&dir);
        assert_eq!(load(&dir, "https://api.example.com", "team-1"), None);
        remove(&dir);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unreadable_cache_file_is_removed() {
        let dir = crate::test_backend::temp_dir("ppvpn-route-dispatch-corrupt");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(Path::new(&dir).join(ENTRY_ROUTE_CACHE_FILE), b"{broken").unwrap();
        assert_eq!(load(&dir, "https://api.example.com", "team-1"), None);
        assert!(!Path::new(&dir).join(ENTRY_ROUTE_CACHE_FILE).exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn ordered_ingress_keys_filters_dedupes_and_flags_unknown_endpoints() {
        let t0 = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let dispatch = sample_dispatch(
            300,
            vec![
                RouteDispatchInstance {
                    instance_id: "inst-1".into(),
                    node_id: "node-1".into(),
                    entry_key: "hk-1".into(),
                    ttl_seconds: 300,
                    primary: entry("ep-2", 1),
                    backups: vec![entry("ep-2", 2), entry("ep-1", 3)],
                },
                RouteDispatchInstance {
                    instance_id: "inst-2".into(),
                    node_id: "node-2".into(),
                    entry_key: "jp-1".into(),
                    ttl_seconds: 300,
                    primary: entry("ep-unknown", 1),
                    backups: vec![entry("ep-still-unknown", 2)],
                },
            ],
        );
        let cached = CachedRouteDispatch {
            version: CACHE_FILE_VERSION,
            api_base: "https://api.example.com".into(),
            team_id: "team-1".into(),
            saved_at_unix_secs: unix_secs(t0),
            dispatch,
        };
        let profile_nodes = vec![
            node_view("node-1", &["ep-1", "ep-2", "ep-3"]),
            node_view("node-2", &["ep-a", "ep-b"]),
        ];

        let plan = cached.ordered_ingress_keys(&profile_nodes);
        assert!(plan.has_unknown_endpoint);
        assert_eq!(
            plan.ingress_order.get("node-1"),
            Some(&vec!["ep-2".to_string(), "ep-1".to_string()])
        );
        // node-2 matched no known endpoint_key, so no empty Vec is inserted.
        assert!(!plan.ingress_order.contains_key("node-2"));

        // All known endpoints -> has_unknown_endpoint is false.
        let clean_dispatch = sample_dispatch(
            300,
            vec![RouteDispatchInstance {
                instance_id: "inst-1".into(),
                node_id: "node-1".into(),
                entry_key: "hk-1".into(),
                ttl_seconds: 300,
                primary: entry("ep-3", 1),
                backups: vec![entry("ep-1", 2)],
            }],
        );
        let clean_cached = CachedRouteDispatch {
            dispatch: clean_dispatch,
            ..cached
        };
        let clean_plan = clean_cached.ordered_ingress_keys(&profile_nodes);
        assert!(!clean_plan.has_unknown_endpoint);
        assert_eq!(
            clean_plan.ingress_order.get("node-1"),
            Some(&vec!["ep-3".to_string(), "ep-1".to_string()])
        );
    }
}
