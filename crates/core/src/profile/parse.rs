//! Strict decoding of the profile bytes, as Go's `profile.Parse`: unknown
//! fields are ignored, `null` reads as absent, a removed field is rejected
//! with a code, and `replica_ordinal` (whose zero is a valid value) must be
//! present.

use std::collections::HashSet;

use serde_json::Value;

use super::model::{is_supported_protocol, Profile, RoutingAction};
use crate::error::{codes, Error};

/// Decodes a profile. Validation is separate ([`super::validate`]).
///
/// Unrecognized non-empty `ingress.protocol` entries are pruned for forward
/// compatibility (#1015): nodes retaining at least one supported ingress stay
/// usable, and nodes whose ingresses are all unrecognized are skipped.
pub fn parse(data: &[u8]) -> Result<Profile, Error> {
    if data.iter().all(u8::is_ascii_whitespace) {
        return Err(Error::invalid(
            codes::PROFILE_REQUIRED,
            "",
            "profile is required",
        ));
    }
    let mut value: Value = serde_json::from_slice(data).map_err(malformed)?;
    reject_removed_fields(&value)?;
    require_presence(&value)?;
    // Go decodes a top-level `null` into the zero profile (which then fails
    // validation on its schema version).
    if value.is_null() {
        value = Value::Object(Default::default());
    }
    strip_nulls(&mut value);
    let mut profile: Profile = serde_json::from_value(value).map_err(malformed)?;
    prune_unknown_protocols(&mut profile);
    Ok(profile)
}

/// Where the profile did not decode, without what serde quotes of its values
/// (a credential among them): the host may log or show the message. A
/// position exists only for a syntax error, not for a type error found after
/// the bytes were read.
fn malformed(err: serde_json::Error) -> Error {
    let message = if err.line() == 0 {
        format!("decode profile: {:?} error", err.classify())
    } else {
        format!(
            "decode profile: {:?} error at line {} column {}",
            err.classify(),
            err.line(),
            err.column()
        )
    };
    Error::invalid(codes::PROFILE_MALFORMED, "", message)
}

fn ingresses(value: &Value) -> impl Iterator<Item = (usize, usize, &Value)> {
    value
        .get("nodes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .flat_map(|(i, node)| {
            node.get("ingresses")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .enumerate()
                .map(move |(j, ingress)| (i, j, ingress))
        })
}

fn is_unknown_future_protocol(protocol: &str) -> bool {
    let trimmed = protocol.trim();
    !trimmed.is_empty() && !is_supported_protocol(trimmed)
}

fn value_has_unknown_protocol(ingress: &Value) -> bool {
    ingress
        .get("protocol")
        .and_then(Value::as_str)
        .is_some_and(is_unknown_future_protocol)
}

/// `shadowsocks.server_key` was replaced by `identity_keys` + `user_key`; a
/// backend still sending it had the two roles swapped.
fn reject_removed_fields(value: &Value) -> Result<(), Error> {
    for (i, j, ingress) in ingresses(value) {
        if value_has_unknown_protocol(ingress) {
            continue;
        }
        let removed = ingress
            .pointer("/credentials/shadowsocks")
            .and_then(Value::as_object)
            .is_some_and(|shadowsocks| shadowsocks.contains_key("server_key"));
        if removed {
            return Err(Error::invalid(
                codes::SHADOWSOCKS_SERVER_KEY_REMOVED,
                format!("nodes[{i}].ingresses[{j}].credentials.shadowsocks.server_key"),
                "server_key was removed; send the server iPSKs as identity_keys and the user uPSK as user_key",
            ));
        }
    }
    Ok(())
}

/// `replica_ordinal` 0 is legal but must be sent.
fn require_presence(value: &Value) -> Result<(), Error> {
    for (i, j, ingress) in ingresses(value) {
        if value_has_unknown_protocol(ingress) {
            continue;
        }
        if ingress.get("replica_ordinal").is_none_or(Value::is_null) {
            return Err(Error::invalid(
                codes::FIELD_REQUIRED,
                format!("nodes[{i}].ingresses[{j}].replica_ordinal"),
                "replica ordinal is required",
            ));
        }
    }
    Ok(())
}

