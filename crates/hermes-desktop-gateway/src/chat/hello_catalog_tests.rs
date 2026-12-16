use serde_json::{json, Value};
use tokio::sync::mpsc;

use super::{Chat, Conn, Origin, INVALID_PARAMS};
use crate::CANONICAL_PROTOCOL;

fn local_conn(id: u64, canonical: bool) -> (Conn, mpsc::UnboundedReceiver<super::Outgoing>) {
    let (outbox, rx) = mpsc::unbounded_channel();
    let mut conn = Conn::new(id, outbox, canonical);
    conn.origin = Origin::Local;
    (conn, rx)
}

fn test_chat(home: &std::path::Path) -> std::sync::Arc<Chat> {
    let cfg = hermes_config::GatewayConfig {
        home_dir: Some(home.to_string_lossy().into_owned()),
        ..hermes_config::GatewayConfig::default()
    };
    std::sync::Arc::new(Chat::new(cfg))
}

fn recv_event(rx: &mut mpsc::UnboundedReceiver<super::Outgoing>) -> Value {
    serde_json::from_str(&rx.try_recv().unwrap().text).unwrap()
}

#[tokio::test]
async fn client_hello_negotiates_canonical_handshake_and_gateway_version() {
    let dir = tempfile::tempdir().unwrap();
    let chat = test_chat(dir.path());
    let (conn, _rx) = local_conn(1, true);

    let reply = chat
        .call(
            &conn,
            "client.hello",
            json!({
                "client_name": "  reformed-desktop  ",
                "client_version": "0.24.0",
                "protocol_version": CANONICAL_PROTOCOL,
                "resumed": true,
                "capabilities": ["i18n_catalog", "unknown_cap", "i18n_catalog", "client_hello"],
            }),
        )
        .await
        .unwrap();
    assert_eq!(reply["protocol"], CANONICAL_PROTOCOL);
    assert_eq!(reply["canonical"], true);
    assert_eq!(reply["negotiated_protocol"], CANONICAL_PROTOCOL);
    assert_eq!(reply["protocol_supported"], true);
    assert_eq!(reply["resumed"], true);
    assert_eq!(
        reply["gateway_version"],
        hermes_core::version::PACKAGE_VERSION
    );
    assert_eq!(
        reply["gateway_version_label"],
        hermes_core::version::version_label()
    );
    assert_eq!(reply["replay_epoch"], chat.replay_epoch());
    assert_eq!(reply["client"]["name"], "reformed-desktop");
    assert_eq!(reply["client"]["version"], "0.24.0");
    assert_eq!(
        reply["client"]["capabilities"],
        json!(["client_hello", "i18n_catalog"])
    );
    let methods = reply["methods"].as_array().unwrap();
    assert!(methods.iter().any(|m| m == "client.hello"));
    assert!(methods.iter().any(|m| m == "i18n.catalog"));
}

#[tokio::test]
async fn client_hello_handles_legacy_and_unsupported_protocol_versions() {
    let dir = tempfile::tempdir().unwrap();
    let chat = test_chat(dir.path());
    let (canonical_conn, _rx1) = local_conn(1, true);
    let (legacy_conn, _rx2) = local_conn(2, false);

    let unsupported = chat
        .call(
            &legacy_conn,
            "client.hello",
            json!({
                "client_name": "   ",
                "client_version": null,
                "protocol_version": "unsupported-v99",
                "capabilities": null,
                "resumed": null,
            }),
        )
        .await
        .unwrap();
    assert_eq!(unsupported["protocol"], "legacy");
    assert_eq!(unsupported["canonical"], false);
    assert_eq!(unsupported["negotiated_protocol"], "legacy");
    assert_eq!(unsupported["protocol_supported"], false);
    assert_eq!(unsupported["resumed"], false);
    assert!(unsupported["client"]["name"].is_null());
    assert_eq!(unsupported["client"]["capabilities"], json!([]));

    let default_hello = chat
        .call(&legacy_conn, "client.hello", json!({}))
        .await
        .unwrap();
    assert_eq!(default_hello["negotiated_protocol"], "legacy");
    assert_eq!(default_hello["protocol_supported"], true);

    let legacy_req = chat
        .call(
            &canonical_conn,
            "client.hello",
            json!({"protocol_version": "legacy"}),
        )
        .await
        .unwrap();
    assert_eq!(legacy_req["negotiated_protocol"], "legacy");
    assert_eq!(legacy_req["protocol_supported"], true);
}

#[tokio::test]
async fn client_hello_enforces_exact_param_types_and_length_bounds() {
    let dir = tempfile::tempdir().unwrap();
    let chat = test_chat(dir.path());
    let (conn, _rx) = local_conn(1, true);

    let ok = chat
        .call(
            &conn,
            "client.hello",
            json!({
                "client_name": "a".repeat(128),
                "client_version": "v".repeat(64),
                "capabilities": vec!["x".repeat(64); 64],
            }),
        )
        .await;
    assert!(ok.is_ok(), "{ok:?}");

    for bad in [
        json!({"client_name": 42}),
        json!({"client_name": "a".repeat(129)}),
        json!({"client_version": "v".repeat(65)}),
        json!({"resumed": "yes"}),
        json!({"capabilities": "client_hello"}),
        json!({"capabilities": [123]}),
        json!({"capabilities": ["x".repeat(65)]}),
        json!({"capabilities": vec!["client_hello"; 65]}),
    ] {
        let err = chat
            .call(&conn, "client.hello", bad.clone())
            .await
            .unwrap_err();
        assert_eq!(err.0, INVALID_PARAMS, "{bad}");
    }
}

