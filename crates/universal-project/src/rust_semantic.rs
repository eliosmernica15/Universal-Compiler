//! Bounded Rust-to-semantic-IR frontend.
//!
//! Rust is parsed with the MIT-licensed Tree-sitter Rust grammar; no rustc is
//! invoked. The accepted subset is the part whose meaning survives the Python,
//! Rust and Go backends unchanged:
//!
//! * flat files (one Rust module per file, no `mod`/`use`); named-field structs
//!   (become IR classes with a synthesized field constructor, like the Go
//!   frontend), payload-free unit enums, and type aliases;
//! * free functions with typed parameters and return types; a plain `&str`
//!   parameter maps to the IR string type, `Vec<T>` to an array and
//!   `Option<T>` to an optional; all fixed-width integers map to the IR integer
//!   type, `f32`/`f64` to the IR float type;
//! * `let`/`let mut` with initializers, assignment (including fields and
//!   `+=`/`-=`/`*=`/`/=`/`%=`), `if`/`else`, `while`, `for` over ranges and over
//!   `Vec` values, `return`, `break`, `continue`;
//! * literals, identifiers, arithmetic/comparison/boolean binary operators
//!   (with float-only division, like the targets), unary `-`/`!`, calls to
//!   subset functions, struct literals, field access, and `.len()` on `Vec`
//!   values, `.to_string()` on strings, `String::from(..)`/`String::new()` and
//!   `Vec::new()` where an array type is expected.
//!
//! Everything else (macros, generics other than `Vec<T>`/`Option<T>`, traits,
//! `impl` blocks, lifetimes and references other than `&str` parameters,
//! closures, `async`, `unsafe`, attributes, `match`, indexing/slicing, casts,
//! `const`/`static` items, modules and imports) is refused with file, line,
//! column and a reason. Rust fixed-width integers wrap or panic on overflow
//! depending on build profile while the backends fail loudly; programs that
//! stay in range behave identically. `String::len()` (a byte count) is refused
//! because the targets count characters/elements.

use std::collections::{BTreeMap, BTreeSet};
use universal_core::{
    BinaryOperator, ClassDeclaration, ClassMember, ClassMemberKind, Declaration, DeclarationKind,
    EnumVariant, Expression, ExpressionKind, FunctionDeclaration, LiteralValue, LocalBinding,
    Parameter, PrimitiveType, SemanticIr, SemanticIrMetadata, SemanticModule, SourceSpan,
    Statement, StatementKind, TypeDeclaration, TypeDefinition, TypeRef, TypeRefKind, UnaryOperator,
    Visibility, SEMANTIC_IR_SCHEMA_VERSION, SEMANTIC_IR_VERSION,
};

use crate::ProjectError;

const MAX_FILES: usize = 500_000;
const MAX_ALIAS_DEPTH: usize = 32;

struct RustFile {
    path: String,
    source: Vec<u8>,
    tree: tree_sitter::Tree,
}

fn span_of(file: &RustFile, node: tree_sitter::Node<'_>) -> SourceSpan {
    SourceSpan {
        source_id: file.path.clone(),
        start_byte: node.start_byte() as u64,
        end_byte: node.end_byte() as u64,
    }
}

fn refuse<T>(
    file: &RustFile,
    node: tree_sitter::Node<'_>,
    message: impl AsRef<str>,
) -> Result<T, ProjectError> {
    let position = node.start_position();
    Err(ProjectError::Unsupported(format!(
        "unsupported Rust construct in {}:{}:{}: {}",
        file.path,
        position.row + 1,
        position.column + 1,
        message.as_ref()
    )))
}

fn text<'a>(file: &'a RustFile, node: tree_sitter::Node<'_>) -> &'a str {
    node.utf8_text(&file.source).unwrap_or("").trim()
}

/// Untrimmed source text, for string literal contents where whitespace matters.
fn raw_text<'a>(file: &'a RustFile, node: tree_sitter::Node<'_>) -> &'a str {
    node.utf8_text(&file.source).unwrap_or("")
}

fn module_id(path: &str) -> String {
    format!("module::{path}")
}

fn declaration_id(module: &str, kind: &str, name: &str) -> String {
    format!("{module}::{kind}::{name}")
}

fn primitive(file: &RustFile, node: tree_sitter::Node<'_>, kind: PrimitiveType) -> TypeRef {
    TypeRef {
        span: span_of(file, node),
        kind: TypeRefKind::Primitive(kind),
    }
}

fn same_type(left: &TypeRef, right: &TypeRef) -> bool {
    match (&left.kind, &right.kind) {
        (TypeRefKind::Primitive(a), TypeRefKind::Primitive(b)) => a == b,
        (TypeRefKind::Named(a), TypeRefKind::Named(b)) => a == b,
        (TypeRefKind::Array(a), TypeRefKind::Array(b)) => same_type(a, b),
        (TypeRefKind::Optional(a), TypeRefKind::Optional(b)) => same_type(a, b),
        _ => false,
    }
}

fn is_numeric(ty: &TypeRef) -> bool {
    matches!(
        ty.kind,
        TypeRefKind::Primitive(PrimitiveType::Integer | PrimitiveType::Float)
    )
}

fn is_boolean(ty: &TypeRef) -> bool {
    matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Boolean))
}

fn type_name(ty: &TypeRef) -> String {
    match &ty.kind {
        TypeRefKind::Primitive(p) => format!("{p:?}").to_lowercase(),
        TypeRefKind::Named(id) => id.rsplit("::").next().unwrap_or(id).to_string(),
        TypeRefKind::Array(inner) => format!("Vec<{}>", type_name(inner)),
        TypeRefKind::Optional(inner) => format!("Option<{}>", type_name(inner)),
        _ => "?".to_string(),
    }
}

fn is_comment(node: tree_sitter::Node<'_>) -> bool {
    node.kind() == "comment"
}

fn child_of_kind<'t>(node: tree_sitter::Node<'t>, kind: &str) -> Option<tree_sitter::Node<'t>> {
    let mut cursor = node.walk();
    let found = node
        .children(&mut cursor)
        .find(|child| child.kind() == kind);
    found
}

/// `pub` or private visibility; restricted visibility (`pub(crate)` and kin)
/// and attributes on the item itself are refused.
fn check_visibility(
    file: &RustFile,
    item: tree_sitter::Node<'_>,
    what: &str,
) -> Result<(), ProjectError> {
    if let Some(attribute) = child_of_kind(item, "attribute_item") {
        return refuse(file, attribute, "attributes are unsupported");
    }
    if let Some(visibility) = child_of_kind(item, "visibility_modifier") {
        let normalized: String = text(file, visibility)
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect();
        if normalized != "pub" {
            return refuse(
                file,
                visibility,
                format!("restricted visibility on {what} is unsupported; use `pub` or private"),
            );
        }
    }
    Ok(())
}

#[derive(Clone)]
struct StructInfo {
    id: String,
    /// `(name, type, field span)`.
    fields: Vec<(String, TypeRef, SourceSpan)>,
}

impl StructInfo {
    fn field_type(&self, name: &str) -> Option<&TypeRef> {
        self.fields
            .iter()
            .find(|(field, _, _)| field == name)
            .map(|(_, ty, _)| ty)
    }
}

#[derive(Clone)]
struct EnumInfo {
    id: String,
    /// `(variant, variant-name span)`.
    variants: Vec<(String, SourceSpan)>,
}

/// A type alias as the byte span of its target in one parsed file, so the
/// target can be lowered (and aliases followed) without holding tree nodes.
#[derive(Clone)]
struct AliasInfo {
    file_index: usize,
    start_byte: usize,
    end_byte: usize,
}

#[derive(Clone)]
struct FunctionSig {
    id: String,
    parameters: Vec<TypeRef>,
    result: TypeRef,
}

#[derive(Default)]
struct Project {
    structs: BTreeMap<String, StructInfo>,
    enums: BTreeMap<String, EnumInfo>,
    aliases: BTreeMap<String, AliasInfo>,
    functions: BTreeMap<String, FunctionSig>,
}

impl Project {
    fn struct_by_id(&self, id: &str) -> Option<&StructInfo> {
        self.structs.get(id.rsplit("::").next()?)
    }

    fn type_name_taken(&self, name: &str) -> bool {
        self.structs.contains_key(name)
            || self.enums.contains_key(name)
            || self.aliases.contains_key(name)
    }
}

/// Whether a function parameter may use a reference type (`&str` only).
#[derive(Clone, Copy, PartialEq, Eq)]
enum TypeCtx {
    Parameter,
    Other,
}

/// Lowers a Rust type. Aliases are expanded to their target.
fn lower_type(
    files: &[RustFile],
    file: &RustFile,
    node: tree_sitter::Node<'_>,
    project: &Project,
    ctx: TypeCtx,
    depth: usize,
) -> Result<TypeRef, ProjectError> {
    match node.kind() {
        "primitive_type" => match text(file, node) {
            "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize" => {
                Ok(primitive(file, node, PrimitiveType::Integer))
            }
            "f32" | "f64" => Ok(primitive(file, node, PrimitiveType::Float)),
            "bool" => Ok(primitive(file, node, PrimitiveType::Boolean)),
            "char" => refuse(file, node, "`char` is unsupported"),
            "str" => refuse(
                file,
                node,
                "bare `str` is unsupported; a `&str` function parameter maps to String",
            ),
            other => refuse(
                file,
                node,
                format!("primitive type `{other}` is unsupported"),
            ),
        },
        "unit_type" => Ok(primitive(file, node, PrimitiveType::Unit)),
        "tuple_type" => {
            if node.named_child_count() == 0 {
                Ok(primitive(file, node, PrimitiveType::Unit))
            } else {
                refuse(file, node, "tuple types are unsupported")
            }
        }
        "type_identifier" => {
            let name = text(file, node);
            match name {
                "String" => Ok(primitive(file, node, PrimitiveType::String)),
                _ => {
                    if let Some(info) = project.structs.get(name) {
                        return Ok(TypeRef {
                            span: span_of(file, node),
                            kind: TypeRefKind::Named(info.id.clone()),
                        });
                    }
                    if let Some(info) = project.enums.get(name) {
                        return Ok(TypeRef {
                            span: span_of(file, node),
                            kind: TypeRefKind::Named(info.id.clone()),
                        });
                    }
                    if let Some(alias) = project.aliases.get(name) {
                        if depth >= MAX_ALIAS_DEPTH {
                            return refuse(
                                file,
                                node,
                                format!("type alias `{name}` is cyclic or too deeply nested"),
                            );
                        }
                        let alias = alias.clone();
                        let target_file = &files[alias.file_index];
                        let target = find_span_node(
                            target_file.tree.root_node(),
                            alias.start_byte,
                            alias.end_byte,
                        )
                        .ok_or_else(|| {
                            ProjectError::Scan("type alias target node is missing".to_string())
                        })?;
                        let mut resolved =
                            lower_type(files, target_file, target, project, ctx, depth + 1)?;
                        resolved.span = span_of(file, node);
                        return Ok(resolved);
                    }
                    refuse(
                        file,
                        node,
                        format!(
                            "type `{name}` is not declared in this project (qualified or external types are unsupported)"
                        ),
                    )
                }
            }
        }
        "generic_type" => {
            let base_node = node
                .child_by_field_name("type")
                .ok_or_else(|| ProjectError::Scan("generic type has no base".to_string()))?;
            let base = text(file, base_node);
            if !matches!(base, "Vec" | "Option") {
                return refuse(
                    file,
                    node,
                    format!(
                        "generic type `{base}<...>` is unsupported (only `Vec<T>` and `Option<T>`)"
                    ),
                );
            }
            let arguments = node
                .child_by_field_name("type_arguments")
                .ok_or_else(|| ProjectError::Scan("generic type has no arguments".to_string()))?;
            let mut cursor = arguments.walk();
            let args = arguments.named_children(&mut cursor).collect::<Vec<_>>();
            let [arg] = args.as_slice() else {
                return refuse(
                    file,
                    node,
                    format!("`{base}` takes exactly one type argument"),
                );
            };
            let inner = lower_type(files, file, *arg, project, TypeCtx::Other, depth)?;
            Ok(TypeRef {
                span: span_of(file, node),
                kind: if base == "Vec" {
                    TypeRefKind::Array(Box::new(inner))
                } else {
                    TypeRefKind::Optional(Box::new(inner))
                },
            })
        }
        "reference_type" => {
            let raw = text(file, node);
            let inner = node.child_by_field_name("type");
            let is_plain_str_param = ctx == TypeCtx::Parameter
                && !raw.starts_with("&mut")
                && !raw.contains('\'')
                && inner.is_some_and(|inner| {
                    inner.kind() == "primitive_type" && text(file, inner) == "str"
                });
            if is_plain_str_param {
                Ok(primitive(file, node, PrimitiveType::String))
            } else {
                refuse(
                    file,
                    node,
                    "only a plain `&str` function parameter is supported (it maps to String); other references and lifetimes are unsupported",
                )
            }
        }
        "scoped_type_identifier" => refuse(
            file,
            node,
            "qualified type names are unsupported; declare the type in this project",
        ),
        other => refuse(file, node, format!("type form `{other}` is unsupported")),
    }
}

