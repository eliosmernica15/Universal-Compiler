#![no_main]
libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let _ = universal_project::extract_python_semantic_ir(&[("m.py".to_string(), data.to_vec())]);
});
