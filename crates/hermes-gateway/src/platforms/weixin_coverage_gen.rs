use super::*;
use wiremock::matchers::{body_partial_json, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn test_config(base: &str) -> WeixinConfig {
    WeixinConfig {
        account_id: "bot-acc".into(),
        token: "tok-123".into(),
        base_url: base.into(),
        cdn_base_url: base.into(),
        dm_policy: "open".into(),
        group_policy: "open".into(),
        allow_from: vec![],
        group_allow_from: vec![],
        proxy: AdapterProxyConfig::default(),
    }
}

fn make_adapter(base: &str) -> WeChatAdapter {
    WeChatAdapter::new(test_config(base)).expect("adapter")
}

fn text_items(t: &str) -> Value {
    serde_json::json!([{ "type": 1, "text_item": { "text": t } }])
}

async fn bodies_for(server: &MockServer, p: &str) -> Vec<Value> {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.url.path() == p)
        .map(|r| serde_json::from_slice(&r.body).expect("json body"))
        .collect()
}

async fn deliver(config: WeixinConfig, msg: Value) -> Option<IncomingMessage> {
    let dir = tempfile::tempdir().expect("temporary cache");
    deliver_with_cache(config, msg, dir.path()).await
}

async fn deliver_with_cache(
    config: WeixinConfig,
    msg: Value,
    cache_dir: &Path,
) -> Option<IncomingMessage> {
    let a = WeChatAdapter::new(config).expect("adapter");
    let (tx, mut rx) = mpsc::channel(4);
    a.set_inbound_sender(tx).await;
    WeChatAdapter::process_inbound(a.inner.clone(), msg, cache_dir).await;
    drop(a);
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("recv timed out")
}

#[test]
fn pkcs7_unpad_empty_and_invalid_padding() {
    assert_eq!(pkcs7_unpad(&[]).unwrap(), Vec::<u8>::new());
    let zero_pad = [1u8, 2, 3, 0];
    assert_eq!(pkcs7_unpad(&zero_pad).unwrap(), zero_pad.to_vec());
    let mismatched = [5u8, 9, 9, 3];
    assert_eq!(pkcs7_unpad(&mismatched).unwrap(), mismatched.to_vec());
}

#[test]
fn parse_aes_key_hex_and_non_hex_32_bytes() {
    let hex = "00112233445566778899aabbccddeeff";
    let b64 = base64::engine::general_purpose::STANDARD.encode(hex);
    let k = parse_aes_key(&b64).unwrap();
    assert_eq!(
        k,
        [
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
            0xee, 0xff
        ]
    );
    let nonhex = "zz112233445566778899aabbccddeeff";
    let b64 = base64::engine::general_purpose::STANDARD.encode(nonhex);
    let err = parse_aes_key(&b64).unwrap_err();
    assert!(matches!(err, GatewayError::Platform(ref m) if m.contains("32 decoded bytes")));
}

#[test]
fn cdn_download_url_builds_and_rejects_invalid_base() {
    let u = cdn_download_url("https://cdn.example.com/c2c/", "abc").unwrap();
    assert_eq!(
        u,
        "https://cdn.example.com/c2c/download?encrypted_query_param=abc"
    );
    let err = cdn_download_url("not a url", "abc").unwrap_err();
    assert!(matches!(err, GatewayError::ConnectionFailed(_)));
}