/// First node (pre-order) occupying exactly `start_byte..end_byte`.
fn find_span_node<'t>(
    root: tree_sitter::Node<'t>,
    start_byte: usize,
    end_byte: usize,
) -> Option<tree_sitter::Node<'t>> {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.start_byte() == start_byte && node.end_byte() == end_byte {
            return Some(node);
        }
        let mut cursor = node.walk();
        let children = node.children(&mut cursor).collect::<Vec<_>>();
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
    None
}

/// `(name, name node, mutable, type)` for every parameter of a function.
fn parameter_entries<'t>(
    files: &[RustFile],
    file: &'t RustFile,
    list: tree_sitter::Node<'t>,
    project: &Project,
) -> Result<Vec<(String, tree_sitter::Node<'t>, bool, TypeRef)>, ProjectError> {
    let mut entries = Vec::new();
    let mut cursor = list.walk();
    for parameter in list.named_children(&mut cursor) {
        match parameter.kind() {
            "parameter" => {
                let (name, name_node, mutable) = pattern_binding(file, parameter)?;
                let ty_node = parameter
                    .child_by_field_name("type")
                    .ok_or_else(|| ProjectError::Scan("parameter has no type".to_string()))?;
                let ty = lower_type(files, file, ty_node, project, TypeCtx::Parameter, 0)?;
                if matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Unit)) {
                    return refuse(file, ty_node, "a parameter cannot be `()`");
                }
                if entries.iter().any(|(existing, _, _, _)| existing == &name) {
                    return refuse(
                        file,
                        parameter,
                        format!("parameter `{name}` is declared twice"),
                    );
                }
                entries.push((name, name_node, mutable, ty));
            }
            "self_parameter" => {
                return refuse(
                    file,
                    parameter,
                    "`self` parameters are unsupported (impl blocks are unsupported)",
                )
            }
            "variadic_parameter" => {
                return refuse(file, parameter, "variadic parameters are unsupported")
            }
            other => return refuse(file, parameter, format!("parameter form `{other}`")),
        }
    }
    Ok(entries)
}

/// The single identifier a pattern binds, plus whether it is declared `mut`.
/// Destructuring, wildcard and reference patterns are refused.
fn pattern_binding<'t>(
    file: &RustFile,
    container: tree_sitter::Node<'t>,
) -> Result<(String, tree_sitter::Node<'t>, bool), ProjectError> {
    let pattern = container
        .child_by_field_name("pattern")
        .ok_or_else(|| ProjectError::Scan("pattern is missing".to_string()))?;
    let mut mutable = child_of_kind(container, "mutable_specifier").is_some();
    let ident = if pattern.kind() == "identifier" {
        pattern
    } else if pattern.kind() == "mutable_pattern" {
        mutable = true;
        pattern
            .named_child(0)
            .filter(|child| child.kind() == "identifier")
            .ok_or_else(|| ProjectError::Scan("mutable pattern has no identifier".to_string()))?
    } else {
        return refuse(
            file,
            pattern,
            "only simple identifier patterns are supported (no destructuring, wildcards or reference patterns)",
        );
    };
    let name = text(file, ident);
    if name == "_" {
        return refuse(file, ident, "wildcard patterns are unsupported");
    }
    Ok((name.to_string(), ident, mutable))
}

fn function_result(
    files: &[RustFile],
    file: &RustFile,
    node: tree_sitter::Node<'_>,
    project: &Project,
) -> Result<TypeRef, ProjectError> {
    match node.child_by_field_name("return_type") {
        None => Ok(primitive(file, node, PrimitiveType::Unit)),
        Some(result) => lower_type(files, file, result, project, TypeCtx::Other, 0),
    }
}

/// Checks the function-level unsupported modifiers and generics.
fn check_function_head(file: &RustFile, item: tree_sitter::Node<'_>) -> Result<(), ProjectError> {
    if let Some(modifiers) = child_of_kind(item, "function_modifiers") {
        return refuse(
            file,
            modifiers,
            format!(
                "function modifier `{}` is unsupported (no async, const, unsafe or extern functions)",
                text(file, modifiers)
            ),
        );
    }
    if let Some(parameters) = item.child_by_field_name("type_parameters") {
        return refuse(file, parameters, "generic functions are unsupported");
    }
    if let Some(where_clause) = child_of_kind(item, "where_clause") {
        return refuse(file, where_clause, "`where` clauses are unsupported");
    }
    Ok(())
}

fn register_type_name(
    project: &mut Project,
    file: &RustFile,
    item: tree_sitter::Node<'_>,
    name: &str,
    insert: impl FnOnce(&mut Project),
) -> Result<(), ProjectError> {
    if project.type_name_taken(name) {
        return refuse(
            file,
            item,
            format!("type `{name}` is declared more than once in this project"),
        );
    }
    insert(project);
    Ok(())
}

/// First pass: type names, then struct fields, enum variants, alias targets
/// (validated) and function signatures, so bodies can resolve every name.
fn collect_project(files: &[RustFile]) -> Result<Project, ProjectError> {
    let mut project = Project::default();
    for (file_index, file) in files.iter().enumerate() {
        let module = module_id(&file.path);
        let root = file.tree.root_node();
        let mut cursor = root.walk();
        for item in root.named_children(&mut cursor) {
            match item.kind() {
                "struct_item" => {
                    if let Some(parameters) = item.child_by_field_name("type_parameters") {
                        return refuse(file, parameters, "generic structs are unsupported");
                    }
                    check_visibility(file, item, "a struct")?;
                    let name_node = item
                        .child_by_field_name("name")
                        .ok_or_else(|| ProjectError::Scan("struct has no name".to_string()))?;
                    let name = text(file, name_node).to_string();
                    let id = declaration_id(&module, "class", &name);
                    register_type_name(&mut project, file, item, &name, |project| {
                        project.structs.insert(
                            name.clone(),
                            StructInfo {
                                id,
                                fields: Vec::new(),
                            },
                        );
                    })?;
                }
                "enum_item" => {
                    if let Some(parameters) = item.child_by_field_name("type_parameters") {
                        return refuse(file, parameters, "generic enums are unsupported");
                    }
                    check_visibility(file, item, "an enum")?;
                    let name_node = item
                        .child_by_field_name("name")
                        .ok_or_else(|| ProjectError::Scan("enum has no name".to_string()))?;
                    let name = text(file, name_node).to_string();
                    let id = declaration_id(&module, "enum", &name);
                    register_type_name(&mut project, file, item, &name, |project| {
                        project.enums.insert(
                            name.clone(),
                            EnumInfo {
                                id,
                                variants: Vec::new(),
                            },
                        );
                    })?;
                }
                "type_item" => {
                    if let Some(parameters) = item.child_by_field_name("type_parameters") {
                        return refuse(file, parameters, "generic type aliases are unsupported");
                    }
                    check_visibility(file, item, "a type alias")?;
                    let name_node = item
                        .child_by_field_name("name")
                        .ok_or_else(|| ProjectError::Scan("type alias has no name".to_string()))?;
                    let name = text(file, name_node).to_string();
                    let target = item.child_by_field_name("type").ok_or_else(|| {
                        ProjectError::Scan("type alias has no target".to_string())
                    })?;
                    let alias = AliasInfo {
                        file_index,
                        start_byte: target.start_byte(),
                        end_byte: target.end_byte(),
                    };
                    register_type_name(&mut project, file, item, &name, |project| {
                        project.aliases.insert(name.clone(), alias);
                    })?;
                }
                "function_item" => {}
                "attribute_item" => return refuse(file, item, "attributes are unsupported"),
                "impl_item" => {
                    return refuse(
                        file,
                        item,
                        "impl blocks are unsupported (methods are not in the subset)",
                    )
                }
                "trait_item" => return refuse(file, item, "traits are unsupported"),
                "mod_item" => {
                    return refuse(
                        file,
                        item,
                        "modules are unsupported (one flat Rust file per module)",
                    )
                }
                "use_declaration" => {
                    return refuse(
                        file,
                        item,
                        "imports (`use`) are unsupported (self-contained project only)",
                    )
                }
                "const_item" => return refuse(file, item, "constants (`const`) are unsupported"),
                "static_item" => return refuse(file, item, "statics (`static`) are unsupported"),
                "macro_definition" => {
                    return refuse(file, item, "macro definitions are unsupported")
                }
                "macro_invocation" => {
                    return refuse(file, item, "macros are unsupported (any `!` invocation)")
                }
                "extern_crate_item" => return refuse(file, item, "extern crates are unsupported"),
                other if is_comment(item) => {
                    let _ = other;
                }
                other => return refuse(file, item, format!("top-level `{other}` is unsupported")),
            }
        }
    }
    // Struct fields and enum variants (types may reference any registered type).
    for file in files {
        let root = file.tree.root_node();
        let mut cursor = root.walk();
        for item in root.named_children(&mut cursor) {
            match item.kind() {
                "struct_item" => collect_struct_fields(files, file, item, &mut project)?,
                "enum_item" => collect_enum_variants(file, item, &mut project)?,
                _ => {}
            }
        }
    }
    // Alias targets must lower now, so an unsupported target is refused here
    // rather than only when the alias is used.
    for alias in project.aliases.values().cloned().collect::<Vec<_>>() {
        let target_file = &files[alias.file_index];
        let target = find_span_node(
            target_file.tree.root_node(),
            alias.start_byte,
            alias.end_byte,
        )
        .ok_or_else(|| ProjectError::Scan("type alias target node is missing".to_string()))?;
        lower_type(files, target_file, target, &project, TypeCtx::Other, 0)?;
    }
    // Function signatures.
    for file in files {
        let module = module_id(&file.path);
        let root = file.tree.root_node();
        let mut cursor = root.walk();
        for item in root.named_children(&mut cursor) {
            if item.kind() != "function_item" {
                continue;
            }
            check_function_head(file, item)?;
            check_visibility(file, item, "a function")?;
            let name_node = item
                .child_by_field_name("name")
                .ok_or_else(|| ProjectError::Scan("function has no name".to_string()))?;
            let name = text(file, name_node).to_string();
            let parameters_node = item
                .child_by_field_name("parameters")
                .ok_or_else(|| ProjectError::Scan("function has no parameter list".to_string()))?;
            let entries = parameter_entries(files, file, parameters_node, &project)?;
            let result = function_result(files, file, item, &project)?;
            let signature = FunctionSig {
                id: declaration_id(&module, "function", &name),
                parameters: entries.into_iter().map(|(_, _, _, ty)| ty).collect(),
                result,
            };
            if project.functions.insert(name.clone(), signature).is_some() {
                return refuse(
                    file,
                    item,
                    format!(
                        "function `{name}` is declared more than once (overloads are unsupported)"
                    ),
                );
            }
        }
    }
    Ok(project)
}