fn prune_unknown_protocols(profile: &mut Profile) {
    let mut skipped_node_ids = HashSet::new();
    let mut surviving_nodes = Vec::with_capacity(profile.nodes.len());
    for mut node in profile.nodes.drain(..) {
        if node.ingresses.is_empty() {
            surviving_nodes.push(node);
            continue;
        }
        let first_was_unknown = is_unknown_future_protocol(&node.ingresses[0].protocol);
        let original_len = node.ingresses.len();
        node.ingresses
            .retain(|ing| !is_unknown_future_protocol(&ing.protocol));
        if node.ingresses.is_empty() {
            if !node.id.is_empty() {
                skipped_node_ids.insert(node.id);
            }
            continue;
        }
        if first_was_unknown && node.ingresses.len() < original_len {
            node.ingresses[0].role = "primary".into();
            let primary_caps = node.ingresses[0].capabilities;
            if primary_caps.tcp || primary_caps.udp {
                node.capabilities.tcp &= primary_caps.tcp;
                node.capabilities.udp &= primary_caps.udp;
                if !node.capabilities.tcp && !node.capabilities.udp {
                    node.capabilities = primary_caps;
                }
            }
        }
        surviving_nodes.push(node);
    }
    profile.nodes = surviving_nodes;
    if !skipped_node_ids.is_empty() {
        if profile.nodes.is_empty() {
            profile.all_nodes_unsupported = true;
        } else {
            if skipped_node_ids.contains(&profile.selection.default_node_id) {
                profile.selection.default_node_id = profile.nodes[0].id.clone();
            }
            for rule in &mut profile.routing.rules {
                rewrite_skipped_node_action(&mut rule.action, &skipped_node_ids);
            }
            rewrite_skipped_node_action(&mut profile.routing.final_action, &skipped_node_ids);
        }
    }
}

fn rewrite_skipped_node_action(action: &mut RoutingAction, skipped_node_ids: &HashSet<String>) {
    if action.kind == "proxy"
        && action.target == "node"
        && skipped_node_ids.contains(&action.node_id)
    {
        action.target = "selected".into();
        action.node_id.clear();
    }
}

