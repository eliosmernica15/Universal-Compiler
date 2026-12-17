use std::collections::BTreeSet;
use std::process::Command;

#[test]
fn sbom_command_emits_a_closed_cyclonedx_dependency_graph() {
    let output = Command::new(env!("CARGO_BIN_EXE_universal"))
        .arg("sbom")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "SBOM generation failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let bom: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(bom["bomFormat"], "CycloneDX");
    assert_eq!(bom["specVersion"], "1.5");
    assert_eq!(bom["version"], 1);
    assert_eq!(bom["metadata"]["component"]["name"], "universal");
    assert_eq!(
        bom["metadata"]["component"]["licenses"][0]["license"]["id"],
        "MIT"
    );
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains("registry+"),
        "SBOM should not disclose Cargo source URLs"
    );
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains("git+"),
        "SBOM should not disclose Git source URLs"
    );

    let root_ref = bom["metadata"]["component"]["bom-ref"]
        .as_str()
        .unwrap()
        .to_string();
    let components = bom["components"].as_array().unwrap();
    assert!(!components.is_empty());
    let mut references = BTreeSet::from([root_ref.clone()]);
    for component in components {
        assert_eq!(component["type"], "library");
        assert!(component["name"].is_string());
        assert!(component["version"].is_string());
        assert!(component["purl"]
            .as_str()
            .unwrap()
            .starts_with("pkg:cargo/"));
        assert!(
            references.insert(component["bom-ref"].as_str().unwrap().to_string()),
            "duplicate CycloneDX bom-ref"
        );
        if let Some(hashes) = component["hashes"].as_array() {
            for hash in hashes {
                assert_eq!(hash["alg"], "SHA-256");
                assert_eq!(hash["content"].as_str().unwrap().len(), 64);
            }
        }
    }

    let dependencies = bom["dependencies"].as_array().unwrap();
    assert!(dependencies.iter().any(|entry| entry["ref"] == root_ref));
    for dependency in dependencies {
        assert!(references.contains(dependency["ref"].as_str().unwrap()));
        for target in dependency["dependsOn"].as_array().unwrap() {
            assert!(references.contains(target.as_str().unwrap()));
        }
    }
    let lock_hash = bom["metadata"]["properties"][1]["value"].as_str().unwrap();
    assert_eq!(lock_hash.len(), 64);
}