fn collect_struct_fields(
    files: &[RustFile],
    file: &RustFile,
    item: tree_sitter::Node<'_>,
    project: &mut Project,
) -> Result<(), ProjectError> {
    let name = text(
        file,
        item.child_by_field_name("name")
            .ok_or_else(|| ProjectError::Scan("struct has no name".to_string()))?,
    )
    .to_string();
    let Some(body) = item.child_by_field_name("body") else {
        return refuse(
            file,
            item,
            "unit and tuple structs are unsupported; use a named-field struct",
        );
    };
    if body.kind() != "field_declaration_list" {
        return refuse(
            file,
            body,
            "tuple structs are unsupported; use a named-field struct",
        );
    }
    let mut fields = Vec::new();
    let mut cursor = body.walk();
    for field in body.named_children(&mut cursor) {
        if is_comment(field) {
            continue;
        }
        if field.kind() != "field_declaration" {
            return refuse(
                file,
                field,
                format!("struct member `{}` is unsupported", field.kind()),
            );
        }
        check_visibility(file, field, "a struct field")?;
        let field_name_node = field
            .child_by_field_name("name")
            .ok_or_else(|| ProjectError::Scan("struct field has no name".to_string()))?;
        let field_name = text(file, field_name_node).to_string();
        let ty_node = field
            .child_by_field_name("type")
            .ok_or_else(|| ProjectError::Scan("struct field has no type".to_string()))?;
        let ty = lower_type(files, file, ty_node, project, TypeCtx::Other, 0)?;
        if matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Unit)) {
            return refuse(file, ty_node, "a field cannot be `()`");
        }
        if fields
            .iter()
            .any(|(existing, _, _)| existing == &field_name)
        {
            return refuse(
                file,
                field,
                format!("field `{field_name}` is declared twice"),
            );
        }
        fields.push((field_name, ty, span_of(file, field_name_node)));
    }
    if let Some(info) = project.structs.get_mut(&name) {
        info.fields = fields;
    }
    Ok(())
}

fn collect_enum_variants(
    file: &RustFile,
    item: tree_sitter::Node<'_>,
    project: &mut Project,
) -> Result<(), ProjectError> {
    let name = text(
        file,
        item.child_by_field_name("name")
            .ok_or_else(|| ProjectError::Scan("enum has no name".to_string()))?,
    )
    .to_string();
    let body = item
        .child_by_field_name("body")
        .ok_or_else(|| ProjectError::Scan("enum has no body".to_string()))?;
    let mut variants = Vec::new();
    let mut cursor = body.walk();
    for variant in body.named_children(&mut cursor) {
        if is_comment(variant) {
            continue;
        }
        if variant.kind() != "enum_variant" {
            return refuse(
                file,
                variant,
                format!("enum member `{}` is unsupported", variant.kind()),
            );
        }
        if let Some(discriminant) = variant.child_by_field_name("value") {
            return refuse(file, discriminant, "enum discriminants are unsupported");
        }
        let name_node = variant
            .child_by_field_name("name")
            .ok_or_else(|| ProjectError::Scan("enum variant has no name".to_string()))?;
        if variant.named_child_count() != 1 {
            return refuse(
                file,
                variant,
                "tuple and struct enum variants are unsupported; unit variants only",
            );
        }
        let variant_name = text(file, name_node).to_string();
        if variants
            .iter()
            .any(|(existing, _)| existing == &variant_name)
        {
            return refuse(
                file,
                variant,
                format!("variant `{variant_name}` is repeated"),
            );
        }
        variants.push((variant_name, span_of(file, name_node)));
    }
    if variants.is_empty() {
        return refuse(file, item, "empty enums are unsupported");
    }
    if let Some(info) = project.enums.get_mut(&name) {
        info.variants = variants;
    }
    Ok(())
}

/// One name in scope.
#[derive(Clone)]
struct Binding {
    id: String,
    ty: TypeRef,
    /// Whether Rust source allows assigning to it (`let mut` / `mut` parameter).
    assignable: bool,
}

/// Module-level names a local must not shadow in generated targets.
fn reserved_names(project: &Project) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    names.extend(project.structs.keys().cloned());
    names.extend(project.enums.keys().cloned());
    names.extend(project.aliases.keys().cloned());
    names.extend(project.functions.keys().cloned());
    names
}

fn call_argument_nodes<'t>(
    node: tree_sitter::Node<'t>,
) -> Result<Vec<tree_sitter::Node<'t>>, ProjectError> {
    let list = node
        .child_by_field_name("arguments")
        .ok_or_else(|| ProjectError::Scan("call has no arguments".to_string()))?;
    let mut cursor = list.walk();
    let arguments = list.named_children(&mut cursor).collect();
    Ok(arguments)
}

struct Lowering<'a> {
    files: &'a [RustFile],
    file: &'a RustFile,
    project: &'a Project,
    function_id: String,
    result: TypeRef,
    scopes: Vec<BTreeMap<String, Binding>>,
    next_local: usize,
    ids: std::cell::Cell<usize>,
    reserved: &'a BTreeSet<String>,
    used_names: BTreeSet<String>,
}

impl<'a> Lowering<'a> {
    fn fresh(&self, tag: &str) -> String {
        let n = self.ids.get();
        self.ids.set(n + 1);
        format!("{}::{tag}::{n}", self.function_id)
    }

    fn resolve(&self, name: &str) -> Option<Binding> {
        for scope in self.scopes.iter().rev() {
            if let Some(value) = scope.get(name) {
                return Some(value.clone());
            }
        }
        None
    }

    /// Declares a local and returns its stable ID plus the unique name the
    /// targets will emit (Rust shadowing and loop scoping flatten in the IR).
    fn declare(&mut self, name: &str, ty: &TypeRef, assignable: bool) -> (String, String) {
        let id = format!("{}::local::{}::{name}", self.function_id, self.next_local);
        self.next_local += 1;
        let mut emitted = name.to_string();
        let taken = |this: &Self, candidate: &str| {
            this.reserved.contains(candidate) || this.used_names.contains(candidate)
        };
        if taken(self, &emitted) {
            let mut suffix = 1usize;
            loop {
                let candidate = format!("{name}{suffix}");
                if !taken(self, &candidate) {
                    emitted = candidate;
                    break;
                }
                suffix += 1;
            }
        }
        self.used_names.insert(emitted.clone());
        self.scopes.last_mut().expect("function scope").insert(
            name.to_string(),
            Binding {
                id: id.clone(),
                ty: ty.clone(),
                assignable,
            },
        );
        (id, emitted)
    }

    fn expr(&self, node: tree_sitter::Node<'_>, kind: ExpressionKind) -> Expression {
        Expression {
            id: self.fresh(node.kind()),
            span: span_of(self.file, node),
            kind,
        }
    }

    fn stmt(&self, node: tree_sitter::Node<'_>, kind: StatementKind) -> Statement {
        Statement {
            id: self.fresh(&format!("{}::stmt", node.kind())),
            span: span_of(self.file, node),
            kind,
        }
    }

    fn is_untyped_number(&self, node: tree_sitter::Node<'_>) -> bool {
        match node.kind() {
            "integer_literal" | "float_literal" => true,
            "parenthesized_expression" => node
                .named_child(0)
                .is_some_and(|inner| self.is_untyped_number(inner)),
            "unary_expression" => {
                text(self.file, node).starts_with('-')
                    && node
                        .named_child(0)
                        .is_some_and(|inner| self.is_untyped_number(inner))
            }
            _ => false,
        }
    }

    fn lower_expr(
        &mut self,
        node: tree_sitter::Node<'_>,
        expected: Option<&TypeRef>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        let file = self.file;
        match node.kind() {
            "integer_literal" => self.lower_integer_literal(node, expected),
            "float_literal" => self.lower_float_literal(node),
            "boolean_literal" => {
                let ty = primitive(file, node, PrimitiveType::Boolean);
                Ok((
                    self.expr(
                        node,
                        ExpressionKind::Literal {
                            value: LiteralValue::Boolean(text(file, node) == "true"),
                        },
                    ),
                    ty,
                ))
            }
            "string_literal" => self.lower_string_literal(node),
            "identifier" => {
                let name = text(file, node);
                if let Some(binding) = self.resolve(name) {
                    return Ok((
                        self.expr(
                            node,
                            ExpressionKind::Identifier {
                                declaration_id: binding.id,
                            },
                        ),
                        binding.ty,
                    ));
                }
                if name == "None" {
                    if let Some(expected) = expected {
                        if matches!(expected.kind, TypeRefKind::Optional(_)) {
                            return Ok((
                                self.expr(
                                    node,
                                    ExpressionKind::Literal {
                                        value: LiteralValue::Unit,
                                    },
                                ),
                                expected.clone(),
                            ));
                        }
                    }
                    return refuse(
                        file,
                        node,
                        "`None` is only supported where an `Option<T>` is expected",
                    );
                }
                if self.project.type_name_taken(name) {
                    return refuse(file, node, format!("type name `{name}` is not a value"));
                }
                refuse(file, node, format!("unresolved identifier `{name}`"))
            }
            "parenthesized_expression" => {
                let inner = node
                    .named_child(0)
                    .ok_or_else(|| ProjectError::Scan("empty parentheses".to_string()))?;
                self.lower_expr(inner, expected)
            }
            "unary_expression" => self.lower_unary(node, expected),
            "binary_expression" => self.lower_binary(node),
            "call_expression" => self.lower_call(node, expected),
            "field_expression" => self.lower_field_access(node),
            "struct_expression" => self.lower_struct_literal(node),
            "scoped_identifier" => self.lower_scoped(node),
            "assignment_expression" | "compound_assignment_expr" => refuse(
                file,
                node,
                "assignments are only supported as statements",
            ),
            "macro_invocation" => refuse(
                file,
                node,
                "macros are unsupported (any `!` invocation, including `vec!`)",
            ),
            "match_expression" => refuse(file, node, "`match` is unsupported"),
            "closure_expression" => refuse(file, node, "closures are unsupported"),
            "index_expression" => {
                refuse(file, node, "indexing and slicing are unsupported")
            }
            "reference_expression" => refuse(
                file,
                node,
                "references are unsupported (only `&str` parameters map to String)",
            ),
            "type_cast_expression" => {
                refuse(file, node, "casts (`as`) are unsupported")
            }
            "range_expression" => {
                refuse(file, node, "ranges are only supported in `for` loops")
            }
            "if_expression" | "while_expression" | "for_expression" | "loop_expression"
            | "block" => refuse(
                file,
                node,
                "control-flow expressions are only supported as statements (the function tail position excepted)",
            ),
            "return_expression" | "break_expression" | "continue_expression" => refuse(
                file,
                node,
                "control-flow expressions are only supported as statements",
            ),
            "char_literal" => refuse(file, node, "`char` literals are unsupported"),
            "raw_string_literal" => refuse(file, node, "raw string literals are unsupported"),
            "array_expression" => {
                refuse(file, node, "array literals are unsupported (pass `Vec<T>` values in)")
            }
            "tuple_expression" => refuse(file, node, "tuples are unsupported"),
            other => refuse(file, node, format!("expression `{other}` is unsupported")),
        }
    }

