use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use universal_core::{ArchitectureSpec, TargetSpec};

#[derive(Debug)]
pub enum SpecError {
    Parse(String),
    Io(std::io::Error),
    Validation(String),
}

impl std::fmt::Display for SpecError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Parse(error) => write!(formatter, "TOML parse error: {error}"),
            Self::Io(error) => write!(formatter, "I/O error: {error}"),
            Self::Validation(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for SpecError {}

impl From<toml::de::Error> for SpecError {
    fn from(error: toml::de::Error) -> Self {
        Self::Parse(error.to_string())
    }
}

impl From<std::io::Error> for SpecError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

fn table<'a>(
    value: &'a toml::Value,
    name: &str,
) -> Result<&'a toml::map::Map<String, toml::Value>, SpecError> {
    value
        .as_table()
        .ok_or_else(|| SpecError::Validation(format!("{name} must be a TOML table")))
}

fn check_keys(
    values: &toml::map::Map<String, toml::Value>,
    allowed: &[&str],
    path: &str,
) -> Result<(), SpecError> {
    if let Some(key) = values.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(SpecError::Validation(format!(
            "unknown field `{path}.{key}`"
        )));
    }
    Ok(())
}

fn required_string(
    values: &toml::map::Map<String, toml::Value>,
    key: &str,
    path: &str,
) -> Result<String, SpecError> {
    values
        .get(key)
        .and_then(toml::Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| SpecError::Validation(format!("{path}.{key} must be a string")))
}

fn optional_string(
    values: &toml::map::Map<String, toml::Value>,
    key: &str,
    path: &str,
) -> Result<Option<String>, SpecError> {
    match values.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_str()
            .map(|value| Some(value.to_string()))
            .ok_or_else(|| SpecError::Validation(format!("{path}.{key} must be a string"))),
    }
}

fn validation(message: impl Into<String>) -> SpecError {
    SpecError::Validation(message.into())
}

fn project_name(project: &toml::map::Map<String, toml::Value>) -> Result<String, SpecError> {
    let project_name = required_string(project, "name", "project")?;
    if project_name.trim().is_empty() {
        return Err(SpecError::Validation(
            "project.name must not be empty".to_string(),
        ));
    }
    if project_name.chars().count() > 128 || project_name.chars().any(char::is_control) {
        return Err(SpecError::Validation(
            "project.name must be at most 128 characters and contain no control characters"
                .to_string(),
        ));
    }
    Ok(project_name)
}

pub fn validate_and_parse(text: &str) -> Result<ArchitectureSpec, SpecError> {
    if text.len() > 1024 * 1024 {
        return Err(SpecError::Validation(
            "specification exceeds the 1 MiB size limit".to_string(),
        ));
    }
    let value: toml::Value = toml::from_str(text)?;
    let root = table(&value, "specification")?;
    check_keys(
        root,
        &["schema_version", "project", "targets", "output"],
        "root",
    )?;
    if root.get("schema_version").and_then(toml::Value::as_integer) != Some(1) {
        return Err(SpecError::Validation(
            "schema_version must be 1".to_string(),
        ));
    }

    let project = table(
        root.get("project")
            .ok_or_else(|| SpecError::Validation("project is required".to_string()))?,
        "project",
    )?;
    check_keys(project, &["name", "mode"], "project")?;
    let project_name = project_name(project)?;
    let mode = required_string(project, "mode", "project")?;
    if !matches!(mode.as_str(), "scaffold" | "convert" | "re-architect") {
        return Err(SpecError::Validation(
            "project.mode must be scaffold, convert, or re-architect".to_string(),
        ));
    }

    let targets_table = table(
        root.get("targets")
            .ok_or_else(|| SpecError::Validation("targets is required".to_string()))?,
        "targets",
    )?;
    if targets_table.is_empty() {
        return Err(SpecError::Validation(
            "at least one target is required".to_string(),
        ));
    }
    let valid_roles = [
        "frontend",
        "backend",
        "shared",
        "database",
        "mobile",
        "desktop",
        "deployment",
    ];
    let mut targets = BTreeMap::new();
    for (role, value) in targets_table {
        if !valid_roles.contains(&role.as_str()) {
            return Err(SpecError::Validation(format!(
                "unknown target role `{role}`"
            )));
        }
        let target_path = format!("targets.{role}");
        let target = table(value, &target_path)?;
        check_keys(target, &["language", "framework", "platform"], &target_path)?;
        let language = required_string(target, "language", &target_path)?;
        if language.trim().is_empty() {
            return Err(SpecError::Validation(format!(
                "{target_path}.language must not be empty"
            )));
        }
        targets.insert(
            role.clone(),
            TargetSpec {
                language,
                framework: optional_string(target, "framework", &target_path)?,
                platform: optional_string(target, "platform", &target_path)?,
            },
        );
    }

    let output = table(
        root.get("output")
            .ok_or_else(|| SpecError::Validation("output is required".to_string()))?,
        "output",
    )?;
    check_keys(output, &["strategy"], "output")?;
    let output_strategy = required_string(output, "strategy", "output")?;
    if !matches!(
        output_strategy.as_str(),
        "new-directory" | "separate-destination"
    ) {
        return Err(SpecError::Validation(
            "output.strategy must be new-directory or separate-destination".to_string(),
        ));
    }

    Ok(ArchitectureSpec {
        schema_version: 1,
        project_name,
        mode,
        targets,
        output_strategy,
    })
}

pub fn read_spec(path: &Path) -> Result<ArchitectureSpec, SpecError> {
    let metadata = fs::metadata(path)?;
    if metadata.len() > 1024 * 1024 {
        return Err(SpecError::Validation(
            "specification exceeds the 1 MiB size limit".to_string(),
        ));
    }
    validate_and_parse(&fs::read_to_string(path)?)
}

// ---------------------------------------------------------------------------
// Schema version 2: a repeatable output list for conversion specifications
// ---------------------------------------------------------------------------

/// Schema version of the repeatable-output conversion specification.
pub const CONVERSION_SPEC_SCHEMA_VERSION: u32 = 2;

/// Resource ceiling for the number of `[[outputs]]` entries in one specification.
///
/// This is a bounded-work and bounded-staging limit, not a semantic cap on how many
/// target languages a conversion may have: every positive count up to this ceiling is
/// valid, and duplicates of one language are allowed when ids and directories differ.
pub const MAX_OUTPUTS: usize = 32;

/// Resource ceiling for target-specific `options` entries on one output.
pub const MAX_OUTPUT_OPTIONS: usize = 32;

/// Maximum length of an output id, in characters.
pub const MAX_OUTPUT_ID_CHARS: usize = 64;

/// Maximum length of an output directory, in characters.
pub const MAX_OUTPUT_DIRECTORY_CHARS: usize = 256;

/// Resource ceiling for entries of a `[sources]` language or component selector.
pub const MAX_SOURCE_SELECTORS: usize = 16;

/// A conversion specification in the repeatable-output view.
///
/// Version 2 documents are parsed natively by [`parse_spec`]. Version 1 documents
/// keep the version 1 parser ([`validate_and_parse`]) and are adapted by
/// [`adapt_v1_spec`]; they are never rewritten on disk. The canonical model is the
/// version 2 shape, so `schema_version` records which document it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversionSpec {
    /// Schema version of the source document this view came from (1 or 2).
    pub schema_version: u32,
    pub project_name: String,
    pub mode: String,
    pub sources: SourceSelectionSpec,
    pub conversion: ConversionSettings,
    /// Independently configured outputs, in document order.
    pub outputs: Vec<OutputSpec>,
    pub output_strategy: String,
    /// Version 1 architecture roles preserved verbatim by the adapter.
    ///
    /// Empty for natively parsed version 2 documents. Scaffold specifications
    /// keep their roles here because they are not forced into the conversion
    /// output model.
    pub legacy_targets: BTreeMap<String, TargetSpec>,
}