#[tokio::test]
async fn i18n_catalog_serves_default_normalized_fallback_and_namespaced_strings() {
    let dir = tempfile::tempdir().unwrap();
    let chat = test_chat(dir.path());
    let (conn, _rx) = local_conn(1, true);

    let default_cat = chat.call(&conn, "i18n.catalog", json!({})).await.unwrap();
    assert_eq!(default_cat["locale"], "en");
    assert_eq!(default_cat["requested_locale"], "en");
    assert_eq!(default_cat["fallback"], false);
    assert_eq!(default_cat["available_locales"], json!(["en"]));
    assert_eq!(default_cat["strings"]["common.save"], "Save");
    assert_eq!(
        default_cat["strings"]["desktop.about.gateway_version"],
        "Gateway version"
    );

    let au = chat
        .call(&conn, "i18n.catalog", json!({"locale": "en_AU"}))
        .await
        .unwrap();
    assert_eq!(au["requested_locale"], "en-au");
    assert_eq!(au["fallback"], false);

    let fr = chat
        .call(
            &conn,
            "i18n.catalog",
            json!({"locale": "fr-FR", "namespace": "desktop.about"}),
        )
        .await
        .unwrap();
    assert_eq!(fr["locale"], "en");
    assert_eq!(fr["requested_locale"], "fr-fr");
    assert_eq!(fr["fallback"], true);
    let strings = fr["strings"].as_object().unwrap();
    assert_eq!(strings.len(), 2);
    assert!(strings.contains_key("desktop.about.title"));
    assert!(strings.contains_key("desktop.about.gateway_version"));

    let empty_ns = chat
        .call(&conn, "i18n.catalog", json!({"namespace": "nonexistent"}))
        .await
        .unwrap();
    assert!(empty_ns["strings"].as_object().unwrap().is_empty());
}

#[tokio::test]
async fn i18n_catalog_rejects_invalid_locale_and_namespace_params() {
    let dir = tempfile::tempdir().unwrap();
    let chat = test_chat(dir.path());
    let (conn, _rx) = local_conn(1, true);

    assert!(chat
        .call(&conn, "i18n.catalog", json!({"locale": "a".repeat(32)}))
        .await
        .is_ok());
    assert!(chat
        .call(&conn, "i18n.catalog", json!({"locale": null}))
        .await
        .is_ok());

    for bad in [
        json!({"locale": 123}),
        json!({"locale": "   "}),
        json!({"locale": "a".repeat(33)}),
        json!({"locale": "../en"}),
        json!({"namespace": 42}),
        json!({"namespace": "n".repeat(33)}),
    ] {
        let err = chat
            .call(&conn, "i18n.catalog", bad.clone())
            .await
            .unwrap_err();
        assert_eq!(err.0, INVALID_PARAMS, "{bad}");
    }
}

#[tokio::test]
async fn model_catalog_changed_emits_on_key_mutations_and_prunes_disconnected_watchers() {
    let dir = tempfile::tempdir().unwrap();
    let chat = test_chat(dir.path());
    let (conn1, mut rx1) = local_conn(10, true);
    let (conn2, rx2) = local_conn(11, true);

    chat.call(&conn1, "client.hello", json!({})).await.unwrap();
    chat.call(&conn1, "model.options", json!({})).await.unwrap();
    chat.call(&conn2, "client.hello", json!({})).await.unwrap();
    drop(rx2);

    chat.call(
        &conn1,
        "model.save_key",
        json!({"slug": "openai", "api_key": "demo-val-one"}),
    )
    .await
    .unwrap();
    let frame = recv_event(&mut rx1);
    assert_eq!(frame["method"], "event");
    assert_eq!(frame["params"]["type"], "model_catalog.changed");
    assert_eq!(frame["params"]["revision"], 1);
    assert_eq!(frame["params"]["replay_epoch"], chat.replay_epoch());
    assert_eq!(frame["params"]["payload"]["reason"], "key_saved");
    assert_eq!(frame["params"]["payload"]["slug"], "openai");
    assert!(rx1.try_recv().is_err());

    assert_eq!(
        chat.call(&conn1, "reload.env", json!({})).await.unwrap()["updated"],
        0
    );
    assert!(rx1.try_recv().is_err());

    std::fs::write(
        dir.path().join(".env"),
        "HERMES_OPENAI_API_KEY=demo-val-two\n",
    )
    .unwrap();
    assert_eq!(
        chat.call(&conn1, "reload.env", json!({})).await.unwrap()["updated"],
        1
    );
    let frame2 = recv_event(&mut rx1);
    assert_eq!(frame2["params"]["revision"], 2);
    assert_eq!(frame2["params"]["payload"]["reason"], "env_reloaded");
    assert_eq!(frame2["params"]["payload"]["updated"], 1);

    chat.call(&conn1, "model.disconnect", json!({"slug": "openai"}))
        .await
        .unwrap();
    let frame3 = recv_event(&mut rx1);
    assert_eq!(frame3["params"]["revision"], 3);
    assert_eq!(
        frame3["params"]["payload"]["reason"],
        "provider_disconnected"
    );
    assert_eq!(frame3["params"]["payload"]["slug"], "openai");

    chat.disconnect(conn1.id);
    chat.call(
        &conn1,
        "model.save_key",
        json!({"slug": "openai", "api_key": "demo-val-three"}),
    )
    .await
    .unwrap();
    assert!(rx1.try_recv().is_err());
}
