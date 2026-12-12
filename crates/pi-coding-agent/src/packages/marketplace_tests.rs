//! Marketplace installs against a local signed release server.

use serde_json::{Value, json};

use super::marketplace::{LEGACY_MARKETPLACE_URL, MARKETPLACE_PUBLIC_KEY, Marketplace, UpdateOutcome};
use super::marketplace_index::{
    MARKETPLACE_TARGETS, MAX_ASSET_BYTES, download_limited, host_target, sha256_hex, verify_signature,
};
use super::marketplace_test_support::{BINARY, MockMarketplace};
use crate::platform::test_http::{TestReply, TestServer, client};

fn read_json(path: &std::path::Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

async fn expect_install_error(mock: &MockMarketplace, index: Value, needle: &str) {
    let dir = tempfile::tempdir().unwrap();
    mock.publish(&index, true);
    let error = mock.marketplace(dir.path(), false).install("todo", None).await.unwrap_err();
    assert!(format!("{error:#}").contains(needle), "{error:#} does not contain {needle}");
    assert!(!dir.path().join("marketplace/packages/todo").exists());
    assert!(!dir.path().join("marketplace/bin").read_dir().is_ok_and(|mut entries| entries.next().is_some()));
}

#[test]
fn embedded_key_and_wrapped_signature_decode() {
    use base64::Engine as _;
    let key = base64::engine::general_purpose::STANDARD.decode(MARKETPLACE_PUBLIC_KEY).unwrap();
    assert_eq!(key.len(), 32);
    let error = verify_signature(&key, b"{}", &[b'A'; 88]).unwrap_err();
    assert!(error.to_string().contains("signature is not valid"));
}

#[tokio::test]
async fn install_writes_native_manifest_and_shares_the_binary() {
    let mock = MockMarketplace::start().await;
    mock.publish(&mock.release("v1.0.0", &["todo", "notes"], "binary-v1"), true);
    let dir = tempfile::tempdir().unwrap();
    let marketplace = mock.marketplace(dir.path(), false);

    let path = marketplace.install("todo", None).await.unwrap();
    assert_eq!(path, marketplace.package_path("todo").unwrap());
    let manifest = read_json(&path.join("package.json"));
    assert_eq!(manifest["name"], "@pi-rust-extensions/todo");
    assert_eq!(manifest["pi"]["native"][0]["args"], json!(["todo"]));
    assert_eq!(manifest["piMarketplace"]["pinned"], false);
    let command = std::path::PathBuf::from(manifest["pi"]["native"][0]["command"].as_str().unwrap());
    assert!(command.is_absolute());
    assert_eq!(std::fs::read_to_string(&command).unwrap(), "binary-v1");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&command).unwrap().permissions().mode() & 0o777, 0o755);
    }

    marketplace.install("notes", None).await.unwrap();
    assert_eq!(mock.server.count(&MockMarketplace::archive_path("v1.0.0")), 1);
    let installed = marketplace.installed().unwrap();
    assert_eq!(installed.iter().map(|package| package.name.as_str()).collect::<Vec<_>>(), ["notes", "todo"]);
    assert!(installed.iter().all(|package| package.binary_path == command && package.tag == "v1.0.0"));
    assert_eq!(marketplace.installed_tag("todo").unwrap().as_deref(), Some("v1.0.0"));

    let catalog = marketplace.browse(None).await.unwrap();
    assert_eq!((catalog.index.tag.as_str(), catalog.installed.len()), ("v1.0.0", 2));
    assert_eq!(catalog.installed("todo").map(|package| package.version.as_str()), Some("1.0.0"));
}

