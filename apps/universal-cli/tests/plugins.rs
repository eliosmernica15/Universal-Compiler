use std::process::Command;

#[test]
fn plugin_info_returns_registered_metadata_and_rejects_unknown_ids() {
    let output = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["plugins", "info", "universal-typescript-dto-rust"])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "plugins info failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(result["plugin"]["id"], "universal-typescript-dto-rust");
    assert_eq!(result["plugin"]["status"], "partial-implemented");

    let unknown = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["plugins", "info", "not-registered"])
        .output()
        .unwrap();
    assert_eq!(unknown.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("not registered"));
}
