#![no_main]
libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let _ = universal_project::extract_go_semantic_ir(&[("m.go".to_string(), data.to_vec())]);
});
