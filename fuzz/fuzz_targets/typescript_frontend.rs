#![no_main]
libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let _ = universal_project::extract_typescript_semantic_ir(&[("m.ts".to_string(), data.to_vec())]);
});