impl ConversionSpec {
    /// Whether this view was adapted from a version 1 document.
    pub fn is_adapted_v1(&self) -> bool {
        self.schema_version == 1
    }

    /// The output with the given stable id, if any.
    pub fn output(&self, id: &str) -> Option<&OutputSpec> {
        self.outputs.iter().find(|output| output.id == id)
    }

    /// Output ids in deterministic document order.
    pub fn output_ids(&self) -> impl Iterator<Item = &str> {
        self.outputs.iter().map(|output| output.id.as_str())
    }
}

/// How source files are selected for a conversion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceSelectionSpec {
    pub selection: SourceSelectionKind,
    pub languages: Vec<String>,
    pub components: Vec<String>,
    pub unsupported_policy: UnsupportedSourcePolicy,
}

impl Default for SourceSelectionSpec {
    fn default() -> Self {
        Self {
            selection: SourceSelectionKind::AllSupported,
            languages: Vec::new(),
            components: Vec::new(),
            unsupported_policy: UnsupportedSourcePolicy::Fail,
        }
    }
}

/// Source selection strategy declared by `[sources] selection`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SourceSelectionKind {
    #[default]
    AllSupported,
    Languages,
    Components,
}

impl SourceSelectionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AllSupported => "all-supported",
            Self::Languages => "languages",
            Self::Components => "components",
        }
    }
}

/// Policy for selected source groups that cannot be analyzed or converted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum UnsupportedSourcePolicy {
    /// Every selected source group must be supported or nothing is published.
    #[default]
    Fail,
    /// Convert compatible groups and report the rest explicitly.
    Partial,
    /// Keep only compatible groups, declared before planning.
    Exclude,
}

impl UnsupportedSourcePolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fail => "fail",
            Self::Partial => "partial",
            Self::Exclude => "exclude",
        }
    }
}

/// Conversion-wide settings declared by `[conversion]`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConversionSettings {
    pub mode: ConversionMode,
    pub publication: PublicationPolicy,
}

/// How many outputs one conversion may request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ConversionMode {
    /// Every declared output is generated (bounded by [`MAX_OUTPUTS`]).
    #[default]
    Fanout,
    /// Exactly one output is generated.
    Single,
}

impl ConversionMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fanout => "fanout",
            Self::Single => "single",
        }
    }
}

/// When a conversion's outputs become visible.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PublicationPolicy {
    /// All outputs are staged and committed together, or nothing is published.
    #[default]
    Atomic,
    /// Each output is published independently; incompleteness must be reported.
    PerTarget,
}

impl PublicationPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Atomic => "atomic",
            Self::PerTarget => "per-target",
        }
    }
}

/// One independently configured target output from `[[outputs]]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputSpec {
    /// Stable unique identifier within one specification.
    pub id: String,
    /// Target language id, for example `python`, `rust` or `go`.
    pub language: String,
    /// Optional target framework, for example `dataclasses` or `plugin:<id>`.
    pub framework: Option<String>,
    /// Optional target platform, for example `server` or `library`.
    pub platform: Option<String>,
    /// Optional target profile, for example `module` or `dto`.
    pub profile: Option<String>,
    /// Safe relative output directory below the selected output root.
    pub directory: String,
    /// Target-specific options with bounded scalar values.
    pub options: BTreeMap<String, OutputOptionValue>,
}

/// A bounded target-specific option value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputOptionValue {
    String(String),
    Boolean(bool),
    Integer(i64),
    StringList(Vec<String>),
}

/// Parses a version 1 or version 2 specification into the repeatable-output view.
///
/// Version 1 documents go through the unchanged version 1 parser and
/// [`adapt_v1_spec`], so their acceptance and meaning are identical to
/// [`validate_and_parse`]. Version 2 documents are validated strictly.
pub fn parse_spec(text: &str) -> Result<ConversionSpec, SpecError> {
    let value = parse_toml_document(text)?;
    let root = table(&value, "specification")?;
    match schema_version(root)? {
        1 => {
            let spec = validate_and_parse(text)?;
            Ok(adapt_v1_spec(&spec))
        }
        CONVERSION_SPEC_SCHEMA_VERSION => parse_v2_root(root),
        other => Err(validation(format!(
            "schema_version must be 1 or {CONVERSION_SPEC_SCHEMA_VERSION}, found {other}"
        ))),
    }
}

/// Parses and validates a schema version 2 specification.
pub fn parse_v2_spec(text: &str) -> Result<ConversionSpec, SpecError> {
    let value = parse_toml_document(text)?;
    let root = table(&value, "specification")?;
    let version = schema_version(root)?;
    if version != CONVERSION_SPEC_SCHEMA_VERSION {
        return Err(validation(format!(
            "schema_version must be {CONVERSION_SPEC_SCHEMA_VERSION} for the version 2 parser, found {version}"
        )));
    }
    parse_v2_root(root)
}

/// Reads and parses a version 1 or version 2 specification from disk.
pub fn read_conversion_spec(path: &Path) -> Result<ConversionSpec, SpecError> {
    let metadata = fs::metadata(path)?;
    if metadata.len() > 1024 * 1024 {
        return Err(SpecError::Validation(
            "specification exceeds the 1 MiB size limit".to_string(),
        ));
    }
    parse_spec(&fs::read_to_string(path)?)
}

/// Adapts an already validated version 1 specification to the repeatable-output view.
///
/// Conversion modes map each `[targets.<role>]` to one output whose id and directory
/// are the role, preserving the existing `backend/` and `shared/` layout and every
/// target field. Scaffold roles stay in [`ConversionSpec::legacy_targets`] and produce
/// no outputs, because scaffold semantics are not the conversion output model.
///
/// The adapter never re-interprets a version 1 document: it performs no target
/// compatibility checks, so anything [`validate_and_parse`] accepts is adapted.
pub fn adapt_v1_spec(spec: &ArchitectureSpec) -> ConversionSpec {
    let outputs = if spec.mode == "convert" || spec.mode == "re-architect" {
        spec.targets
            .iter()
            .map(|(role, target)| OutputSpec {
                id: role.clone(),
                language: target.language.clone(),
                framework: target.framework.clone(),
                platform: target.platform.clone(),
                profile: None,
                directory: role.clone(),
                options: BTreeMap::new(),
            })
            .collect()
    } else {
        Vec::new()
    };
    ConversionSpec {
        schema_version: spec.schema_version,
        project_name: spec.project_name.clone(),
        mode: spec.mode.clone(),
        sources: SourceSelectionSpec::default(),
        conversion: ConversionSettings::default(),
        outputs,
        output_strategy: spec.output_strategy.clone(),
        legacy_targets: spec.targets.clone(),
    }
}

fn parse_toml_document(text: &str) -> Result<toml::Value, SpecError> {
    if text.len() > 1024 * 1024 {
        return Err(validation("specification exceeds the 1 MiB size limit"));
    }
    Ok(toml::from_str(text)?)
}

fn schema_version(root: &toml::map::Map<String, toml::Value>) -> Result<u32, SpecError> {
    let version = root
        .get("schema_version")
        .and_then(toml::Value::as_integer)
        .ok_or_else(|| validation("schema_version must be an integer"))?;
    u32::try_from(version).map_err(|_| validation(format!("unsupported schema_version {version}")))
}

