use hermes_config::GatewayConfig;
use hermes_tool_planning::configured_platform_toolsets;

#[test]
fn platform_aliases_preserve_explicit_toolsets() {
    let cases: [(&str, &str, &[&str]); 3] = [
        ("  Dc ", "discord", &["terminal", "web"]),
        ("\tTG ", "telegram", &[]),
        (" Local ", "cli", &["session_search"]),
    ];

    for (input, key, expected) in cases {
        let mut config = GatewayConfig::default();
        config.platform_toolsets.insert(
            key.to_owned(),
            expected.iter().map(|name| (*name).to_owned()).collect(),
        );

        assert_eq!(
            configured_platform_toolsets(&config, input),
            expected,
            "input {input:?} should use the {key} override"
        );
    }
}