    fn lower_integer_literal(
        &mut self,
        node: tree_sitter::Node<'_>,
        expected: Option<&TypeRef>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        let file = self.file;
        let raw_full = text(file, node);
        let (digits_end, radix) = if let Some(rest) = raw_full
            .strip_prefix("0x")
            .or_else(|| raw_full.strip_prefix("0X"))
        {
            (
                2 + rest
                    .find(|c: char| !(c.is_ascii_hexdigit() || c == '_'))
                    .unwrap_or(rest.len()),
                16,
            )
        } else if let Some(rest) = raw_full
            .strip_prefix("0b")
            .or_else(|| raw_full.strip_prefix("0B"))
        {
            (
                2 + rest
                    .find(|c: char| !(c == '0' || c == '1' || c == '_'))
                    .unwrap_or(rest.len()),
                2,
            )
        } else if let Some(rest) = raw_full
            .strip_prefix("0o")
            .or_else(|| raw_full.strip_prefix("0O"))
        {
            (
                2 + rest
                    .find(|c: char| !(c.is_ascii_digit() || c == '_'))
                    .unwrap_or(rest.len()),
                8,
            )
        } else {
            (
                raw_full
                    .find(|c: char| !(c.is_ascii_digit() || c == '_'))
                    .unwrap_or(raw_full.len()),
                10,
            )
        };
        let (digits_raw, suffix) = raw_full.split_at(digits_end);
        if !matches!(
            suffix,
            "" | "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize"
        ) {
            return refuse(
                file,
                node,
                format!("integer suffix `{suffix}` is unsupported"),
            );
        }
        let digits: String = digits_raw
            .strip_prefix("0x")
            .or_else(|| digits_raw.strip_prefix("0X"))
            .or_else(|| digits_raw.strip_prefix("0b"))
            .or_else(|| digits_raw.strip_prefix("0B"))
            .or_else(|| digits_raw.strip_prefix("0o"))
            .or_else(|| digits_raw.strip_prefix("0O"))
            .unwrap_or(digits_raw)
            .replace('_', "");
        if digits.is_empty() {
            return refuse(file, node, "unsupported integer literal");
        }
        let Ok(value) = u64::from_str_radix(&digits, radix) else {
            return refuse(file, node, "integer literal does not fit in 64 bits");
        };
        if value > i64::MAX as u64 {
            return refuse(
                file,
                node,
                "integer literal does not fit in a positive i64 value",
            );
        }
        if expected
            .is_some_and(|ty| matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Float)))
        {
            if radix != 10 {
                return refuse(
                    file,
                    node,
                    "non-decimal integer literals cannot stand for a float; write a float literal",
                );
            }
            let ty = primitive(file, node, PrimitiveType::Float);
            return Ok((
                self.expr(
                    node,
                    ExpressionKind::Literal {
                        value: LiteralValue::Float(format!("{value}.0")),
                    },
                ),
                ty,
            ));
        }
        let ty = primitive(file, node, PrimitiveType::Integer);
        Ok((
            self.expr(
                node,
                ExpressionKind::Literal {
                    value: LiteralValue::Integer(value.to_string()),
                },
            ),
            ty,
        ))
    }

    fn lower_float_literal(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        let file = self.file;
        let mut raw = text(file, node).replace('_', "");
        if raw.ends_with("f32") {
            return refuse(
                file,
                node,
                "`f32` literals are unsupported (the IR float is 64-bit); use an unsuffixed or `f64` literal",
            );
        }
        if let Some(stripped) = raw.strip_suffix("f64") {
            raw = stripped.to_string();
        }
        if raw.parse::<f64>().is_err() {
            return refuse(file, node, "unsupported float literal");
        }
        let raw = if let Some(rest) = raw.strip_prefix('.') {
            format!("0.{rest}")
        } else if raw.ends_with('.') {
            format!("{raw}0")
        } else if !raw.contains('.') && !raw.contains('e') && !raw.contains('E') {
            format!("{raw}.0")
        } else {
            raw
        };
        let ty = primitive(file, node, PrimitiveType::Float);
        Ok((
            self.expr(
                node,
                ExpressionKind::Literal {
                    value: LiteralValue::Float(raw),
                },
            ),
            ty,
        ))
    }

    fn lower_string_literal(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        let file = self.file;
        let mut value = String::new();
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                "string_content" => value.push_str(raw_text(file, child)),
                "escape_sequence" => {
                    let escape = raw_text(file, child);
                    let decoded = match escape {
                        "\\n" => '\n',
                        "\\r" => '\r',
                        "\\t" => '\t',
                        "\\\\" => '\\',
                        "\\\"" => '"',
                        "\\'" => '\'',
                        "\\0" => '\0',
                        _ if escape.starts_with("\\x") => {
                            let hex = &escape[2..];
                            let byte = u8::from_str_radix(hex, 16).map_err(|_| {
                                ProjectError::Unsupported(format!(
                                    "unsupported Rust construct in {}:{}:{}: escape sequence `{escape}` is unsupported",
                                    file.path,
                                    node.start_position().row + 1,
                                    node.start_position().column + 1,
                                ))
                            })?;
                            if byte >= 0x80 {
                                return refuse(
                                    file,
                                    child,
                                    "non-ASCII `\\x` escapes are unsupported; use `\\u{...}`",
                                );
                            }
                            char::from(byte)
                        }
                        _ if escape.starts_with("\\u{") && escape.ends_with('}') => {
                            let hex = &escape[3..escape.len() - 1];
                            let code = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32);
                            match code {
                                Some(character) => character,
                                None => {
                                    return refuse(
                                        file,
                                        child,
                                        format!("escape sequence `{escape}` is unsupported"),
                                    )
                                }
                            }
                        }
                        other => {
                            return refuse(
                                file,
                                child,
                                format!("escape sequence `{other}` is unsupported"),
                            )
                        }
                    };
                    value.push(decoded);
                }
                other => return refuse(file, child, format!("string part `{other}`")),
            }
        }
        let ty = primitive(file, node, PrimitiveType::String);
        Ok((
            self.expr(
                node,
                ExpressionKind::Literal {
                    value: LiteralValue::String(value),
                },
            ),
            ty,
        ))
    }

    fn lower_unary(
        &mut self,
        node: tree_sitter::Node<'_>,
        expected: Option<&TypeRef>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        let file = self.file;
        let operand = node
            .named_child(0)
            .ok_or_else(|| ProjectError::Scan("unary has no operand".to_string()))?;
        let operator = node.child(0).map(|child| child.kind()).unwrap_or("");
        match operator {
            "-" => {
                let (value, ty) = self.lower_expr(operand, expected)?;
                if !is_numeric(&ty) {
                    return refuse(file, node, "negation needs a number");
                }
                Ok((
                    self.expr(
                        node,
                        ExpressionKind::Unary {
                            operator: UnaryOperator::Negate,
                            operand: Box::new(value),
                        },
                    ),
                    ty,
                ))
            }
            "!" => {
                let (value, ty) = self.lower_expr(operand, None)?;
                if !is_boolean(&ty) {
                    return refuse(file, node, "`!` needs a bool");
                }
                Ok((
                    self.expr(
                        node,
                        ExpressionKind::Unary {
                            operator: UnaryOperator::Not,
                            operand: Box::new(value),
                        },
                    ),
                    ty,
                ))
            }
            other => refuse(
                file,
                node,
                format!("unary operator `{other}` is unsupported"),
            ),
        }
    }

    fn lower_binary(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        let file = self.file;
        let left_node = node
            .child_by_field_name("left")
            .ok_or_else(|| ProjectError::Scan("binary has no left".to_string()))?;
        let right_node = node
            .child_by_field_name("right")
            .ok_or_else(|| ProjectError::Scan("binary has no right".to_string()))?;
        let operator_text = node
            .child_by_field_name("operator")
            .map(|operator| text(file, operator))
            .unwrap_or("");
        let (operator, arithmetic, boolean) = match operator_text {
            "+" => (BinaryOperator::Add, true, false),
            "-" => (BinaryOperator::Subtract, true, false),
            "*" => (BinaryOperator::Multiply, true, false),
            "/" => (BinaryOperator::Divide, true, false),
            "%" => (BinaryOperator::Remainder, true, false),
            "==" => (BinaryOperator::Equal, false, false),
            "!=" => (BinaryOperator::NotEqual, false, false),
            "<" => (BinaryOperator::LessThan, false, false),
            "<=" => (BinaryOperator::LessThanOrEqual, false, false),
            ">" => (BinaryOperator::GreaterThan, false, false),
            ">=" => (BinaryOperator::GreaterThanOrEqual, false, false),
            "&&" => (BinaryOperator::And, false, true),
            "||" => (BinaryOperator::Or, false, true),
            other => {
                return refuse(
                    file,
                    node,
                    format!("operator `{other}` is unsupported (no bitwise or shift operators)"),
                )
            }
        };
        let (mut left, mut left_ty) = self.lower_expr(left_node, None)?;
        let (mut right, mut right_ty) = self.lower_expr(right_node, None)?;
        if !same_type(&left_ty, &right_ty) {
            // An untyped numeric literal adopts the other operand's type.
            if self.is_untyped_number(left_node) && is_numeric(&right_ty) {
                (left, left_ty) = self.lower_expr(left_node, Some(&right_ty))?;
            } else if self.is_untyped_number(right_node) && is_numeric(&left_ty) {
                (right, right_ty) = self.lower_expr(right_node, Some(&left_ty))?;
            }
        }
        if !same_type(&left_ty, &right_ty) {
            return refuse(
                file,
                node,
                format!(
                    "operands have different types ({} and {}); Rust requires the same numeric type, so make both the same",
                    type_name(&left_ty),
                    type_name(&right_ty)
                ),
            );
        }
        let result_ty = if boolean {
            if !is_boolean(&left_ty) {
                return refuse(file, node, "`&&`/`||` need bool operands");
            }
            primitive(file, node, PrimitiveType::Boolean)
        } else if arithmetic {
            let is_string = matches!(left_ty.kind, TypeRefKind::Primitive(PrimitiveType::String));
            if !(is_numeric(&left_ty) || (is_string && operator == BinaryOperator::Add)) {
                return refuse(file, node, "arithmetic operand types are unsupported");
            }
            if operator == BinaryOperator::Divide
                && matches!(left_ty.kind, TypeRefKind::Primitive(PrimitiveType::Integer))
            {
                return refuse(
                    file,
                    node,
                    "integer division truncates in Rust but not in the targets; only float division is supported",
                );
            }
            left_ty.clone()
        } else {
            // `==` on a Rust enum needs a `#[derive(PartialEq)]` the subset
            // refuses, so enums are constructed, passed and returned but not
            // compared; struct/Option equality is likewise unsupported.
            let comparable = matches!(
                left_ty.kind,
                TypeRefKind::Primitive(
                    PrimitiveType::Integer
                        | PrimitiveType::Float
                        | PrimitiveType::String
                        | PrimitiveType::Boolean
                )
            );
            if !comparable {
                return refuse(
                    file,
                    node,
                    "only primitives can be compared; enum/struct/option equality and string ordering are unsupported",
                );
            }
            if matches!(
                operator,
                BinaryOperator::LessThan
                    | BinaryOperator::LessThanOrEqual
                    | BinaryOperator::GreaterThan
                    | BinaryOperator::GreaterThanOrEqual
            ) && !is_numeric(&left_ty)
            {
                return refuse(file, node, "ordering comparisons need numeric operands");
            }
            primitive(file, node, PrimitiveType::Boolean)
        };
        Ok((
            self.expr(
                node,
                ExpressionKind::Binary {
                    operator,
                    left: Box::new(left),
                    right: Box::new(right),
                },
            ),
            result_ty,
        ))
    }

    fn lower_arguments(
        &mut self,
        node: tree_sitter::Node<'_>,
        signature: &FunctionSig,
        callee: &str,
    ) -> Result<Vec<Expression>, ProjectError> {
        let file = self.file;
        let list = node
            .child_by_field_name("arguments")
            .ok_or_else(|| ProjectError::Scan("call has no arguments".to_string()))?;
        let mut cursor = list.walk();
        let arguments = list.named_children(&mut cursor).collect::<Vec<_>>();
        if arguments.len() != signature.parameters.len() {
            return refuse(
                file,
                node,
                format!(
                    "`{callee}` takes {} argument(s), got {}",
                    signature.parameters.len(),
                    arguments.len()
                ),
            );
        }
        let mut lowered = Vec::new();
        for (argument, expected) in arguments.into_iter().zip(&signature.parameters) {
            let (expression, ty) = self.lower_expr(argument, Some(expected))?;
            if !same_type(&ty, expected) {
                return refuse(
                    file,
                    argument,
                    format!(
                        "argument to `{callee}` has type {}, expected {}",
                        type_name(&ty),
                        type_name(expected)
                    ),
                );
            }
            lowered.push(expression);
        }
        Ok(lowered)
    }

    fn lower_call(
        &mut self,
        node: tree_sitter::Node<'_>,
        expected: Option<&TypeRef>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        let file = self.file;
        let function = node
            .child_by_field_name("function")
            .ok_or_else(|| ProjectError::Scan("call has no function".to_string()))?;
        match function.kind() {
            "identifier" => {
                let name = text(file, function).to_string();
                if name == "Some" {
                    let Some(expected) = expected else {
                        return refuse(
                            file,
                            node,
                            "`Some(..)` is only supported where an `Option<T>` is expected",
                        );
                    };
                    let TypeRefKind::Optional(inner) = &expected.kind else {
                        return refuse(
                            file,
                            node,
                            "`Some(..)` is only supported where an `Option<T>` is expected",
                        );
                    };
                    let inner = (**inner).clone();
                    let arguments = call_argument_nodes(node)?;
                    let [argument] = arguments.as_slice() else {
                        return refuse(file, node, "`Some` takes exactly one argument");
                    };
                    let (value, ty) = self.lower_expr(*argument, Some(&inner))?;
                    if !same_type(&ty, &inner) {
                        return refuse(
                            file,
                            *argument,
                            format!(
                                "`Some(..)` holds {}, expected {}",
                                type_name(&ty),
                                type_name(&inner)
                            ),
                        );
                    }
                    let callee = self.expr(
                        node,
                        ExpressionKind::Identifier {
                            declaration_id: "__some".to_string(),
                        },
                    );
                    return Ok((
                        self.expr(
                            node,
                            ExpressionKind::New {
                                callee: Box::new(callee),
                                arguments: vec![value],
                            },
                        ),
                        expected.clone(),
                    ));
                }
                if self.resolve(&name).is_some() {
                    return refuse(
                        file,
                        function,
                        format!("`{name}` is a local value, not a callable function"),
                    );
                }
                let Some(signature) = self.project.functions.get(&name).cloned() else {
                    return refuse(file, function, format!("call to unknown function `{name}`"));
                };
                let arguments = self.lower_arguments(node, &signature, &name)?;
                let callee = self.expr(
                    function,
                    ExpressionKind::Identifier {
                        declaration_id: signature.id.clone(),
                    },
                );
                Ok((
                    self.expr(
                        node,
                        ExpressionKind::Call {
                            callee: Box::new(callee),
                            arguments,
                        },
                    ),
                    signature.result,
                ))
            }
            "field_expression" => {
                let receiver = function
                    .child_by_field_name("value")
                    .ok_or_else(|| ProjectError::Scan("method call has no receiver".to_string()))?;
                let method_node = function
                    .child_by_field_name("field")
                    .ok_or_else(|| ProjectError::Scan("method call has no method".to_string()))?;
                let method = text(file, method_node);
                let arguments = call_argument_nodes(node)?;
                match method {
                    "len" => {
                        if !arguments.is_empty() {
                            return refuse(file, node, "`.len()` takes no arguments");
                        }
                        let (value, ty) = self.lower_expr(receiver, None)?;
                        if !matches!(ty.kind, TypeRefKind::Array(_)) {
                            return refuse(
                                file,
                                node,
                                "`.len()` is only supported on `Vec<T>` values (`String::len` counts bytes and differs across targets)",
                            );
                        }
                        let result = primitive(file, node, PrimitiveType::Integer);
                        Ok((
                            self.expr(
                                node,
                                ExpressionKind::Length {
                                    value: Box::new(value),
                                    float: false,
                                },
                            ),
                            result,
                        ))
                    }
                    "to_string" => {
                        if !arguments.is_empty() {
                            return refuse(file, node, "`.to_string()` takes no arguments");
                        }
                        let (value, ty) = self.lower_expr(receiver, None)?;
                        if !matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::String)) {
                            return refuse(file, node, "`.to_string()` is only supported on strings");
                        }
                        Ok((value, ty))
                    }
                    other => refuse(
                        file,
                        function,
                        format!(
                            "method call `.{other}()` is unsupported (impl blocks are unsupported; only `.len()` and `.to_string()`)"
                        ),
                    ),
                }
            }
            "scoped_identifier" => {
                let path = function
                    .child_by_field_name("path")
                    .ok_or_else(|| ProjectError::Scan("scoped call has no path".to_string()))?;
                let name_node = function
                    .child_by_field_name("name")
                    .ok_or_else(|| ProjectError::Scan("scoped call has no name".to_string()))?;
                let (path_text, call_name) = (text(file, path), text(file, name_node));
                let arguments = call_argument_nodes(node)?;
                match (path_text, call_name) {
                    ("String", "new") => {
                        if !arguments.is_empty() {
                            return refuse(file, node, "`String::new()` takes no arguments");
                        }
                        let ty = primitive(file, node, PrimitiveType::String);
                        Ok((
                            self.expr(
                                node,
                                ExpressionKind::Literal {
                                    value: LiteralValue::String(String::new()),
                                },
                            ),
                            ty,
                        ))
                    }
                    ("String", "from") => {
                        let [argument] = arguments.as_slice() else {
                            return refuse(file, node, "`String::from` takes exactly one argument");
                        };
                        let (value, ty) = self.lower_expr(*argument, None)?;
                        if !matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::String)) {
                            return refuse(
                                file,
                                *argument,
                                "`String::from` is only supported on strings",
                            );
                        }
                        Ok((value, ty))
                    }
                    ("Vec", "new") => {
                        if !arguments.is_empty() {
                            return refuse(file, node, "`Vec::new()` takes no arguments");
                        }
                        let Some(expected) = expected else {
                            return refuse(
                                file,
                                node,
                                "`Vec::new()` needs an expected `Vec<T>` type (annotate the binding or return it)",
                            );
                        };
                        if !matches!(expected.kind, TypeRefKind::Array(_)) {
                            return refuse(
                                file,
                                node,
                                "`Vec::new()` is only supported for `Vec<T>`",
                            );
                        }
                        Ok((
                            self.expr(
                                node,
                                ExpressionKind::Array {
                                    elements: Vec::new(),
                                },
                            ),
                            expected.clone(),
                        ))
                    }
                    _ => refuse(
                        file,
                        function,
                        format!("call `{path_text}::{call_name}` is unsupported"),
                    ),
                }
            }
            other => refuse(
                file,
                function,
                format!("call target `{other}` is unsupported"),
            ),
        }
    }

    fn lower_field_access(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        let file = self.file;
        let target_node = node
            .child_by_field_name("value")
            .ok_or_else(|| ProjectError::Scan("field access has no target".to_string()))?;
        let field_node = node
            .child_by_field_name("field")
            .ok_or_else(|| ProjectError::Scan("field access has no field".to_string()))?;
        let (target, owner) = self.lower_expr(target_node, None)?;
        let TypeRefKind::Named(class_id) = &owner.kind else {
            return refuse(
                file,
                node,
                "field access needs a struct value (`.len()` on a `Vec` is a call)",
            );
        };
        let info = self
            .project
            .struct_by_id(class_id)
            .ok_or_else(|| ProjectError::Scan("field access on an unknown struct".to_string()))?;
        let name = text(file, field_node);
        let Some(ty) = info.field_type(name).cloned() else {
            return refuse(file, node, format!("unknown field `{name}`"));
        };
        Ok((
            self.expr(
                node,
                ExpressionKind::Member {
                    target: Box::new(target),
                    member: name.to_string(),
                },
            ),
            ty,
        ))
    }

    fn lower_scoped(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        let file = self.file;
        let path = node
            .child_by_field_name("path")
            .ok_or_else(|| ProjectError::Scan("scoped identifier has no path".to_string()))?;
        let name_node = node
            .child_by_field_name("name")
            .ok_or_else(|| ProjectError::Scan("scoped identifier has no name".to_string()))?;
        if path.kind() != "identifier" {
            return refuse(
                file,
                node,
                "qualified paths are unsupported; only `EnumName::Variant` unit variants",
            );
        }
        let enum_name = text(file, path);
        let variant = text(file, name_node);
        let Some(info) = self.project.enums.get(enum_name) else {
            return refuse(
                file,
                node,
                format!("`{enum_name}::{variant}` is unsupported (only unit enum variants of project enums)"),
            );
        };
        if !info
            .variants
            .iter()
            .any(|(existing, _)| existing == variant)
        {
            return refuse(
                file,
                node,
                format!("enum `{enum_name}` has no variant `{variant}`"),
            );
        }
        let ty = TypeRef {
            span: span_of(file, node),
            kind: TypeRefKind::Named(info.id.clone()),
        };
        let target = self.expr(
            path,
            ExpressionKind::Identifier {
                declaration_id: info.id.clone(),
            },
        );
        Ok((
            self.expr(
                node,
                ExpressionKind::Member {
                    target: Box::new(target),
                    member: variant.to_string(),
                },
            ),
            ty,
        ))
    }

    fn lower_struct_literal(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        let file = self.file;
        let name_node = node
            .child_by_field_name("name")
            .ok_or_else(|| ProjectError::Scan("struct literal has no name".to_string()))?;
        if name_node.kind() != "type_identifier" {
            return refuse(file, node, "qualified struct literals are unsupported");
        }
        let name = text(file, name_node);
        let Some(info) = self.project.structs.get(name).cloned() else {
            return refuse(file, node, format!("`{name}` is not a project struct"));
        };
        let body = node
            .child_by_field_name("body")
            .ok_or_else(|| ProjectError::Scan("struct literal has no body".to_string()))?;
        let mut given: BTreeMap<String, tree_sitter::Node<'_>> = BTreeMap::new();
        let mut cursor = body.walk();
        for initializer in body.named_children(&mut cursor) {
            if initializer.kind() != "field_initializer" {
                return refuse(
                    file,
                    initializer,
                    "struct update syntax (`..base`) is unsupported; set every field",
                );
            }
            let field_node = initializer
                .child_by_field_name("field")
                .ok_or_else(|| ProjectError::Scan("field initializer has no field".to_string()))?;
            let value = initializer
                .child_by_field_name("value")
                .ok_or_else(|| ProjectError::Scan("field initializer has no value".to_string()))?;
            let field_name = text(file, field_node).to_string();
            if given.insert(field_name.clone(), value).is_some() {
                return refuse(file, initializer, format!("field `{field_name}` set twice"));
            }
        }
        for key in given.keys() {
            if info.field_type(key).is_none() {
                return refuse(file, node, format!("unknown field `{key}`"));
            }
        }
        for (field, _, _) in &info.fields {
            if !given.contains_key(field) {
                return refuse(
                    file,
                    node,
                    format!("struct literal is missing field `{field}` (struct update syntax is unsupported)"),
                );
            }
        }
        let mut arguments = Vec::new();
        for (field, field_ty, _) in &info.fields {
            let value = given[field];
            let (expression, ty) = self.lower_expr(value, Some(field_ty))?;
            if !same_type(&ty, field_ty) {
                return refuse(
                    file,
                    value,
                    format!(
                        "field `{field}` expects {}, got {}",
                        type_name(field_ty),
                        type_name(&ty)
                    ),
                );
            }
            arguments.push(expression);
        }
        let callee = self.expr(
            name_node,
            ExpressionKind::Identifier {
                declaration_id: info.id.clone(),
            },
        );
        let ty = TypeRef {
            span: span_of(file, node),
            kind: TypeRefKind::Named(info.id),
        };
        Ok((
            self.expr(
                node,
                ExpressionKind::New {
                    callee: Box::new(callee),
                    arguments,
                },
            ),
            ty,
        ))
    }

    fn lower_condition(&mut self, node: tree_sitter::Node<'_>) -> Result<Expression, ProjectError> {
        let (expression, ty) = self.lower_expr(node, None)?;
        if !is_boolean(&ty) {
            return refuse(self.file, node, "condition must be a bool");
        }
        Ok(expression)
    }

    fn block(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        self.scopes.push(BTreeMap::new());
        let result = self.block_in_scope(node, false);
        self.scopes.pop();
        result
    }

    fn block_in_scope(
        &mut self,
        node: tree_sitter::Node<'_>,
        function_tail: bool,
    ) -> Result<Statement, ProjectError> {
        let mut statements = Vec::new();
        let mut cursor = node.walk();
        let children = node.named_children(&mut cursor).collect::<Vec<_>>();
        let last_index = children.len().saturating_sub(1);
        for (index, child) in children.iter().enumerate() {
            if is_comment(*child) {
                continue;
            }
            let is_tail = function_tail && index == last_index;
            if is_tail
                && !matches!(
                    child.kind(),
                    "let_declaration" | "expression_statement" | "comment"
                )
            {
                statements.extend(self.lower_tail(*child)?);
            } else {
                statements.extend(self.lower_statement(*child)?);
            }
        }
        Ok(self.stmt(node, StatementKind::Block { statements }))
    }

    /// A trailing expression in a function body: control flow stays a
    /// statement; any other expression becomes the return value (or a plain
    /// expression statement in a unit function).
    fn lower_tail(&mut self, node: tree_sitter::Node<'_>) -> Result<Vec<Statement>, ProjectError> {
        let file = self.file;
        match node.kind() {
            "if_expression" | "while_expression" | "for_expression" => self.lower_statement(node),
            _ => {
                let expected = self.result.clone();
                let is_unit = matches!(expected.kind, TypeRefKind::Primitive(PrimitiveType::Unit));
                let (expression, ty) = self.lower_expr(node, Some(&expected))?;
                if is_unit {
                    if !matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Unit)) {
                        return refuse(
                            file,
                            node,
                            "the trailing expression has a value but the function returns `()`; add `return` or `;`",
                        );
                    }
                    Ok(vec![
                        self.stmt(node, StatementKind::Expression { expression })
                    ])
                } else {
                    if !same_type(&ty, &expected) {
                        return refuse(
                            file,
                            node,
                            format!(
                                "the function returns {} but the trailing expression has type {}",
                                type_name(&expected),
                                type_name(&ty)
                            ),
                        );
                    }
                    Ok(vec![self.stmt(
                        node,
                        StatementKind::Return {
                            value: Some(expression),
                        },
                    )])
                }
            }
        }
    }

    fn make_let(
        &mut self,
        node: tree_sitter::Node<'_>,
        name_node: tree_sitter::Node<'_>,
        name: &str,
        ty: TypeRef,
        mutable: bool,
        initializer: Option<Expression>,
    ) -> Statement {
        let (id, emitted) = self.declare(name, &ty, mutable);
        self.stmt(
            node,
            StatementKind::Let {
                binding: LocalBinding {
                    id,
                    name: emitted,
                    span: span_of(self.file, name_node),
                    ty: Some(ty),
                    mutable,
                },
                initializer,
            },
        )
    }

    fn lower_statement(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<Vec<Statement>, ProjectError> {
        let file = self.file;
        match node.kind() {
            "let_declaration" => {
                let (name, name_node, mutable) = pattern_binding(file, node)?;
                let declared = match node.child_by_field_name("type") {
                    Some(ty_node) => {
                        let ty =
                            lower_type(self.files, file, ty_node, self.project, TypeCtx::Other, 0)?;
                        if matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Unit)) {
                            return refuse(file, ty_node, "a binding cannot have type `()`");
                        }
                        Some(ty)
                    }
                    None => None,
                };
                let Some(value) = node.child_by_field_name("value") else {
                    return refuse(
                        file,
                        node,
                        "uninitialized `let` bindings are unsupported; give an initializer",
                    );
                };
                let (initializer, ty) = self.lower_expr(value, declared.as_ref())?;
                if let Some(declared) = &declared {
                    if !same_type(&ty, declared) {
                        return refuse(
                            file,
                            value,
                            format!(
                                "initializer has type {}, expected {}",
                                type_name(&ty),
                                type_name(declared)
                            ),
                        );
                    }
                }
                if matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Unit)) {
                    return refuse(file, value, "the initializer has no value");
                }
                Ok(vec![self.make_let(
                    node,
                    name_node,
                    &name,
                    declared.unwrap_or(ty),
                    mutable,
                    Some(initializer),
                )])
            }
            "expression_statement" => {
                let inner = node
                    .named_child(0)
                    .ok_or_else(|| ProjectError::Scan("empty expression statement".to_string()))?;
                self.lower_statement(inner)
            }
            "assignment_expression" => Ok(vec![self.lower_assignment(node)?]),
            "compound_assignment_expr" => Ok(vec![self.lower_compound_assignment(node)?]),
            "if_expression" => self.lower_if(node),
            "while_expression" => Ok(vec![self.lower_while(node)?]),
            "for_expression" => self.lower_for(node),
            "return_expression" => Ok(vec![self.lower_return(node)?]),
            "break_expression" => {
                if node.named_child_count() > 0 {
                    return refuse(file, node, "labeled or valued `break` is unsupported");
                }
                Ok(vec![self.stmt(node, StatementKind::Break)])
            }
            "continue_expression" => {
                if node.named_child_count() > 0 {
                    return refuse(file, node, "labeled `continue` is unsupported");
                }
                Ok(vec![self.stmt(node, StatementKind::Continue)])
            }
            "call_expression" => {
                let (expression, _) = self.lower_expr(node, None)?;
                Ok(vec![
                    self.stmt(node, StatementKind::Expression { expression })
                ])
            }
            "block" => Ok(vec![self.block(node)?]),
            "comment" => Ok(Vec::new()),
            "macro_invocation" => refuse(file, node, "macros are unsupported (any `!` invocation)"),
            "function_item" => refuse(file, node, "nested functions are unsupported"),
            other => refuse(file, node, format!("statement `{other}` is unsupported")),
        }
    }

    /// The root identifier binding a field-assignment target mutates.
    fn assignment_root(&self, target: tree_sitter::Node<'_>) -> Result<Binding, ProjectError> {
        let file = self.file;
        let mut root = target;
        loop {
            match root.kind() {
                "identifier" => {
                    let name = text(file, root);
                    return self.resolve(name).ok_or_else(|| {
                        ProjectError::Unsupported(format!(
                            "unsupported Rust construct in {}:{}:{}: cannot assign to `{name}` because it is not a local binding",
                            file.path,
                            root.start_position().row + 1,
                            root.start_position().column + 1,
                        ))
                    });
                }
                "field_expression" => {
                    root = root.child_by_field_name("value").ok_or_else(|| {
                        ProjectError::Scan("field target has no value".to_string())
                    })?;
                }
                other => {
                    return refuse(
                        file,
                        target,
                        format!("assignment target `{other}` is unsupported"),
                    )
                }
            }
        }
    }

    fn check_assignable(
        &self,
        node: tree_sitter::Node<'_>,
        target: tree_sitter::Node<'_>,
    ) -> Result<(), ProjectError> {
        let binding = self.assignment_root(target)?;
        if !binding.assignable {
            let name = match target.kind() {
                "identifier" => text(self.file, target).to_string(),
                _ => "the field's binding".to_string(),
            };
            return refuse(
                self.file,
                node,
                format!(
                    "cannot assign to immutable `{name}`; Rust requires `let mut` (or a `mut` parameter)"
                ),
            );
        }
        Ok(())
    }

    fn lower_assignment(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        let file = self.file;
        let target = node
            .child_by_field_name("left")
            .ok_or_else(|| ProjectError::Scan("assignment has no left".to_string()))?;
        let value_node = node
            .child_by_field_name("right")
            .ok_or_else(|| ProjectError::Scan("assignment has no right".to_string()))?;
        if !matches!(target.kind(), "identifier" | "field_expression") {
            return refuse(
                file,
                target,
                "unsupported assignment target (locals and struct fields only)",
            );
        }
        self.check_assignable(node, target)?;
        let (target_expr, ty) = self.lower_expr(target, None)?;
        let (value, value_ty) = self.lower_expr(value_node, Some(&ty))?;
        if !same_type(&value_ty, &ty) {
            return refuse(
                file,
                value_node,
                format!("assigns {} to a {}", type_name(&value_ty), type_name(&ty)),
            );
        }
        Ok(self.stmt(
            node,
            StatementKind::Assignment {
                target: target_expr,
                value,
            },
        ))
    }

    fn lower_compound_assignment(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<Statement, ProjectError> {
        let file = self.file;
        let target = node
            .child_by_field_name("left")
            .ok_or_else(|| ProjectError::Scan("compound assignment has no left".to_string()))?;
        let value_node = node
            .child_by_field_name("right")
            .ok_or_else(|| ProjectError::Scan("compound assignment has no right".to_string()))?;
        let operator_text = node
            .child_by_field_name("operator")
            .map(|operator| text(file, operator))
            .unwrap_or("");
        let operator = match operator_text {
            "+=" => BinaryOperator::Add,
            "-=" => BinaryOperator::Subtract,
            "*=" => BinaryOperator::Multiply,
            "/=" => BinaryOperator::Divide,
            "%=" => BinaryOperator::Remainder,
            other => {
                return refuse(
                    file,
                    node,
                    format!("compound assignment operator `{other}` is unsupported"),
                )
            }
        };
        if !matches!(target.kind(), "identifier" | "field_expression") {
            return refuse(
                file,
                target,
                "unsupported assignment target (locals and struct fields only)",
            );
        }
        self.check_assignable(node, target)?;
        let (target_expr, ty) = self.lower_expr(target, None)?;
        let (value, value_ty) = self.lower_expr(value_node, Some(&ty))?;
        if !same_type(&value_ty, &ty) {
            return refuse(
                file,
                value_node,
                format!("assigns {} to a {}", type_name(&value_ty), type_name(&ty)),
            );
        }
        let is_string = matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::String));
        if !(is_numeric(&ty) || (is_string && operator == BinaryOperator::Add)) {
            return refuse(
                file,
                node,
                "compound assignment operand type is unsupported",
            );
        }
        if operator == BinaryOperator::Divide
            && matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Integer))
        {
            return refuse(
                file,
                node,
                "integer division truncates in Rust but not in the targets; only float division is supported",
            );
        }
        let (reread, _) = self.lower_expr(target, None)?;
        let combined = self.expr(
            node,
            ExpressionKind::Binary {
                operator,
                left: Box::new(reread),
                right: Box::new(value),
            },
        );
        Ok(self.stmt(
            node,
            StatementKind::Assignment {
                target: target_expr,
                value: combined,
            },
        ))
    }

    fn lower_if(&mut self, node: tree_sitter::Node<'_>) -> Result<Vec<Statement>, ProjectError> {
        let file = self.file;
        let condition_node = node
            .child_by_field_name("condition")
            .ok_or_else(|| ProjectError::Scan("`if` has no condition".to_string()))?;
        let condition = self.lower_condition(condition_node)?;
        let then_node = node
            .child_by_field_name("consequence")
            .ok_or_else(|| ProjectError::Scan("`if` has no body".to_string()))?;
        let then_branch = Box::new(self.block(then_node)?);
        let else_branch = match node.child_by_field_name("alternative") {
            None => None,
            Some(alternative) => {
                let inner = alternative
                    .named_child(0)
                    .ok_or_else(|| ProjectError::Scan("`else` has no body".to_string()))?;
                if inner.kind() == "if_expression" {
                    let mut nested = self.lower_if(inner)?;
                    Some(Box::new(nested.remove(0)))
                } else {
                    let _ = file;
                    Some(Box::new(self.block(inner)?))
                }
            }
        };
        Ok(vec![self.stmt(
            node,
            StatementKind::If {
                condition,
                then_branch,
                else_branch,
            },
        )])
    }

    fn lower_while(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        let condition_node = node
            .child_by_field_name("condition")
            .ok_or_else(|| ProjectError::Scan("`while` has no condition".to_string()))?;
        let condition = self.lower_condition(condition_node)?;
        let body_node = node
            .child_by_field_name("body")
            .ok_or_else(|| ProjectError::Scan("`while` has no body".to_string()))?;
        let body = Box::new(self.block(body_node)?);
        Ok(self.stmt(node, StatementKind::While { condition, body }))
    }

    fn lower_for(&mut self, node: tree_sitter::Node<'_>) -> Result<Vec<Statement>, ProjectError> {
        let file = self.file;
        let (name, name_node, mutable) = pattern_binding(file, node)?;
        let iterable_node = node
            .child_by_field_name("value")
            .ok_or_else(|| ProjectError::Scan("`for` has no iterable".to_string()))?;
        let body_node = node
            .child_by_field_name("body")
            .ok_or_else(|| ProjectError::Scan("`for` has no body".to_string()))?;
        if iterable_node.kind() == "range_expression" {
            return self.lower_for_range(node, &name, name_node, iterable_node, body_node);
        }
        let (iterable, ty) = self.lower_expr(iterable_node, None)?;
        let TypeRefKind::Array(element) = &ty.kind else {
            return refuse(
                file,
                iterable_node,
                "`for` is only supported over ranges and `Vec<T>` values",
            );
        };
        let element = (**element).clone();
        self.scopes.push(BTreeMap::new());
        let (id, emitted) = self.declare(&name, &element, mutable);
        let body = self.block(body_node);
        self.scopes.pop();
        let body = Box::new(body?);
        Ok(vec![self.stmt(
            node,
            StatementKind::ForEach {
                binding: LocalBinding {
                    id,
                    name: emitted,
                    span: span_of(file, name_node),
                    ty: Some(element),
                    mutable,
                },
                iterable,
                body,
            },
        )])
    }

    fn lower_for_range(
        &mut self,
        node: tree_sitter::Node<'_>,
        name: &str,
        name_node: tree_sitter::Node<'_>,
        range: tree_sitter::Node<'_>,
        body_node: tree_sitter::Node<'_>,
    ) -> Result<Vec<Statement>, ProjectError> {
        let file = self.file;
        let mut cursor = range.walk();
        let bounds = range.named_children(&mut cursor).collect::<Vec<_>>();
        let [start_node, end_node] = bounds.as_slice() else {
            return refuse(file, range, "open-ended ranges are unsupported");
        };
        let inclusive = {
            let mut children = range.walk();
            let mut found = false;
            for child in range.children(&mut children) {
                if child.kind() == "..=" {
                    found = true;
                    break;
                }
            }
            found
        };
        let integer = primitive(file, range, PrimitiveType::Integer);
        let (start, start_ty) = self.lower_expr(*start_node, Some(&integer))?;
        if !same_type(&start_ty, &integer) {
            return refuse(file, *start_node, "range start must be an integer");
        }
        let (end, end_ty) = self.lower_expr(*end_node, Some(&integer))?;
        if !same_type(&end_ty, &integer) {
            return refuse(file, *end_node, "range end must be an integer");
        }
        // The counter is declared in its own scope and the loop rewritten as
        // `let mut i = start; while i < end { body; i = i + 1; }`, so a
        // `continue` (which would skip the increment) is refused below.
        self.scopes.push(BTreeMap::new());
        let (counter_id, emitted) = self.declare(name, &integer, true);
        let body = self.block(body_node);
        let body = match body {
            Ok(body) => body,
            Err(error) => {
                self.scopes.pop();
                return Err(error);
            }
        };
        self.scopes.pop();
        if universal_core::statement_contains_loop_continue(&body) {
            return refuse(
                file,
                node,
                "`continue` in a range `for` would skip the counter increment in the targets",
            );
        }
        let read = |lowering: &Self| Expression {
            id: lowering.fresh("counter"),
            span: span_of(file, node),
            kind: ExpressionKind::Identifier {
                declaration_id: counter_id.clone(),
            },
        };
        let condition = self.expr(
            range,
            ExpressionKind::Binary {
                operator: if inclusive {
                    BinaryOperator::LessThanOrEqual
                } else {
                    BinaryOperator::LessThan
                },
                left: Box::new(read(self)),
                right: Box::new(end),
            },
        );
        let increment = self.expr(
            node,
            ExpressionKind::Binary {
                operator: BinaryOperator::Add,
                left: Box::new(read(self)),
                right: Box::new(Expression {
                    id: self.fresh("one"),
                    span: span_of(file, node),
                    kind: ExpressionKind::Literal {
                        value: LiteralValue::Integer("1".to_string()),
                    },
                }),
            },
        );
        let mut body_statements = match body.kind {
            StatementKind::Block { statements } => statements,
            _ => unreachable!("a block lowers to a block statement"),
        };
        body_statements.push(self.stmt(
            node,
            StatementKind::Assignment {
                target: Expression {
                    id: self.fresh("counter-target"),
                    span: span_of(file, node),
                    kind: ExpressionKind::Identifier {
                        declaration_id: counter_id.clone(),
                    },
                },
                value: increment,
            },
        ));
        let loop_body = self.stmt(
            node,
            StatementKind::Block {
                statements: body_statements,
            },
        );
        let while_stmt = self.stmt(
            node,
            StatementKind::While {
                condition,
                body: Box::new(loop_body),
            },
        );
        let initializer = self.stmt(
            node,
            StatementKind::Let {
                binding: LocalBinding {
                    id: counter_id,
                    name: emitted,
                    span: span_of(file, name_node),
                    ty: Some(integer),
                    // Synthetic counter the loop itself reassigns.
                    mutable: true,
                },
                initializer: Some(start),
            },
        );
        Ok(vec![self.stmt(
            node,
            StatementKind::Block {
                statements: vec![initializer, while_stmt],
            },
        )])
    }

    fn lower_return(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        let file = self.file;
        let value = match node.named_child(0) {
            None => {
                if !matches!(
                    self.result.kind,
                    TypeRefKind::Primitive(PrimitiveType::Unit)
                ) {
                    return refuse(
                        file,
                        node,
                        format!(
                            "returns no value but the function returns {}",
                            type_name(&self.result)
                        ),
                    );
                }
                None
            }
            Some(value_node) => {
                let expected = self.result.clone();
                let (expression, ty) = self.lower_expr(value_node, Some(&expected))?;
                if !same_type(&ty, &expected) {
                    return refuse(
                        file,
                        value_node,
                        format!(
                            "returns {} but the function returns {} (wrap plain values in `Some(..)` for an `Option` return)",
                            type_name(&ty),
                            type_name(&expected)
                        ),
                    );
                }
                Some(expression)
            }
        };
        Ok(self.stmt(node, StatementKind::Return { value }))
    }
}

