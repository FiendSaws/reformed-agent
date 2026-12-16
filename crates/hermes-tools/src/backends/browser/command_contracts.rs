use super::*;
use hermes_core::sync::MutexExt;

fn reply(raw: String) -> Value {
    serde_json::from_str(&raw).expect("browser result")
}

#[tokio::test]
async fn camofox_forwards_page_commands_and_reports_the_rewritten_address() {
    let _scope = EnvScope::new();
    let home = tempfile::tempdir().expect("browser home");
    std::env::set_var("HERMES_HOME", home.path());
    std::env::set_var("CAMOFOX_REWRITE_LOOPBACK_URLS", "1");
    std::env::set_var("CAMOFOX_LOOPBACK_HOST_ALIAS", "bridge.fixture.invalid");

    let current = std::sync::Mutex::new(String::from("about:blank"));
    let (addr, mut commands) = spawn_cdp_websocket(attachable_browser(Arc::new(move |command| {
        let response = match command["method"].as_str().expect("command method") {
            "Page.navigate" => {
                *current.lock_or_recover() = command["params"]["url"].as_str().unwrap().into();
                json!({"frameId": "F1"})
            }
            "Page.getNavigationHistory" => {
                json!({"currentIndex": 0, "entries": [{"url": *current.lock_or_recover()}]})
            }
            "Accessibility.getFullAXTree" => json!({"nodes": []}),
            "Runtime.evaluate" => json!({"result": {"type": "string", "value": "fixture"}}),
            "Page.captureScreenshot" => json!({"data": "iVBORw0KGgo="}),
            _ => json!({}),
        };
        Some(vec![cdp_result(command, response)])
    })))
    .await;
    let backend = CamoFoxBrowserBackend::new(
        format!("ws://{addr}/devtools/browser/B"),
        "croft-manor".into(),
    );

    let requested = "http://127.0.0.1:4321/books?q=1";
    let landed = "http://bridge.fixture.invalid:4321/books?q=1";
    let navigation = reply(backend.navigate(requested).await.unwrap());
    assert_eq!(navigation["url"], landed);
    assert_eq!(navigation["camofox_profile"], "croft-manor");
    assert_eq!(navigation["requested_url"], requested);
    assert_eq!(navigation["url_rewrite"]["rewritten_url"], landed);

    let snapshot = reply(backend.snapshot().await.unwrap());
    assert_eq!(snapshot["status"], "snapshot");
    assert_eq!(snapshot["cdp"]["nodes"], json!([]));
    let clicked = reply(backend.click("#catalogue").await.unwrap());
    assert_eq!(clicked["status"], "clicked");
    assert_eq!(clicked["selector"], "#catalogue");
    let typed = reply(backend.r#type("#search", "library").await.unwrap());
    assert_eq!(typed["status"], "typed");
    assert_eq!(typed["text"], "library");
    for (direction, amount, effective) in [
        ("up", Some(12), 12),
        ("down", None, 500),
        ("left", Some(34), 34),
        ("right", Some(56), 56),
    ] {
        let scrolled = reply(backend.scroll(direction, amount).await.unwrap());
        assert_eq!(scrolled["status"], "scrolled");
        assert_eq!(scrolled["direction"], direction);
        assert_eq!(scrolled["amount"], effective);
    }
    assert_eq!(
        reply(backend.go_back().await.unwrap())["status"],
        "navigated_back"
    );
    assert_eq!(reply(backend.press("Tab").await.unwrap())["key"], "Tab");
    assert_eq!(
        reply(backend.get_images(Some("main img")).await.unwrap())["selector"],
        "main img"
    );
    assert_eq!(
        reply(backend.console("clear").await.unwrap())["status"],
        "console_cleared"
    );
    let screenshot = reply(backend.screenshot().await.unwrap());
    let path = std::path::PathBuf::from(screenshot["screenshot_path"].as_str().unwrap());
    assert!(path.starts_with(home.path().join("cache").join("screenshots")));
    assert_eq!(std::fs::read(path).unwrap(), b"\x89PNG\r\n\x1a\n");
    assert_eq!(
        reply(backend.blank_page().await.unwrap())["status"],
        "blank"
    );
    assert!(!backend.is_retired());

    let (sent, setup): (Vec<_>, Vec<_>) = drain_commands(&mut commands)
        .into_iter()
        .partition(|command| command["sessionId"] == "S1");
    assert!(methods(&setup)
        .iter()
        .all(|method| matches!(*method, "Target.getTargets" | "Target.attachToTarget")));
    assert_eq!(
        methods(&sent),
        [
            "Page.navigate",
            "Page.getNavigationHistory",
            "Accessibility.getFullAXTree",
            "Runtime.evaluate",
            "Runtime.evaluate",
            "Runtime.evaluate",
            "Runtime.evaluate",
            "Runtime.evaluate",
            "Runtime.evaluate",
            "Runtime.evaluate",
            "Input.dispatchKeyEvent",
            "Input.dispatchKeyEvent",
            "Runtime.evaluate",
            "Runtime.evaluate",
            "Page.captureScreenshot",
            "Page.navigate",
            "Page.resetNavigationHistory",
            "Page.getNavigationHistory",
        ]
    );
    assert_eq!(sent[0]["params"]["url"], landed);
    let click = sent[3]["params"]["expression"].as_str().unwrap();
    assert!(click.contains(r##"document.querySelector("#catalogue")"##));
    assert!(click.contains("el.click()"));
    let typed = sent[4]["params"]["expression"].as_str().unwrap();
    assert!(typed.contains(r##"document.querySelector("#search")"##));
    assert!(typed.contains(r#"el.value = "library""#));
    let expressions = [
        "window.scrollBy(0, -12); 'scrolled'",
        "window.scrollBy(0, 500); 'scrolled'",
        "window.scrollBy(-34, 0); 'scrolled'",
        "window.scrollBy(56, 0); 'scrolled'",
        "history.back(); 'back'",
    ];
    for (command, expected) in sent[5..10].iter().zip(expressions) {
        assert_eq!(command["params"]["expression"], expected);
    }
    for (command, event) in [(10, "rawKeyDown"), (11, "keyUp")] {
        assert_eq!(sent[command]["params"]["type"], event);
        assert_eq!(sent[command]["params"]["key"], "Tab");
    }
    let images = sent[12]["params"]["expression"].as_str().unwrap();
    assert!(images.contains(r#"document.querySelectorAll("main img")"#));
    assert_eq!(
        sent[13]["params"]["expression"],
        "console.clear(); 'cleared'"
    );
    assert_eq!(sent[15]["params"]["url"], "about:blank");
}

#[tokio::test]
async fn isolated_browser_stops_on_missing_identity_and_disposes_created_contexts() {
    let create_context = "Target.createBrowserContext";
    let create_tab = "Target.createTarget";
    let attach = "Target.attachToTarget";
    let dispose = "Target.disposeBrowserContext";
    for (missing, reason, expected) in [
        (create_context, "no browserContextId", &[create_context][..]),
        (
            create_tab,
            "no targetId",
            &[create_context, create_tab, dispose][..],
        ),
        (
            attach,
            "no sessionId",
            &[create_context, create_tab, attach, dispose][..],
        ),
    ] {
        let (addr, mut commands) = spawn_cdp_websocket(Arc::new(move |command| {
            let method = command["method"].as_str().unwrap();
            let response = if method == missing {
                json!({})
            } else {
                match method {
                    "Target.createBrowserContext" => json!({"browserContextId": "owned-context"}),
                    "Target.createTarget" => json!({"targetId": "owned-tab"}),
                    "Target.attachToTarget" => json!({"sessionId": "owned-session"}),
                    "Target.disposeBrowserContext" => json!({}),
                    method => panic!("unexpected browser command {method}"),
                }
            };
            Some(vec![cdp_result(command, response)])
        }))
        .await;
        let backend = isolated_backend(addr);
        assert!(
            matches!(
                backend.snapshot().await,
                Err(ToolError::ExecutionFailed(detail)) if detail.contains(reason)
            ),
            "{missing}"
        );
        let sent = drain_commands(&mut commands);
        assert_eq!(methods(&sent), expected, "{missing}");
        if expected.last() == Some(&dispose) {
            assert_eq!(
                sent.last().unwrap()["params"]["browserContextId"],
                "owned-context"
            );
        }
        assert!(backend.tab.lock().await.is_none(), "{missing}");
    }
}

#[tokio::test]
async fn cdp_distinguishes_a_missing_result_from_a_reported_error() {
    for (payload, message) in [
        (json!({}), "CDP response has neither result nor error"),
        (
            json!({"error": {"code": -32602, "message": "Unsupported argument", "data": "fixture detail"}}),
            "CDP error -32602: Unsupported argument (fixture detail)",
        ),
    ] {
        let (addr, mut commands) =
            spawn_cdp_websocket(attachable_browser(Arc::new(move |command| {
                let mut response = payload.clone();
                response["id"] = command["id"].clone();
                response["sessionId"] = command["sessionId"].clone();
                Some(vec![response])
            })))
            .await;
        let backend = CdpBrowserBackend::new(format!("ws://{addr}/devtools/browser/B"));
        let error = backend.snapshot().await.unwrap_err();
        assert!(
            matches!(
                error,
                ToolError::ExecutionFailed(ref detail) if detail.contains(message)
            ),
            "{error}"
        );
        assert_eq!(
            methods(&drain_commands(&mut commands)),
            [
                "Target.getTargets",
                "Target.attachToTarget",
                "Accessibility.getFullAXTree"
            ]
        );
    }
}