#[test]
fn from_platform_config_reads_extra_values() {
    let mut p = hermes_config::PlatformConfig::default();
    p.extra
        .insert("account_id".into(), serde_json::json!(" acc1 "));
    p.extra.insert("token".into(), serde_json::json!("tok-x"));
    p.extra
        .insert("base_url".into(), serde_json::json!("https://base.example"));
    p.extra.insert(
        "cdn_base_url".into(),
        serde_json::json!("https://cdn.example"),
    );
    p.extra
        .insert("dm_policy".into(), serde_json::json!("allowlist"));
    p.extra
        .insert("group_policy".into(), serde_json::json!("open"));
    p.extra
        .insert("allow_from".into(), serde_json::json!("a, b,,c"));
    p.extra.insert(
        "group_allow_from".into(),
        serde_json::json!(["g1", " ", 3, "g2 "]),
    );
    let c = WeixinConfig::from_platform_config(&p);
    assert_eq!(c.account_id, "acc1");
    assert_eq!(c.token, "tok-x");
    assert_eq!(c.base_url, "https://base.example");
    assert_eq!(c.cdn_base_url, "https://cdn.example");
    assert_eq!(c.dm_policy, "allowlist");
    assert_eq!(c.group_policy, "open");
    assert_eq!(c.allow_from, vec!["a", "b", "c"]);
    assert_eq!(c.group_allow_from, vec!["g1", "g2"]);
}

#[test]
fn new_requires_account_id() {
    let mut c = test_config("https://ilink.invalid");
    c.account_id = String::new();
    let err = WeChatAdapter::new(c).err().expect("should fail");
    assert!(matches!(err, GatewayError::Platform(ref m) if m.contains("account_id")));
}

#[test]
fn account_paths_have_expected_names() {
    let a = WeChatAdapter::account_json_path("acc9");
    assert_eq!(a.file_name().unwrap().to_str().unwrap(), "acc9.json");
    let parent = a.parent().unwrap();
    assert_eq!(parent.file_name().unwrap().to_str().unwrap(), "accounts");
    assert_eq!(
        parent
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap(),
        "weixin"
    );
    let s = WeChatAdapter::sync_buf_path("acc9");
    assert_eq!(s.file_name().unwrap().to_str().unwrap(), "acc9.sync.json");
    let c = WeChatAdapter::context_path("acc9");
    assert_eq!(
        c.file_name().unwrap().to_str().unwrap(),
        "acc9.context-tokens.json"
    );
}

#[tokio::test]
async fn adapter_trait_basics_and_stop() {
    let a = make_adapter("https://ilink.invalid");
    assert_eq!(a.config().account_id, "bot-acc");
    assert_eq!(a.platform_name(), "weixin");
    assert!(a.splits_long_messages());
    assert!(a.edit_message("c", "m", "t").await.is_ok());
    assert!(a.stop().await.is_ok());
    assert!(!a.is_running());
}

#[tokio::test]
async fn download_and_decrypt_media_requires_source() {
    let a = make_adapter("https://ilink.invalid");
    let err = WeChatAdapter::download_and_decrypt_media(
        &a.inner,
        Some(""),
        None,
        None,
        Duration::from_secs(1),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, GatewayError::Platform(ref m) if m.contains("neither")));
}

