//! Deep merge logic for configuration values.
//!
//! Priority order (highest wins):
//!   1. Environment variables
//!   2. config.yaml
//!   3. gateway.json
//!   4. Built-in defaults

use serde_json::Value;

use crate::config::GatewayConfig;

// ---------------------------------------------------------------------------
// deep_merge
// ---------------------------------------------------------------------------

/// Recursively merge `overlay` into `base`.
///
/// - Objects are merged key-by-key; keys present in `overlay` replace those in `base`.
/// - All other types (arrays, strings, numbers, etc.) are overwritten by `overlay`.
/// - `null` values in `overlay` cause the corresponding key to be **removed** from `base`.
pub fn deep_merge(base: &mut Value, overlay: &Value) {
    match (base, overlay) {
        (Value::Object(base_map), Value::Object(overlay_map)) => {
            for (key, overlay_val) in overlay_map {
                if overlay_val.is_null() {
                    // Remove key on null overlay
                    base_map.remove(key);
                } else if let Some(base_val) = base_map.get_mut(key) {
                    deep_merge(base_val, overlay_val);
                } else {
                    base_map.insert(key.clone(), overlay_val.clone());
                }
            }
        }
        // All non-object overlays simply replace the base value
        (base, overlay) => {
            *base = overlay.clone();
        }
    }
}

// ---------------------------------------------------------------------------
// merge_configs
// ---------------------------------------------------------------------------

/// A non-string YAML route key must not prevent other settings from reaching
/// the managed overlay, later merges or the credential redactor. Callers that
/// round-trip the config retain the original routes outside the JSON bridge.
pub(crate) fn config_as_json(config: &GatewayConfig) -> Result<Value, serde_json::Error> {
    serde_json::to_value(config).or_else(|_| {
        let mut copy = config.clone();
        copy.gateway.profile_routes = None;
        serde_json::to_value(copy)
    })
}