fn lower_function(
    files: &[RustFile],
    file: &RustFile,
    node: tree_sitter::Node<'_>,
    project: &Project,
    reserved: &BTreeSet<String>,
    id: &str,
) -> Result<FunctionDeclaration, ProjectError> {
    let list = node
        .child_by_field_name("parameters")
        .ok_or_else(|| ProjectError::Scan("function has no parameters".to_string()))?;
    let result = function_result(files, file, node, project)?;
    let mut lowering = Lowering {
        files,
        file,
        project,
        function_id: id.to_string(),
        result: result.clone(),
        scopes: vec![BTreeMap::new()],
        next_local: 0,
        ids: std::cell::Cell::new(0),
        reserved,
        used_names: BTreeSet::new(),
    };
    let mut parameters = Vec::new();
    for (name, name_node, mutable, ty) in parameter_entries(files, file, list, project)? {
        let parameter_id = format!("{id}::param::{name}");
        lowering.used_names.insert(name.clone());
        lowering.scopes.last_mut().expect("function scope").insert(
            name.clone(),
            Binding {
                id: parameter_id.clone(),
                ty: ty.clone(),
                assignable: mutable,
            },
        );
        parameters.push(Parameter {
            id: parameter_id,
            name,
            span: span_of(file, name_node),
            ty,
        });
    }
    let body_node = node
        .child_by_field_name("body")
        .ok_or_else(|| ProjectError::Scan("function has no body".to_string()))?;
    let body = lowering.block_in_scope(body_node, true)?;
    Ok(FunctionDeclaration {
        async_: false,
        type_parameters: Vec::new(),
        parameters,
        return_type: result,
        body: Some(body),
    })
}

