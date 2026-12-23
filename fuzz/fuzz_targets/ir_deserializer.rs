#![no_main]
libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    if let Ok(ir) = serde_json::from_slice::<universal_core::SemanticIr>(data) {
        let _ = ir.validate();
    }
});
