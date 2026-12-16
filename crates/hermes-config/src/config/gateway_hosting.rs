/// `gateway:` in `config.yaml`: one gateway serving several profiles. Only
/// `reformed gateway migrate --multiplex --dry-run` reads it so far; the gateway
/// still serves one profile a process whatever it says.
///
/// Read flags leniently. Preserve routes even when malformed so an unrelated
/// save cannot discard them before the planner reports the error.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct GatewayHostingConfig {
    /// In the default profile: serve every named profile from this profile's
    /// gateway. Off by default.
    pub multiplex_profiles: bool,
    /// In a named profile: keep this profile's own gateway when the default
    /// profile's gateway serves the others.
    pub standalone: bool,
    /// In the default profile: rules that send chats reaching its bots to
    /// another profile, kept as written; `hermes_gateway::multiplex` checks them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_routes: Option<serde_yaml::Value>,
}

impl GatewayHostingConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl<'de> Deserialize<'de> for GatewayHostingConfig {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = serde_yaml::Value::deserialize(deserializer)?;
        let flag = |key: &str| match raw.get(key) {
            Some(serde_yaml::Value::Bool(on)) => *on,
            Some(serde_yaml::Value::String(token)) => matches!(
                token.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            ),
            _ => false,
        };
        Ok(Self {
            multiplex_profiles: flag("multiplex_profiles"),
            standalone: flag("standalone"),
            profile_routes: raw.get("profile_routes").cloned(),
        })
    }
}

#[cfg(test)]
mod gateway_hosting_tests {
    use super::*;

    fn hosting(yaml: &str) -> GatewayHostingConfig {
        serde_yaml::from_str::<GatewayConfig>(yaml)
            .expect("config loads")
            .gateway
    }

    #[test]
    fn multiplexing_is_off_and_the_section_is_not_saved_by_default() {
        let config = GatewayConfig::default();
        assert!(!config.gateway.multiplex_profiles);
        assert!(config.gateway.is_default());
        assert!(serde_json::to_value(&config)
            .unwrap()
            .get("gateway")
            .is_none());
    }

    #[test]
    fn the_section_reads_flags_and_routes() {
        let read = hosting(
            "gateway:\n  multiplex_profiles: true\n  standalone: ' Yes '\n  profile_routes:\n    - {platform: telegram, profile: work, chat_id: 42}\n",
        );
        assert!(read.multiplex_profiles);
        assert!(read.standalone);
        assert!(!read.is_default());
        assert_eq!(
            serde_json::to_value(read.profile_routes).unwrap(),
            serde_json::json!([{"platform": "telegram", "profile": "work", "chat_id": 42}])
        );
        for token in ["1", "true", "on"] {
            let yaml = format!("gateway: {{multiplex_profiles: '{token}'}}\n");
            assert!(hosting(&yaml).multiplex_profiles, "{token}");
        }
        for token in ["0", "off", "maybe", ""] {
            let yaml = format!("gateway: {{standalone: '{token}'}}\n");
            assert!(!hosting(&yaml).standalone, "{token}");
        }
    }

    #[test]
    fn a_wrongly_typed_section_reads_as_unset_and_the_rest_still_loads() {
        for yaml in [
            "gateway: on\nmax_turns: 7\n",
            "gateway: [1, 2]\nmax_turns: 7\n",
            "gateway:\n  multiplex_profiles: [true]\n  standalone: 1\nmax_turns: 7\n",
            "gateway:\nmax_turns: 7\n",
        ] {
            let config: GatewayConfig = serde_yaml::from_str(yaml).expect(yaml);
            assert_eq!(config.max_turns, 7, "{yaml}");
            assert!(config.gateway.is_default(), "{yaml}");
        }
    }

    #[test]
    fn a_non_list_route_setting_is_reportable_without_losing_the_rest() {
        for value in ["{platform: telegram}", "false", "null"] {
            let yaml = format!("gateway:\n  profile_routes: {value}\nmax_turns: 7\n");
            let config: GatewayConfig = serde_yaml::from_str(&yaml).unwrap();
            assert_eq!(config.max_turns, 7);
            assert!(config
                .gateway
                .profile_routes
                .as_ref()
                .is_some_and(|routes| !routes.is_sequence()));
            let saved = serde_yaml::to_string(&config).unwrap();
            assert_eq!(hosting(&saved), config.gateway);
        }
        assert_eq!(
            hosting("gateway: {profile_routes: []}").profile_routes,
            Some(serde_yaml::Value::Sequence(Vec::new()))
        );
    }

    #[test]
    fn a_non_json_route_key_survives_loading_merging_and_saving() {
        let yaml =
            "max_turns: 7\ngateway:\n  profile_routes:\n    - ? [broken, key]\n      : value\n";
        let config: GatewayConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.max_turns, 7);
        let merged = crate::merge_configs(&config, &GatewayConfig::default());
        assert_eq!(merged.max_turns, 7);
        assert_eq!(merged.gateway, config.gateway);
        assert_eq!(
            hosting(&serde_yaml::to_string(&merged).unwrap()),
            config.gateway
        );
    }

    #[test]
    fn the_section_survives_a_merge_and_a_save() {
        let set = hosting(
            "gateway:\n  multiplex_profiles: true\n  profile_routes: [{platform: slack, profile: work}]\n",
        );
        let config = GatewayConfig {
            gateway: set.clone(),
            ..GatewayConfig::default()
        };
        let merged = crate::merge_configs(&config, &GatewayConfig::default());
        assert_eq!(merged.gateway, set);
        let saved = serde_yaml::to_string(&config).unwrap();
        assert_eq!(hosting(&saved), set);
    }
}