fn lower_struct(
    file: &RustFile,
    item: tree_sitter::Node<'_>,
    project: &Project,
    name: &str,
) -> Result<Declaration, ProjectError> {
    let info = &project.structs[name];
    let class_id = info.id.clone();
    let mut members = Vec::new();
    for (field, ty, span) in &info.fields {
        members.push(ClassMember {
            id: format!("{class_id}::field::{field}"),
            name: field.clone(),
            span: span.clone(),
            // One generated module tree, so fields stay visible (as in the Go
            // frontend); Rust field privacy is not modeled in the IR.
            visibility: Visibility::Public,
            kind: ClassMemberKind::Field {
                ty: ty.clone(),
                optional: false,
            },
        });
    }
    let this_type = TypeRef {
        span: span_of(file, item),
        kind: TypeRefKind::Named(class_id.clone()),
    };
    let constructor_id = format!("{class_id}::member::constructor");
    let mut parameters = info
        .fields
        .iter()
        .map(|(field, ty, span)| Parameter {
            id: format!("{constructor_id}::param::{field}"),
            name: field.clone(),
            span: span.clone(),
            ty: ty.clone(),
        })
        .collect::<Vec<_>>();
    parameters.push(Parameter {
        id: format!("{constructor_id}::this"),
        name: "this".to_string(),
        span: span_of(file, item),
        ty: this_type,
    });
    members.push(ClassMember {
        id: constructor_id.clone(),
        name: "constructor".to_string(),
        span: span_of(file, item),
        visibility: Visibility::Public,
        kind: ClassMemberKind::Constructor(FunctionDeclaration {
            async_: false,
            type_parameters: Vec::new(),
            parameters,
            return_type: primitive(file, item, PrimitiveType::Unit),
            body: Some(Statement {
                id: format!("{constructor_id}::body"),
                span: span_of(file, item),
                kind: StatementKind::Block {
                    statements: Vec::new(),
                },
            }),
        }),
    });
    Ok(Declaration {
        id: class_id,
        name: name.to_string(),
        span: span_of(file, item),
        kind: DeclarationKind::Class(Box::new(ClassDeclaration {
            abstract_: false,
            type_parameters: Vec::new(),
            extends: Vec::new(),
            implements: Vec::new(),
            members,
        })),
    })
}