fn parse_v2_root(root: &toml::map::Map<String, toml::Value>) -> Result<ConversionSpec, SpecError> {
    check_keys(
        root,
        &[
            "schema_version",
            "project",
            "sources",
            "conversion",
            "outputs",
            "output",
        ],
        "root",
    )?;

    let project = table(
        root.get("project")
            .ok_or_else(|| validation("project is required"))?,
        "project",
    )?;
    check_keys(project, &["name", "mode"], "project")?;
    let project_name = project_name(project)?;
    let mode = required_string(project, "mode", "project")?;
    if !matches!(mode.as_str(), "convert" | "re-architect") {
        if mode == "scaffold" {
            return Err(validation(
                "schema version 2 carries conversion outputs; scaffold specifications use schema version 1",
            ));
        }
        return Err(validation(
            "project.mode must be scaffold, convert, or re-architect",
        ));
    }

    let sources = match root.get("sources") {
        None => SourceSelectionSpec::default(),
        Some(value) => parse_sources(table(value, "sources")?)?,
    };

    let conversion = match root.get("conversion") {
        None => ConversionSettings::default(),
        Some(value) => parse_conversion_settings(table(value, "conversion")?)?,
    };

    let output = table(
        root.get("output")
            .ok_or_else(|| validation("output is required"))?,
        "output",
    )?;
    check_keys(output, &["strategy"], "output")?;
    let output_strategy = required_string(output, "strategy", "output")?;
    if !matches!(
        output_strategy.as_str(),
        "new-directory" | "separate-destination"
    ) {
        return Err(validation(
            "output.strategy must be new-directory or separate-destination",
        ));
    }

    let outputs_value = root
        .get("outputs")
        .ok_or_else(|| validation("outputs is required"))?;
    let outputs_array = outputs_value
        .as_array()
        .ok_or_else(|| validation("outputs must be an array of tables ([[outputs]])"))?;
    if outputs_array.len() > MAX_OUTPUTS {
        return Err(validation(format!(
            "outputs has {} entries, exceeding the resource ceiling of {MAX_OUTPUTS} outputs",
            outputs_array.len()
        )));
    }
    let mut outputs = Vec::with_capacity(outputs_array.len());
    for (index, value) in outputs_array.iter().enumerate() {
        let path = format!("outputs[{index}]");
        outputs.push(parse_output(index, table(value, &path)?)?);
    }
    validate_outputs(&outputs)?;
    if conversion.mode == ConversionMode::Single && outputs.len() != 1 {
        return Err(validation(format!(
            "conversion.mode = \"single\" requires exactly one output, found {}",
            outputs.len()
        )));
    }

    Ok(ConversionSpec {
        schema_version: CONVERSION_SPEC_SCHEMA_VERSION,
        project_name,
        mode,
        sources,
        conversion,
        outputs,
        output_strategy,
        legacy_targets: BTreeMap::new(),
    })
}

fn parse_sources(
    sources: &toml::map::Map<String, toml::Value>,
) -> Result<SourceSelectionSpec, SpecError> {
    check_keys(
        sources,
        &["selection", "languages", "components", "unsupported_policy"],
        "sources",
    )?;
    let selection = match optional_string(sources, "selection", "sources")?.as_deref() {
        None | Some("all-supported") => SourceSelectionKind::AllSupported,
        Some("languages") => SourceSelectionKind::Languages,
        Some("components") => SourceSelectionKind::Components,
        Some(_) => {
            return Err(validation(
                "sources.selection must be all-supported, languages, or components",
            ))
        }
    };
    let languages = string_list(sources, "languages", "sources", MAX_SOURCE_SELECTORS)?;
    let components = string_list(sources, "components", "sources", MAX_SOURCE_SELECTORS)?;
    match selection {
        SourceSelectionKind::AllSupported => {
            if !languages.is_empty() {
                return Err(validation(
                    "sources.languages requires sources.selection = \"languages\"",
                ));
            }
            if !components.is_empty() {
                return Err(validation(
                    "sources.components requires sources.selection = \"components\"",
                ));
            }
        }
        SourceSelectionKind::Languages => {
            if languages.is_empty() {
                return Err(validation(
                    "sources.languages must not be empty when sources.selection = \"languages\"",
                ));
            }
            if !components.is_empty() {
                return Err(validation(
                    "sources.components cannot be combined with sources.selection = \"languages\"",
                ));
            }
        }
        SourceSelectionKind::Components => {
            if components.is_empty() {
                return Err(validation(
                    "sources.components must not be empty when sources.selection = \"components\"",
                ));
            }
            if !languages.is_empty() {
                return Err(validation(
                    "sources.languages cannot be combined with sources.selection = \"components\"",
                ));
            }
        }
    }
    let unsupported_policy =
        match optional_string(sources, "unsupported_policy", "sources")?.as_deref() {
            None | Some("fail") => UnsupportedSourcePolicy::Fail,
            Some("partial") => UnsupportedSourcePolicy::Partial,
            Some("exclude") => UnsupportedSourcePolicy::Exclude,
            Some(_) => {
                return Err(validation(
                    "sources.unsupported_policy must be fail, partial, or exclude",
                ))
            }
        };
    Ok(SourceSelectionSpec {
        selection,
        languages,
        components,
        unsupported_policy,
    })
}

fn parse_conversion_settings(
    conversion: &toml::map::Map<String, toml::Value>,
) -> Result<ConversionSettings, SpecError> {
    check_keys(conversion, &["mode", "publication"], "conversion")?;
    let mode = match optional_string(conversion, "mode", "conversion")?.as_deref() {
        None | Some("fanout") => ConversionMode::Fanout,
        Some("single") => ConversionMode::Single,
        Some(_) => return Err(validation("conversion.mode must be fanout or single")),
    };
    let publication = match optional_string(conversion, "publication", "conversion")?.as_deref() {
        None | Some("atomic") => PublicationPolicy::Atomic,
        Some("per-target") => PublicationPolicy::PerTarget,
        Some(_) => {
            return Err(validation(
                "conversion.publication must be atomic or per-target",
            ))
        }
    };
    Ok(ConversionSettings { mode, publication })
}

fn parse_output(
    index: usize,
    output: &toml::map::Map<String, toml::Value>,
) -> Result<OutputSpec, SpecError> {
    let path = format!("outputs[{index}]");
    check_keys(
        output,
        &[
            "id",
            "language",
            "framework",
            "platform",
            "profile",
            "directory",
            "options",
        ],
        &path,
    )?;
    let id = required_string(output, "id", &path)?;
    validate_output_id(&id, &path)?;
    let language = required_string(output, "language", &path)?;
    validate_identifier(&language, "language", &path)?;
    let framework = optional_identifier(output, "framework", &path)?;
    let platform = optional_identifier(output, "platform", &path)?;
    let profile = optional_identifier(output, "profile", &path)?;
    let directory = required_string(output, "directory", &path)?;
    validate_output_directory(&directory, &path)?;
    let options = match output.get("options") {
        None => BTreeMap::new(),
        Some(value) => parse_output_options(table(value, &format!("{path}.options"))?, &path)?,
    };
    Ok(OutputSpec {
        id,
        language,
        framework,
        platform,
        profile,
        directory,
        options,
    })
}

