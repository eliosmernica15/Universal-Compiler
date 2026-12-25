use proptest::prelude::*;
use universal_config::{
    example_conversion_spec, example_spec, parse_spec, parse_v2_spec, validate_and_parse,
    ConversionSpec, OutputOptionValue, MAX_OUTPUTS,
};

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn arbitrary_text_never_panics(text in "\\PC{0,512}") {
        let _ = validate_and_parse(&text);
        let _ = parse_spec(&text);
        let _ = parse_v2_spec(&text);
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

    #[test]
    fn mutated_v2_spec_never_panics_and_is_deterministic(
        start in 0usize..400, len in 0usize..16, insert in "\\PC{0,12}"
    ) {
        let seed = example_conversion_spec(
            "demo",
            &[("python", "python", "python"), ("rust", "rust", "rust")],
        )
        .unwrap();
        let mut bytes = seed.into_bytes();
        let start = start % (bytes.len() + 1);
        let end = (start + len).min(bytes.len());
        bytes.splice(start..end, insert.bytes());
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let a = parse_v2_spec(&text).map(|s| format!("{s:?}")).map_err(|e| e.to_string());
        let b = parse_v2_spec(&text).map(|s| format!("{s:?}")).map_err(|e| e.to_string());
        prop_assert_eq!(a, b);
    }

    #[test]
    fn generated_output_lists_round_trip(
        project in "[a-zA-Z][a-zA-Z0-9 _-]{0,20}",
        components in prop::collection::vec("[a-z][a-z0-9_]{0,6}", 1..=MAX_OUTPUTS),
    ) {
        let outputs = components
            .iter()
            .enumerate()
            .map(|(index, component)| {
                (
                    format!("target-{index}"),
                    "python".to_string(),
                    format!("out-{component}-{index}"),
                )
            })
            .collect::<Vec<_>>();
        let output_refs = outputs
            .iter()
            .map(|(id, language, directory)| {
                (id.as_str(), language.as_str(), directory.as_str())
            })
            .collect::<Vec<_>>();
        let text = example_conversion_spec(&project, &output_refs).unwrap();
        let spec = parse_v2_spec(&text).unwrap();
        prop_assert_eq!(spec.outputs.len(), components.len());
        prop_assert_eq!(&spec.project_name, &project);
        for (index, output) in spec.outputs.iter().enumerate() {
            prop_assert_eq!(&output.id, &format!("target-{index}"));
            prop_assert_eq!(&output.directory, &format!("out-{}-{index}", components[index]));
        }
        let reparsed = parse_v2_spec(&render(&spec)).unwrap();
        prop_assert_eq!(spec, reparsed);
    }
}

#[test]
fn example_spec_is_valid() {
    validate_and_parse(&example_spec("demo").unwrap()).unwrap();
}

#[test]
fn example_conversion_spec_is_valid() {
    for outputs in [
        vec![("python", "python", "python")],
        vec![("python", "python", "python"), ("rust", "rust", "rust")],
        vec![
            ("python", "python", "python"),
            ("rust", "rust", "rust"),
            ("go", "go", "go"),
        ],
        vec![
            ("python-a", "python", "python-a"),
            ("python-b", "python", "python-b"),
            ("rust", "rust", "rust"),
            ("go", "go", "go"),
        ],
    ] {
        let text = example_conversion_spec("demo", &outputs).unwrap();
        let spec = parse_v2_spec(&text).unwrap();
        assert_eq!(spec.outputs.len(), outputs.len());
    }
}

/// Re-renders a parsed version 2 view as TOML so round-trip properties exercise
/// every field the parser accepts.
fn render(spec: &ConversionSpec) -> String {
    let mut root = toml::map::Map::new();
    root.insert("schema_version".to_string(), toml::Value::Integer(2));

    let mut project = toml::map::Map::new();
    project.insert(
        "name".to_string(),
        toml::Value::String(spec.project_name.clone()),
    );
    project.insert("mode".to_string(), toml::Value::String(spec.mode.clone()));
    root.insert("project".to_string(), toml::Value::Table(project));

    let mut sources = toml::map::Map::new();
    sources.insert(
        "selection".to_string(),
        toml::Value::String(spec.sources.selection.as_str().to_string()),
    );
    if !spec.sources.languages.is_empty() {
        sources.insert(
            "languages".to_string(),
            toml::Value::Array(
                spec.sources
                    .languages
                    .iter()
                    .cloned()
                    .map(toml::Value::String)
                    .collect(),
            ),
        );
    }
    if !spec.sources.components.is_empty() {
        sources.insert(
            "components".to_string(),
            toml::Value::Array(
                spec.sources
                    .components
                    .iter()
                    .cloned()
                    .map(toml::Value::String)
                    .collect(),
            ),
        );
    }
    sources.insert(
        "unsupported_policy".to_string(),
        toml::Value::String(spec.sources.unsupported_policy.as_str().to_string()),
    );
    root.insert("sources".to_string(), toml::Value::Table(sources));

    let mut conversion = toml::map::Map::new();
    conversion.insert(
        "mode".to_string(),
        toml::Value::String(spec.conversion.mode.as_str().to_string()),
    );
    conversion.insert(
        "publication".to_string(),
        toml::Value::String(spec.conversion.publication.as_str().to_string()),
    );
    root.insert("conversion".to_string(), toml::Value::Table(conversion));

    let outputs = spec
        .outputs
        .iter()
        .map(|output| {
            let mut table = toml::map::Map::new();
            table.insert("id".to_string(), toml::Value::String(output.id.clone()));
            table.insert(
                "language".to_string(),
                toml::Value::String(output.language.clone()),
            );
            for (key, value) in [
                ("framework", &output.framework),
                ("platform", &output.platform),
                ("profile", &output.profile),
            ] {
                if let Some(value) = value {
                    table.insert(key.to_string(), toml::Value::String(value.clone()));
                }
            }
            table.insert(
                "directory".to_string(),
                toml::Value::String(output.directory.clone()),
            );
            if !output.options.is_empty() {
                let mut options = toml::map::Map::new();
                for (key, value) in &output.options {
                    options.insert(key.clone(), option_value(value));
                }
                table.insert("options".to_string(), toml::Value::Table(options));
            }
            toml::Value::Table(table)
        })
        .collect::<Vec<_>>();
    root.insert("outputs".to_string(), toml::Value::Array(outputs));

    let mut output = toml::map::Map::new();
    output.insert(
        "strategy".to_string(),
        toml::Value::String(spec.output_strategy.clone()),
    );
    root.insert("output".to_string(), toml::Value::Table(output));

    toml::to_string_pretty(&toml::Value::Table(root)).unwrap()
}

fn option_value(value: &OutputOptionValue) -> toml::Value {
    match value {
        OutputOptionValue::String(text) => toml::Value::String(text.clone()),
        OutputOptionValue::Boolean(flag) => toml::Value::Boolean(*flag),
        OutputOptionValue::Integer(number) => toml::Value::Integer(*number),
        OutputOptionValue::StringList(items) => {
            toml::Value::Array(items.iter().cloned().map(toml::Value::String).collect())
        }
    }
}