fn lower_enum(
    file: &RustFile,
    item: tree_sitter::Node<'_>,
    project: &Project,
    name: &str,
) -> Result<Declaration, ProjectError> {
    let info = &project.enums[name];
    let variants = info
        .variants
        .iter()
        .map(|(variant, span)| EnumVariant {
            id: format!("{}::variant::{variant}", info.id),
            name: variant.clone(),
            span: span.clone(),
            fields: Vec::new(),
        })
        .collect();
    Ok(Declaration {
        id: info.id.clone(),
        name: name.to_string(),
        span: span_of(file, item),
        kind: DeclarationKind::Type(TypeDeclaration {
            definition: TypeDefinition::Enum { variants },
        }),
    })
}

fn lower_alias(
    files: &[RustFile],
    file: &RustFile,
    item: tree_sitter::Node<'_>,
    project: &Project,
    name: &str,
) -> Result<Declaration, ProjectError> {
    let target_node = item
        .child_by_field_name("type")
        .ok_or_else(|| ProjectError::Scan("type alias has no target".to_string()))?;
    let target = lower_type(files, file, target_node, project, TypeCtx::Other, 0)?;
    Ok(Declaration {
        id: declaration_id(&module_id(&file.path), "type", name),
        name: name.to_string(),
        span: span_of(file, item),
        kind: DeclarationKind::Type(TypeDeclaration {
            definition: TypeDefinition::Alias { target },
        }),
    })
}