fn validate_outputs(outputs: &[OutputSpec]) -> Result<(), SpecError> {
    if outputs.is_empty() {
        return Err(validation(
            "at least one output is required for conversion mode",
        ));
    }
    let mut ids = BTreeMap::new();
    for (index, output) in outputs.iter().enumerate() {
        if let Some(previous) = ids.insert(output.id.as_str(), index) {
            return Err(validation(format!(
                "duplicate output id `{}` at outputs[{index}] (already declared by outputs[{previous}])",
                output.id
            )));
        }
    }
    for (index, output) in outputs.iter().enumerate() {
        for (previous, earlier) in outputs[..index].iter().enumerate() {
            let earlier_key = earlier.directory.to_lowercase();
            let output_key = output.directory.to_lowercase();
            if earlier_key == output_key {
                return Err(validation(format!(
                    "duplicate output directory `{}` at outputs[{index}] (outputs[{previous}] already uses `{}`; directories are compared case-insensitively)",
                    output.directory, earlier.directory
                )));
            }
            if output_key.starts_with(&format!("{earlier_key}/"))
                || earlier_key.starts_with(&format!("{output_key}/"))
            {
                return Err(validation(format!(
                    "overlapping output directories `{}` (outputs[{previous}]) and `{}` (outputs[{index}]); each output needs its own directory",
                    earlier.directory, output.directory
                )));
            }
        }
    }
    for (index, output) in outputs.iter().enumerate() {
        validate_output_target(index, output)?;
    }
    Ok(())
}

fn validate_output_id(id: &str, path: &str) -> Result<(), SpecError> {
    if id.is_empty() || id.chars().count() > MAX_OUTPUT_ID_CHARS {
        return Err(validation(format!(
            "{path}.id must be 1 to {MAX_OUTPUT_ID_CHARS} characters"
        )));
    }
    let first = id.chars().next().expect("non-empty id");
    if !first.is_ascii_alphanumeric() {
        return Err(validation(format!(
            "{path}.id `{id}` must start with an ASCII letter or digit"
        )));
    }
    if let Some(character) = id.chars().find(|character| {
        !(character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.'))
    }) {
        return Err(validation(format!(
            "{path}.id `{id}` contains unsupported character `{character}`; use ASCII letters, digits, '-', '_' or '.'"
        )));
    }
    Ok(())
}

fn validate_identifier(value: &str, field: &str, path: &str) -> Result<(), SpecError> {
    if value.is_empty() || value != value.trim() {
        return Err(validation(format!(
            "{path}.{field} must be non-empty without surrounding whitespace"
        )));
    }
    if value.chars().count() > 64 {
        return Err(validation(format!(
            "{path}.{field} must be at most 64 characters"
        )));
    }
    if let Some(character) = value.chars().find(|character| {
        !(character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.' | ':' | '/'))
    }) {
        return Err(validation(format!(
            "{path}.{field} `{value}` contains unsupported character `{character}`"
        )));
    }
    Ok(())
}

fn optional_identifier(
    values: &toml::map::Map<String, toml::Value>,
    key: &str,
    path: &str,
) -> Result<Option<String>, SpecError> {
    match optional_string(values, key, path)? {
        None => Ok(None),
        Some(value) => {
            validate_identifier(&value, key, path)?;
            Ok(Some(value))
        }
    }
}

fn validate_output_directory(directory: &str, path: &str) -> Result<(), SpecError> {
    if directory.is_empty() {
        return Err(validation(format!("{path}.directory must not be empty")));
    }
    if directory.chars().count() > MAX_OUTPUT_DIRECTORY_CHARS {
        return Err(validation(format!(
            "{path}.directory must be at most {MAX_OUTPUT_DIRECTORY_CHARS} characters"
        )));
    }
    if directory.contains('\\') {
        return Err(validation(format!(
            "{path}.directory `{directory}` must use '/' as the path separator"
        )));
    }
    if directory.starts_with('/') {
        return Err(validation(format!(
            "{path}.directory `{directory}` must be relative to the output root"
        )));
    }
    if directory.ends_with('/') {
        return Err(validation(format!(
            "{path}.directory `{directory}` must not end with '/'"
        )));
    }
    for component in directory.split('/') {
        if component.is_empty() {
            return Err(validation(format!(
                "{path}.directory `{directory}` must not contain empty components"
            )));
        }
        if component == "." || component == ".." {
            return Err(validation(format!(
                "{path}.directory `{directory}` must not contain '.' or '..' components"
            )));
        }
        if component.ends_with('.') || component.ends_with(' ') {
            return Err(validation(format!(
                "{path}.directory component `{component}` must not end with '.' or ' '"
            )));
        }
        if let Some(character) = component.chars().find(|character| character.is_control()) {
            return Err(validation(format!(
                "{path}.directory contains control character {character:?}"
            )));
        }
        if let Some(character) = component
            .chars()
            .find(|character| matches!(character, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
        {
            return Err(validation(format!(
                "{path}.directory component `{component}` contains `{character}`, which is not portable"
            )));
        }
        if is_windows_reserved_name(component) {
            return Err(validation(format!(
                "{path}.directory component `{component}` is a reserved Windows device name"
            )));
        }
    }
    Ok(())
}

fn is_windows_reserved_name(component: &str) -> bool {
    let stem = component
        .split('.')
        .next()
        .unwrap_or(component)
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    if let Some(rest) = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
    {
        return rest.len() == 1 && matches!(rest.as_bytes()[0], b'1'..=b'9');
    }
    false
}

fn parse_output_options(
    options: &toml::map::Map<String, toml::Value>,
    path: &str,
) -> Result<BTreeMap<String, OutputOptionValue>, SpecError> {
    if options.len() > MAX_OUTPUT_OPTIONS {
        return Err(validation(format!(
            "{path}.options has {} entries, exceeding the resource ceiling of {MAX_OUTPUT_OPTIONS}",
            options.len()
        )));
    }
    let mut parsed = BTreeMap::new();
    for (key, value) in options {
        if key.is_empty()
            || key.chars().count() > 64
            || !key.chars().all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
            })
        {
            return Err(validation(format!(
                "{path}.options key `{key}` must be 1 to 64 ASCII letters, digits, '-', '_' or '.'"
            )));
        }
        let value = match value {
            toml::Value::String(text) => {
                validate_option_string(text, &format!("{path}.options.{key}"))?;
                OutputOptionValue::String(text.clone())
            }
            toml::Value::Boolean(flag) => OutputOptionValue::Boolean(*flag),
            toml::Value::Integer(number) => OutputOptionValue::Integer(*number),
            toml::Value::Array(items) => {
                if items.len() > 16 {
                    return Err(validation(format!(
                        "{path}.options.{key} exceeds the resource ceiling of 16 list entries"
                    )));
                }
                let mut list = Vec::with_capacity(items.len());
                for (index, item) in items.iter().enumerate() {
                    let Some(text) = item.as_str() else {
                        return Err(validation(format!(
                            "{path}.options.{key}[{index}] must be a string"
                        )));
                    };
                    validate_option_string(text, &format!("{path}.options.{key}[{index}]"))?;
                    list.push(text.to_string());
                }
                OutputOptionValue::StringList(list)
            }
            _ => {
                return Err(validation(format!(
                    "{path}.options.{key} must be a string, boolean, integer, or array of strings"
                )))
            }
        };
        parsed.insert(key.clone(), value);
    }
    Ok(parsed)
}

fn validate_option_string(text: &str, path: &str) -> Result<(), SpecError> {
    if text.chars().count() > 1024 {
        return Err(validation(format!(
            "{path} must be at most 1024 characters"
        )));
    }
    if let Some(character) = text
        .chars()
        .find(|character| character.is_control() && *character != '\n' && *character != '\t')
    {
        return Err(validation(format!(
            "{path} contains control character {character:?}"
        )));
    }
    Ok(())
}

fn string_list(
    values: &toml::map::Map<String, toml::Value>,
    key: &str,
    path: &str,
    maximum: usize,
) -> Result<Vec<String>, SpecError> {
    let Some(value) = values.get(key) else {
        return Ok(Vec::new());
    };
    let Some(items) = value.as_array() else {
        return Err(validation(format!(
            "{path}.{key} must be an array of strings"
        )));
    };
    if items.len() > maximum {
        return Err(validation(format!(
            "{path}.{key} has {} entries, exceeding the resource ceiling of {maximum}",
            items.len()
        )));
    }
    let mut list: Vec<String> = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let Some(text) = item.as_str() else {
            return Err(validation(format!(
                "{path}.{key}[{index}] must be a string"
            )));
        };
        if text.is_empty() || text != text.trim() {
            return Err(validation(format!(
                "{path}.{key}[{index}] must be non-empty without surrounding whitespace"
            )));
        }
        if text.chars().count() > 128 || text.chars().any(char::is_control) {
            return Err(validation(format!(
                "{path}.{key}[{index}] must be at most 128 characters and contain no control characters"
            )));
        }
        if list.iter().any(|existing| existing == text) {
            return Err(validation(format!(
                "{path}.{key} contains duplicate entry `{text}`"
            )));
        }
        list.push(text.to_string());
    }
    Ok(list)
}

fn validate_output_target(index: usize, output: &OutputSpec) -> Result<(), SpecError> {
    let path = format!("outputs[{index}]");
    if let Some(plugin) = output
        .framework
        .as_deref()
        .and_then(|framework| framework.strip_prefix("plugin:"))
    {
        if plugin.is_empty() {
            return Err(validation(format!(
                "{path}.framework `plugin:` must name a plugin id"
            )));
        }
        return Ok(());
    }
    let language_descriptors = target_descriptors_for_language(&output.language);
    if language_descriptors.is_empty() {
        let mut languages: Vec<&str> = TARGET_DESCRIPTORS
            .iter()
            .map(|descriptor| descriptor.language)
            .collect();
        languages.sort_unstable();
        languages.dedup();
        return Err(validation(format!(
            "unsupported target language `{}` for output `{}`; known target languages: {}",
            output.language,
            output.id,
            languages.join(", ")
        )));
    }
    let matching = matching_target_descriptors(
        &output.language,
        output.profile.as_deref(),
        output.framework.as_deref(),
    );
    if matching.is_empty() {
        let supported = language_descriptors
            .iter()
            .map(|descriptor| {
                format!(
                    "{} (profiles: {}; frameworks: {})",
                    descriptor.id,
                    describe_list(descriptor.supported_profiles),
                    describe_list(descriptor.supported_frameworks)
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        return Err(validation(format!(
            "unsupported target combination for output `{}`: language `{}`, profile `{}`, framework `{}`; supported targets for this language: {supported}",
            output.id,
            output.language,
            output.profile.as_deref().unwrap_or("(default)"),
            output.framework.as_deref().unwrap_or("(default)")
        )));
    }
    Ok(())
}

fn describe_list(values: &[&str]) -> String {
    if values.is_empty() {
        "none declared".to_string()
    } else {
        values.join(", ")
    }
}

// ---------------------------------------------------------------------------
// Target backend descriptors
// ---------------------------------------------------------------------------

/// Honest capability vocabulary of a target descriptor.
///
/// It reuses the support-status words of the product documentation; a descriptor
/// status is not a support claim by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetCapabilityStatus {
    Identified,
    Parsed,
    Semantic,
    Partial,
    Experimental,
    Verified,
    Unsupported,
    Blocked,
    NotImplemented,
}

impl TargetCapabilityStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Identified => "IDENTIFIED",
            Self::Parsed => "PARSED",
            Self::Semantic => "SEMANTIC",
            Self::Partial => "PARTIAL",
            Self::Experimental => "EXPERIMENTAL",
            Self::Verified => "VERIFIED",
            Self::Unsupported => "UNSUPPORTED",
            Self::Blocked => "BLOCKED",
            Self::NotImplemented => "NOT IMPLEMENTED",
        }
    }
}

