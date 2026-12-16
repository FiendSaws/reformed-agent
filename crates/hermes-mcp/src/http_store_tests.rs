use std::collections::BTreeMap;
use std::fs;

use tempfile::tempdir;

use super::*;

fn sample_server(name: &str, url: &str) -> NamedHttpMcpServer {
    NamedHttpMcpServer {
        name: name.to_string(),
        url: url.to_string(),
        headers: BTreeMap::new(),
        bearer_token: None,
        enabled: true,
    }
}

#[test]
fn empty_store_crud_sorting_and_persistence_roundtrip() {
    let dir = tempdir().unwrap();
    let store = HttpMcpServerStore::in_dir(dir.path().join("nested"));
    assert_eq!(
        store.path(),
        dir.path().join("nested").join(DEFAULT_STORE_FILENAME)
    );
    assert!(store.list().unwrap().is_empty());
    assert!(store.list_summaries().unwrap().is_empty());
    assert!(store.get("alpha").unwrap().is_none());
    assert!(store.get("../bad").is_err());
    assert!(!store.remove("alpha").unwrap());
    assert!(store.remove("../bad").is_err());

    let mut zeta = sample_server("zeta_1-ok", "https://mcp.example.com/v1");
    zeta.headers
        .insert("x-api-key".into(), "hdr-secret-val".into());
    zeta.bearer_token = Some("tok-secret-val".into());

    let mut alpha = sample_server("alpha-local", "http://127.0.0.1:8080/mcp");
    alpha.enabled = false;

    let zeta_summary = store.upsert(zeta.clone()).unwrap();
    assert_eq!(zeta_summary.name, "zeta_1-ok");
    assert_eq!(zeta_summary.header_names, vec!["x-api-key"]);
    assert!(zeta_summary.has_bearer_token);
    store.upsert(alpha.clone()).unwrap();

    let listed = store.list().unwrap();
    assert_eq!(listed, vec![alpha.clone(), zeta.clone()]);
    let summaries = store.list_summaries().unwrap();
    assert_eq!(
        summaries
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>(),
        vec!["alpha-local", "zeta_1-ok"]
    );
    assert_eq!(store.get("zeta_1-ok").unwrap(), Some(zeta));

    // Upsert replaces existing entry without duplicating.
    let mut updated = alpha.clone();
    updated.enabled = true;
    store.upsert(updated.clone()).unwrap();
    assert_eq!(store.get("alpha-local").unwrap(), Some(updated));
    assert_eq!(store.list().unwrap().len(), 2);

    assert!(store.remove("alpha-local").unwrap());
    assert!(!store.remove("alpha-local").unwrap());
    assert_eq!(store.list().unwrap().len(), 1);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(store.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn debug_display_and_summary_redact_headers_and_bearer_token() {
    let mut server = sample_server("billing-mcp", "https://billing.example.com/mcp");
    server
        .headers
        .insert("x-custom-auth".into(), "very-private-hdr".into());
    server.bearer_token = Some("very-private-tok".into());

    let debug_str = format!("{server:?}");
    let display_str = format!("{server}");
    let summary_str = format!("{}", server.summary());
    for rendered in [&debug_str, &display_str, &summary_str] {
        assert!(!rendered.contains("very-private-hdr"), "{rendered}");
        assert!(!rendered.contains("very-private-tok"), "{rendered}");
        assert!(rendered.contains(REDACTED_VALUE), "{rendered}");
    }
    assert!(debug_str.contains("x-custom-auth"));

    let plain = sample_server("plain-mcp", "http://localhost:9000/mcp");
    let plain_display = format!("{plain}");
    assert!(plain_display.contains("bearer=none"));
    assert!(!plain_display.contains(REDACTED_VALUE));
}

#[test]
fn validation_enforces_name_url_header_and_token_boundaries() {
    // Name boundaries: 1..=64, starts alphanumeric, only [A-Za-z0-9_-].
    let max_name = "a".repeat(MAX_SERVER_NAME_LEN);
    let over_name = "a".repeat(MAX_SERVER_NAME_LEN + 1);
    assert!(validate_server_name(&max_name).is_ok());
    for bad in [
        "",
        over_name.as_str(),
        "-leading",
        "_leading",
        "bad/slash",
        "bad\\slash",
        "bad.dot",
        "bad space",
        "bad\x1bctrl",
    ] {
        assert!(
            validate_server_name(bad).is_err(),
            "expected err for {bad:?}"
        );
    }

    // URL validation: HTTPS or loopback HTTP, no userinfo.
    assert!(validate_server_entry(&sample_server("ok1", "https://mcp.example.com")).is_ok());
    assert!(validate_server_entry(&sample_server("ok2", "http://localhost:3000/mcp")).is_ok());
    assert!(validate_server_entry(&sample_server("ok3", "http://[::1]:3000/mcp")).is_ok());
    let cred_url = format!("https://{}@mcp.example.com/mcp", "alice:pw");
    for bad_url in [
        "http://mcp.example.com/mcp",
        "ftp://mcp.example.com/mcp",
        "not-a-url",
        cred_url.as_str(),
    ] {
        assert!(
            validate_server_entry(&sample_server("srv", bad_url)).is_err(),
            "expected url err for {bad_url}"
        );
    }

    // Header count, name length, value length, and invalid chars.
    let mut entry = sample_server("hdrs", "https://mcp.example.com");
    for i in 0..MAX_HEADERS_PER_SERVER {
        entry.headers.insert(format!("x-h-{i}"), "ok".into());
    }
    assert!(validate_server_entry(&entry).is_ok());
    entry.headers.insert("x-h-extra".into(), "ok".into());
    assert!(validate_server_entry(&entry).is_err());

    let mut hdr_bounds = sample_server("hb", "https://mcp.example.com");
    hdr_bounds.headers.insert(
        "x".repeat(MAX_HEADER_NAME_LEN),
        "v".repeat(MAX_HEADER_VALUE_LEN),
    );
    assert!(validate_server_entry(&hdr_bounds).is_ok());

    for (k, v) in [
        ("".to_string(), "ok".to_string()),
        ("x".repeat(MAX_HEADER_NAME_LEN + 1), "ok".to_string()),
        ("bad header".to_string(), "ok".to_string()),
        ("x-ok".to_string(), "v".repeat(MAX_HEADER_VALUE_LEN + 1)),
        ("x-ok".to_string(), "bad\r\nval".to_string()),
    ] {
        let mut s = sample_server("hb", "https://mcp.example.com");
        s.headers.insert(k, v);
        assert!(validate_server_entry(&s).is_err());
    }

    // Bearer token boundaries & control/whitespace checks.
    let mut tok = sample_server("tok", "https://mcp.example.com");
    tok.bearer_token = Some("t".repeat(MAX_HEADER_VALUE_LEN));
    assert!(validate_server_entry(&tok).is_ok());
    for bad_tok in [
        "".to_string(),
        "t".repeat(MAX_HEADER_VALUE_LEN + 1),
        "bad\x1btok".to_string(),
        "bad tok".to_string(),
    ] {
        tok.bearer_token = Some(bad_tok);
        assert!(validate_server_entry(&tok).is_err());
    }
}

#[test]
fn store_rejects_oversized_corrupt_mismatched_non_regular_and_limit_overflow() {
    let dir = tempdir().unwrap();

    // Non-regular target (directory at store path) fails both load and save.
    let dir_path = dir.path().join("as-dir");
    fs::create_dir(&dir_path).unwrap();
    let dir_store = HttpMcpServerStore::new(&dir_path);
    assert!(dir_store.list().is_err());
    assert!(dir_store.save_map(&BTreeMap::new()).is_err());

    // Parent path that is an existing file fails directory creation on save and load.
    let file_parent = dir.path().join("not-a-dir");
    fs::write(&file_parent, b"x").unwrap();
    let bad_parent_store = HttpMcpServerStore::new(file_parent.join(DEFAULT_STORE_FILENAME));
    assert!(bad_parent_store.save_map(&BTreeMap::new()).is_err());
    #[cfg(unix)]
    assert!(bad_parent_store.list().is_err());

    // Exact MAX_STORE_BYTES is accepted (and verifies `default_enabled` == true); +1 byte is rejected.
    let exact_path = dir.path().join("exact.json");
    let base_json = r#"{"version":1,"servers":{"a":{"name":"a","url":"https://mcp.example.com"}}}"#;
    let mut exact_bytes = base_json.as_bytes().to_vec();
    exact_bytes.resize(MAX_STORE_BYTES as usize, b' ');
    fs::write(&exact_path, &exact_bytes).unwrap();
    let exact_loaded = HttpMcpServerStore::new(&exact_path).list().unwrap();
    assert_eq!(exact_loaded.len(), 1);
    assert!(exact_loaded[0].enabled);

    let big_path = dir.path().join("big.json");
    fs::write(&big_path, vec![b' '; MAX_STORE_BYTES as usize + 1]).unwrap();
    assert!(HttpMcpServerStore::new(&big_path).list().is_err());

    // Unsupported schema version.
    let bad_ver = dir.path().join("ver.json");
    fs::write(&bad_ver, r#"{"version":2,"servers":{}}"#).unwrap();
    assert!(HttpMcpServerStore::new(&bad_ver).list().is_err());

    // Mismatched map key vs entry.name.
    let mismatch = dir.path().join("mismatch.json");
    fs::write(
        &mismatch,
        r#"{"version":1,"servers":{"a":{"name":"b","url":"https://mcp.example.com"}}}"#,
    )
    .unwrap();
    assert!(HttpMcpServerStore::new(&mismatch).list().is_err());

    // Invalid server entry smuggled on disk (e.g. non-loopback HTTP).
    let tampered = dir.path().join("tampered.json");
    fs::write(
        &tampered,
        r#"{"version":1,"servers":{"a":{"name":"a","url":"http://mcp.example.com"}}}"#,
    )
    .unwrap();
    assert!(HttpMcpServerStore::new(&tampered).list().is_err());

    // Server count limit: MAX_SERVERS allowed, existing update allowed, MAX_SERVERS + 1 rejected.
    let full_path = dir.path().join("full.json");
    let mut map = BTreeMap::new();
    for i in 0..MAX_SERVERS {
        let name = format!("srv-{i}");
        map.insert(
            name.clone(),
            sample_server(&name, "https://mcp.example.com"),
        );
    }
    let payload = StoredServersFile {
        version: STORE_SCHEMA_VERSION,
        servers: map.clone(),
    };
    fs::write(&full_path, serde_json::to_vec(&payload).unwrap()).unwrap();
    let full_store = HttpMcpServerStore::new(&full_path);
    assert_eq!(full_store.list().unwrap().len(), MAX_SERVERS);
    assert!(full_store
        .upsert(sample_server("srv-0", "https://mcp.example.com/updated"))
        .is_ok());
    assert!(full_store
        .upsert(sample_server("srv-overflow", "https://mcp.example.com"))
        .is_err());

    // Loading a file already exceeding MAX_SERVERS is rejected.
    map.insert(
        "srv-overflow".into(),
        sample_server("srv-overflow", "https://mcp.example.com"),
    );
    let over_payload = StoredServersFile {
        version: STORE_SCHEMA_VERSION,
        servers: map,
    };
    fs::write(&full_path, serde_json::to_vec(&over_payload).unwrap()).unwrap();
    assert!(full_store.list().is_err());
}

#[cfg(unix)]
#[test]
fn unix_symlink_store_path_is_rejected_for_read_and_write() {
    let dir = tempdir().unwrap();
    let outside = dir.path().join("outside.json");
    fs::write(&outside, r#"{"version":1,"servers":{}}"#).unwrap();
    let link = dir.path().join(DEFAULT_STORE_FILENAME);
    std::os::unix::fs::symlink(&outside, &link).unwrap();

    let store = HttpMcpServerStore::new(&link);
    assert!(store.list().is_err());
    assert!(store
        .upsert(sample_server("srv", "https://mcp.example.com"))
        .is_err());
}