#[tokio::test]
async fn signed_managed_permissions_survive_install_and_executable_is_rechecked() {
    let mock = MockMarketplace::start().await;
    let binary = b"\x7fELF\x02\x01\x01 fixture";
    let target = host_target().unwrap();
    let mut index = mock.release_bytes("v1.0.0", &["todo", "notes"], binary);
    index["extensions"][0]["permissions"] = json!(["workspaceRead"]);
    index["extensions"][1]["permissions"] = json!([]);
    index["binaries"][BINARY][target]["executableSha256"] = json!(sha256_hex(binary));
    mock.publish(&index, true);
    let dir = tempfile::tempdir().unwrap();
    let marketplace = mock.marketplace(dir.path(), false);
    let todo = marketplace.install("todo", None).await.unwrap().join("package.json");
    let notes = marketplace.install("notes", None).await.unwrap().join("package.json");
    assert_eq!(mock.server.count(&MockMarketplace::archive_path("v1.0.0")), 1);
    let native = super::manifest::native_commands(&todo);
    assert_eq!(native[0].plugin_id.as_deref(), Some("todo"));
    assert_eq!(native[0].permissions, Some(["workspaceRead".into()].into()));
    assert_eq!(super::manifest::native_commands(&notes)[0].permissions, Some(Default::default()));

    std::fs::write(&native[0].program, b"changed").unwrap();
    assert!(super::manifest::native_commands(&todo).is_empty());
    assert!(super::manifest::native_commands(&notes).is_empty());

    mock.publish(&mock.release("v1.1.0", &["todo"], "legacy"), true);
    assert!(marketplace.update("todo").await.unwrap_err().to_string().contains("cannot replace managed"));
}

#[tokio::test]
async fn signed_managed_entry_requires_matching_executable_digest() {
    let mock = MockMarketplace::start().await;
    let target = host_target().unwrap();
    let mut index = mock.release("v1.0.0", &["todo"], "fixture");
    index["extensions"][0]["permissions"] = json!([]);
    expect_install_error(&mock, index.clone(), "requires executableSha256").await;

    index["binaries"][BINARY][target]["executableSha256"] = json!(sha256_hex(b"different"));
    let dir = tempfile::tempdir().unwrap();
    mock.publish(&index, true);
    let marketplace = mock.marketplace(dir.path(), false);
    assert!(
        marketplace.install("todo", None).await.unwrap_err().to_string().contains("does not match the signed index")
    );
    assert!(marketplace.installed_package("todo").unwrap().is_none());
}

#[cfg(not(feature = "compatibility"))]
#[tokio::test]
async fn native_profile_rejects_signed_managed_script_entry_points() {
    let mock = MockMarketplace::start().await;
    let script = "#!/bin/sh\n";
    let mut index = mock.release("v1.0.0", &["todo"], script);
    index["extensions"][0]["permissions"] = json!([]);
    index["binaries"][BINARY][host_target().unwrap()]["executableSha256"] = json!(sha256_hex(script.as_bytes()));
    mock.publish(&index, true);
    let dir = tempfile::tempdir().unwrap();
    let installed = mock.marketplace(dir.path(), false).install("todo", None).await.unwrap();
    assert!(super::manifest::native_commands(&installed.join("package.json")).is_empty());
}

#[tokio::test]
async fn install_rejects_a_bad_signature() {
    let mock = MockMarketplace::start().await;
    mock.publish(&mock.release("v1.0.0", &["todo"], "x"), true);
    mock.put("/index.json.sig", mock.signature(b"other bytes"));
    let dir = tempfile::tempdir().unwrap();
    let error = mock.marketplace(dir.path(), false).install("todo", None).await.unwrap_err();
    assert!(error.to_string().contains("signature is not valid"), "{error}");
    let unsigned =
        Marketplace::new(dir.path().into(), client(), false).with_registry_settings(Some(&mock.server.url), None);
    mock.publish(&mock.release("v1.0.0", &["todo"], "x"), true);
    assert!(unsigned.fetch_index(None).await.unwrap_err().to_string().contains("signature"));
    assert!(!dir.path().join("marketplace").exists());
}

