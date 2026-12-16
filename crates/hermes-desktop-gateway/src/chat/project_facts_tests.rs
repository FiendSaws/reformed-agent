//! Unit tests for `machine.facts` and `projects.tree`.

use std::sync::Arc;

use hermes_config::GatewayConfig;
use serde_json::{json, Value};
use tokio::sync::mpsc;

use super::{Chat, Conn, INVALID_PARAMS};

fn test_chat(workspace: Option<std::path::PathBuf>) -> Arc<Chat> {
    let mut chat = Chat::new(GatewayConfig::default());
    if let Some(dir) = workspace {
        chat = chat.with_workspace_dir(dir);
    }
    Arc::new(chat)
}

fn test_conn(canonical: bool) -> (Conn, mpsc::UnboundedReceiver<super::Outgoing>) {
    let (tx, rx) = mpsc::unbounded_channel();
    (Conn::new(1, tx, canonical), rx)
}

#[tokio::test]
async fn machine_facts_returns_bounded_os_version_and_grouped_capabilities() {
    let chat = test_chat(None);
    let (conn, _rx) = test_conn(true);

    let res = chat
        .call(&conn, "machine.facts", Value::Null)
        .await
        .expect("machine.facts succeeds");
    assert_eq!(res["os"], std::env::consts::OS);
    assert_eq!(res["arch"], std::env::consts::ARCH);
    assert_eq!(res["family"], std::env::consts::FAMILY);
    assert!(res["logical_cpus"].as_u64().unwrap() >= 1);
    assert_eq!(
        res["gateway_version"],
        hermes_core::version::PACKAGE_VERSION
    );
    assert_eq!(
        res["gateway_version_label"],
        hermes_core::version::version_label()
    );
    assert_eq!(
        res["gateway_git_sha"],
        json!(hermes_core::version::build_git_sha())
    );
    assert!(res["total_methods"].as_u64().unwrap() > 10);

    let caps = res["capabilities"].as_object().unwrap();
    assert!(caps["machine"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "machine.facts"));
    assert!(caps["projects"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "projects.tree"));
}

#[tokio::test]
async fn projects_tree_discovers_sorted_entries_and_multi_folder_git_repos() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join(".git")).unwrap();
    std::fs::write(root.path().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::create_dir_all(root.path().join("alpha/.git")).unwrap();
    std::fs::write(root.path().join("alpha/lib.rs"), "fn a() {}\n").unwrap();
    std::fs::create_dir_all(root.path().join("beta/sub")).unwrap();
    std::fs::write(root.path().join("beta/.git"), "gitdir: ../alpha/.git\n").unwrap();
    std::fs::write(root.path().join("beta/sub/deep.txt"), "hello").unwrap();
    std::fs::write(root.path().join("readme.md"), "doc").unwrap();

    let chat = test_chat(Some(root.path().to_path_buf()));
    let (conn, _rx) = test_conn(true);

    let res = chat
        .call(&conn, "projects.tree", Value::Null)
        .await
        .expect("default workspace projects.tree succeeds");
    assert_eq!(res["subpath"], "");
    assert_eq!(res["max_depth"], 3);
    assert_eq!(res["max_entries"], 200);
    assert_eq!(res["truncated"], false);
    assert_eq!(res["skipped_symlinks"], 0);
    assert_eq!(res["git_repos"], json!([".", "alpha", "beta"]));

    let paths: Vec<&str> = res["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        vec![
            "alpha",
            "beta",
            "readme.md",
            "alpha/lib.rs",
            "beta/sub",
            "beta/sub/deep.txt",
        ]
    );
    assert_eq!(res["entry_count"], 6);
    let readme = res["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["path"] == "readme.md")
        .unwrap();
    assert_eq!(readme["kind"], "file");
    assert_eq!(readme["size_bytes"], 3);
    assert_eq!(readme["depth"], 1);
    let alpha = &res["entries"][0];
    assert_eq!(alpha["kind"], "dir");
    assert_eq!(alpha["is_git_repo"], true);

    let sub = chat
        .call(
            &conn,
            "projects.tree",
            json!({ "subpath": "./beta", "max_depth": 2, "max_entries": 10 }),
        )
        .await
        .expect("subpath succeeds");
    assert_eq!(sub["subpath"], "beta");
    assert_eq!(sub["git_repos"], json!(["."]));
    assert_eq!(sub["entry_count"], 2);
}

#[tokio::test]
async fn projects_tree_enforces_depth_and_entry_bounds_and_truncation() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("a/b/c")).unwrap();
    std::fs::write(root.path().join("a/b/c/leaf.txt"), "x").unwrap();
    std::fs::write(root.path().join("f1.txt"), "1").unwrap();
    std::fs::write(root.path().join("f2.txt"), "2").unwrap();

    let chat = test_chat(Some(root.path().to_path_buf()));
    let (conn, _rx) = test_conn(true);

    let zero = chat
        .call(
            &conn,
            "projects.tree",
            json!({ "max_depth": 0, "max_entries": 1 }),
        )
        .await
        .expect("depth 0 succeeds");
    assert_eq!(zero["entry_count"], 0);
    assert_eq!(zero["truncated"], false);

    let max_ok = chat
        .call(
            &conn,
            "projects.tree",
            json!({
                "root": root.path().to_string_lossy(),
                "subpath": "",
                "max_depth": 6,
                "max_entries": 500
            }),
        )
        .await
        .expect("upper bounds accepted");
    assert_eq!(max_ok["max_depth"], 6);
    assert_eq!(max_ok["max_entries"], 500);
    assert_eq!(max_ok["entry_count"], 6);
    assert_eq!(max_ok["truncated"], false);

    let depth_one = chat
        .call(
            &conn,
            "projects.tree",
            json!({ "max_depth": 1, "max_entries": 10 }),
        )
        .await
        .expect("depth 1 non-truncated succeeds");
    assert_eq!(depth_one["entry_count"], 3);
    assert_eq!(depth_one["truncated"], false);

    let trunc = chat
        .call(
            &conn,
            "projects.tree",
            json!({ "max_depth": 1, "max_entries": 2 }),
        )
        .await
        .expect("truncation succeeds");
    assert_eq!(trunc["entry_count"], 2);
    assert_eq!(trunc["truncated"], true);

    let nulls = chat
        .call(
            &conn,
            "projects.tree",
            json!({ "root": null, "subpath": null, "max_depth": null, "max_entries": null }),
        )
        .await
        .expect("null params use defaults");
    assert_eq!(nulls["max_depth"], 3);
    assert_eq!(nulls["max_entries"], 200);
}