/// Static metadata for one built-in target backend.
///
/// Descriptors are data: the registry below is queried by language and by
/// compatibility instead of matching hardcoded target strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetDescriptor {
    /// Stable target id, for example `python-dataclasses-module`.
    pub id: &'static str,
    pub display_name: &'static str,
    /// Stable target language id.
    pub language: &'static str,
    /// Project/architecture profiles this target can consume.
    pub supported_profiles: &'static [&'static str],
    /// Framework ids this target implements.
    pub supported_frameworks: &'static [&'static str],
    /// Runtime/platform profiles this target generates for.
    pub supported_platforms: &'static [&'static str],
    /// Project IR schema versions this target can consume.
    pub supported_project_ir_schema_versions: &'static [u32],
    /// Built-in package ecosystem used for dependency mapping, if any.
    pub dependency_mapping_provider: Option<&'static str>,
    /// Output validators this target can request.
    pub validator_options: &'static [&'static str],
    pub capability_status: TargetCapabilityStatus,
    /// Known limitations, stated as data rather than implied by the status.
    pub known_limitations: &'static [&'static str],
    /// Identity of the conformance suite that exercises this target.
    pub conformance_suite: &'static str,
}

impl TargetDescriptor {
    pub fn supports_profile(&self, profile: &str) -> bool {
        self.supported_profiles.contains(&profile)
    }

    pub fn supports_framework(&self, framework: &str) -> bool {
        self.supported_frameworks.contains(&framework)
    }

    pub fn supports_project_ir_schema(&self, version: u32) -> bool {
        self.supported_project_ir_schema_versions.contains(&version)
    }
}

/// The built-in target descriptor registry.
pub static TARGET_DESCRIPTORS: &[TargetDescriptor] = &[
    TargetDescriptor {
        id: "python-dataclasses-module",
        display_name: "Python dataclasses module project",
        language: "python",
        supported_profiles: &["module"],
        supported_frameworks: &["dataclasses"],
        supported_platforms: &["server"],
        supported_project_ir_schema_versions: &[1],
        dependency_mapping_provider: Some("pip"),
        validator_options: &["python-syntax"],
        capability_status: TargetCapabilityStatus::Partial,
        known_limitations: &[
            "bounded statement and type subset; unsupported constructs are refused",
            "cross-module imports are limited to relative source imports",
        ],
        conformance_suite: "python-module",
    },
    TargetDescriptor {
        id: "python-pydantic-dto",
        display_name: "Pydantic DTO output",
        language: "python",
        supported_profiles: &["dto"],
        supported_frameworks: &["pydantic"],
        supported_platforms: &["server"],
        supported_project_ir_schema_versions: &[1],
        dependency_mapping_provider: Some("pip"),
        validator_options: &["python-syntax"],
        capability_status: TargetCapabilityStatus::Partial,
        known_limitations: &[
            "bounded TypeScript interface subset only",
            "emits a DTO model layer, not a complete application migration",
        ],
        conformance_suite: "typescript-dto-python",
    },
    TargetDescriptor {
        id: "rust-module",
        display_name: "Rust module project",
        language: "rust",
        supported_profiles: &["module"],
        supported_frameworks: &["module"],
        supported_platforms: &["library"],
        supported_project_ir_schema_versions: &[1],
        dependency_mapping_provider: Some("cargo"),
        validator_options: &["rust-compile"],
        capability_status: TargetCapabilityStatus::Partial,
        known_limitations: &[
            "bounded statement and type subset; unsupported constructs are refused",
            "generated code is compiled by tests, not by default conversion",
        ],
        conformance_suite: "rust-module",
    },
    TargetDescriptor {
        id: "rust-dto-structs",
        display_name: "Rust DTO structs",
        language: "rust",
        supported_profiles: &["dto"],
        supported_frameworks: &[],
        supported_platforms: &["library"],
        supported_project_ir_schema_versions: &[1],
        dependency_mapping_provider: Some("cargo"),
        validator_options: &["rust-compile"],
        capability_status: TargetCapabilityStatus::Partial,
        known_limitations: &[
            "bounded TypeScript interface subset only",
            "emits model structs, not a Cargo project",
        ],
        conformance_suite: "typescript-dto-rust",
    },
    TargetDescriptor {
        id: "go-module",
        display_name: "Go module project",
        language: "go",
        supported_profiles: &["module"],
        supported_frameworks: &["module"],
        supported_platforms: &["library"],
        supported_project_ir_schema_versions: &[1],
        dependency_mapping_provider: None,
        validator_options: &["go-build"],
        capability_status: TargetCapabilityStatus::Partial,
        known_limitations: &[
            "flat single-package output",
            "Go maps, optionals, async and inheritance are not represented",
        ],
        conformance_suite: "go-module",
    },
];