#[tokio::test]
async fn install_rejects_hash_size_and_target_mismatches() {
    let mock = MockMarketplace::start().await;
    let target = host_target().unwrap();
    let mut index = mock.release("v1.0.0", &["todo"], "binary");
    index["binaries"]["pi-rust-ext"][target]["sha256"] = json!("0".repeat(64));
    expect_install_error(&mock, index, "SHA-256").await;

    let mut index = mock.release("v1.0.0", &["todo"], "binary");
    index["binaries"]["pi-rust-ext"][target]["size"] = json!(MAX_ASSET_BYTES + 1);
    let requests = mock.server.count(&MockMarketplace::archive_path("v1.0.0"));
    expect_install_error(&mock, index, "download limit").await;
    assert_eq!(mock.server.count(&MockMarketplace::archive_path("v1.0.0")), requests);

    let mut index = mock.release("v1.0.0", &["todo"], "binary");
    let size = index["binaries"]["pi-rust-ext"][target]["size"].as_u64().unwrap();
    index["binaries"]["pi-rust-ext"][target]["size"] = json!(size + 1);
    expect_install_error(&mock, index, "bytes").await;

    let mut index = mock.release("v1.0.0", &["todo"], "binary");
    index["binaries"]["pi-rust-ext"][target]["size"] = json!(size - 1);
    expect_install_error(&mock, index, "larger than").await;

    let other = MARKETPLACE_TARGETS.iter().find(|candidate| **candidate != target).unwrap();
    let mut index = mock.release("v1.0.0", &["todo"], "binary");
    index["extensions"][0]["platforms"] = json!([other]);
    expect_install_error(&mock, index, "does not support").await;
}

#[tokio::test]
async fn install_rejects_schema_protocol_version_and_tag_mismatches() {
    let mock = MockMarketplace::start().await;
    let cases = [
        ("schemaVersion", json!(2), "schema 2"),
        ("protocolVersion", json!(2), "protocol 2"),
        ("minPiVersion", json!("999.0.0"), "needs pi 999.0.0"),
    ];
    for (field, value, needle) in cases {
        let mut index = mock.release("v1.0.0", &["todo"], "binary");
        index[field] = value;
        expect_install_error(&mock, index, needle).await;
    }
    let mut index = mock.release("v1.0.0", &["todo"], "binary");
    index["extensions"][0]["binary"] = json!("../evil");
    expect_install_error(&mock, index, "not valid").await;

    let dir = tempfile::tempdir().unwrap();
    let marketplace = mock.marketplace(dir.path(), false);
    let body = serde_json::to_vec(&mock.release("v2.0.0", &["todo"], "binary")).unwrap();
    mock.put("/v1.0.0/index.json.sig", mock.signature(&body));
    mock.put("/v1.0.0/index.json", body);
    let error = marketplace.install("todo", Some("v1.0.0")).await.unwrap_err();
    assert!(error.to_string().contains("tag v1.0.0 was requested"), "{error}");
    for (name, tag) in [("../todo", None), ("Todo", None), ("todo", Some("../v1")), ("todo", Some("v1/x"))] {
        assert!(marketplace.install(name, tag).await.unwrap_err().to_string().contains("is not valid"));
    }
    assert!(marketplace.package_path("a/b").is_err());
}