#[tokio::test]
async fn projects_tree_rejects_invalid_params_and_root_escapes() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("only_file.txt");
    std::fs::write(&file, "hi").unwrap();

    let chat_no_ws = test_chat(None);
    let chat = test_chat(Some(root.path().to_path_buf()));
    let (conn, _rx) = test_conn(true);

    let err = chat_no_ws
        .call(&conn, "projects.tree", Value::Null)
        .await
        .unwrap_err();
    assert_eq!(err.0, INVALID_PARAMS);

    let bad_cases = [
        json!({ "max_depth": -1 }),
        json!({ "max_depth": 7 }),
        json!({ "max_depth": "3" }),
        json!({ "max_entries": 0 }),
        json!({ "max_entries": 501 }),
        json!({ "max_entries": "5" }),
        json!({ "root": 42 }),
        json!({ "root": "   " }),
        json!({ "root": "a\0b" }),
        json!({ "root": "x".repeat(4097) }),
        json!({ "root": file.to_string_lossy() }),
        json!({ "root": root.path().join("missing_dir").to_string_lossy() }),
        json!({ "subpath": 99 }),
        json!({ "subpath": "a\0b" }),
        json!({ "subpath": "s".repeat(1025) }),
        json!({ "subpath": "../outside" }),
        json!({ "subpath": "a/../b" }),
        json!({ "subpath": "/abs/path" }),
        json!({ "subpath": "only_file.txt" }),
        json!({ "subpath": "does_not_exist" }),
    ];
    for case in bad_cases {
        let err = chat
            .call(&conn, "projects.tree", case.clone())
            .await
            .unwrap_err();
        assert_eq!(err.0, INVALID_PARAMS, "expected INVALID_PARAMS for {case}");
    }

    for root_case in [
        json!({ "root": "   " }),
        json!({ "root": "a\0b" }),
        json!({ "root": "x".repeat(4097) }),
    ] {
        let err = chat
            .call(&conn, "projects.tree", root_case)
            .await
            .unwrap_err();
        assert_eq!(err.1, "root must be a valid non-empty path");
    }
    for sub_case in [
        json!({ "subpath": "a\0b" }),
        json!({ "subpath": "s".repeat(1025) }),
    ] {
        let err = chat
            .call(&conn, "projects.tree", sub_case)
            .await
            .unwrap_err();
        assert_eq!(err.1, "subpath is too long or contains NUL");
    }
    assert!(super::project_facts::validate_path_input("", 4096, "bad").is_err());
    assert!(super::project_facts::validate_path_input(&"a".repeat(4096), 4096, "bad").is_ok());
    assert!(super::project_facts::validate_path_input(&"a".repeat(4097), 4096, "bad").is_err());
    assert!(super::project_facts::validate_path_input("a\0b", 4096, "bad").is_err());
    assert!(super::project_facts::validate_path_input(&"a".repeat(1024), 1024, "bad").is_ok());
    assert!(super::project_facts::validate_path_input(&"a".repeat(1025), 1024, "bad").is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn projects_tree_handles_in_root_and_escaping_symlinks_safely() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.txt"), "nope").unwrap();
    std::fs::create_dir_all(root.path().join("inside")).unwrap();
    std::fs::write(root.path().join("inside/ok.txt"), "ok").unwrap();

    symlink(outside.path(), root.path().join("escape_dir")).unwrap();
    symlink(
        outside.path().join("secret.txt"),
        root.path().join("escape_file"),
    )
    .unwrap();
    symlink(
        root.path().join("missing_target"),
        root.path().join("broken_link"),
    )
    .unwrap();
    symlink(root.path().join("inside"), root.path().join("in_root_link")).unwrap();

    let chat = test_chat(Some(root.path().to_path_buf()));
    let (conn, _rx) = test_conn(true);

    let err = chat
        .call(&conn, "projects.tree", json!({ "subpath": "escape_dir" }))
        .await
        .unwrap_err();
    assert_eq!(err.0, INVALID_PARAMS);

    let res = chat
        .call(&conn, "projects.tree", json!({ "max_depth": 2 }))
        .await
        .expect("tree walk succeeds");
    assert_eq!(res["skipped_symlinks"], 3);
    let paths: Vec<&str> = res["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, vec!["in_root_link", "inside", "inside/ok.txt"]);
    assert_eq!(res["entries"][0]["kind"], "symlink");

    let trunc = chat
        .call(
            &conn,
            "projects.tree",
            json!({ "max_depth": 1, "max_entries": 1 }),
        )
        .await
        .expect("truncated symlink tree succeeds");
    assert_eq!(trunc["entry_count"], 1);
    assert_eq!(trunc["truncated"], true);
}