fn lower_file(
    files: &[RustFile],
    file: &RustFile,
    project: &Project,
    reserved: &BTreeSet<String>,
) -> Result<Option<SemanticModule>, ProjectError> {
    let module = module_id(&file.path);
    let root = file.tree.root_node();
    let mut declarations = Vec::new();
    let mut cursor = root.walk();
    for item in root.named_children(&mut cursor) {
        match item.kind() {
            "struct_item" => {
                let name =
                    text(file, item.child_by_field_name("name").expect("struct name")).to_string();
                declarations.push(lower_struct(file, item, project, &name)?);
            }
            "enum_item" => {
                let name =
                    text(file, item.child_by_field_name("name").expect("enum name")).to_string();
                declarations.push(lower_enum(file, item, project, &name)?);
            }
            "type_item" => {
                let name =
                    text(file, item.child_by_field_name("name").expect("type name")).to_string();
                declarations.push(lower_alias(files, file, item, project, &name)?);
            }
            "function_item" => {
                let name = text(
                    file,
                    item.child_by_field_name("name").expect("function name"),
                )
                .to_string();
                let id = declaration_id(&module, "function", &name);
                let function = lower_function(files, file, item, project, reserved, &id)?;
                declarations.push(Declaration {
                    id,
                    name,
                    span: span_of(file, item),
                    kind: DeclarationKind::Function(Box::new(function)),
                });
            }
            _ => {}
        }
    }
    if declarations.is_empty() {
        return Ok(None);
    }
    let span = SourceSpan {
        source_id: file.path.clone(),
        start_byte: declarations
            .iter()
            .map(|declaration| declaration.span.start_byte)
            .min()
            .unwrap_or(0),
        end_byte: declarations
            .iter()
            .map(|declaration| declaration.span.end_byte)
            .max()
            .unwrap_or(0),
    };
    declarations.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(Some(SemanticModule {
        id: module,
        name: file.path.clone(),
        span,
        declarations,
    }))
}

fn parse_sources(sources: &[(String, Vec<u8>)]) -> Result<Vec<RustFile>, ProjectError> {
    if sources.len() > MAX_FILES {
        return Err(ProjectError::Scan(format!(
            "Rust input exceeds the {MAX_FILES} file limit"
        )));
    }
    let mut files = Vec::new();
    for (path, source) in sources {
        if !path.ends_with(".rs") {
            continue;
        }
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_rust::LANGUAGE.into())
            .map_err(|error| ProjectError::Scan(error.to_string()))?;
        // Re-parse incrementally from this file's previous tree when cached.
        let tree = crate::parse_with_cached_tree(&mut parser, "rust", path, source)
            .ok_or_else(|| ProjectError::Scan("Tree-sitter produced no syntax tree".to_string()))?;
        if crate::syntax_depth_exceeded(tree.root_node()) {
            return Err(ProjectError::Unsupported(format!(
                "Rust nesting deeper than {} levels is unsupported: {path}",
                crate::MAX_SYNTAX_DEPTH
            )));
        }
        if tree.root_node().has_error() {
            return Err(ProjectError::Scan(format!(
                "Rust syntax errors block semantic extraction: {path}"
            )));
        }
        files.push(RustFile {
            path: path.clone(),
            source: source.clone(),
            tree,
        });
    }
    Ok(files)
}

pub fn extract_rust_semantic_ir(sources: &[(String, Vec<u8>)]) -> Result<SemanticIr, ProjectError> {
    let files = parse_sources(sources)?;
    if files.is_empty() {
        return Err(ProjectError::Scan(
            "no Rust source files were provided".to_string(),
        ));
    }
    let mut project = collect_project(&files)?;
    // Synthetic constructor for `Some(x)`: declared below in the first module
    // so IR validation sees a real declaration ID; backends recognize it.
    let synthetic_span = SourceSpan {
        source_id: files[0].path.clone(),
        start_byte: 0,
        end_byte: 0,
    };
    let synthetic_ty = TypeRef {
        kind: TypeRefKind::Primitive(PrimitiveType::Unit),
        span: synthetic_span.clone(),
    };
    project.functions.insert(
        "__some".to_string(),
        FunctionSig {
            id: "__some".to_string(),
            parameters: vec![synthetic_ty.clone()],
            result: synthetic_ty,
        },
    );
    let reserved = reserved_names(&project);
    let mut modules = Vec::new();
    for file in &files {
        if let Some(module) = lower_file(&files, file, &project, &reserved)? {
            modules.push(module);
        }
    }
    // Declare the synthetic __some constructor in the first module so the
    // callee identifier resolves during IR validation.
    if let Some(first) = modules.first_mut() {
        first.declarations.push(Declaration {
            id: "__some".to_string(),
            name: "__some".to_string(),
            span: SourceSpan {
                source_id: first.name.clone(),
                start_byte: 0,
                end_byte: 0,
            },
            kind: DeclarationKind::Function(Box::new(FunctionDeclaration {
                async_: false,
                type_parameters: Vec::new(),
                parameters: vec![Parameter {
                    id: "__some::param::value".to_string(),
                    name: "value".to_string(),
                    span: SourceSpan {
                        source_id: first.name.clone(),
                        start_byte: 0,
                        end_byte: 0,
                    },
                    ty: TypeRef {
                        kind: TypeRefKind::Primitive(PrimitiveType::Unit),
                        span: SourceSpan {
                            source_id: first.name.clone(),
                            start_byte: 0,
                            end_byte: 0,
                        },
                    },
                }],
                return_type: TypeRef {
                    kind: TypeRefKind::Primitive(PrimitiveType::Unit),
                    span: SourceSpan {
                        source_id: first.name.clone(),
                        start_byte: 0,
                        end_byte: 0,
                    },
                },
                body: None,
            })),
        });
    }
    let ir = SemanticIr {
        metadata: SemanticIrMetadata {
            schema_version: SEMANTIC_IR_SCHEMA_VERSION,
            ir_version: SEMANTIC_IR_VERSION.to_string(),
            source_language: "rust".to_string(),
            required_features: vec![
                "modules".to_string(),
                "declarations".to_string(),
                "types".to_string(),
                "expressions".to_string(),
                "statements".to_string(),
                "source-spans".to_string(),
            ],
        },
        modules,
    };
    let validation = ir.validate();
    if !validation.is_valid() {
        let messages = validation
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.message.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        return Err(ProjectError::Scan(format!(
            "Rust frontend produced invalid semantic IR: {messages}"
        )));
    }
    Ok(ir)
}

pub fn read_rust_sources(path: &std::path::Path) -> Result<Vec<(String, Vec<u8>)>, ProjectError> {
    let root = crate::canonicalize_root(path)?;
    let walker = walkdir::WalkDir::new(&root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| {
            entry.depth() == 0
                || !entry.file_type().is_dir()
                || !entry
                    .file_name()
                    .to_str()
                    .is_some_and(crate::is_ignored_component)
        });
    let mut sources = Vec::new();
    for (entries, entry) in walker.enumerate() {
        if entries >= MAX_FILES {
            return Err(ProjectError::Scan(format!(
                "Rust scan exceeds the {MAX_FILES} directory-entry limit"
            )));
        }
        let entry = entry.map_err(|error| ProjectError::Scan(error.to_string()))?;
        if entry.file_type().is_symlink() || !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if !name.ends_with(".rs") {
            continue;
        }
        let relative = entry
            .path()
            .strip_prefix(&root)
            .unwrap_or(entry.path())
            .to_string_lossy()
            .replace('\\', "/");
        sources.push((relative, std::fs::read(entry.path())?));
    }
    sources.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(sources)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEED: &str = r##"
pub struct Counter {
    total: i64,
    step: i64,
}

pub enum Color {
    Red,
    Green,
}

pub type Score = i64;

pub fn fib(n: i64) -> i64 {
    let mut a = 0;
    let mut b = 1;
    for _i in 0..n {
        let next = a + b;
        a = b;
        b = next;
    }
    a
}

pub fn run(start: i64, step: i64) -> i64 {
    let mut c = Counter { total: start, step: step };
    c.total += c.step;
    c.total
}

pub fn sum_list(xs: Vec<i64>, limit: i64) -> i64 {
    let mut total = 0;
    for x in xs {
        if x > limit {
            continue;
        }
        total += x;
    }
    total
}

pub fn greet(name: &str) -> String {
    let mut out = name.to_string();
    out += "!";
    out
}

pub fn pick(n: i64) -> Color {
    if n > 0 {
        return Color::Red;
    }
    Color::Green
}
"##;

    #[test]
    fn seed_lowers_to_valid_ir() {
        let ir = extract_rust_semantic_ir(&[("calc.rs".to_string(), SEED.as_bytes().to_vec())])
            .expect("seed must be supported");
        assert!(ir.validate().is_valid(), "{:?}", ir.validate().diagnostics);
        let json = serde_json::to_value(&ir).unwrap();
        let declarations = json["modules"][0]["declarations"].as_array().unwrap();
        let names = declarations
            .iter()
            .map(|declaration| declaration["name"].as_str().unwrap())
            .collect::<Vec<_>>();
        for expected in ["Counter", "Color", "Score", "fib", "run", "greet"] {
            assert!(names.contains(&expected), "missing declaration {expected}");
        }
        // Structs lower to classes with a synthesized constructor (like Go).
        let counter = declarations
            .iter()
            .find(|declaration| declaration["name"] == "Counter")
            .unwrap();
        assert_eq!(counter["kind"]["kind"], "class");
        assert!(counter["kind"]["members"]
            .as_array()
            .unwrap()
            .iter()
            .any(|member| member["name"] == "constructor"));
    }

    #[test]
    fn refusals_report_file_line_and_column() {
        let source = "pub fn f(xs: Vec<i64>) -> i64 {\n    xs[0]\n}\n";
        let error = extract_rust_semantic_ir(&[("m.rs".to_string(), source.as_bytes().to_vec())])
            .expect_err("indexing must be refused");
        assert!(
            error.to_string().contains("m.rs:2:5"),
            "refusal must name file:line:column, got `{error}`"
        );
    }

    #[test]
    fn macros_generics_impl_and_match_are_refused() {
        for (label, source) in [
            ("macro", "pub fn f() -> i64 { vec![1] }\n"),
            ("generic fn", "pub fn f<T>(x: T) -> T { x }\n"),
            (
                "impl",
                "pub struct P { x: i64 }\nimpl P { pub fn get(&self) -> i64 { self.x } }\n",
            ),
            ("match", "pub fn f(n: i64) -> i64 { match n { _ => 1 } }\n"),
            ("attribute", "#[derive(Debug)]\npub struct P { x: i64 }\n"),
        ] {
            let result =
                extract_rust_semantic_ir(&[("m.rs".to_string(), source.as_bytes().to_vec())]);
            assert!(result.is_err(), "{label} should be refused: {source}");
        }
    }
}