#[tokio::test]
async fn update_moves_unpinned_packages_and_prunes_unused_binaries() {
    let mock = MockMarketplace::start().await;
    mock.publish(&mock.release("v1.0.0", &["todo", "notes"], "binary-v1"), true);
    let dir = tempfile::tempdir().unwrap();
    let marketplace = mock.marketplace(dir.path(), false);
    marketplace.install("todo", None).await.unwrap();
    marketplace.install("notes", Some("v1.0.0")).await.unwrap();
    let v1 = marketplace.installed_package("notes").unwrap().unwrap();
    assert!(v1.pinned);
    assert!(!marketplace.has_update("todo").await.unwrap());

    mock.publish(&mock.release("v2.0.0", &["todo", "notes"], "binary-v2"), true);
    assert!(marketplace.has_update("todo").await.unwrap());
    assert!(!marketplace.has_update("notes").await.unwrap());
    assert!(matches!(marketplace.update("todo").await.unwrap(), UpdateOutcome::Updated(_)));
    let pinned = marketplace.update("notes").await.unwrap();
    assert!(matches!(pinned, UpdateOutcome::Pinned { ref tag, .. } if tag == "v1.0.0"), "{pinned:?}");
    let todo = marketplace.installed_package("todo").unwrap().unwrap();
    assert_eq!((todo.tag.as_str(), todo.pinned), ("v2.0.0", false));
    assert_eq!(std::fs::read_to_string(&todo.binary_path).unwrap(), "binary-v2");
    assert_eq!(marketplace.installed_tag("notes").unwrap().as_deref(), Some("v1.0.0"));
    assert!(v1.binary_path.is_file());

    marketplace.remove("notes").unwrap();
    assert!(!v1.binary_path.exists());
    assert!(!v1.binary_path.parent().unwrap().parent().unwrap().exists());
    assert!(todo.binary_path.is_file());
    marketplace.remove("todo").unwrap();
    assert_eq!(std::fs::read_dir(dir.path().join("marketplace/bin")).unwrap().count(), 0);
    assert!(marketplace.installed().unwrap().is_empty());
    marketplace.remove("todo").unwrap();
}

#[tokio::test]
async fn prune_keeps_binaries_when_a_package_state_cannot_be_read() {
    let mock = MockMarketplace::start().await;
    mock.publish(&mock.release("v1.0.0", &["todo", "notes"], "binary-v1"), true);
    let dir = tempfile::tempdir().unwrap();
    let marketplace = mock.marketplace(dir.path(), false);
    marketplace.install("todo", None).await.unwrap();
    let path = marketplace.install("notes", None).await.unwrap();
    std::fs::write(path.join("package.json"), "{ not json").unwrap();
    let binary = marketplace.installed_package("todo").unwrap().unwrap().binary_path;
    marketplace.remove("todo").unwrap();
    assert!(binary.is_file());
}

#[tokio::test]
async fn a_missing_binary_needs_a_reinstall() {
    let mock = MockMarketplace::start().await;
    mock.publish(&mock.release("v1.0.0", &["todo"], "binary-v1"), true);
    let dir = tempfile::tempdir().unwrap();
    let marketplace = mock.marketplace(dir.path(), false);
    marketplace.install("todo", None).await.unwrap();
    let binary = marketplace.installed_package("todo").unwrap().unwrap().binary_path;
    std::fs::remove_file(&binary).unwrap();
    assert!(marketplace.installed_package("todo").unwrap().is_none());
    assert!(marketplace.installed_tag("todo").unwrap().is_none());

    marketplace.install("todo", None).await.unwrap();
    assert_eq!(mock.server.count(&MockMarketplace::archive_path("v1.0.0")), 2);
    assert_eq!(std::fs::read_to_string(&binary).unwrap(), "binary-v1");
}

#[tokio::test]
async fn offline_mode_makes_no_requests() {
    let mock = MockMarketplace::start().await;
    mock.publish(&mock.release("v1.0.0", &["todo"], "binary-v1"), true);
    let dir = tempfile::tempdir().unwrap();
    let path = mock.marketplace(dir.path(), false).install("todo", None).await.unwrap();
    mock.publish(&mock.release("v2.0.0", &["todo"], "binary-v2"), true);
    let requests = mock.server.requests().len();

    let offline = mock.marketplace(dir.path(), true);
    assert!(offline.fetch_index(None).await.unwrap_err().to_string().contains("offline"));
    assert!(offline.install("notes", None).await.is_err());
    assert!(!offline.has_update("todo").await.unwrap());
    assert!(offline.update("todo").await.unwrap_err().to_string().contains("offline mode"));
    assert!(offline.installed_package("todo").unwrap().is_some_and(|package| package.path == path));
    assert_eq!(offline.installed_tag("todo").unwrap().as_deref(), Some("v1.0.0"));
    assert_eq!(mock.server.requests().len(), requests);
}