#[tokio::test]
async fn download_and_decrypt_media_via_mock_cdn() {
    let server = MockServer::start().await;
    let key: [u8; 16] = rand::random();
    let plaintext = b"hello weixin media";
    let ct = aes128_ecb_encrypt(plaintext, &key);
    Mock::given(method("GET"))
        .and(path("/download"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(ct.clone()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/raw"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"raw".to_vec()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/missing"))
        .respond_with(ResponseTemplate::new(404).set_body_string("nope"))
        .mount(&server)
        .await;
    let a = make_adapter(&server.uri());
    let key_b64 = base64::engine::general_purpose::STANDARD.encode(key);
    let out = WeChatAdapter::download_and_decrypt_media(
        &a.inner,
        Some("q1"),
        Some(&key_b64),
        None,
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert_eq!(out, plaintext.to_vec());

    let raw_url = format!("{}/raw", server.uri());
    let out = WeChatAdapter::download_and_decrypt_media(
        &a.inner,
        None,
        None,
        Some(&raw_url),
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert_eq!(out, b"raw".to_vec());

    let missing = format!("{}/missing", server.uri());
    let err = WeChatAdapter::download_and_decrypt_media(
        &a.inner,
        None,
        None,
        Some(&missing),
        Duration::from_secs(5),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, GatewayError::ConnectionFailed(ref m) if m.contains("404")));
}

#[test]
fn image_aes_key_and_media_map() {
    let item = serde_json::json!({
        "image_item": {
            "aeskey": "00112233445566778899aabbccddeeff",
            "media": { "aes_key": "fallback" }
        }
    });
    let expected = base64::engine::general_purpose::STANDARD.encode([
        0x00u8, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee,
        0xff,
    ]);
    assert_eq!(WeChatAdapter::image_aes_key_b64(&item), Some(expected));

    let item = serde_json::json!({
        "image_item": { "aeskey": "xyz", "media": { "aes_key": "fallback" } }
    });
    assert_eq!(
        WeChatAdapter::image_aes_key_b64(&item),
        Some("fallback".to_string())
    );
    let item = serde_json::json!({ "image_item": {} });
    assert_eq!(WeChatAdapter::image_aes_key_b64(&item), None);

    let v = serde_json::json!({ "video_item": { "media": { "a": 1 } } });
    assert_eq!(
        WeChatAdapter::media_map(&v, "video_item"),
        Some(&serde_json::json!({ "a": 1 }))
    );
    assert!(WeChatAdapter::media_map(&v, "image_item").is_none());
}

#[tokio::test]
async fn media_line_for_item_failure_paths_return_none() {
    let a = make_adapter("https://ilink.invalid");
    let dir = tempfile::tempdir().expect("temporary cache");
    let items = [
        serde_json::json!({ "type": 2, "image_item": { "media": {} } }),
        serde_json::json!({ "type": 2 }),
        serde_json::json!({ "type": 5, "video_item": { "media": {} } }),
        serde_json::json!({ "type": 4, "file_item": { "media": {}, "file_name": "a.txt" } }),
        serde_json::json!({ "type": 3, "voice_item": { "text": "hi", "media": {} } }),
        serde_json::json!({ "type": 3, "voice_item": { "text": "", "media": {} } }),
        serde_json::json!({ "type": 99 }),
        serde_json::json!({ "no_type": true }),
    ];
    for item in &items {
        assert!(
            WeChatAdapter::media_line_for_item(&a.inner, item, dir.path())
                .await
                .is_none()
        );
    }
    let list = vec![serde_json::json!({
        "type": 2,
        "image_item": { "media": {} },
        "ref_msg": { "message_item": { "type": 5, "video_item": { "media": {} } } }
    })];
    assert!(
        WeChatAdapter::collect_media_lines(&a.inner, &list, dir.path())
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn inbound_files_deliver_text_and_cached_attachments() {
    let server = MockServer::start().await;
    let key: [u8; 16] = rand::random();
    let plaintext = b"Library survey notes";
    Mock::given(method("GET"))
        .and(path("/download"))
        .and(query_param("encrypted_query_param", "notes"))
        .respond_with(
            ResponseTemplate::new(200).set_body_bytes(aes128_ecb_encrypt(plaintext, &key)),
        )
        .expect(1)
        .mount(&server)
        .await;
    let quoted = b"Referenced appendix";
    Mock::given(method("GET"))
        .and(path("/appendix"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(quoted.to_vec()))
        .expect(1)
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().expect("temporary cache");
    let cache_dir = dir.path().join("media");
    let message = deliver_with_cache(
        test_config(&server.uri()),
        json!({
            "from_user_id": "u1",
            "item_list": [
                { "type": 1, "text_item": { "text": "Survey" } },
                {
                    "type": 4,
                    "file_item": {
                        "file_name": "croft-manor-notes.txt",
                        "media": {
                            "encrypt_query_param": "notes",
                            "aes_key": base64::engine::general_purpose::STANDARD.encode(key)
                        }
                    },
                    "ref_msg": {
                        "message_item": {
                            "type": 4,
                            "file_item": {
                                "file_name": "appendix",
                                "media": { "full_url": format!("{}/appendix", server.uri()) }
                            }
                        }
                    }
                }
            ]
        }),
        &cache_dir,
    )
    .await
    .expect("message delivered");

    let files: Vec<_> = std::fs::read_dir(&cache_dir)
        .expect("cache directory")
        .map(|entry| entry.expect("cache entry").path())
        .collect();
    assert_eq!(files.len(), 2);
    let attachment = files
        .iter()
        .find(|p| p.extension().is_some_and(|e| e == "txt"))
        .unwrap();
    let quoted_attachment = files
        .iter()
        .find(|p| p.extension().is_some_and(|e| e == "bin"))
        .unwrap();
    assert_eq!(std::fs::read(attachment).unwrap(), plaintext);
    assert_eq!(std::fs::read(quoted_attachment).unwrap(), quoted);
    assert_eq!(
        message.text,
        format!(
            "Survey\n[文件 croft-manor-notes.txt: {}]\n[文件 appendix: {}]",
            attachment.to_string_lossy(),
            quoted_attachment.to_string_lossy()
        )
    );
}

#[tokio::test]
async fn inbound_media_preserves_downloaded_bytes_and_skips_an_unavailable_cache() {
    let server = MockServer::start().await;
    let bytes = b"opaque media bytes";
    Mock::given(method("GET"))
        .and(path("/media"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes.to_vec()))
        .expect(4)
        .mount(&server)
        .await;
    let adapter = make_adapter(&server.uri());
    let full_url = format!("{}/media", server.uri());
    let dir = tempfile::tempdir().expect("temporary cache");

    for (item_type, item_field, extension, label) in [
        (2, "image_item", "jpg", "图片"),
        (5, "video_item", "mp4", "视频"),
        (3, "voice_item", "silk", "语音"),
    ] {
        let item = json!({
            "type": item_type,
            (item_field): { "media": { "full_url": full_url } }
        });
        let cache = dir.path().join(extension);
        let line = WeChatAdapter::media_line_for_item(&adapter.inner, &item, &cache)
            .await
            .expect("attachment line");
        let entries = std::fs::read_dir(cache).expect("cache directory");
        let files: Vec<_> = entries
            .map(|entry| entry.expect("cache entry").path())
            .collect();
        assert_eq!(files.len(), 1);
        let file = &files[0];
        assert_eq!(file.extension().unwrap(), extension);
        assert_eq!(std::fs::read(file).unwrap(), bytes);
        assert_eq!(line, format!("[{label}: {}]", file.to_string_lossy()));
    }

    let unavailable = dir.path().join("occupied");
    std::fs::write(&unavailable, b"original").unwrap();
    let message = deliver_with_cache(
        test_config(&server.uri()),
        json!({
             "from_user_id": "u1",
             "item_list": [
                 { "type": 1, "text_item": { "text": "Survey" } },
                 { "type": 2, "image_item": { "media": { "full_url": full_url } } }
             ]
        }),
        &unavailable,
    )
    .await
    .expect("text delivered despite cache failure");
    assert_eq!(message.text, "Survey");
    assert_eq!(std::fs::read(unavailable).unwrap(), b"original");
}

#[tokio::test]
async fn upload_ciphertext_missing_header_errors() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/upload"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let a = make_adapter(&server.uri());
    let err = WeChatAdapter::upload_ciphertext_to_cdn(&a.inner, b"ct", "p", "fk")
        .await
        .unwrap_err();
    assert!(
        matches!(err, GatewayError::ConnectionFailed(ref m) if m.contains("missing x-encrypted-param"))
    );
}

#[test]
fn outbound_media_item_image_and_video() {
    let v = WeChatAdapter::outbound_media_item(MEDIA_IMAGE, "eq", "k", 32, 20, "a.png");
    assert_eq!(v["type"], ITEM_IMAGE);
    assert_eq!(v["image_item"]["mid_size"], 32);
    assert_eq!(v["image_item"]["media"]["encrypt_query_param"], "eq");
    assert_eq!(v["image_item"]["media"]["aes_key"], "k");
    let v = WeChatAdapter::outbound_media_item(MEDIA_VIDEO, "eq2", "k2", 48, 40, "a.mp4");
    assert_eq!(v["type"], ITEM_VIDEO);
    assert_eq!(v["video_item"]["video_size"], 48);
    assert_eq!(v["video_item"]["media"]["encrypt_type"], 1);
}

#[test]
fn ilink_headers_authorization_variants() {
    let h = WeChatAdapter::ilink_headers(None, "{}");
    assert!(!h.contains_key("authorization"));
    assert_eq!(h.get("content-length").unwrap().to_str().unwrap(), "2");
    let h = WeChatAdapter::ilink_headers(Some("bad\nvalue"), "{}");
    assert!(!h.contains_key("authorization"));
    let h = WeChatAdapter::ilink_headers(Some("ok"), "{}");
    assert_eq!(
        h.get("authorization").unwrap().to_str().unwrap(),
        "Bearer ok"
    );
}

#[tokio::test]
async fn get_updates_ok_and_invalid_json() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/ilink/bot/getupdates"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({ "ret": 0, "msgs": [] })),
        )
        .mount(&server)
        .await;
    let a = make_adapter(&server.uri());
    let v = WeChatAdapter::get_updates(&a.inner, "buf-1", 10)
        .await
        .unwrap();
    assert_eq!(v["ret"], 0);
    let bodies = bodies_for(&server, "/ilink/bot/getupdates").await;
    assert_eq!(bodies.len(), 1);
    assert_eq!(bodies[0]["get_updates_buf"], "buf-1");
    assert_eq!(bodies[0]["base_info"]["channel_version"], CHANNEL_VERSION);

    let bad = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/ilink/bot/getupdates"))
        .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
        .mount(&bad)
        .await;
    let b = make_adapter(&bad.uri());
    let err = WeChatAdapter::get_updates(&b.inner, "", 10)
        .await
        .unwrap_err();
    assert!(matches!(err, GatewayError::ConnectionFailed(ref m) if m.contains("weixin JSON")));
}

#[tokio::test]
async fn polling_reuses_the_cursor_after_failed_updates() {
    const FIXTURE: &str = "REFORMED_WEIXIN_POLL_FIXTURE";
    if std::env::var_os(FIXTURE).is_none() {
        let home = tempfile::tempdir().unwrap();
        let test = concat!(
            module_path!(),
            "::polling_reuses_the_cursor_after_failed_updates"
        )
        .split_once("::")
        .unwrap()
        .1;
        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
        child
            .env_clear()
            .env(FIXTURE, "1")
            .env("HERMES_HOME", home.path())
            .envs(Some("SystemRoot").zip(std::env::var_os("SystemRoot")))
            .envs(Some("LLVM_PROFILE_FILE").zip(std::env::var_os("LLVM_PROFILE_FILE")))
            .current_dir(home.path())
            .kill_on_drop(true)
            .args(["--exact", test]);
        let child = tokio::time::timeout(Duration::from_secs(20), child.output())
            .await
            .expect("isolated polling fixture timed out")
            .expect("run polling fixture in an isolated home");
        assert!(child.status.success(), "{child:?}");
        assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
        return;
    }

    let server = MockServer::start().await;
    let adapter = make_adapter(&server.uri());
    let account = &adapter.config().account_id;
    WeChatAdapter::save_sync_buf(account, "fixture-before");
    let stored_cursors = Arc::new(std::sync::Mutex::new(Vec::new()));
    let message = |text: &str| {
        json!({
            "from_user_id": "fixture-sender",
            "item_list": text_items(text),
        })
    };
    for (priority, response) in [
        (
            1,
            ResponseTemplate::new(503).set_body_string("fixture unavailable"),
        ),
        (
            2,
            ResponseTemplate::new(200).set_body_json(json!({
                "ret": -1,
                "get_updates_buf": "fixture-discarded",
                "msgs": [message("discard this update")],
            })),
        ),
        (
            3,
            ResponseTemplate::new(200).set_body_json(json!({
                "ret": 0,
                "get_updates_buf": "fixture-after",
                "longpolling_timeout_ms": 5000,
                "msgs": [message("resumed update")],
            })),
        ),
    ] {
        let stored_cursors = stored_cursors.clone();
        let account = account.clone();
        Mock::given(method("POST"))
            .and(path("/ilink/bot/getupdates"))
            .and(body_partial_json(
                json!({"get_updates_buf": "fixture-before"}),
            ))
            .respond_with(move |_: &wiremock::Request| {
                stored_cursors
                    .lock()
                    .unwrap()
                    .push(WeChatAdapter::load_sync_buf(&account));
                response.clone()
            })
            .with_priority(priority)
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
    }

    let resumed = Arc::new(Notify::new());
    let observed = resumed.clone();
    Mock::given(method("POST"))
        .and(path("/ilink/bot/getupdates"))
        .and(body_partial_json(
            json!({"get_updates_buf": "fixture-after"}),
        ))
        .respond_with(move |_: &wiremock::Request| {
            observed.notify_one();
            ResponseTemplate::new(200).set_delay(Duration::from_secs(3))
        })
        .expect(1)
        .mount(&server)
        .await;

    let (sender, mut inbound) = mpsc::channel(4);
    adapter.set_inbound_sender(sender).await;
    adapter.start().await.unwrap();
    let delivered = tokio::time::timeout(Duration::from_secs(12), async {
        let incoming = inbound.recv().await.expect("receive resumed update");
        resumed.notified().await;
        incoming
    })
    .await;
    adapter.stop().await.unwrap();
    let incoming = delivered.expect("poller recovers and sends the updated cursor");
    assert_eq!(incoming.user_id, "fixture-sender");
    assert_eq!(incoming.text, "resumed update");
    assert!(inbound.try_recv().is_err());
    assert_eq!(*stored_cursors.lock().unwrap(), ["fixture-before"; 3]);
    assert_eq!(WeChatAdapter::load_sync_buf(account), "fixture-after");
    assert_eq!(bodies_for(&server, "/ilink/bot/getupdates").await.len(), 4);
}

#[tokio::test]
async fn weixin_persisted_token_invalid_files_poll_exit_and_cdn_put_error() {
    let unique = format!("cov-wx-{}", Uuid::new_v4().simple());

    // new() with empty token and no saved file -> error (lines 338-340, 385-387)
    let mut cfg = test_config("http://127.0.0.1:1");
    cfg.account_id = unique.clone();
    cfg.token.clear();
    assert!(WeChatAdapter::new(cfg.clone()).is_err());

    // new() loads persisted token from account file (lines 333-335, 385-394)
    let acc_path = WeChatAdapter::account_json_path(&unique);
    let _ = std::fs::create_dir_all(WeChatAdapter::accounts_dir());
    std::fs::write(&acc_path, r#"{"token":" persisted-tok "}"#).expect("write acc");
    let adapter = WeChatAdapter::new(cfg).expect("loaded persisted token");
    assert_eq!(adapter.config().token, "persisted-tok");
    let _ = std::fs::remove_file(&acc_path);

    // load_sync_buf missing file (399) and invalid JSON (402)
    assert_eq!(WeChatAdapter::load_sync_buf(&unique), "");
    let sync_path = WeChatAdapter::sync_buf_path(&unique);
    std::fs::write(&sync_path, "not-json").expect("write sync");
    assert_eq!(WeChatAdapter::load_sync_buf(&unique), "");
    let _ = std::fs::remove_file(&sync_path);

    // restore_context with invalid JSON (749)
    let ctx_path = WeChatAdapter::context_path(&unique);
    std::fs::write(&ctx_path, "not-json").expect("write ctx");
    WeChatAdapter::restore_context(&adapter.inner).await;
    let _ = std::fs::remove_file(&ctx_path);

    // process_inbound with inbound_tx == None (1005)
    let tmp_dir = tempfile::tempdir().expect("tmp");
    WeChatAdapter::process_inbound(
        adapter.inner.clone(),
        json!({
            "from_user_id": "u1",
            "message_id": "m-nosender",
            "item_list": [{ "type": ITEM_TEXT, "text_item": { "text": "hello" } }]
        }),
        tmp_dir.path(),
    )
    .await;

    // poll_loop exits immediately when not running (1063)
    WeChatAdapter::poll_loop(adapter.inner.clone()).await;

    // start() -> poll_loop exits cleanly via stop notify (1051, 1326)
    let server = MockServer::start().await;
    let seen_poll = Arc::new(tokio::sync::Notify::new());
    let seen_poll_tx = seen_poll.clone();
    Mock::given(method("POST"))
        .and(path("/ilink/bot/getupdates"))
        .respond_with(move |_: &wiremock::Request| {
            seen_poll_tx.notify_one();
            ResponseTemplate::new(200).set_body_json(json!({ "ret": 0, "msgs": [] }))
        })
        .mount(&server)
        .await;
    let mut poll_cfg = test_config(&server.uri());
    poll_cfg.account_id = format!("cov-poll-{}", Uuid::new_v4().simple());
    let poll_adapter = WeChatAdapter::new(poll_cfg).expect("poll adapter");
    poll_adapter.start().await.expect("start");
    tokio::time::timeout(Duration::from_secs(5), seen_poll.notified())
        .await
        .expect("polled");
    poll_adapter.inner.base.mark_stopped();
    poll_adapter.inner.stop.notify_waiters();
    let mut task = poll_adapter
        .poll_task
        .write()
        .await
        .take()
        .expect("poll task");
    let res = tokio::time::timeout(Duration::from_secs(5), &mut task).await;
    task.abort();
    res.expect("poll task timed out")
        .expect("poll task exited with error");

    // poll_loop SESSION_EXPIRED branch (1025-1026) aborted after request observed
    let exp_server = MockServer::start().await;
    let exp_seen = Arc::new(tokio::sync::Notify::new());
    let exp_seen_tx = exp_seen.clone();
    Mock::given(method("POST"))
        .and(path("/ilink/bot/getupdates"))
        .respond_with(move |_: &wiremock::Request| {
            exp_seen_tx.notify_one();
            ResponseTemplate::new(200).set_body_json(json!({ "ret": SESSION_EXPIRED }))
        })
        .mount(&exp_server)
        .await;
    let mut exp_cfg = test_config(&exp_server.uri());
    exp_cfg.account_id = format!("cov-exp-{}", Uuid::new_v4().simple());
    let exp_adapter = WeChatAdapter::new(exp_cfg).expect("exp adapter");
    exp_adapter.start().await.expect("start exp");
    tokio::time::timeout(Duration::from_secs(5), exp_seen.notified())
        .await
        .expect("exp polled");
    tokio::time::sleep(Duration::from_millis(50)).await;
    exp_adapter.stop().await.expect("stop exp");

    // send_ilink_file CDN PUT upload_full_url transport error (1186-1187)
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_addr = closed.local_addr().unwrap();
    drop(closed);
    Mock::given(method("POST"))
        .and(path("/ilink/bot/getuploadurl"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "upload_full_url": format!("http://{closed_addr}/put") })),
        )
        .mount(&server)
        .await;
    let file_path = tmp_dir.path().join("sample.txt");
    std::fs::write(&file_path, b"hello").expect("write");
    assert!(poll_adapter
        .send_ilink_file("u1", &file_path, None)
        .await
        .is_err());
}

#[path = "weixin_part2_coverage_gen.rs"]
mod weixin_part2_coverage_gen;