/// All registered target descriptors in deterministic order.
pub fn target_descriptors() -> &'static [TargetDescriptor] {
    TARGET_DESCRIPTORS
}

/// The descriptor with the given stable target id, if registered.
pub fn target_descriptor(id: &str) -> Option<&'static TargetDescriptor> {
    TARGET_DESCRIPTORS
        .iter()
        .find(|descriptor| descriptor.id == id)
}

/// Every descriptor that targets the given language, in registry order.
pub fn target_descriptors_for_language(language: &str) -> Vec<&'static TargetDescriptor> {
    TARGET_DESCRIPTORS
        .iter()
        .filter(|descriptor| descriptor.language == language)
        .collect()
}

/// Descriptors matching a language and optional profile/framework, ignoring IR version.
pub fn matching_target_descriptors(
    language: &str,
    profile: Option<&str>,
    framework: Option<&str>,
) -> Vec<&'static TargetDescriptor> {
    TARGET_DESCRIPTORS
        .iter()
        .filter(|descriptor| {
            descriptor.language == language
                && profile.is_none_or(|profile| descriptor.supports_profile(profile))
                && framework.is_none_or(|framework| descriptor.supports_framework(framework))
        })
        .collect()
}

/// Descriptors compatible with a language, profile/framework and Project IR schema version.
pub fn compatible_target_descriptors(
    language: &str,
    profile: Option<&str>,
    framework: Option<&str>,
    project_ir_schema_version: u32,
) -> Vec<&'static TargetDescriptor> {
    matching_target_descriptors(language, profile, framework)
        .into_iter()
        .filter(|descriptor| descriptor.supports_project_ir_schema(project_ir_schema_version))
        .collect()
}

#[derive(Clone, Copy)]
pub enum ScaffoldTargets {
    Frontend,
    Backend,
    FrontendAndBackend,
}

pub fn example_spec(project_name: &str) -> Result<String, toml::ser::Error> {
    example_spec_for_targets(project_name, ScaffoldTargets::FrontendAndBackend)
}

pub fn example_spec_for_targets(
    project_name: &str,
    selection: ScaffoldTargets,
) -> Result<String, toml::ser::Error> {
    let mut project = toml::map::Map::new();
    project.insert(
        "name".to_string(),
        toml::Value::String(project_name.to_string()),
    );
    project.insert(
        "mode".to_string(),
        toml::Value::String("scaffold".to_string()),
    );

    let mut targets = toml::map::Map::new();
    if matches!(
        selection,
        ScaffoldTargets::Frontend | ScaffoldTargets::FrontendAndBackend
    ) {
        let mut frontend = toml::map::Map::new();
        frontend.insert(
            "language".to_string(),
            toml::Value::String("typescript".to_string()),
        );
        frontend.insert(
            "framework".to_string(),
            toml::Value::String("react".to_string()),
        );
        frontend.insert(
            "platform".to_string(),
            toml::Value::String("web".to_string()),
        );
        targets.insert("frontend".to_string(), toml::Value::Table(frontend));
    }
    if matches!(
        selection,
        ScaffoldTargets::Backend | ScaffoldTargets::FrontendAndBackend
    ) {
        let mut backend = toml::map::Map::new();
        backend.insert(
            "language".to_string(),
            toml::Value::String("python".to_string()),
        );
        backend.insert(
            "framework".to_string(),
            toml::Value::String("fastapi".to_string()),
        );
        backend.insert(
            "platform".to_string(),
            toml::Value::String("server".to_string()),
        );
        targets.insert("backend".to_string(), toml::Value::Table(backend));
    }

    let mut output = toml::map::Map::new();
    output.insert(
        "strategy".to_string(),
        toml::Value::String("new-directory".to_string()),
    );

    let mut root = toml::map::Map::new();
    root.insert("schema_version".to_string(), toml::Value::Integer(1));
    root.insert("project".to_string(), toml::Value::Table(project));
    root.insert("targets".to_string(), toml::Value::Table(targets));
    root.insert("output".to_string(), toml::Value::Table(output));
    toml::to_string_pretty(&toml::Value::Table(root))
}