#[test]
fn index_urls_require_a_registry_and_follow_its_layout() {
    let dir = std::path::Path::new("agent");
    let default = Marketplace::new(dir.into(), client(), false).with_registry_settings(None, None);
    assert!(default.index_url(None).is_empty());
    assert!(default.index_url(Some("v1.0.0")).is_empty());
    assert!(default.package_path("todo").unwrap().is_absolute());

    let base = LEGACY_MARKETPLACE_URL;
    let legacy = default.clone().with_registry_settings(Some(&format!("{base}/")), None);
    assert_eq!(legacy.index_url(None), format!("{base}/latest/download/index.json"));
    assert_eq!(legacy.index_url(Some("v1.0.0")), format!("{base}/download/v1.0.0/index.json"));

    let mirror = default.with_registry_settings(Some("https://mirror/assets/"), None);
    assert_eq!(mirror.index_url(None), "https://mirror/assets/index.json");
    assert_eq!(mirror.index_url(Some("v1.0.0")), "https://mirror/assets/v1.0.0/index.json");
}

#[tokio::test]
async fn no_registry_keeps_cached_packages_and_disables_downloads() {
    let mock = MockMarketplace::start().await;
    mock.publish(&mock.release("v1.0.0", &["todo"], "binary-v1"), true);
    let dir = tempfile::tempdir().unwrap();
    let configured = mock.marketplace(dir.path(), false);
    configured.install("todo", None).await.unwrap();
    let installed = configured.installed().unwrap();
    assert_eq!(installed.len(), 1);
    mock.publish(&mock.release("v2.0.0", &["todo"], "binary-v2"), true);
    let requests = mock.server.requests().len();

    let proxy = reqwest::Proxy::all(mock.server.url.as_str()).unwrap();
    let http = reqwest::Client::builder().proxy(proxy).redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let local = Marketplace::new(dir.path().into(), http, false).with_registry_settings(None, None);
    assert_eq!(local.installed().unwrap(), installed);
    assert!(!local.has_update("todo").await.unwrap());
    for error in [
        local.browse(None).await.unwrap_err(),
        local.install("todo", Some("v2.0.0")).await.unwrap_err(),
        local.update("todo").await.unwrap_err(),
    ] {
        assert!(error.to_string().contains("Set PI_MARKETPLACE_URL"), "{error}");
    }
    assert_eq!(mock.server.requests().len(), requests);
    assert_eq!(local.installed().unwrap(), installed);
    assert_eq!(std::fs::read(&installed[0].binary_path).unwrap(), b"binary-v1");
}

#[tokio::test]
async fn registry_configuration_errors_prevent_requests() {
    let mock = MockMarketplace::start().await;
    let base = Some(mock.server.url.as_str());
    let cases = [
        (None, Some(MARKETPLACE_PUBLIC_KEY), "requires PI_MARKETPLACE_URL"),
        (base, Some(""), "raw 32-byte Ed25519 public key"),
        (base, Some("YmFk"), "raw 32-byte Ed25519 public key"),
        (Some(""), None, "PI_MARKETPLACE_URL"),
        (Some("https://user:password@example.test"), None, "without credentials"),
        (Some("https://@example.test"), None, "without credentials"),
        (Some("https://example.test/base?key=value"), None, "query or fragment"),
        (Some("http://example.test"), None, "HTTPS"),
        (Some("http://localhost"), None, "loopback IP address"),
        (Some("http://127.1"), None, "literal loopback IP address"),
    ];
    let dir = tempfile::tempdir().unwrap();
    for (url, key, expected) in cases {
        let marketplace = Marketplace::new(dir.path().into(), client(), false).with_registry_settings(url, key);
        let error = marketplace.fetch_index(None).await.unwrap_err();
        assert!(format!("{error:#}").contains(expected), "{error:#}");
    }
    assert!(mock.server.requests().is_empty());
}

