use proptest::prelude::*;
use universal_config::{example_spec, validate_and_parse};

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn arbitrary_text_never_panics(text in "\\PC{0,512}") {
        let _ = validate_and_parse(&text);
    }

    #[test]
    fn mutated_valid_spec_never_panics_and_is_deterministic(
        start in 0usize..300, len in 0usize..16, insert in "\\PC{0,12}"
    ) {
        let seed = example_spec("demo").unwrap();
        let mut bytes = seed.into_bytes();
        let start = start % (bytes.len() + 1);
        let end = (start + len).min(bytes.len());
        bytes.splice(start..end, insert.bytes());
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let a = validate_and_parse(&text).map(|s| format!("{s:?}")).map_err(|e| e.to_string());
        let b = validate_and_parse(&text).map(|s| format!("{s:?}")).map_err(|e| e.to_string());
        prop_assert_eq!(a, b);
    }
}

#[test]
fn example_spec_is_valid() {
    validate_and_parse(&example_spec("demo").unwrap()).unwrap();
}