/// Builds a minimal schema version 2 document with one output per tuple.
///
/// Each tuple is `(id, language, directory)`. The generated document uses the
/// default `[sources]` and `[conversion]` settings and the `new-directory`
/// output strategy; it is validated by [`parse_v2_spec`].
pub fn example_conversion_spec(
    project_name: &str,
    outputs: &[(&str, &str, &str)],
) -> Result<String, toml::ser::Error> {
    let mut project = toml::map::Map::new();
    project.insert(
        "name".to_string(),
        toml::Value::String(project_name.to_string()),
    );
    project.insert(
        "mode".to_string(),
        toml::Value::String("convert".to_string()),
    );

    let outputs = outputs
        .iter()
        .map(|(id, language, directory)| {
            let mut output = toml::map::Map::new();
            output.insert("id".to_string(), toml::Value::String((*id).to_string()));
            output.insert(
                "language".to_string(),
                toml::Value::String((*language).to_string()),
            );
            output.insert(
                "directory".to_string(),
                toml::Value::String((*directory).to_string()),
            );
            toml::Value::Table(output)
        })
        .collect::<Vec<_>>();

    let mut output = toml::map::Map::new();
    output.insert(
        "strategy".to_string(),
        toml::Value::String("new-directory".to_string()),
    );

    let mut root = toml::map::Map::new();
    root.insert(
        "schema_version".to_string(),
        toml::Value::Integer(i64::from(CONVERSION_SPEC_SCHEMA_VERSION)),
    );
    root.insert("project".to_string(), toml::Value::Table(project));
    root.insert("outputs".to_string(), toml::Value::Array(outputs));
    root.insert("output".to_string(), toml::Value::Table(output));
    toml::to_string_pretty(&toml::Value::Table(root))
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &str = r#"
schema_version = 1

[project]
name = "sample"
mode = "scaffold"

[targets.frontend]
language = "typescript"
framework = "react"
platform = "web"

[output]
strategy = "new-directory"
"#;

    #[test]
    fn validates_versioned_spec_and_preserves_target_details() {
        let spec = validate_and_parse(VALID).unwrap();
        assert_eq!(spec.project_name, "sample");
        assert_eq!(spec.targets["frontend"].framework.as_deref(), Some("react"));
    }

    #[test]
    fn rejects_unknown_keys_roles_and_control_characters() {
        assert!(validate_and_parse(&VALID.replace(
            "schema_version = 1",
            "schema_version = 1\nunexpected = true"
        ))
        .is_err());
        assert!(validate_and_parse(&VALID.replace("frontend", "mystery")).is_err());
        assert!(
            validate_and_parse(&VALID.replace("name = \"sample\"", "name = \"bad\\nname\""))
                .is_err()
        );
    }

    #[test]
    fn example_spec_includes_only_selected_targets() {
        let frontend = validate_and_parse(
            &example_spec_for_targets("sample", ScaffoldTargets::Frontend).unwrap(),
        )
        .unwrap();
        assert_eq!(
            frontend
                .targets
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["frontend"]
        );

        let backend = validate_and_parse(
            &example_spec_for_targets("sample", ScaffoldTargets::Backend).unwrap(),
        )
        .unwrap();
        assert_eq!(
            backend
                .targets
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["backend"]
        );

        let both = validate_and_parse(&example_spec("sample").unwrap()).unwrap();
        assert_eq!(
            both.targets.keys().map(String::as_str).collect::<Vec<_>>(),
            vec!["backend", "frontend"]
        );
    }

    const CONVERSION_V1: &str = r#"
schema_version = 1

[project]
name = "sample"
mode = "convert"

[targets.backend]
language = "python"
framework = "pydantic"
platform = "server"

[targets.shared]
language = "rust"
platform = "library"

[output]
strategy = "new-directory"
"#;

    fn v2_document(root_extra: &str, outputs: &str) -> String {
        format!(
            "schema_version = 2\n{root_extra}\n[project]\nname = \"sample\"\nmode = \"convert\"\n\n[output]\nstrategy = \"new-directory\"\n{outputs}"
        )
    }

    fn output_entry(id: &str, language: &str, directory: &str) -> String {
        format!(
            "[[outputs]]\nid = \"{id}\"\nlanguage = \"{language}\"\ndirectory = \"{directory}\"\n"
        )
    }

    fn validation_error(text: &str) -> String {
        parse_spec(text).unwrap_err().to_string()
    }

    #[test]
    fn version_2_accepts_one_to_many_outputs() {
        for count in [1usize, 2, 3, 4, 5, 10] {
            let mut outputs = String::new();
            for index in 0..count {
                outputs.push_str(&output_entry(
                    &format!("target-{index}"),
                    "python",
                    &format!("out-{index}"),
                ));
            }
            let spec = parse_spec(&v2_document("", &outputs)).unwrap();
            assert_eq!(spec.schema_version, 2);
            assert_eq!(spec.outputs.len(), count);
            assert!(!spec.is_adapted_v1());
            assert!(spec.legacy_targets.is_empty());
            assert_eq!(
                spec.output_ids().collect::<Vec<_>>(),
                (0..count)
                    .map(|index| format!("target-{index}"))
                    .collect::<Vec<_>>()
            );
            assert_eq!(spec.output("target-0").unwrap().directory, "out-0");
            assert!(spec.output("missing").is_none());
        }
    }

    #[test]
    fn version_2_accepts_the_resource_ceiling_and_rejects_more() {
        let outputs = (0..MAX_OUTPUTS)
            .map(|index| output_entry(&format!("t{index}"), "go", &format!("o{index}")))
            .collect::<String>();
        assert_eq!(
            parse_spec(&v2_document("", &outputs))
                .unwrap()
                .outputs
                .len(),
            MAX_OUTPUTS
        );

        let outputs = (0..=MAX_OUTPUTS)
            .map(|index| output_entry(&format!("t{index}"), "go", &format!("o{index}")))
            .collect::<String>();
        assert!(validation_error(&v2_document("", &outputs)).contains("resource ceiling"));
    }

    #[test]
    fn version_2_rejects_missing_empty_and_excessive_outputs() {
        assert!(validation_error(&v2_document("", "")).contains("outputs is required"));
        assert!(validation_error(&v2_document("outputs = []\n", ""))
            .contains("at least one output is required"));
        assert!(validation_error(&v2_document("outputs = [1]\n", ""))
            .contains("outputs[0] must be a TOML table"));
    }

    #[test]
    fn version_2_rejects_duplicate_ids_and_directories() {
        let duplicate_ids = v2_document(
            "",
            &format!(
                "{}{}",
                output_entry("same", "python", "first"),
                output_entry("same", "rust", "second")
            ),
        );
        assert!(validation_error(&duplicate_ids).contains("duplicate output id `same`"));

        let duplicate_directories = v2_document(
            "",
            &format!(
                "{}{}",
                output_entry("first", "python", "python"),
                output_entry("second", "rust", "python")
            ),
        );
        assert!(validation_error(&duplicate_directories).contains("duplicate output directory"));

        let case_collision = v2_document(
            "",
            &format!(
                "{}{}",
                output_entry("first", "python", "Python"),
                output_entry("second", "rust", "python")
            ),
        );
        assert!(validation_error(&case_collision).contains("case-insensitively"));

        let overlap = v2_document(
            "",
            &format!(
                "{}{}",
                output_entry("first", "python", "python"),
                output_entry("second", "rust", "python/nested")
            ),
        );
        assert!(validation_error(&overlap).contains("overlapping output directories"));
    }

    #[test]
    fn version_2_rejects_unsafe_output_directories() {
        for directory in [
            "",
            ".",
            "../escape",
            "/absolute",
            "C:/drive",
            "python\\windows",
            "nested/../../escape",
            "nested/./file",
            "nested//empty",
            "trailing/",
            "con",
            "nested/COM1.txt",
            "bad:name",
            "trailing-dot.",
        ] {
            let text = v2_document("", &output_entry("target", "python", directory));
            let error = validation_error(&text);
            assert!(
                error.contains("directory"),
                "directory {directory:?} produced unexpected error: {error}"
            );
        }
    }

    #[test]
    fn version_2_allows_duplicate_languages_with_distinct_ids_and_directories() {
        let text = v2_document(
            "",
            &format!(
                "{}{}",
                output_entry("python-a", "python", "python-a"),
                output_entry("python-b", "python", "python-b")
            ),
        );
        let spec = parse_spec(&text).unwrap();
        assert_eq!(spec.outputs.len(), 2);
        assert_eq!(spec.outputs[0].language, spec.outputs[1].language);
    }

    #[test]
    fn version_2_rejects_unknown_fields_everywhere() {
        let output = output_entry("target", "python", "target");
        let valid = v2_document("", &output);
        assert!(
            validation_error(&v2_document("unexpected = true\n", &output))
                .contains("unknown field")
        );
        assert!(
            validation_error(&valid.replace("[project]", "[project]\nunexpected = true"))
                .contains("unknown field")
        );
        assert!(
            validation_error(&valid.replace("[[outputs]]", "[[outputs]]\nunexpected = true"))
                .contains("unknown field")
        );
        assert!(
            validation_error(&v2_document("[sources]\nunexpected = true\n", &output))
                .contains("unknown field")
        );
        assert!(
            validation_error(&v2_document("[conversion]\nunexpected = true\n", &output))
                .contains("unknown field")
        );
        assert!(
            validation_error(&valid.replace("[output]", "[output]\nunexpected = true"))
                .contains("unknown field")
        );
    }

    #[test]
    fn version_2_rejects_unsupported_target_combinations_with_diagnostics() {
        let unknown_language = v2_document("", &output_entry("web", "typescript", "web"));
        let error = validation_error(&unknown_language);
        assert!(error.contains("unsupported target language `typescript`"));
        assert!(error.contains("known target languages: go, python, rust"));

        let wrong_framework = v2_document(
            "",
            &output_entry("py", "python", "py").replace(
                "directory = \"py\"",
                "framework = \"pydantic\"\nprofile = \"module\"\ndirectory = \"py\"",
            ),
        );
        let error = validation_error(&wrong_framework);
        assert!(error.contains("unsupported target combination"));
        assert!(error.contains("python-dataclasses-module"));

        let plugin = v2_document(
            "",
            &output_entry("custom", "kotlin", "custom").replace(
                "directory = \"custom\"",
                "framework = \"plugin:my-backend\"\ndirectory = \"custom\"",
            ),
        );
        assert!(parse_spec(&plugin).is_ok());
        let empty_plugin = v2_document(
            "",
            &output_entry("custom", "kotlin", "custom").replace(
                "directory = \"custom\"",
                "framework = \"plugin:\"\ndirectory = \"custom\"",
            ),
        );
        assert!(validation_error(&empty_plugin).contains("must name a plugin id"));
    }

    #[test]
    fn version_2_parses_bounded_output_options() {
        let text = v2_document(
            "",
            r#"
[[outputs]]
id = "python"
language = "python"
framework = "dataclasses"
profile = "module"
platform = "server"
directory = "python"

[outputs.options]
package = "app"
emit_init = true
retries = 3
tags = ["a", "b"]
"#,
        );
        let spec = parse_spec(&text).unwrap();
        let options = &spec.outputs[0].options;
        assert_eq!(
            options["package"],
            OutputOptionValue::String("app".to_string())
        );
        assert_eq!(options["emit_init"], OutputOptionValue::Boolean(true));
        assert_eq!(options["retries"], OutputOptionValue::Integer(3));
        assert_eq!(
            options["tags"],
            OutputOptionValue::StringList(vec!["a".to_string(), "b".to_string()])
        );

        let invalid = v2_document(
            "",
            "[[outputs]]\nid = \"python\"\nlanguage = \"python\"\ndirectory = \"python\"\n\n[outputs.options]\nretries = 1.5\n",
        );
        assert!(validation_error(&invalid).contains("must be a string, boolean, integer"));
    }

    #[test]
    fn version_2_validates_sources_and_conversion_settings() {
        let output = output_entry("python", "python", "python");
        let languages = v2_document(
            "[sources]\nselection = \"languages\"\nlanguages = [\"python\", \"rust\"]\nunsupported_policy = \"partial\"\n",
            &output,
        );
        let spec = parse_spec(&languages).unwrap();
        assert_eq!(spec.sources.selection, SourceSelectionKind::Languages);
        assert_eq!(spec.sources.languages, vec!["python", "rust"]);
        assert_eq!(
            spec.sources.unsupported_policy,
            UnsupportedSourcePolicy::Partial
        );

        assert!(validation_error(&v2_document(
            "[sources]\nselection = \"languages\"\n",
            &output
        ))
        .contains("must not be empty"));
        assert!(validation_error(&v2_document(
            "[sources]\nlanguages = [\"python\"]\n",
            &output
        ))
        .contains("requires sources.selection"));
        assert!(validation_error(&v2_document(
            "[sources]\nselection = \"all-supported\"\nunsupported_policy = \"sometimes\"\n",
            &output
        ))
        .contains("unsupported_policy must be fail, partial, or exclude"));

        let single_two = v2_document(
            "[conversion]\nmode = \"single\"\npublication = \"per-target\"\n",
            &format!(
                "{}{}",
                output_entry("a", "python", "a"),
                output_entry("b", "rust", "b")
            ),
        );
        assert!(validation_error(&single_two).contains("exactly one output"));
        let single_one = v2_document(
            "[conversion]\nmode = \"single\"\n",
            &output_entry("a", "python", "a"),
        );
        let spec = parse_spec(&single_one).unwrap();
        assert_eq!(spec.conversion.mode, ConversionMode::Single);
        assert_eq!(spec.conversion.publication, PublicationPolicy::Atomic);
    }

    #[test]
    fn version_2_rejects_scaffold_and_other_schema_versions() {
        let scaffold = v2_document("", &output_entry("a", "python", "a"))
            .replace("mode = \"convert\"", "mode = \"scaffold\"");
        assert!(
            validation_error(&scaffold).contains("scaffold specifications use schema version 1")
        );

        assert!(validation_error(
            &v2_document("", "").replace("schema_version = 2", "schema_version = 3")
        )
        .contains("schema_version must be 1 or 2"));
        assert!(parse_v2_spec(&v2_document("", &output_entry("a", "python", "a"))).is_ok());
        assert!(parse_v2_spec(CONVERSION_V1).is_err());
    }

    #[test]
    fn version_1_conversion_adapts_losslessly() {
        let legacy = validate_and_parse(CONVERSION_V1).unwrap();
        let adapted = parse_spec(CONVERSION_V1).unwrap();
        assert!(adapted.is_adapted_v1());
        assert_eq!(adapted.project_name, legacy.project_name);
        assert_eq!(adapted.mode, legacy.mode);
        assert_eq!(adapted.output_strategy, legacy.output_strategy);
        assert_eq!(adapted.legacy_targets, legacy.targets);
        assert_eq!(adapted.sources, SourceSelectionSpec::default());
        assert_eq!(adapted.conversion, ConversionSettings::default());
        assert_eq!(
            adapted.output_ids().collect::<Vec<_>>(),
            vec!["backend", "shared"]
        );
        for output in &adapted.outputs {
            let target = &legacy.targets[&output.id];
            assert_eq!(output.directory, output.id);
            assert_eq!(output.language, target.language);
            assert_eq!(output.framework, target.framework);
            assert_eq!(output.platform, target.platform);
            assert!(output.profile.is_none());
            assert!(output.options.is_empty());
        }
    }

    #[test]
    fn version_1_scaffold_keeps_roles_and_has_no_outputs() {
        let text = example_spec("sample").unwrap();
        let legacy = validate_and_parse(&text).unwrap();
        let adapted = parse_spec(&text).unwrap();
        assert!(adapted.is_adapted_v1());
        assert!(adapted.outputs.is_empty());
        assert_eq!(adapted.legacy_targets, legacy.targets);
        assert_eq!(adapted.mode, "scaffold");
    }

    #[test]
    fn version_1_parser_still_rejects_version_2_documents() {
        let text = v2_document("", &output_entry("a", "python", "a"));
        assert!(validate_and_parse(&text).is_err());
        assert!(validate_and_parse("schema_version = 2\n").is_err());
    }

    #[test]
    fn descriptor_registry_is_queryable_data() {
        assert!(target_descriptors().len() >= 5);
        assert!(target_descriptors()
            .iter()
            .all(|descriptor| !descriptor.id.is_empty()));
        let python = target_descriptors_for_language("python");
        assert!(python
            .iter()
            .any(|descriptor| descriptor.id == "python-pydantic-dto"));
        assert!(target_descriptor("rust-module").is_some());
        assert!(target_descriptor("missing").is_none());

        let compatible =
            compatible_target_descriptors("python", Some("module"), Some("dataclasses"), 1);
        assert_eq!(
            compatible
                .iter()
                .map(|descriptor| descriptor.id)
                .collect::<Vec<_>>(),
            vec!["python-dataclasses-module"]
        );
        assert!(
            compatible_target_descriptors("python", Some("module"), None, 1)
                .iter()
                .any(|descriptor| descriptor.id == "python-dataclasses-module")
        );
        assert!(compatible_target_descriptors("python", None, None, 99).is_empty());
        assert!(
            matching_target_descriptors("go", Some("module"), Some("module"))
                .iter()
                .any(|descriptor| descriptor.id == "go-module")
        );
        let descriptor = target_descriptor("python-dataclasses-module").unwrap();
        assert!(descriptor.supports_profile("module"));
        assert!(descriptor.supports_framework("dataclasses"));
        assert!(descriptor.supports_project_ir_schema(1));
        assert_eq!(descriptor.capability_status.as_str(), "PARTIAL");
    }
}