/// Go decodes `null` as "leave the zero value"; serde would fail on it for a
/// non-optional field.
fn strip_nulls(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.retain(|_, v| !v.is_null());
            map.values_mut().for_each(strip_nulls);
        }
        Value::Array(items) => items.iter_mut().for_each(strip_nulls),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret() -> String {
        let mut buf = [0u8; 12];
        getrandom::fill(&mut buf).unwrap();
        buf.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// serde quotes a mistyped value in its error text; the profile carries
    /// credentials, so the error the host gets names the kind of failure and
    /// where, never the value.
    #[test]
    fn a_malformed_profile_error_never_quotes_a_value() {
        let secret = secret();
        let ingress = |credentials: &str| {
            format!(
                r#"{{"schema_version": 1, "nodes": [{{"id": "n", "ingresses": [{{"replica_ordinal": 0, "credentials": {credentials}}}]}}]}}"#
            )
        };
        let cases = [
            (
                "string for a number",
                format!(r#"{{"schema_version": "{secret}"}}"#),
            ),
            ("string for an array", format!(r#"{{"nodes": "{secret}"}}"#)),
            (
                "string for an array of keys",
                ingress(&format!(
                    r#"{{"shadowsocks": {{"identity_keys": "{secret}"}}}}"#
                )),
            ),
            (
                "array for a key",
                ingress(&format!(
                    r#"{{"shadowsocks": {{"user_key": ["{secret}"]}}}}"#
                )),
            ),
            (
                "object for a password",
                ingress(&format!(
                    r#"{{"anytls": {{"password": {{"{secret}": 1}}}}}}"#
                )),
            ),
            (
                "object for a sail token",
                ingress(&format!(r#"{{"sail": {{"token": {{"{secret}": 1}}}}}}"#)),
            ),
            ("broken JSON", format!(r#"{{"nodes": [{{"id": "{secret}" "#)),
            ("bare value", format!(r#"{{"nodes": {secret}}}"#)),
        ];
        for (case, json) in cases {
            let err = parse(json.as_bytes()).expect_err(case);
            assert_eq!(err.code, codes::PROFILE_MALFORMED, "{case}: {err:?}");
            let shown = format!("{err:?} {err}");
            assert!(!shown.contains(&secret), "{case}: {shown}");
            assert!(shown.contains("decode profile: "), "{case}: {shown}");
        }
    }

    #[test]
    fn a_syntax_error_says_where() {
        let err = parse(b"{\n  \"nodes\": [,]\n}").unwrap_err();
        assert!(
            err.message
                .starts_with("decode profile: Syntax error at line 2 column "),
            "{}",
            err.message
        );
    }

    /// Go: profile TestParseIgnoresUnknownFields. A backend that adds a
    /// field must not break the clients already out: unknown fields at the
    /// top level, in a node, its exit and an ingress are ignored, and the
    /// known ones beside them still read.
    #[test]
    fn unknown_fields_are_ignored_at_every_level() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../testdata/profiles/multi-ingress.json");
        let data = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let mut doc: Value = serde_json::from_slice(&data).unwrap();
        doc["future_top_level"] = serde_json::json!({"x": 1});
        let node = &mut doc["nodes"][0];
        node["future_node_field"] = "x".into();
        node["exit"]["country_code"] = "CN".into();
        node["exit"]["future_exit_field"] = true.into();
        node["ingresses"][0]["future_ingress_field"] = serde_json::json!([1]);

        let p = parse(&serde_json::to_vec(&doc).unwrap()).expect("unknown fields are ignored");
        assert_eq!(p.nodes[0].exit.country_code, "CN");
        crate::profile::validate(&p, chrono::Utc::now()).expect("and the profile validates");
    }

    #[test]
    fn unknown_ingress_protocols_are_skipped_without_rejecting_the_profile() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../testdata/profiles/multi-ingress.json");
        let base_doc: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();

        // 1. Unknown primary ingress on a multi-ingress node is skipped and
        //    the first surviving supported ingress is promoted to primary.
        let mut mixed = base_doc.clone();
        mixed["nodes"][0]["ingresses"][0]["protocol"] = "future_v2".into();
        mixed["nodes"][0]["ingresses"][0]["credentials"] =
            serde_json::json!({"future_v2": {"token": "opaque"}});
        mixed["nodes"][0]["ingresses"][0]
            .as_object_mut()
            .unwrap()
            .remove("replica_ordinal");
        let p = parse(&serde_json::to_vec(&mixed).unwrap()).expect("mixed node parses");
        assert_eq!(p.nodes[0].ingresses.len(), 1);
        assert_eq!(p.nodes[0].ingresses[0].role, "primary");
        crate::profile::validate(&p, chrono::Utc::now()).expect("mixed node validates");

        // 2. A node whose ingresses are all unknown protocols is skipped;
        //    default_node_id and node-targeted routing rules fall back cleanly.
        let mut node_skipped = base_doc.clone();
        let skipped_id = node_skipped["nodes"][0]["id"].as_str().unwrap().to_owned();
        let surviving_id = node_skipped["nodes"][1]["id"].as_str().unwrap().to_owned();
        node_skipped["selection"]["default_node_id"] = skipped_id.clone().into();
        for ing in node_skipped["nodes"][0]["ingresses"]
            .as_array_mut()
            .unwrap()
        {
            ing["protocol"] = "future_v2".into();
            ing["credentials"] = serde_json::json!({"future_v2": {"token": "opaque"}});
        }
        node_skipped["routing"]["final"] = serde_json::json!({
            "type": "proxy",
            "target": "node",
            "node_id": skipped_id,
        });
        let p = parse(&serde_json::to_vec(&node_skipped).unwrap()).expect("skipped node parses");
        assert_eq!(
            p.nodes.len(),
            base_doc["nodes"].as_array().unwrap().len() - 1
        );
        assert_eq!(p.selection.default_node_id, surviving_id);
        assert_eq!(p.routing.final_action.target, "selected");
        assert!(p.routing.final_action.node_id.is_empty());
        crate::profile::validate(&p, chrono::Utc::now()).expect("surviving nodes validate");

        // 3. When every node in the profile has only unknown protocols,
        //    validation fails explicitly with PROTOCOL_UNSUPPORTED.
        let mut all_unknown = base_doc;
        for node in all_unknown["nodes"].as_array_mut().unwrap() {
            for ing in node["ingresses"].as_array_mut().unwrap() {
                ing["protocol"] = "future_v2".into();
                ing["credentials"] = serde_json::json!({"future_v2": {"token": "opaque"}});
            }
        }
        let p = parse(&serde_json::to_vec(&all_unknown).unwrap()).expect("all-unknown parses");
        let err = crate::profile::validate(&p, chrono::Utc::now()).unwrap_err();
        assert_eq!(err.code, codes::PROTOCOL_UNSUPPORTED);
        assert_eq!(err.field.as_deref(), Some("nodes"));
    }
}
