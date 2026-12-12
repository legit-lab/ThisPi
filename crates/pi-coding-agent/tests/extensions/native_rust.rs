use pi_ai::providers::faux::FauxResponse;
use ring::digest::{SHA256, digest};
use serde_json::json;

use crate::extensions::harness::{Setup, harness};

#[tokio::test]
#[ignore = "requires the compiled first-party hello executable via THISPI_TEST_HELLO"]
async fn sdk_hello_uses_the_managed_process_entry_point() {
    let executable =
        std::env::var_os("THISPI_TEST_HELLO").expect("THISPI_TEST_HELLO must point to the built hello example");
    let bytes = std::fs::read(&executable).unwrap();
    let hash: String = digest(&SHA256, &bytes).as_ref().iter().map(|byte| format!("{byte:02x}")).collect();
    let root = tempfile::tempdir().unwrap();
    let command = format!("bin/{hash}/hello");
    let path = pi_coding_agent::packages::manifest::native_program(root.path(), &command);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::copy(executable, &path).unwrap();
    let manifest = json!({
        "name": "hello", "version": "0.1.0", "description": "Greet by name", "author": "ThisPi", "license": "MIT",
        "pi": {"native": [{"command": command}], "plugin": {
            "schemaVersion": 1, "protocolVersion": 1, "minPiVersion": "0.12.45", "sdkVersion": "0.5.28",
            "platform": format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH), "sha256": hash,
            "capabilities": ["tools", "commands", "events"], "permissions": []
        }}
    });
    std::fs::write(root.path().join("package.json"), manifest.to_string()).unwrap();
    let h = harness(Setup {
        settings: json!({"packages": [root.path()]}),
        from_settings: true,
        responses: vec![
            FauxResponse::tool_call("call", "thispi_hello", json!({"name": "Ada"})),
            FauxResponse::text("done"),
        ],
        ..Setup::default()
    })
    .await;
    assert!(h.errors().is_empty(), "{:?}", h.errors());
    assert!(h.session.active_tool_names().iter().any(|name| name == "thispi_hello"));
    h.session.prompt("/thispi-hello Ada", Vec::new()).await.unwrap();
    h.session.prompt("Greet Ada", Vec::new()).await.unwrap();
    assert!(h.transcript().iter().any(|line| line.contains("Hello, Ada!")), "{:?}", h.transcript());
    h.runner.emit(json!({"type": "session_shutdown", "reason": "quit"})).await;
    h.session.dispose();
}