/// Merge a YAML-sourced config with a JSON-sourced config.
///
/// The `yaml_config` takes priority over `json_config`. The result
/// is a new GatewayConfig where yaml values override json values
/// at every level.
///
/// After the merge, validation is applied (e.g. DailyReset at_hour clamping).
pub fn merge_configs(yaml_config: &GatewayConfig, json_config: &GatewayConfig) -> GatewayConfig {
    // Serialize both to JSON values, deep-merge yaml over json, then deserialize.
    let mut base = config_as_json(json_config).unwrap_or(Value::Null);
    let overlay = config_as_json(yaml_config).unwrap_or(Value::Null);

    if !overlay.is_null() {
        deep_merge(&mut base, &overlay);
    }

    // Deserialize back; fall back to yaml_config on error
    let merged: GatewayConfig = match serde_json::from_value(base) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("Failed to deserialize merged config: {e}; falling back to yaml");
            yaml_config.clone()
        }
    };

    // Validate session reset policies
    let mut merged = merged;
    merged.gateway.profile_routes = yaml_config
        .gateway
        .profile_routes
        .as_ref()
        .or(json_config.gateway.profile_routes.as_ref())
        .cloned();
    // Preserve non-serialized `api_key_env_source` provenance across JSON round-trip.
    for (name, provider) in &mut merged.llm_providers {
        let yaml_src = yaml_config.llm_providers.get(name);
        let source = if yaml_src.and_then(|p| p.api_key.as_ref()).is_some() {
            yaml_src
        } else {
            json_config.llm_providers.get(name)
        };
        provider.api_key_env_source = source.and_then(|p| p.api_key_env_source.clone());
    }
    merged.session.reset_policy = merged.session.reset_policy.validate();
    for policy in merged.session.platform_overrides.values_mut() {
        *policy = policy.validate();
    }
    for policy in merged.session.session_type_overrides.values_mut() {
        *policy = policy.validate();
    }

    merged
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep_merge_objects() {
        let mut base = serde_json::json!({
            "a": 1,
            "b": 2,
            "c": { "x": 10, "y": 20 }
        });
        let overlay = serde_json::json!({
            "b": 99,
            "c": { "y": 99, "z": 30 }
        });
        deep_merge(&mut base, &overlay);
        assert_eq!(base["a"], 1); // kept
        assert_eq!(base["b"], 99); // overridden
        assert_eq!(base["c"]["x"], 10); // kept
        assert_eq!(base["c"]["y"], 99); // overridden
        assert_eq!(base["c"]["z"], 30); // added
    }

    #[test]
    fn deep_merge_null_removes_key() {
        let mut base = serde_json::json!({
            "a": 1,
            "b": 2
        });
        let overlay = serde_json::json!({
            "b": serde_json::Value::Null
        });
        deep_merge(&mut base, &overlay);
        assert_eq!(base["a"], 1);
        assert!(base.get("b").is_none());
    }

    #[test]
    fn deep_merge_array_replaces() {
        let mut base = serde_json::json!({
            "items": [1, 2, 3]
        });
        let overlay = serde_json::json!({
            "items": [4, 5]
        });
        deep_merge(&mut base, &overlay);
        assert_eq!(base["items"], serde_json::json!([4, 5]));
    }

    #[test]
    fn merge_configs_combines() {
        let json_cfg = GatewayConfig {
            model: Some("gpt-3.5-turbo".into()),
            max_turns: 10,
            ..GatewayConfig::default()
        };

        let yaml_cfg = GatewayConfig {
            model: Some("gpt-4o".into()),
            ..GatewayConfig::default()
        };

        let merged = merge_configs(&yaml_cfg, &json_cfg);
        // yaml wins for model
        assert_eq!(merged.model.as_deref(), Some("gpt-4o"));
        // yaml's default max_turns (250) overrides json's 10 since yaml is primary
        assert_eq!(merged.max_turns, 250);
    }

    #[test]
    fn merge_configs_preserves_api_key_env_source_from_yaml_and_json() {
        use crate::config::LlmProviderConfig;
        let mut json_cfg = GatewayConfig::default();
        json_cfg.llm_providers.insert(
            "openai".into(),
            LlmProviderConfig {
                api_key: Some("json-key".into()),
                api_key_env_source: Some("OPENAI_API_KEY".into()),
                ..LlmProviderConfig::default()
            },
        );
        let mut yaml_cfg = GatewayConfig::default();
        yaml_cfg.llm_providers.insert(
            "anthropic".into(),
            LlmProviderConfig {
                api_key: Some("yaml-key".into()),
                api_key_env_source: Some("ANTHROPIC_API_KEY".into()),
                ..LlmProviderConfig::default()
            },
        );
        let merged = merge_configs(&yaml_cfg, &json_cfg);
        assert_eq!(
            merged.llm_providers["anthropic"]
                .api_key_env_source
                .as_deref(),
            Some("ANTHROPIC_API_KEY")
        );
        assert_eq!(
            merged.llm_providers["openai"].api_key_env_source.as_deref(),
            Some("OPENAI_API_KEY")
        );
    }

    #[test]
    fn merge_configs_validates_session_reset_overrides() {
        use crate::session::{SessionConfig, SessionResetPolicy, SessionType};

        let invalid = SessionResetPolicy::Daily { at_hour: 24 };
        let json_cfg = GatewayConfig {
            session: SessionConfig {
                platform_overrides: [("discord".into(), invalid.clone())].into(),
                ..SessionConfig::default()
            },
            ..GatewayConfig::default()
        };
        let yaml_cfg = GatewayConfig {
            session: SessionConfig {
                reset_policy: invalid.clone(),
                session_type_overrides: [(SessionType::Dm, invalid)].into(),
                ..SessionConfig::default()
            },
            ..GatewayConfig::default()
        };

        let merged = merge_configs(&yaml_cfg, &json_cfg);
        let reset = SessionResetPolicy::Daily { at_hour: 0 };
        assert_eq!(merged.session.reset_policy, reset);
        assert_eq!(merged.session.platform_overrides["discord"], reset);
        assert_eq!(
            merged.session.session_type_overrides[&SessionType::Dm],
            reset
        );
    }

    #[test]
    fn merge_configs_falls_back_to_yaml_when_merged_value_cannot_deserialize() {
        let mut bad_aux = crate::config::AuxiliaryTaskConfig::default();
        bad_aux
            .extra
            .insert("timeout".into(), serde_json::json!("not-a-number"));
        let mut yaml_cfg = GatewayConfig {
            personality: Some("fallback".into()),
            ..GatewayConfig::default()
        };
        yaml_cfg.auxiliary.insert("broken".into(), bad_aux);
        let mut json_cfg = GatewayConfig::default();
        json_cfg.llm_providers.insert(
            "json-only".into(),
            crate::config::LlmProviderConfig {
                api_key: Some("json-key".into()),
                ..crate::config::LlmProviderConfig::default()
            },
        );
        let merged = merge_configs(&yaml_cfg, &json_cfg);
        assert_eq!(merged.personality.as_deref(), Some("fallback"));
        assert!(!merged.llm_providers.contains_key("json-only"));
    }
}