#[tokio::test]
async fn marketplace_redirects_check_the_destination_before_requesting_it() {
    let server = TestServer::start(|request| match request.path() {
        "/start" => TestReply::status(302, "").header("location", "/end"),
        "/end" => TestReply::status(200, "ok"),
        _ => TestReply::status(302, "").header("location", "http://example.test/index.json"),
    })
    .await;
    let http = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    assert_eq!(download_limited(&http, &format!("{}/start", server.url), 2).await.unwrap(), b"ok");
    let error = download_limited(&http, &format!("{}/blocked", server.url), 2).await.unwrap_err();
    assert!(error.to_string().contains("must use HTTPS"), "{error}");
}

#[tokio::test]
async fn cached_binary_is_rehashed_before_reuse() {
    let mock = MockMarketplace::start().await;
    mock.publish(&mock.release("v1.0.0", &["todo", "notes"], "binary-v1"), true);
    let dir = tempfile::tempdir().unwrap();
    let marketplace = mock.marketplace(dir.path(), false);
    marketplace.install("todo", None).await.unwrap();
    let binary = marketplace.installed_package("todo").unwrap().unwrap().binary_path;
    std::fs::write(&binary, "tampered!").unwrap();

    marketplace.install("notes", None).await.unwrap();
    assert_eq!(std::fs::read_to_string(binary).unwrap(), "binary-v1");
    assert_eq!(mock.server.count(&MockMarketplace::archive_path("v1.0.0")), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_installs_share_one_binary() {
    let mock = MockMarketplace::start().await;
    mock.publish(&mock.release("v1.0.0", &["todo", "notes"], "binary-v1"), true);
    let dir = tempfile::tempdir().unwrap();
    let marketplace = std::sync::Arc::new(mock.marketplace(dir.path(), false));
    let tasks = ["todo", "notes"].map(|name| {
        let marketplace = marketplace.clone();
        tokio::spawn(async move { marketplace.install(name, None).await })
    });
    for task in tasks {
        task.await.unwrap().unwrap();
    }
    let installed = marketplace.installed().unwrap();
    assert_eq!(installed.len(), 2);
    let binary = &installed[0].binary_path;
    assert_eq!(binary, &installed[1].binary_path);
    assert_eq!(std::fs::read_to_string(binary).unwrap(), "binary-v1");
    let mut files: Vec<String> = std::fs::read_dir(binary.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    files.sort();
    let name = binary.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(files, [name.clone(), format!("{name}.sha256")]);
}

#[tokio::test]
async fn a_failed_update_keeps_the_installed_release() {
    let mock = MockMarketplace::start().await;
    mock.publish(&mock.release("v1.0.0", &["todo"], "binary-v1"), true);
    let dir = tempfile::tempdir().unwrap();
    let marketplace = mock.marketplace(dir.path(), false);
    let path = marketplace.install("todo", None).await.unwrap();
    let manifest = std::fs::read_to_string(path.join("package.json")).unwrap();
    let binary = marketplace.installed_package("todo").unwrap().unwrap().binary_path;

    let mut index = mock.release("v2.0.0", &["todo"], "binary-v2");
    index["binaries"]["pi-rust-ext"][host_target().unwrap()]["sha256"] = json!("0".repeat(64));
    mock.publish(&index, true);
    let error = marketplace.update("todo").await.unwrap_err();
    assert!(error.to_string().contains("SHA-256"), "{error}");
    assert_eq!(std::fs::read_to_string(path.join("package.json")).unwrap(), manifest);
    assert_eq!(std::fs::read_to_string(&binary).unwrap(), "binary-v1");
    assert_eq!(marketplace.installed_tag("todo").unwrap().as_deref(), Some("v1.0.0"));
    assert_eq!(std::fs::read_dir(dir.path().join("marketplace/bin")).unwrap().count(), 1);
}
