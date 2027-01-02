//! Bounded TypeScript-to-semantic-IR frontend.
//!
//! This pass extracts exported interfaces, type aliases, enums, and functions
//! from TypeScript/TSX sources and lowers them into the language-independent
//! semantic IR. It performs real scope resolution for parameters and local
//! bindings, resolves named types through same-file declarations and named
//! relative imports, and refuses constructs it cannot represent instead of
//! approximating them.
//!
//! Supported function bodies: blocks, `let`/`const` with an explicit type,
//! `return`, `if`, `while`, expression statements containing a call, and
//! expressions built from literals, identifiers, parentheses, binary
//! operators, member access, and calls to known declarations. Everything else
//! is reported as unsupported with a file, line, and reason.

use std::collections::{BTreeMap, BTreeSet};
use universal_core::{
    BinaryOperator, CatchClause, ClassDeclaration, ClassMember, ClassMemberKind, Declaration,
    DeclarationKind, Expression, ExpressionKind, Field, FunctionDeclaration, InterfaceDeclaration,
    LiteralValue, LocalBinding, ObjectEntry, Parameter, PrimitiveType, SemanticIr,
    SemanticIrMetadata, SemanticModule, SourceSpan, Statement, StatementKind, SwitchCase,
    TypeDeclaration, TypeDefinition, TypeParameter, TypeRef, TypeRefKind, UnaryOperator,
    Visibility, SEMANTIC_IR_SCHEMA_VERSION, SEMANTIC_IR_VERSION,
};

use crate::ProjectError;

const MAX_FILES: usize = 500_000;

struct ParsedFile {
    path: String,
    source: Vec<u8>,
    tree: tree_sitter::Tree,
}

#[derive(Clone)]
struct TypeSymbol {
    declaration_id: String,
    is_enum: bool,
}

#[derive(Clone)]
struct FunctionSymbol {
    declaration_id: String,
}

#[derive(Default)]
struct FileSymbols {
    imports: BTreeMap<String, ImportSymbol>,
}

#[derive(Clone)]
struct ImportSymbol {
    imported_name: String,
    resolved_source_id: Option<String>,
}

enum DeclarationPlan<'a> {
    Interface(tree_sitter::Node<'a>),
    Alias(tree_sitter::Node<'a>),
    Enum(tree_sitter::Node<'a>),
    Function(tree_sitter::Node<'a>),
    Class(tree_sitter::Node<'a>),
}

fn source_span(source_id: &str, node: tree_sitter::Node<'_>) -> SourceSpan {
    SourceSpan {
        source_id: source_id.to_string(),
        start_byte: node.start_byte() as u64,
        end_byte: node.end_byte() as u64,
    }
}

fn location(
    file: &ParsedFile,
    node: tree_sitter::Node<'_>,
    message: impl AsRef<str>,
) -> ProjectError {
    let position = node.start_position();
    ProjectError::Unsupported(format!(
        "unsupported TypeScript construct in {}:{}:{}: {}",
        file.path,
        position.row + 1,
        position.column + 1,
        message.as_ref()
    ))
}

fn text<'a>(file: &'a ParsedFile, node: tree_sitter::Node<'_>) -> &'a str {
    node.utf8_text(&file.source).unwrap_or("")
}

fn declaration_id(module_id: &str, kind: &str, name: &str) -> String {
    format!("{module_id}::{kind}::{name}")
}

fn module_id(source_id: &str) -> String {
    format!("module::{source_id}")
}

fn exports<'a>(root: tree_sitter::Node<'a>) -> Vec<tree_sitter::Node<'a>> {
    let mut declarations = Vec::new();
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        if child.kind() != "export_statement" {
            continue;
        }
        let mut inner = child.walk();
        for candidate in child.children(&mut inner) {
            if matches!(
                candidate.kind(),
                "interface_declaration"
                    | "type_alias_declaration"
                    | "enum_declaration"
                    | "function_declaration"
                    | "class_declaration"
            ) {
                declarations.push(candidate);
            }
        }
    }
    declarations
}

/// Rejects top-level module forms the frontend cannot represent instead of
/// silently dropping them.
///
/// Only named imports and exported declarations are modeled. Re-exports,
/// export lists, default value exports, default/namespace imports and
/// side-effect imports have no IR representation (the IR has no import nodes;
/// cross-file references are resolved by name), so accepting them would either
/// lose code or change initialization behavior.
fn check_module_forms(files: &[ParsedFile]) -> Result<(), ProjectError> {
    for file in files {
        // Decorators wrap declarations at runtime; the frontend never lowers them,
        // so a decorated file is refused as a whole rather than lowered undecorated.
        reject_decorators(file, file.tree.root_node())?;
        let root = file.tree.root_node();
        let mut cursor = root.walk();
        for statement in root.children(&mut cursor) {
            match statement.kind() {
                "import_statement" => {
                    let mut inner = statement.walk();
                    let clause = statement
                        .children(&mut inner)
                        .find(|child| child.kind() == "import_clause");
                    let Some(clause) = clause else {
                        return Err(location(
                            file,
                            statement,
                            "side-effect imports are unsupported",
                        ));
                    };
                    let mut clause_cursor = clause.walk();
                    for child in clause.children(&mut clause_cursor) {
                        match child.kind() {
                            "named_imports" => {}
                            "identifier" => {
                                return Err(location(
                                    file,
                                    child,
                                    "default imports are unsupported; use a named import",
                                ))
                            }
                            "namespace_import" => {
                                return Err(location(
                                    file,
                                    child,
                                    "namespace imports are unsupported; use named imports",
                                ))
                            }
                            _ => {}
                        }
                    }
                }
                "export_statement" => {
                    let mut inner = statement.walk();
                    let declarations = statement
                        .children(&mut inner)
                        .filter(|child| {
                            matches!(
                                child.kind(),
                                "interface_declaration"
                                    | "type_alias_declaration"
                                    | "enum_declaration"
                                    | "function_declaration"
                                    | "class_declaration"
                            )
                        })
                        .collect::<Vec<_>>();
                    if declarations.is_empty() {
                        return Err(location(
                            file,
                            statement,
                            "export lists, re-exports and default value exports are unsupported; export a declaration",
                        ));
                    }
                    for declaration in declarations {
                        if declaration.child_by_field_name("name").is_none() {
                            return Err(location(
                                file,
                                declaration,
                                "anonymous default exports are unsupported; name the declaration",
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// Decorators are runtime behavior (wrapping, metadata) that the IR does not model,
/// so a decorated file is refused instead of being lowered undecorated.
fn reject_decorators(file: &ParsedFile, node: tree_sitter::Node<'_>) -> Result<(), ProjectError> {
    if node.kind() == "decorator" {
        return Err(location(
            file,
            node,
            "decorators are unsupported; they are runtime behavior the IR does not model",
        ));
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        reject_decorators(file, child)?;
    }
    Ok(())
}

fn imports_for_file(
    file: &ParsedFile,
    source_paths: &BTreeSet<String>,
) -> BTreeMap<String, ImportSymbol> {
    fn resolve_relative(
        source_id: &str,
        module_specifier: &str,
        source_paths: &BTreeSet<String>,
    ) -> Option<String> {
        if !(module_specifier.starts_with("./") || module_specifier.starts_with("../"))
            || module_specifier.contains('\\')
        {
            return None;
        }
        let parent = std::path::Path::new(source_id)
            .parent()
            .unwrap_or(std::path::Path::new(""));
        let joined = parent.join(module_specifier);
        let mut components = Vec::new();
        for component in joined.components() {
            match component {
                std::path::Component::CurDir => {}
                std::path::Component::Normal(part) => components.push(part.to_str()?.to_string()),
                std::path::Component::ParentDir => {
                    components.pop()?;
                }
                std::path::Component::Prefix(_) | std::path::Component::RootDir => return None,
            }
        }
        let base = components.join("/");
        if base.is_empty() {
            return None;
        }
        let candidates = match std::path::Path::new(&base)
            .extension()
            .and_then(|value| value.to_str())
        {
            Some("ts" | "tsx") => vec![base],
            Some(_) => return None,
            None => vec![
                format!("{base}.ts"),
                format!("{base}.tsx"),
                format!("{base}/index.ts"),
                format!("{base}/index.tsx"),
            ],
        };
        let mut matches = candidates
            .into_iter()
            .filter(|candidate| source_paths.contains(candidate));
        let resolved = matches.next()?;
        matches.next().is_none().then_some(resolved)
    }

    let mut imports = BTreeMap::new();
    let mut cursor = file.tree.root_node().walk();
    for statement in file.tree.root_node().children(&mut cursor) {
        if statement.kind() != "import_statement" {
            continue;
        }
        let Some(source_node) = statement.child_by_field_name("source") else {
            continue;
        };
        let raw = text(file, source_node).trim();
        let Some(quote) = raw.chars().next() else {
            continue;
        };
        if !matches!(quote, '\'' | '"') || !raw.ends_with(quote) {
            continue;
        }
        let module_specifier = &raw[1..raw.len() - 1];
        let resolved_source_id = resolve_relative(&file.path, module_specifier, source_paths);
        let mut statement_cursor = statement.walk();
        for clause in statement.children(&mut statement_cursor) {
            if clause.kind() != "import_clause" {
                continue;
            }
            let mut clause_cursor = clause.walk();
            for named in clause.children(&mut clause_cursor) {
                if named.kind() != "named_imports" {
                    continue;
                }
                let mut named_cursor = named.walk();
                for specifier in named.children(&mut named_cursor) {
                    if specifier.kind() != "import_specifier" {
                        continue;
                    }
                    let Some(name) = specifier.child_by_field_name("name") else {
                        continue;
                    };
                    let imported_name = text(file, name).trim().to_string();
                    let local_name = specifier
                        .child_by_field_name("alias")
                        .map(|alias| text(file, alias).trim().to_string())
                        .unwrap_or_else(|| imported_name.clone());
                    imports.insert(
                        local_name,
                        ImportSymbol {
                            imported_name,
                            resolved_source_id: resolved_source_id.clone(),
                        },
                    );
                }
            }
        }
    }
    imports
}

fn parse_source_file(path: String, source: Vec<u8>) -> Result<Option<ParsedFile>, ProjectError> {
    let extension = std::path::Path::new(&path)
        .extension()
        .and_then(|value| value.to_str());
    let (grammar, source, grammar_tag) = match extension {
        Some("ts") => (
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
            source,
            "typescript",
        ),
        Some("tsx") => (
            tree_sitter_typescript::LANGUAGE_TSX,
            source,
            "typescript-tsx",
        ),
        // JSDoc-typed JavaScript is normalized to TypeScript text first.
        Some("js" | "mjs") => (
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
            crate::javascript_jsdoc::jsdoc_to_typescript(&path, &source)?,
            "typescript",
        ),
        _ => return Ok(None),
    };
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&grammar.into())
        .map_err(|error| ProjectError::Scan(error.to_string()))?;
    // Re-parse incrementally from the previous tree of this file when one is
    // cached; the result is a complete tree for the current text either way.
    let tree = crate::parse_with_cached_tree(&mut parser, grammar_tag, &path, &source)
        .ok_or_else(|| ProjectError::Scan("Tree-sitter produced no syntax tree".to_string()))?;
    if crate::syntax_depth_exceeded(tree.root_node()) {
        return Err(ProjectError::Unsupported(format!(
            "TypeScript nesting deeper than {} levels is unsupported: {path}",
            crate::MAX_SYNTAX_DEPTH
        )));
    }
    if tree.root_node().has_error() {
        return Err(ProjectError::Scan(format!(
            "TypeScript syntax errors block semantic extraction: {path}"
        )));
    }
    Ok(Some(ParsedFile { path, source, tree }))
}

fn parse_sources(sources: &[(String, Vec<u8>)]) -> Result<Vec<ParsedFile>, ProjectError> {
    if sources.len() > MAX_FILES {
        return Err(ProjectError::Scan(format!(
            "TypeScript input exceeds the {MAX_FILES} file limit"
        )));
    }
    let mut seen = BTreeSet::new();
    for (path, _) in sources {
        if !seen.insert(path.to_lowercase()) {
            return Err(ProjectError::Scan(format!(
                "duplicate case-insensitive TypeScript path: {path}"
            )));
        }
    }

    let threads = std::thread::available_parallelism()
        .map(|value| value.get())
        .unwrap_or(1)
        .clamp(1, 8)
        .min(sources.len().max(1));
    if threads <= 1 || sources.len() <= 1 {
        return sources
            .iter()
            .map(|(path, source)| parse_source_file(path.clone(), source.clone()))
            .filter_map(Result::transpose)
            .collect();
    }

    let chunk_size = sources.len().div_ceil(threads);
    let mut results = std::thread::scope(|scope| {
        let handles = sources
            .chunks(chunk_size)
            .enumerate()
            .map(|(chunk_index, chunk)| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .enumerate()
                        .map(|(offset, (path, source))| {
                            (
                                chunk_index * chunk_size + offset,
                                parse_source_file(path.clone(), source.clone()),
                            )
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect::<Vec<_>>();
        let mut results = Vec::new();
        for handle in handles {
            match handle.join() {
                Ok(chunk) => results.extend(chunk),
                Err(_) => {
                    return vec![(
                        usize::MAX,
                        Err(ProjectError::Scan(
                            "TypeScript parser thread panicked".to_string(),
                        )),
                    )]
                }
            }
        }
        results
    });
    // Sorting by input index keeps errors and output order deterministic.
    results.sort_by_key(|(index, _)| *index);
    results
        .into_iter()
        .filter_map(|(_, result)| result.transpose())
        .collect()
}

fn plan_declarations<'a>(
    files: &'a [ParsedFile],
) -> BTreeMap<String, BTreeMap<String, DeclarationPlan<'a>>> {
    let mut planned = BTreeMap::new();
    for file in files {
        let mut entries = BTreeMap::new();
        for declaration in exports(file.tree.root_node()) {
            let Some(name_node) = declaration.child_by_field_name("name") else {
                continue;
            };
            let name = text(file, name_node).trim().to_string();
            let plan = match declaration.kind() {
                "interface_declaration" => DeclarationPlan::Interface(declaration),
                "type_alias_declaration" => DeclarationPlan::Alias(declaration),
                "enum_declaration" => DeclarationPlan::Enum(declaration),
                "function_declaration" => DeclarationPlan::Function(declaration),
                "class_declaration" => DeclarationPlan::Class(declaration),
                _ => continue,
            };
            entries.insert(name, plan);
        }
        planned.insert(file.path.clone(), entries);
    }
    planned
}

fn lower_type(
    file: &ParsedFile,
    node: tree_sitter::Node<'_>,
    types: &BTreeMap<String, TypeSymbol>,
    imports: &BTreeMap<String, ImportSymbol>,
    global_types: &BTreeMap<(String, String), TypeSymbol>,
) -> Result<TypeRef, ProjectError> {
    let span = source_span(&file.path, node);
    let kind = match node.kind() {
        "type_annotation" => {
            let child = node
                .named_child(0)
                .ok_or_else(|| location(file, node, "empty type annotation"))?;
            return lower_type(file, child, types, imports, global_types);
        }
        "predefined_type" => match text(file, node).trim() {
            "string" => TypeRefKind::Primitive(PrimitiveType::String),
            "number" => TypeRefKind::Primitive(PrimitiveType::Float),
            "boolean" => TypeRefKind::Primitive(PrimitiveType::Boolean),
            "void" => TypeRefKind::Primitive(PrimitiveType::Unit),
            other => {
                return Err(location(
                    file,
                    node,
                    format!("unsupported predefined type `{other}`"),
                ))
            }
        },
        "array_type" => {
            let element = node
                .named_child(0)
                .ok_or_else(|| location(file, node, "array type has no element"))?;
            TypeRefKind::Array(Box::new(lower_type(
                file,
                element,
                types,
                imports,
                global_types,
            )?))
        }
        "generic_type" => {
            let name = node
                .child_by_field_name("name")
                .ok_or_else(|| location(file, node, "generic type has no name"))?;
            let arguments = node
                .child_by_field_name("type_arguments")
                .ok_or_else(|| location(file, node, "generic type has no arguments"))?;
            let mut cursor = arguments.walk();
            let mut lowered = Vec::new();
            for argument in arguments.named_children(&mut cursor) {
                lowered.push(lower_type(file, argument, types, imports, global_types)?);
            }
            match text(file, name).trim() {
                "Array" => {
                    if lowered.len() != 1 {
                        return Err(location(
                            file,
                            node,
                            "Array<> requires exactly one type argument",
                        ));
                    }
                    TypeRefKind::Array(Box::new(lowered.remove(0)))
                }
                // The built-in collection types have first-class IR forms.
                "Map" => {
                    if lowered.len() != 2 {
                        return Err(location(
                            file,
                            node,
                            "Map<> requires exactly two type arguments",
                        ));
                    }
                    let value = lowered.remove(1);
                    let key = lowered.remove(0);
                    TypeRefKind::Map {
                        key: Box::new(key),
                        value: Box::new(value),
                    }
                }
                "Set" => {
                    if lowered.len() != 1 {
                        return Err(location(
                            file,
                            node,
                            "Set<> requires exactly one type argument",
                        ));
                    }
                    TypeRefKind::Set(Box::new(lowered.remove(0)))
                }
                _ => TypeRefKind::Generic {
                    base: Box::new(lower_type(file, name, types, imports, global_types)?),
                    arguments: lowered,
                },
            }
        }
        "union_type" => {
            let mut members = Vec::new();
            let mut nullable = false;
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                let member_text = text(file, child).trim();
                if member_text == "null" || member_text == "undefined" {
                    nullable = true;
                } else {
                    members.push(lower_type(file, child, types, imports, global_types)?);
                }
            }
            if members.is_empty() {
                return Err(location(file, node, "union has no supported member"));
            }
            let value = if members.len() == 1 {
                members.remove(0)
            } else {
                TypeRef {
                    span: span.clone(),
                    kind: TypeRefKind::Union(members),
                }
            };
            return Ok(if nullable {
                TypeRef {
                    span,
                    kind: TypeRefKind::Optional(Box::new(value)),
                }
            } else {
                value
            });
        }
        "type_identifier" => {
            let name = text(file, node).trim();
            let symbol =
                resolve_type_symbol(name, types, imports, global_types).ok_or_else(|| {
                    location(file, node, format!("unresolved TypeScript type `{name}`"))
                })?;
            TypeRefKind::Named(symbol.declaration_id)
        }
        other => {
            return Err(location(
                file,
                node,
                format!("unsupported TypeScript type syntax `{other}`"),
            ))
        }
    };
    Ok(TypeRef { span, kind })
}

fn resolve_type_symbol(
    name: &str,
    types: &BTreeMap<String, TypeSymbol>,
    imports: &BTreeMap<String, ImportSymbol>,
    global_types: &BTreeMap<(String, String), TypeSymbol>,
) -> Option<TypeSymbol> {
    if let Some(import) = imports.get(name) {
        let resolved_source = import.resolved_source_id.as_ref()?;
        return global_types
            .get(&(resolved_source.clone(), import.imported_name.clone()))
            .cloned();
    }
    types.get(name).cloned()
}

/// Field types per class (declaration id), and the type-parameter ids that carry an
/// interface bound. Lets `this.item.method()` and `a.b.method()` be type-checked.
#[derive(Default)]
struct ClassTable {
    fields: BTreeMap<String, BTreeMap<String, TypeRef>>,
    /// Return types of non-async, non-generic top-level functions by declaration id.
    returns: BTreeMap<String, TypeRef>,
}

#[derive(Clone, Copy)]
struct LoweringContext<'a> {
    classes: &'a ClassTable,
    types: &'a BTreeMap<String, TypeSymbol>,
    imports: &'a BTreeMap<String, ImportSymbol>,
    global_types: &'a BTreeMap<(String, String), TypeSymbol>,
    functions: &'a BTreeMap<String, FunctionSymbol>,
}

struct FunctionLowering<'a> {
    classes: &'a ClassTable,
    file: &'a ParsedFile,
    function_id: &'a str,
    types: &'a BTreeMap<String, TypeSymbol>,
    imports: &'a BTreeMap<String, ImportSymbol>,
    global_types: &'a BTreeMap<(String, String), TypeSymbol>,
    functions: &'a BTreeMap<String, FunctionSymbol>,
    scopes: Vec<BTreeMap<String, (String, TypeRef)>>,
    next_local: usize,
}

impl<'a> FunctionLowering<'a> {
    fn resolve_value(&self, name: &str) -> Option<(String, TypeRef)> {
        for scope in self.scopes.iter().rev() {
            if let Some(value) = scope.get(name) {
                return Some(value.clone());
            }
        }
        if let Some(function) = self.functions.get(name) {
            return Some((
                function.declaration_id.clone(),
                TypeRef {
                    span: SourceSpan {
                        source_id: self.file.path.clone(),
                        start_byte: 0,
                        end_byte: 0,
                    },
                    kind: TypeRefKind::Primitive(PrimitiveType::Unit),
                },
            ));
        }
        None
    }

    fn primitive_type(&self, node: tree_sitter::Node<'_>, primitive: PrimitiveType) -> TypeRef {
        TypeRef {
            span: source_span(&self.file.path, node),
            kind: TypeRefKind::Primitive(primitive),
        }
    }

    /// Static type of a simple expression, used only to reject operators whose
    /// semantics differ between JavaScript and the targets (loose equality,
    /// truthiness of collections). Unknown expressions answer `None`.
    fn expression_type(&self, node: tree_sitter::Node<'_>) -> Option<TypeRef> {
        match node.kind() {
            "number" => Some(self.primitive_type(node, PrimitiveType::Float)),
            "string" => Some(self.primitive_type(node, PrimitiveType::String)),
            "true" | "false" => Some(self.primitive_type(node, PrimitiveType::Boolean)),
            "null" => Some(self.primitive_type(node, PrimitiveType::Unit)),
            "identifier" | "this" | "call_expression" | "member_expression" | "new_expression" => {
                self.receiver_type(node)
            }
            "parenthesized_expression" => self.expression_type(node.named_child(0)?),
            "unary_expression" => {
                let operator = node.child_by_field_name("operator")?;
                let argument = node.child_by_field_name("argument")?;
                if operator.kind() == "!" {
                    Some(self.primitive_type(node, PrimitiveType::Boolean))
                } else {
                    self.expression_type(argument)
                }
            }
            "binary_expression" => {
                let operator = node.child_by_field_name("operator")?;
                match operator.kind() {
                    "==" | "!=" | "===" | "!==" | "<" | "<=" | ">" | ">=" | "&&" | "||" => {
                        Some(self.primitive_type(node, PrimitiveType::Boolean))
                    }
                    "+" | "-" | "*" | "/" => {
                        let left = self.expression_type(node.child_by_field_name("left")?)?;
                        let right = self.expression_type(node.child_by_field_name("right")?)?;
                        let either = |primitive: PrimitiveType| {
                            matches!(left.kind, TypeRefKind::Primitive(kind) if kind == primitive)
                                || matches!(right.kind, TypeRefKind::Primitive(kind) if kind == primitive)
                        };
                        if either(PrimitiveType::String) {
                            Some(self.primitive_type(node, PrimitiveType::String))
                        } else if either(PrimitiveType::Float) || operator.kind() == "/" {
                            Some(self.primitive_type(node, PrimitiveType::Float))
                        } else {
                            Some(self.primitive_type(node, PrimitiveType::Integer))
                        }
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// True when `===` on this type compares object identity in JavaScript but
    /// value equality in the targets.
    fn is_identity_only(&self, ty: &TypeRef) -> bool {
        match &ty.kind {
            TypeRefKind::Array(_)
            | TypeRefKind::Map { .. }
            | TypeRefKind::Set(_)
            | TypeRefKind::Generic { .. } => true,
            TypeRefKind::Named(id) => !self.is_enum_type(id),
            TypeRefKind::Optional(inner) => self.is_identity_only(inner),
            _ => false,
        }
    }

    fn is_enum_type(&self, declaration_id: &str) -> bool {
        self.types
            .values()
            .chain(self.global_types.values())
            .any(|symbol| symbol.declaration_id == declaration_id && symbol.is_enum)
    }

    /// Reject conditions whose truthiness differs between TypeScript and the
    /// supported target languages. TypeScript treats empty arrays and objects
    /// as truthy; Python treats them as falsy.
    fn ensure_condition_supported(&self, node: tree_sitter::Node<'_>) -> Result<(), ProjectError> {
        let mut node = node;
        while node.kind() == "parenthesized_expression" {
            let Some(child) = node.named_child(0) else {
                break;
            };
            node = child;
        }
        if matches!(node.kind(), "array" | "object") {
            return Err(location(
                self.file,
                node,
                "array/object truthiness differs between TypeScript and the target languages",
            ));
        }
        if let Some(ty) = self.expression_type(node) {
            if matches!(
                ty.kind,
                TypeRefKind::Array(_)
                    | TypeRefKind::Map { .. }
                    | TypeRefKind::Set(_)
                    | TypeRefKind::Generic { .. }
            ) {
                return Err(location(
                    self.file,
                    node,
                    "array/collection truthiness differs between TypeScript and the target languages",
                ));
            }
        }
        Ok(())
    }

    /// `receiver.method(args)` where `receiver` is a variable (or `this`) typed as a
    /// user class or interface. Anything else (builtin methods, chained receivers) is refused.
    /// Static type of a method-call receiver: a variable, `this`, or a field chain
    /// (`this.item`, `a.b.c`) resolved through the class field table.
    fn receiver_type(&self, node: tree_sitter::Node<'_>) -> Option<TypeRef> {
        match node.kind() {
            "identifier" | "this" => {
                let name = if node.kind() == "this" {
                    "this".to_string()
                } else {
                    text(self.file, node).trim().to_string()
                };
                self.resolve_value(&name).map(|(_, ty)| ty)
            }
            "new_expression" => {
                let constructor = node.child_by_field_name("constructor")?;
                if constructor.kind() != "identifier" {
                    return None;
                }
                let name = text(self.file, constructor).trim();
                let symbol =
                    resolve_type_symbol(name, self.types, self.imports, self.global_types)?;
                (!symbol.is_enum).then(|| TypeRef {
                    span: source_span(&self.file.path, node),
                    kind: TypeRefKind::Named(symbol.declaration_id),
                })
            }
            "parenthesized_expression" => self.receiver_type(node.named_child(0)?),
            "call_expression" => {
                let callee = node.child_by_field_name("function")?;
                if callee.kind() != "identifier" {
                    return None;
                }
                let symbol = self.functions.get(text(self.file, callee).trim())?;
                self.classes.returns.get(&symbol.declaration_id).cloned()
            }
            "member_expression" => {
                let object = node.child_by_field_name("object")?;
                let property = node.child_by_field_name("property")?;
                let owner = self.receiver_type(object)?;
                let class_id = match owner.kind {
                    TypeRefKind::Named(id) => id,
                    TypeRefKind::Generic { base, .. } => match base.kind {
                        TypeRefKind::Named(id) => id,
                        _ => return None,
                    },
                    _ => return None,
                };
                self.classes
                    .fields
                    .get(&class_id)?
                    .get(text(self.file, property).trim())
                    .cloned()
            }
            _ => None,
        }
    }

    /// `set.add(value)` as a statement lowers to `SetInsert`. Returns
    /// `None` when the call is not a set insertion.
    fn set_add_statement(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<Option<StatementKind>, ProjectError> {
        let callee = node
            .child_by_field_name("function")
            .ok_or_else(|| location(self.file, node, "call expression has no function"))?;
        if callee.kind() != "member_expression" {
            return Ok(None);
        }
        let method = callee
            .child_by_field_name("property")
            .ok_or_else(|| location(self.file, callee, "member expression has no property"))?;
        if text(self.file, method).trim() != "add" {
            return Ok(None);
        }
        let target = callee
            .child_by_field_name("object")
            .ok_or_else(|| location(self.file, callee, "member expression has no object"))?;
        let is_set = self
            .receiver_type(target)
            .is_some_and(|ty| matches!(ty.kind, TypeRefKind::Set(_)));
        if !is_set {
            return Ok(None);
        }
        let arguments_node = node
            .child_by_field_name("arguments")
            .ok_or_else(|| location(self.file, node, "call expression has no arguments"))?;
        let arguments: Vec<_> = arguments_node
            .named_children(&mut arguments_node.walk())
            .collect();
        if arguments.len() != 1 {
            return Err(location(
                self.file,
                node,
                "`add` takes exactly one argument",
            ));
        }
        let span = source_span(&self.file.path, node);
        Ok(Some(StatementKind::Expression {
            expression: Expression {
                id: format!("{span:?}"),
                span,
                kind: ExpressionKind::SetInsert {
                    collection: Box::new(self.lower_expression(target)?),
                    value: Box::new(self.lower_expression(arguments[0])?),
                },
            },
        }))
    }

    /// `collection.clear()` as a statement lowers to `CollectionClear`.
    /// Returns `None` when the call is not a clear.
    fn collection_clear_statement(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<Option<StatementKind>, ProjectError> {
        let callee = node
            .child_by_field_name("function")
            .ok_or_else(|| location(self.file, node, "call expression has no function"))?;
        if callee.kind() != "member_expression" {
            return Ok(None);
        }
        let method = callee
            .child_by_field_name("property")
            .ok_or_else(|| location(self.file, callee, "member expression has no property"))?;
        if text(self.file, method).trim() != "clear" {
            return Ok(None);
        }
        let target = callee
            .child_by_field_name("object")
            .ok_or_else(|| location(self.file, callee, "member expression has no object"))?;
        let is_collection = self
            .receiver_type(target)
            .is_some_and(|ty| matches!(ty.kind, TypeRefKind::Map { .. } | TypeRefKind::Set(_)));
        if !is_collection {
            return Ok(None);
        }
        if target.kind() != "identifier" {
            return Err(location(
                self.file,
                target,
                "map/set `clear` is supported only on identifier receivers (other backends would evaluate the receiver twice)",
            ));
        }
        let arguments_node = node
            .child_by_field_name("arguments")
            .ok_or_else(|| location(self.file, node, "call expression has no arguments"))?;
        let arguments: Vec<_> = arguments_node
            .named_children(&mut arguments_node.walk())
            .collect();
        if !arguments.is_empty() {
            return Err(location(self.file, node, "`clear` takes no arguments"));
        }
        let span = source_span(&self.file.path, node);
        Ok(Some(StatementKind::Expression {
            expression: Expression {
                id: format!("{span:?}"),
                span,
                kind: ExpressionKind::CollectionClear {
                    collection: Box::new(self.lower_expression(target)?),
                },
            },
        }))
    }

    /// `map.set(key, value)` as a statement lowers to an index assignment,
    /// the same IR form Python `d[k] = v` uses. Returns `None` when the
    /// call is not a map mutation so the caller lowers it normally.
    fn map_set_statement(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<Option<StatementKind>, ProjectError> {
        let callee = node
            .child_by_field_name("function")
            .ok_or_else(|| location(self.file, node, "call expression has no function"))?;
        if callee.kind() != "member_expression" {
            return Ok(None);
        }
        let method = callee
            .child_by_field_name("property")
            .ok_or_else(|| location(self.file, callee, "member expression has no property"))?;
        if text(self.file, method).trim() != "set" {
            return Ok(None);
        }
        let target = callee
            .child_by_field_name("object")
            .ok_or_else(|| location(self.file, callee, "member expression has no object"))?;
        let is_map = self
            .receiver_type(target)
            .is_some_and(|ty| matches!(ty.kind, TypeRefKind::Map { .. }));
        if !is_map {
            return Ok(None);
        }
        let arguments_node = node
            .child_by_field_name("arguments")
            .ok_or_else(|| location(self.file, node, "call expression has no arguments"))?;
        let arguments: Vec<_> = arguments_node
            .named_children(&mut arguments_node.walk())
            .collect();
        if arguments.len() != 2 {
            return Err(location(
                self.file,
                node,
                "`set` takes exactly two arguments",
            ));
        }
        let span = source_span(&self.file.path, node);
        Ok(Some(StatementKind::Assignment {
            target: Expression {
                id: format!("{span:?}"),
                span,
                kind: ExpressionKind::Index {
                    target: Box::new(self.lower_expression(target)?),
                    index: Box::new(self.lower_expression(arguments[0])?),
                },
            },
            value: self.lower_expression(arguments[1])?,
        }))
    }

    fn lower_method_call(
        &mut self,
        node: tree_sitter::Node<'_>,
        callee: tree_sitter::Node<'_>,
        span: SourceSpan,
    ) -> Result<Expression, ProjectError> {
        let target = callee
            .child_by_field_name("object")
            .ok_or_else(|| location(self.file, callee, "member expression has no object"))?;
        let method = callee
            .child_by_field_name("property")
            .ok_or_else(|| location(self.file, callee, "member expression has no property"))?;
        let receiver_name = text(self.file, target).trim().to_string();
        let collection_kind = self.receiver_type(target).and_then(|ty| match ty.kind {
            TypeRefKind::Map { .. } => Some(false),
            TypeRefKind::Set(_) => Some(true),
            _ => None,
        });
        if let Some(is_set) = collection_kind {
            let method_name = text(self.file, method).trim().to_string();
            return match method_name.as_str() {
                "has" => {
                    let arguments_node = node.child_by_field_name("arguments").ok_or_else(
                        || location(self.file, node, "call expression has no arguments"),
                    )?;
                    let arguments = arguments_node
                        .named_children(&mut arguments_node.walk())
                        .collect::<Vec<_>>();
                    if arguments.len() != 1 {
                        return Err(location(
                            self.file,
                            node,
                            "`has` takes exactly one argument",
                        ));
                    }
                    Ok(Expression {
                        id: format!("{span:?}"),
                        span,
                        kind: ExpressionKind::Contains {
                            collection: Box::new(self.lower_expression(target)?),
                            value: Box::new(self.lower_expression(arguments[0])?),
                            set: is_set,
                        },
                    })
                }
                "get" if !is_set => {
                    let arguments_node = node.child_by_field_name("arguments").ok_or_else(
                        || location(self.file, node, "call expression has no arguments"),
                    )?;
                    let arguments = arguments_node
                        .named_children(&mut arguments_node.walk())
                        .collect::<Vec<_>>();
                    if arguments.len() != 1 {
                        return Err(location(
                            self.file,
                            node,
                            "`get` takes exactly one argument",
                        ));
                    }
                    Ok(Expression {
                        id: format!("{span:?}"),
                        span,
                        kind: ExpressionKind::MapGet {
                            collection: Box::new(self.lower_expression(target)?),
                            key: Box::new(self.lower_expression(arguments[0])?),
                        },
                    })
                }
                "get" => Err(location(
                    self.file,
                    callee,
                    "`get` is only supported on maps, not sets",
                )),
                "add" if is_set => Err(location(
                    self.file,
                    callee,
                    "`add` returns the set in TypeScript; use it as a statement",
                )),
                "clear" => Err(location(
                    self.file,
                    callee,
                    "`clear` has no value in TypeScript; use it as a statement",
                )),
                "delete" => {
                    let arguments_node = node.child_by_field_name("arguments").ok_or_else(
                        || location(self.file, node, "call expression has no arguments"),
                    )?;
                    let arguments = arguments_node
                        .named_children(&mut arguments_node.walk())
                        .collect::<Vec<_>>();
                    if arguments.len() != 1 {
                        return Err(location(
                            self.file,
                            node,
                            "`delete` takes exactly one argument",
                        ));
                    }
                    if target.kind() != "identifier" {
                        return Err(location(
                            self.file,
                            target,
                            "map/set `delete` is supported only on identifier receivers (other backends would evaluate the receiver twice)",
                        ));
                    }
                    Ok(Expression {
                        id: format!("{span:?}"),
                        span,
                        kind: ExpressionKind::CollectionDelete {
                            collection: Box::new(self.lower_expression(target)?),
                            value: Box::new(self.lower_expression(arguments[0])?),
                            set: is_set,
                        },
                    })
                }
                other => Err(location(
                    self.file,
                    callee,
                    format!(
                        "`{other}` on a Map/Set is not modeled: only `has`, `size`, (for maps) `get` and statement-position `set`, (for sets) statement-position `add`, `delete`, and statement-position `clear` are supported (iteration order is not represented)"
                    ),
                )),
            };
        }
        let is_user_type = self.receiver_type(target).is_some_and(|ty| match ty.kind {
            TypeRefKind::Named(_) => true,
            TypeRefKind::Generic { base, .. } => matches!(base.kind, TypeRefKind::Named(_)),
            _ => false,
        });
        if !is_user_type {
            return Err(location(
                self.file,
                callee,
                format!(
                    "method call on `{receiver_name}` is unsupported: only user-defined class or interface receivers are modeled"
                ),
            ));
        }
        let arguments = node
            .child_by_field_name("arguments")
            .ok_or_else(|| location(self.file, node, "call expression has no arguments"))?;
        let mut cursor = arguments.walk();
        let mut lowered = Vec::new();
        for argument in arguments.named_children(&mut cursor) {
            lowered.push(self.lower_expression(argument)?);
        }
        let callee_span = source_span(&self.file.path, callee);
        let target = self.lower_expression(target)?;
        Ok(Expression {
            id: format!("{span:?}"),
            span,
            kind: ExpressionKind::Call {
                callee: Box::new(Expression {
                    id: format!("{callee_span:?}"),
                    span: callee_span,
                    kind: ExpressionKind::Member {
                        target: Box::new(target),
                        member: text(self.file, method).trim().to_string(),
                    },
                }),
                arguments: lowered,
            },
        })
    }

    fn lower_expression(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<Expression, ProjectError> {
        let span = source_span(&self.file.path, node);
        let id = format!("{span:?}");
        let kind = match node.kind() {
            "parenthesized_expression" => {
                let child = node
                    .named_child(0)
                    .ok_or_else(|| location(self.file, node, "empty parenthesized expression"))?;
                return self.lower_expression(child);
            }
            "number" => {
                let value = text(self.file, node).trim().to_string();
                ExpressionKind::Literal {
                    value: LiteralValue::Float(value),
                }
            }
            "string" => {
                let value = serde_json::from_str::<String>(text(self.file, node).trim())
                    .map_err(|error| location(self.file, node, error.to_string()))?;
                ExpressionKind::Literal {
                    value: LiteralValue::String(value),
                }
            }
            "true" | "false" => ExpressionKind::Literal {
                value: LiteralValue::Boolean(node.kind() == "true"),
            },
            "null" => ExpressionKind::Literal {
                value: LiteralValue::Unit,
            },
            "identifier" => {
                let name = text(self.file, node).trim();
                let (declaration_id, _) = self.resolve_value(name).ok_or_else(|| {
                    location(self.file, node, format!("unresolved identifier `{name}`"))
                })?;
                ExpressionKind::Identifier { declaration_id }
            }
            "unary_expression" => {
                let operator_node = node
                    .child_by_field_name("operator")
                    .ok_or_else(|| location(self.file, node, "unary expression has no operator"))?;
                let argument = node
                    .child_by_field_name("argument")
                    .ok_or_else(|| location(self.file, node, "unary expression has no argument"))?;
                match (operator_node.kind(), argument.kind()) {
                    ("-", "number") => {
                        let value = format!("-{}", text(self.file, argument).trim());
                        ExpressionKind::Literal {
                            value: LiteralValue::Float(value),
                        }
                    }
                    ("-", _) => ExpressionKind::Unary {
                        operator: UnaryOperator::Negate,
                        operand: Box::new(self.lower_expression(argument)?),
                    },
                    ("!", _) => {
                        // `![]` is false in JavaScript but true in Python: refuse
                        // collection truthiness for the same reason conditions do.
                        if self.expression_type(argument).is_some_and(|ty| {
                            matches!(
                                ty.kind,
                                TypeRefKind::Array(_)
                                    | TypeRefKind::Map { .. }
                                    | TypeRefKind::Set(_)
                            )
                        }) {
                            return Err(location(
                                self.file,
                                argument,
                                "array/collection truthiness differs between TypeScript and the target languages",
                            ));
                        }
                        ExpressionKind::Unary {
                            operator: UnaryOperator::Not,
                            operand: Box::new(self.lower_expression(argument)?),
                        }
                    }
                    (other, _) => {
                        return Err(location(
                            self.file,
                            operator_node,
                            format!("unsupported unary operator `{other}`"),
                        ))
                    }
                }
            }
            "binary_expression" => {
                let left = node.child_by_field_name("left").ok_or_else(|| {
                    location(self.file, node, "binary expression has no left operand")
                })?;
                let right = node.child_by_field_name("right").ok_or_else(|| {
                    location(self.file, node, "binary expression has no right operand")
                })?;
                let operator_node = node.child_by_field_name("operator").ok_or_else(|| {
                    location(self.file, node, "binary expression has no operator")
                })?;
                let operator = match operator_node.kind() {
                    "+" => BinaryOperator::Add,
                    "-" => BinaryOperator::Subtract,
                    "*" => BinaryOperator::Multiply,
                    "/" => BinaryOperator::Divide,
                    "%" => BinaryOperator::Remainder,
                    "===" | "==" => BinaryOperator::Equal,
                    "!==" | "!=" => BinaryOperator::NotEqual,
                    "<" => BinaryOperator::LessThan,
                    "<=" => BinaryOperator::LessThanOrEqual,
                    ">" => BinaryOperator::GreaterThan,
                    ">=" => BinaryOperator::GreaterThanOrEqual,
                    "&&" => BinaryOperator::And,
                    "||" => BinaryOperator::Or,
                    other => {
                        return Err(location(
                            self.file,
                            operator_node,
                            format!("unsupported binary operator `{other}`"),
                        ))
                    }
                };
                // `&&`/`||` return an operand, so operand truthiness matters
                // exactly as it does for conditions: refuse collections whose
                // emptiness changes the result between JavaScript and Python.
                if matches!(operator, BinaryOperator::And | BinaryOperator::Or) {
                    self.ensure_condition_supported(left)?;
                    self.ensure_condition_supported(right)?;
                }
                // JavaScript `%` coerces strings and booleans to numbers; no
                // target preserves that (Python `%` on a string is formatting).
                if matches!(operator, BinaryOperator::Remainder) {
                    let non_numeric = |node| {
                        self.expression_type(node).is_some_and(|ty| {
                            matches!(
                                ty.kind,
                                TypeRefKind::Primitive(PrimitiveType::String)
                                    | TypeRefKind::Primitive(PrimitiveType::Boolean)
                            )
                        })
                    };
                    if non_numeric(left) || non_numeric(right) {
                        return Err(location(
                            self.file,
                            node,
                            "`%` on strings or booleans has no semantics-preserving IR representation",
                        ));
                    }
                }
                // JavaScript coerces the non-string side of `+` differently
                // from every target ("v" + 2 is "v2", but Python gives "v2.0",
                // Rust formats numbers its own way, and booleans/null differ
                // too). Only string+string concatenation is equivalent.
                if matches!(operator, BinaryOperator::Add) {
                    let is_string = |node| {
                        self.expression_type(node).is_some_and(|ty| {
                            matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::String))
                        })
                    };
                    if is_string(left) != is_string(right) {
                        return Err(location(
                            self.file,
                            node,
                            "string concatenation with a non-string operand has no target representation",
                        ));
                    }
                }
                // `===`/`!==` compare object identity in JavaScript while the
                // targets compare values, and `==`/`!=` coerce mixed types.
                // Only equalities whose JavaScript result is preserved convert.
                let loose = matches!(operator_node.kind(), "==" | "!=");
                let strict = matches!(operator_node.kind(), "===" | "!==");
                if loose || strict {
                    let left_ty = self.expression_type(left);
                    let right_ty = self.expression_type(right);
                    let is_null = |ty: &Option<TypeRef>| {
                        ty.as_ref().is_some_and(|ty| {
                            matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Unit))
                        })
                    };
                    if is_null(&left_ty) != is_null(&right_ty) {
                        let other = if is_null(&right_ty) {
                            &left_ty
                        } else {
                            &right_ty
                        };
                        if !other
                            .as_ref()
                            .is_some_and(|ty| matches!(ty.kind, TypeRefKind::Optional(_)))
                        {
                            return Err(location(
                                self.file,
                                node,
                                "comparing a non-optional value with null has no target representation",
                            ));
                        }
                    } else if loose {
                        let safe = matches!(
                            (&left_ty, &right_ty),
                            (Some(left), Some(right))
                                if matches!(
                                    (&left.kind, &right.kind),
                                    (
                                        TypeRefKind::Primitive(a),
                                        TypeRefKind::Primitive(b)
                                    ) if a == b
                                )
                        );
                        if !safe {
                            return Err(location(
                                self.file,
                                node,
                                "loose equality `==`/`!=` is only converted when both operands have the same known primitive type; use `===`/`!==`",
                            ));
                        }
                    } else if let (Some(left_ty), Some(right_ty)) = (&left_ty, &right_ty) {
                        if self.is_identity_only(left_ty) || self.is_identity_only(right_ty) {
                            return Err(location(
                                self.file,
                                node,
                                "identity equality on objects/arrays has no target representation (the targets compare values)",
                            ));
                        }
                        if let (TypeRefKind::Primitive(left), TypeRefKind::Primitive(right)) =
                            (&left_ty.kind, &right_ty.kind)
                        {
                            if left != right {
                                return Err(location(
                                    self.file,
                                    node,
                                    "strict equality on different primitive types has no target representation",
                                ));
                            }
                        }
                    }
                }
                ExpressionKind::Binary {
                    operator,
                    left: Box::new(self.lower_expression(left)?),
                    right: Box::new(self.lower_expression(right)?),
                }
            }
            "member_expression" => {
                let target = node
                    .child_by_field_name("object")
                    .ok_or_else(|| location(self.file, node, "member expression has no object"))?;
                let member = node.child_by_field_name("property").ok_or_else(|| {
                    location(self.file, node, "member expression has no property")
                })?;
                // `xs.length` on a value statically typed as an array.
                if text(self.file, member).trim() == "length"
                    && self
                        .receiver_type(target)
                        .is_some_and(|ty| matches!(ty.kind, TypeRefKind::Array(_)))
                {
                    let value = self.lower_expression(target)?;
                    return Ok(Expression {
                        id: format!("{:?}::length", source_span(&self.file.path, node)),
                        span: source_span(&self.file.path, node),
                        kind: ExpressionKind::Length {
                            value: Box::new(value),
                            float: true,
                        },
                    });
                }
                // `m.size` on a Map/Set is their element count; `length` is the
                // same IR operation and every backend renders it for collections.
                if text(self.file, member).trim() == "size"
                    && self.receiver_type(target).is_some_and(|ty| {
                        matches!(ty.kind, TypeRefKind::Map { .. } | TypeRefKind::Set(_))
                    })
                {
                    let value = self.lower_expression(target)?;
                    return Ok(Expression {
                        id: format!("{:?}::size", source_span(&self.file.path, node)),
                        span: source_span(&self.file.path, node),
                        kind: ExpressionKind::Length {
                            value: Box::new(value),
                            float: true,
                        },
                    });
                }
                // Any other member of a Map/Set is a builtin method or a
                // JavaScript property that the IR does not represent.
                if self.receiver_type(target).is_some_and(|ty| {
                    matches!(ty.kind, TypeRefKind::Map { .. } | TypeRefKind::Set(_))
                }) {
                    return Err(location(
                        self.file,
                        member,
                        format!(
                            "`{}` on a Map/Set is not modeled: only `size` and `has(...)` are supported",
                            text(self.file, member).trim()
                        ),
                    ));
                }
                // `Color.Red`: the object names an enum type, not a value.
                let enum_type = (target.kind() == "identifier")
                    .then(|| text(self.file, target).trim().to_string())
                    .filter(|name| self.resolve_value(name).is_none())
                    .and_then(|name| {
                        resolve_type_symbol(&name, self.types, self.imports, self.global_types)
                    })
                    .filter(|symbol| symbol.is_enum);
                let lowered_target = match enum_type {
                    Some(symbol) => Expression {
                        id: format!("{:?}::enum", source_span(&self.file.path, target)),
                        span: source_span(&self.file.path, target),
                        kind: ExpressionKind::Identifier {
                            declaration_id: symbol.declaration_id,
                        },
                    },
                    None => self.lower_expression(target)?,
                };
                ExpressionKind::Member {
                    target: Box::new(lowered_target),
                    member: text(self.file, member).trim().to_string(),
                }
            }
            "subscript_expression" => {
                if node.child_by_field_name("optional_chain").is_some() {
                    return Err(location(
                        self.file,
                        node,
                        "optional indexing is unsupported",
                    ));
                }
                let target = node
                    .child_by_field_name("object")
                    .ok_or_else(|| location(self.file, node, "subscript has no object"))?;
                let index = node
                    .child_by_field_name("index")
                    .ok_or_else(|| location(self.file, node, "subscript has no index"))?;
                if self.receiver_type(target).is_some_and(|ty| {
                    matches!(ty.kind, TypeRefKind::Map { .. } | TypeRefKind::Set(_))
                }) {
                    return Err(location(
                        self.file,
                        node,
                        "indexing a Map/Set is not modeled: JavaScript yields undefined for a missing map key while the targets raise or panic",
                    ));
                }
                ExpressionKind::Index {
                    target: Box::new(self.lower_expression(target)?),
                    index: Box::new(self.lower_expression(index)?),
                }
            }
            "call_expression" => {
                let callee = node
                    .child_by_field_name("function")
                    .ok_or_else(|| location(self.file, node, "call expression has no callee"))?;
                if callee.kind() == "member_expression" {
                    return self.lower_method_call(node, callee, span);
                }
                if callee.kind() != "identifier" {
                    return Err(location(
                        self.file,
                        callee,
                        "only calls to known named declarations are supported",
                    ));
                }
                let name = text(self.file, callee).trim();
                let (declaration_id, _) = self.resolve_value(name).ok_or_else(|| {
                    location(self.file, callee, format!("unresolved function `{name}`"))
                })?;
                let arguments = node
                    .child_by_field_name("arguments")
                    .ok_or_else(|| location(self.file, node, "call expression has no arguments"))?;
                let mut cursor = arguments.walk();
                let mut lowered = Vec::new();
                for argument in arguments.named_children(&mut cursor) {
                    lowered.push(self.lower_expression(argument)?);
                }
                ExpressionKind::Call {
                    callee: Box::new(Expression {
                        id: format!("{span:?}::callee"),
                        span: span.clone(),
                        kind: ExpressionKind::Identifier { declaration_id },
                    }),
                    arguments: lowered,
                }
            }
            "await_expression" => {
                let value = node
                    .named_child(0)
                    .ok_or_else(|| location(self.file, node, "await has no operand"))?;
                ExpressionKind::Await {
                    value: Box::new(self.lower_expression(value)?),
                }
            }
            "array" => {
                // A hole (`[1, , 3]`) is a real element (`undefined`) in
                // JavaScript and changes the length; the IR has no hole node,
                // so it must not be silently dropped.
                let mut previous_was_element = false;
                let mut all = node.walk();
                for child in node.children(&mut all) {
                    match child.kind() {
                        "[" | "]" => previous_was_element = false,
                        "," => {
                            if !previous_was_element {
                                return Err(location(
                                    self.file,
                                    child,
                                    "sparse arrays (holes) are unsupported",
                                ));
                            }
                            previous_was_element = false;
                        }
                        "comment" => {}
                        _ => previous_was_element = true,
                    }
                }
                let mut elements = Vec::new();
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.kind() == "comment" {
                        continue;
                    }
                    if child.kind() == "spread_element" {
                        return Err(location(
                            self.file,
                            child,
                            "spread elements are unsupported",
                        ));
                    }
                    elements.push(self.lower_expression(child)?);
                }
                ExpressionKind::Array { elements }
            }
            "object" => {
                let mut entries = Vec::new();
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    match child.kind() {
                        "pair" => {
                            let key = child.child_by_field_name("key").ok_or_else(|| {
                                location(self.file, child, "object entry has no key")
                            })?;
                            let key = match key.kind() {
                                "property_identifier" | "identifier" => {
                                    text(self.file, key).trim().to_string()
                                }
                                "string" => {
                                    serde_json::from_str::<String>(text(self.file, key).trim())
                                        .map_err(|error| {
                                            location(self.file, key, error.to_string())
                                        })?
                                }
                                other => {
                                    return Err(location(
                                        self.file,
                                        key,
                                        format!("unsupported object key `{other}`"),
                                    ))
                                }
                            };
                            let value = child.child_by_field_name("value").ok_or_else(|| {
                                location(self.file, child, "object entry has no value")
                            })?;
                            entries.push(ObjectEntry {
                                key,
                                value: self.lower_expression(value)?,
                            });
                        }
                        "shorthand_property_identifier" => {
                            let name = text(self.file, child).trim().to_string();
                            let (declaration_id, _) =
                                self.resolve_value(&name).ok_or_else(|| {
                                    location(
                                        self.file,
                                        child,
                                        format!("unresolved identifier `{name}`"),
                                    )
                                })?;
                            entries.push(ObjectEntry {
                                key: name,
                                value: Expression {
                                    id: format!(
                                        "{:?}::shorthand",
                                        source_span(&self.file.path, child)
                                    ),
                                    span: source_span(&self.file.path, child),
                                    kind: ExpressionKind::Identifier { declaration_id },
                                },
                            });
                        }
                        other => {
                            return Err(location(
                                self.file,
                                child,
                                format!("unsupported object member `{other}`"),
                            ))
                        }
                    }
                }
                ExpressionKind::Object { entries }
            }
            "new_expression" => {
                let callee = node.child_by_field_name("constructor").ok_or_else(|| {
                    location(self.file, node, "new expression has no constructor")
                })?;
                if callee.kind() != "identifier" {
                    return Err(location(
                        self.file,
                        callee,
                        "only named constructors are supported",
                    ));
                }
                let name = text(self.file, callee).trim();
                if matches!(name, "Map" | "Set") {
                    let arguments_node =
                        node.child_by_field_name("arguments").ok_or_else(|| {
                            location(self.file, node, "new expression has no arguments")
                        })?;
                    if arguments_node.named_child_count() > 0 {
                        return Err(location(
                            self.file,
                            node,
                            format!(
                                "`new {name}(...)` with initial entries is not modeled; only the empty constructor is supported"
                            ),
                        ));
                    }
                    // The declared type of the binding carries the instantiation;
                    // explicit type arguments must still resolve.
                    if let Some(type_arguments) = node.child_by_field_name("type_arguments") {
                        let mut type_cursor = type_arguments.walk();
                        for argument in type_arguments.named_children(&mut type_cursor) {
                            lower_type(
                                self.file,
                                argument,
                                self.types,
                                self.imports,
                                self.global_types,
                            )?;
                        }
                    }
                    return Ok(Expression {
                        id: format!("{span:?}"),
                        span,
                        kind: if name == "Map" {
                            ExpressionKind::Map {
                                entries: Vec::new(),
                            }
                        } else {
                            ExpressionKind::Set {
                                elements: Vec::new(),
                            }
                        },
                    });
                }
                let declaration_id = self
                    .resolve_value(name)
                    .map(|(id, _)| id)
                    .or_else(|| {
                        resolve_type_symbol(name, self.types, self.imports, self.global_types)
                            .map(|symbol| symbol.declaration_id)
                    })
                    .ok_or_else(|| {
                        location(
                            self.file,
                            callee,
                            format!("unresolved constructor `{name}`"),
                        )
                    })?;
                // Explicit type arguments must at least resolve; the declared type of the
                // binding carries the instantiation in the IR.
                if let Some(type_arguments) = node.child_by_field_name("type_arguments") {
                    let mut type_cursor = type_arguments.walk();
                    for argument in type_arguments.named_children(&mut type_cursor) {
                        lower_type(
                            self.file,
                            argument,
                            self.types,
                            self.imports,
                            self.global_types,
                        )?;
                    }
                }
                let arguments_node = node
                    .child_by_field_name("arguments")
                    .ok_or_else(|| location(self.file, node, "new expression has no arguments"))?;
                let mut cursor = arguments_node.walk();
                let mut arguments = Vec::new();
                for argument in arguments_node.named_children(&mut cursor) {
                    arguments.push(self.lower_expression(argument)?);
                }
                ExpressionKind::New {
                    callee: Box::new(Expression {
                        id: format!("{:?}::callee", source_span(&self.file.path, callee)),
                        span: source_span(&self.file.path, callee),
                        kind: ExpressionKind::Identifier { declaration_id },
                    }),
                    arguments,
                }
            }
            "ternary_expression" => {
                let condition = node
                    .child_by_field_name("condition")
                    .ok_or_else(|| location(self.file, node, "ternary has no condition"))?;
                let consequence = node
                    .child_by_field_name("consequence")
                    .ok_or_else(|| location(self.file, node, "ternary has no consequence"))?;
                let alternative = node
                    .child_by_field_name("alternative")
                    .ok_or_else(|| location(self.file, node, "ternary has no alternative"))?;
                ExpressionKind::Conditional {
                    condition: Box::new(self.lower_expression(condition)?),
                    then_value: Box::new(self.lower_expression(consequence)?),
                    else_value: Box::new(self.lower_expression(alternative)?),
                }
            }
            "as_expression" | "satisfies_expression" | "non_null_expression" => {
                let inner = node
                    .named_child(0)
                    .ok_or_else(|| location(self.file, node, "type assertion has no expression"))?;
                return self.lower_expression(inner);
            }
            "arrow_function" => {
                let mut parameters = Vec::new();
                let mut scope = BTreeMap::new();
                if let Some(parameters_node) = node.child_by_field_name("parameters") {
                    let mut cursor = parameters_node.walk();
                    for (index, parameter) in
                        parameters_node.named_children(&mut cursor).enumerate()
                    {
                        if parameter.kind() == "optional_parameter" {
                            return Err(location(
                                self.file,
                                parameter,
                                "optional arrow parameters are unsupported",
                            ));
                        }
                        if parameter.kind() != "required_parameter" {
                            return Err(location(
                                self.file,
                                parameter,
                                "only typed arrow parameters are supported",
                            ));
                        }
                        let pattern =
                            parameter.child_by_field_name("pattern").ok_or_else(|| {
                                location(self.file, parameter, "arrow parameter has no name")
                            })?;
                        if pattern.kind() != "identifier" {
                            return Err(location(
                                self.file,
                                pattern,
                                "only simple arrow parameters are supported",
                            ));
                        }
                        if parameter.child_by_field_name("value").is_some() {
                            return Err(location(
                                self.file,
                                parameter,
                                "default arrow parameter values are unsupported",
                            ));
                        }
                        let name = text(self.file, pattern).trim().to_string();
                        let ty = parameter.child_by_field_name("type").ok_or_else(|| {
                            location(
                                self.file,
                                parameter,
                                format!(
                                    "arrow parameter `{name}` requires an explicit type annotation"
                                ),
                            )
                        })?;
                        let ty =
                            lower_type(self.file, ty, self.types, self.imports, self.global_types)?;
                        let id = format!("{}::lambda::{index}::{name}", self.function_id);
                        scope.insert(name.clone(), (id.clone(), ty.clone()));
                        parameters.push(Parameter {
                            id,
                            name,
                            span: source_span(&self.file.path, pattern),
                            ty,
                        });
                    }
                } else if node.child_by_field_name("parameter").is_some() {
                    return Err(location(
                        self.file,
                        node,
                        "single arrow parameters require an explicit type annotation",
                    ));
                }
                let body = node
                    .child_by_field_name("body")
                    .ok_or_else(|| location(self.file, node, "arrow function has no body"))?;
                if body.kind() == "statement_block" {
                    return Err(location(
                        self.file,
                        body,
                        "block-bodied arrow functions are unsupported",
                    ));
                }
                self.scopes.push(scope);
                let body = self.lower_expression(body);
                self.scopes.pop();
                ExpressionKind::Lambda {
                    parameters,
                    body: Box::new(body?),
                }
            }
            "this" => {
                let (declaration_id, _) = self.resolve_value("this").ok_or_else(|| {
                    location(
                        self.file,
                        node,
                        "`this` is only supported inside class members",
                    )
                })?;
                ExpressionKind::Identifier { declaration_id }
            }
            other => {
                return Err(location(
                    self.file,
                    node,
                    format!("unsupported TypeScript expression `{other}`"),
                ))
            }
        };
        Ok(Expression { id, span, kind })
    }

    /// `x++`, `x--`, `x += e`, `x -= e`, `x *= e` as a plain assignment.
    fn lower_update(&mut self, node: tree_sitter::Node<'_>) -> Result<StatementKind, ProjectError> {
        let span = source_span(&self.file.path, node);
        let (target_node, operator, value_node) = if node.kind() == "update_expression" {
            let argument = node
                .child_by_field_name("argument")
                .ok_or_else(|| location(self.file, node, "update has no operand"))?;
            let operator = node
                .child_by_field_name("operator")
                .map(|operator| text(self.file, operator).trim().to_string())
                .unwrap_or_default();
            (argument, operator, None)
        } else {
            let left = node
                .child_by_field_name("left")
                .ok_or_else(|| location(self.file, node, "assignment has no target"))?;
            let operator = node
                .child_by_field_name("operator")
                .map(|operator| text(self.file, operator).trim().to_string())
                .unwrap_or_default();
            (left, operator, node.child_by_field_name("right"))
        };
        let operator = match operator.as_str() {
            "++" | "+=" => BinaryOperator::Add,
            "--" | "-=" => BinaryOperator::Subtract,
            "*=" => BinaryOperator::Multiply,
            "%=" => BinaryOperator::Remainder,
            other => {
                return Err(location(
                    self.file,
                    node,
                    format!("unsupported update operator `{other}`"),
                ))
            }
        };
        let target = self.lower_expression(target_node)?;
        let current = reid(self.lower_expression(target_node)?, "::read")
            .ok_or_else(|| location(self.file, target_node, "unsupported assignment target"))?;
        let operand = match value_node {
            Some(value) => self.lower_expression(value)?,
            None => Expression {
                id: format!("{span:?}::one"),
                span: span.clone(),
                kind: ExpressionKind::Literal {
                    value: LiteralValue::Float("1".to_string()),
                },
            },
        };
        Ok(StatementKind::Assignment {
            target,
            value: Expression {
                id: format!("{span:?}::update"),
                span,
                kind: ExpressionKind::Binary {
                    operator,
                    left: Box::new(current),
                    right: Box::new(operand),
                },
            },
        })
    }

    fn lower_for_statement(
        &mut self,
        node: tree_sitter::Node<'_>,
        id: &str,
    ) -> Result<StatementKind, ProjectError> {
        let span = source_span(&self.file.path, node);
        let mut statements = Vec::new();
        if let Some(initializer) = node.child_by_field_name("initializer") {
            if initializer.kind() != "empty_statement" {
                statements.push(self.lower_statement(initializer)?);
            }
        }
        let condition = match node.child_by_field_name("condition") {
            Some(condition) if condition.kind() != "empty_statement" => {
                let expression = if condition.kind() == "expression_statement" {
                    condition.named_child(0)
                } else {
                    Some(condition)
                };
                let expression = expression
                    .ok_or_else(|| location(self.file, condition, "empty for condition"))?;
                self.lower_expression(expression)?
            }
            _ => Expression {
                id: format!("{span:?}::true"),
                span: span.clone(),
                kind: ExpressionKind::Literal {
                    value: LiteralValue::Boolean(true),
                },
            },
        };
        let body_node = node
            .child_by_field_name("body")
            .ok_or_else(|| location(self.file, node, "for has no body"))?;
        let mut body = self.lower_statement(body_node)?;
        if let Some(increment) = node.child_by_field_name("increment") {
            if universal_core::statement_contains_loop_continue(&body) {
                return Err(location(
                    self.file,
                    node,
                    "`continue` in a three-clause `for` would skip the update clause in the targets",
                ));
            }
            let update = self.lower_update_or_assignment(increment, id)?;
            let mut inner = match body.kind {
                StatementKind::Block { statements } => statements,
                other => vec![Statement {
                    id: format!("{id}::body"),
                    span: body.span.clone(),
                    kind: other,
                }],
            };
            inner.push(update);
            body = Statement {
                id: format!("{id}::body-with-update"),
                span: body.span.clone(),
                kind: StatementKind::Block { statements: inner },
            };
        }
        statements.push(Statement {
            id: format!("{id}::while"),
            span: span.clone(),
            kind: StatementKind::While {
                condition,
                body: Box::new(body),
            },
        });
        Ok(StatementKind::Block { statements })
    }

    fn lower_update_or_assignment(
        &mut self,
        node: tree_sitter::Node<'_>,
        id: &str,
    ) -> Result<Statement, ProjectError> {
        let span = source_span(&self.file.path, node);
        let kind = if node.kind() == "assignment_expression" {
            let target = node
                .child_by_field_name("left")
                .ok_or_else(|| location(self.file, node, "assignment has no target"))?;
            let value = node
                .child_by_field_name("right")
                .ok_or_else(|| location(self.file, node, "assignment has no value"))?;
            StatementKind::Assignment {
                target: self.lower_expression(target)?,
                value: self.lower_expression(value)?,
            }
        } else if matches!(
            node.kind(),
            "update_expression" | "augmented_assignment_expression"
        ) {
            self.lower_update(node)?
        } else {
            return Err(location(
                self.file,
                node,
                "the `for` update clause must be `i++`, `i--`, `i += n` or an assignment",
            ));
        };
        Ok(Statement {
            id: format!("{id}::update"),
            span,
            kind,
        })
    }

    fn lower_statement(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        let span = source_span(&self.file.path, node);
        let id = format!("{span:?}::stmt");
        let kind = match node.kind() {
            "statement_block" => {
                let mut statements = Vec::new();
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.kind() == "comment" {
                        continue;
                    }
                    statements.push(self.lower_statement(child)?);
                }
                StatementKind::Block { statements }
            }
            "return_statement" => {
                let value = node
                    .named_child(0)
                    .map(|child| self.lower_expression(child))
                    .transpose()?;
                StatementKind::Return { value }
            }
            "lexical_declaration" | "variable_declaration" => {
                let mut statements = Vec::new();
                // `const` bindings cannot be reassigned; `let`/`var` can.
                let mutable = node
                    .child(0)
                    .map(|token| token.kind() != "const")
                    .unwrap_or(true);
                let mut cursor = node.walk();
                for declarator in node.named_children(&mut cursor) {
                    if declarator.kind() != "variable_declarator" {
                        continue;
                    }
                    let name = declarator
                        .child_by_field_name("name")
                        .ok_or_else(|| location(self.file, declarator, "declarator has no name"))?;
                    if name.kind() != "identifier" {
                        return Err(location(
                            self.file,
                            name,
                            "only simple identifier bindings are supported",
                        ));
                    }
                    let name_text = text(self.file, name).trim().to_string();
                    let ty = declarator.child_by_field_name("type").ok_or_else(|| {
                        location(
                            self.file,
                            declarator,
                            format!("local `{name_text}` requires an explicit type annotation"),
                        )
                    })?;
                    let ty =
                        lower_type(self.file, ty, self.types, self.imports, self.global_types)?;
                    let value = declarator.child_by_field_name("value");
                    // A structural object literal is a Python dict in the target;
                    // it is only meaningful for map-typed bindings. A class type
                    // must be constructed with `new`.
                    if let Some(value) = value {
                        if value.kind() == "object" && !matches!(ty.kind, TypeRefKind::Map { .. }) {
                            return Err(location(
                                self.file,
                                value,
                                "object literals are only supported for map-typed bindings; construct a class with `new`",
                            ));
                        }
                    }
                    let initializer = value
                        .map(|value| self.lower_expression(value))
                        .transpose()?;
                    let binding_id = format!(
                        "{}::local::{}::{name_text}",
                        self.function_id, self.next_local
                    );
                    self.next_local += 1;
                    self.scopes
                        .last_mut()
                        .expect("function scope exists")
                        .insert(name_text.clone(), (binding_id.clone(), ty.clone()));
                    let binding = LocalBinding {
                        id: binding_id.clone(),
                        name: name_text,
                        span: source_span(&self.file.path, name),
                        ty: Some(ty),
                        mutable,
                    };
                    statements.push(Statement {
                        id: format!("{binding_id}::stmt"),
                        span: source_span(&self.file.path, declarator),
                        kind: StatementKind::Let {
                            binding,
                            initializer,
                        },
                    });
                }
                StatementKind::Block { statements }
            }
            "if_statement" => {
                let condition = node
                    .child_by_field_name("condition")
                    .ok_or_else(|| location(self.file, node, "if statement has no condition"))?;
                self.ensure_condition_supported(condition)?;
                let consequence = node
                    .child_by_field_name("consequence")
                    .ok_or_else(|| location(self.file, node, "if statement has no consequence"))?;
                let alternative = node.child_by_field_name("alternative");
                self.scopes.push(BTreeMap::new());
                let then_branch = self.lower_statement(consequence)?;
                self.scopes.pop();
                let else_branch = match alternative {
                    Some(alternative) => {
                        self.scopes.push(BTreeMap::new());
                        let branch = if alternative.kind() == "else_clause" {
                            let inner = alternative.named_child(0).ok_or_else(|| {
                                location(self.file, alternative, "else clause is empty")
                            })?;
                            self.lower_statement(inner)?
                        } else {
                            self.lower_statement(alternative)?
                        };
                        self.scopes.pop();
                        Some(Box::new(branch))
                    }
                    None => None,
                };
                StatementKind::If {
                    condition: self.lower_expression(condition)?,
                    then_branch: Box::new(then_branch),
                    else_branch,
                }
            }
            "while_statement" => {
                let condition = node
                    .child_by_field_name("condition")
                    .ok_or_else(|| location(self.file, node, "while statement has no condition"))?;
                self.ensure_condition_supported(condition)?;
                let body = node
                    .child_by_field_name("body")
                    .ok_or_else(|| location(self.file, node, "while statement has no body"))?;
                self.scopes.push(BTreeMap::new());
                let body = self.lower_statement(body)?;
                self.scopes.pop();
                StatementKind::While {
                    condition: self.lower_expression(condition)?,
                    body: Box::new(body),
                }
            }
            "for_in_statement" => {
                let operator = node
                    .child_by_field_name("operator")
                    .map(|operator| operator.kind().to_string());
                if operator.as_deref() != Some("of") {
                    return Err(location(
                        self.file,
                        node,
                        "only `for ... of` iteration is supported",
                    ));
                }
                let left = node
                    .child_by_field_name("left")
                    .ok_or_else(|| location(self.file, node, "for-of has no binding"))?;
                let right = node
                    .child_by_field_name("right")
                    .ok_or_else(|| location(self.file, node, "for-of has no iterable"))?;
                // A Map yields [key, value] pairs (not representable) and a Set's
                // iteration order is insertion order, which no target preserves.
                if self.receiver_type(right).is_some_and(|ty| {
                    matches!(ty.kind, TypeRefKind::Map { .. } | TypeRefKind::Set(_))
                }) {
                    return Err(location(
                        self.file,
                        right,
                        "iterating a Map/Set directly is not modeled: Map yields entry pairs and Set iteration order is not preserved by the targets",
                    ));
                }
                let body = node
                    .child_by_field_name("body")
                    .ok_or_else(|| location(self.file, node, "for-of has no body"))?;
                let name_node = match left.kind() {
                    "identifier" => left,
                    "lexical_declaration" | "variable_declaration" => {
                        let declarator = left.named_child(0).ok_or_else(|| {
                            location(self.file, left, "for-of declaration has no declarator")
                        })?;
                        declarator.child_by_field_name("name").ok_or_else(|| {
                            location(self.file, declarator, "for-of declarator has no name")
                        })?
                    }
                    _ => {
                        return Err(location(
                            self.file,
                            left,
                            "only simple identifier for-of bindings are supported",
                        ))
                    }
                };
                if name_node.kind() != "identifier" {
                    return Err(location(
                        self.file,
                        name_node,
                        "only simple identifier for-of bindings are supported",
                    ));
                }
                let name = text(self.file, name_node).trim().to_string();
                let mutable = match left.kind() {
                    "lexical_declaration" => left
                        .child(0)
                        .map(|token| token.kind() != "const")
                        .unwrap_or(true),
                    _ => true,
                };
                let iterable = self.lower_expression(right)?;
                let element_type = match &iterable.kind {
                    ExpressionKind::Identifier { declaration_id } => self
                        .scopes
                        .iter()
                        .rev()
                        .find_map(|scope| {
                            scope
                                .values()
                                .find(|(id, _)| id == declaration_id)
                                .map(|(_, ty)| ty.clone())
                        })
                        .and_then(|ty| match ty.kind {
                            TypeRefKind::Array(element) => Some(*element),
                            _ => None,
                        }),
                    _ => None,
                };
                let binding_id = format!("{}::foreach::{name}", self.function_id);
                self.scopes.push(BTreeMap::new());
                self.scopes
                    .last_mut()
                    .expect("function scope exists")
                    .insert(
                        name.clone(),
                        (
                            binding_id.clone(),
                            element_type.clone().unwrap_or(TypeRef {
                                span: source_span(&self.file.path, node),
                                kind: TypeRefKind::Primitive(PrimitiveType::Unit),
                            }),
                        ),
                    );
                let body = self.lower_statement(body)?;
                self.scopes.pop();
                StatementKind::ForEach {
                    binding: LocalBinding {
                        id: binding_id,
                        name,
                        span: source_span(&self.file.path, name_node),
                        ty: element_type,
                        mutable,
                    },
                    iterable,
                    body: Box::new(body),
                }
            }
            "expression_statement" => {
                let child = node
                    .named_child(0)
                    .ok_or_else(|| location(self.file, node, "empty expression statement"))?;
                if child.kind() == "assignment_expression" {
                    let target = child
                        .child_by_field_name("left")
                        .ok_or_else(|| location(self.file, child, "assignment has no target"))?;
                    let value = child
                        .child_by_field_name("right")
                        .ok_or_else(|| location(self.file, child, "assignment has no value"))?;
                    StatementKind::Assignment {
                        target: self.lower_expression(target)?,
                        value: self.lower_expression(value)?,
                    }
                } else if child.kind() == "call_expression" {
                    match self.map_set_statement(child)? {
                        Some(kind) => kind,
                        None => match self.set_add_statement(child)? {
                            Some(kind) => kind,
                            None => match self.collection_clear_statement(child)? {
                                Some(kind) => kind,
                                None => StatementKind::Expression {
                                    expression: self.lower_expression(child)?,
                                },
                            },
                        },
                    }
                } else if matches!(
                    child.kind(),
                    "update_expression" | "augmented_assignment_expression"
                ) {
                    self.lower_update(child)?
                } else {
                    return Err(location(
                        self.file,
                        child,
                        "only call or assignment expression statements are supported",
                    ));
                }
            }
            "for_statement" => {
                // `for (init; cond; update) body` becomes `{ init; while (cond) { body; update } }`.
                // A `continue` in the body would skip the update in the targets, so it is refused.
                self.scopes.push(BTreeMap::new());
                let result = self.lower_for_statement(node, &id);
                self.scopes.pop();
                result?
            }
            "throw_statement" => {
                let value = node
                    .named_child(0)
                    .ok_or_else(|| location(self.file, node, "throw has no value"))?;
                StatementKind::Throw {
                    value: self.lower_expression(value)?,
                }
            }
            "try_statement" => {
                let body = node
                    .child_by_field_name("body")
                    .ok_or_else(|| location(self.file, node, "try has no body"))?;
                let body = self.lower_statement(body)?;
                let catch = match node.child_by_field_name("handler") {
                    Some(handler) => {
                        self.scopes.push(BTreeMap::new());
                        let binding = match handler.child_by_field_name("parameter") {
                            Some(parameter) => {
                                if parameter.kind() != "identifier" {
                                    return Err(location(
                                        self.file,
                                        parameter,
                                        "only simple catch bindings are supported",
                                    ));
                                }
                                let name = text(self.file, parameter).trim().to_string();
                                let id = format!("{}::catch::{name}", self.function_id);
                                self.scopes.last_mut().expect("function scope").insert(
                                    name.clone(),
                                    (
                                        id.clone(),
                                        TypeRef {
                                            span: source_span(&self.file.path, parameter),
                                            kind: TypeRefKind::Primitive(PrimitiveType::Unit),
                                        },
                                    ),
                                );
                                Some(LocalBinding {
                                    id,
                                    name,
                                    span: source_span(&self.file.path, parameter),
                                    ty: None,
                                    mutable: true,
                                })
                            }
                            None => None,
                        };
                        let catch_body = handler
                            .child_by_field_name("body")
                            .ok_or_else(|| location(self.file, handler, "catch has no body"))?;
                        let catch_body = self.lower_statement(catch_body)?;
                        self.scopes.pop();
                        Some(CatchClause {
                            binding,
                            body: Box::new(catch_body),
                        })
                    }
                    None => None,
                };
                let finally = match node.child_by_field_name("finalizer") {
                    Some(finalizer) => {
                        let finally_body = finalizer
                            .child_by_field_name("body")
                            .ok_or_else(|| location(self.file, finalizer, "finally has no body"))?;
                        self.scopes.push(BTreeMap::new());
                        let finally_body = self.lower_statement(finally_body)?;
                        self.scopes.pop();
                        Some(Box::new(finally_body))
                    }
                    None => None,
                };
                StatementKind::Try {
                    body: Box::new(body),
                    catch,
                    finally,
                }
            }
            "switch_statement" => {
                let discriminant = node
                    .child_by_field_name("value")
                    .or_else(|| node.named_child(0))
                    .ok_or_else(|| location(self.file, node, "switch has no discriminant"))?;
                let discriminant = self.lower_expression(discriminant)?;
                let body = node
                    .child_by_field_name("body")
                    .or_else(|| node.named_child(node.named_child_count().saturating_sub(1) as u32))
                    .ok_or_else(|| location(self.file, node, "switch has no body"))?;
                let mut cases = Vec::new();
                let mut cursor = body.walk();
                for case in body.named_children(&mut cursor) {
                    match case.kind() {
                        "switch_case" => {
                            let test = case
                                .child_by_field_name("value")
                                .ok_or_else(|| location(self.file, case, "case has no value"))?;
                            let test = Some(self.lower_expression(test)?);
                            let statements = self.lower_switch_body(case)?;
                            cases.push(SwitchCase { test, statements });
                        }
                        "switch_default" => {
                            let statements = self.lower_switch_body(case)?;
                            cases.push(SwitchCase {
                                test: None,
                                statements,
                            });
                        }
                        other => {
                            return Err(location(
                                self.file,
                                case,
                                format!("unsupported switch member `{other}`"),
                            ))
                        }
                    }
                }
                StatementKind::Switch {
                    discriminant,
                    cases,
                }
            }
            "break_statement" => StatementKind::Break,
            "continue_statement" => StatementKind::Continue,
            other => {
                return Err(location(
                    self.file,
                    node,
                    format!("unsupported TypeScript statement `{other}`"),
                ))
            }
        };
        Ok(Statement { id, span, kind })
    }

    fn lower_switch_body(
        &mut self,
        case: tree_sitter::Node<'_>,
    ) -> Result<Vec<Statement>, ProjectError> {
        // `child_by_field_name("body")` yields only the FIRST statement of a case; take
        // every named child except the case value (and comments), flattening a lone block.
        let mut statements = Vec::new();
        let value_id = case
            .child_by_field_name("value")
            .map(|value| value.id())
            .unwrap_or(usize::MAX);
        let mut cursor = case.walk();
        for child in case.named_children(&mut cursor) {
            if child.id() == value_id || child.kind() == "comment" {
                continue;
            }
            if child.kind() == "statement_block" {
                let mut block_cursor = child.walk();
                for inner in child.named_children(&mut block_cursor) {
                    statements.push(self.lower_statement(inner)?);
                }
            } else {
                statements.push(self.lower_statement(child)?);
            }
        }
        Ok(statements)
    }
}

/// For a return annotation `Promise<T>` (optionally wrapped in a `type_annotation`),
/// returns the node of `T`.
fn promise_argument<'tree>(
    file: &ParsedFile,
    annotation: tree_sitter::Node<'tree>,
) -> Option<tree_sitter::Node<'tree>> {
    let mut node = annotation;
    if node.kind() == "type_annotation" {
        node = node.named_child(0)?;
    }
    if node.kind() != "generic_type" {
        return None;
    }
    let name = node.child_by_field_name("name")?;
    if text(file, name).trim() != "Promise" {
        return None;
    }
    let arguments = node.child_by_field_name("type_arguments")?;
    if arguments.named_child_count() != 1 {
        return None;
    }
    arguments.named_child(0)
}

/// Lowers `<T, U>` on a function or class into type parameters plus a type map in which
/// they resolve. Constraints and defaults are refused.
fn lower_type_parameters(
    file: &ParsedFile,
    node: tree_sitter::Node<'_>,
    declaration_id: &str,
    context: LoweringContext<'_>,
) -> Result<(Vec<TypeParameter>, BTreeMap<String, TypeSymbol>), ProjectError> {
    let mut local_types = context.types.clone();
    let mut type_parameters = Vec::new();
    if let Some(list) = node.child_by_field_name("type_parameters") {
        let mut cursor = list.walk();
        for parameter in list.named_children(&mut cursor) {
            let name_node = parameter
                .child_by_field_name("name")
                .ok_or_else(|| location(file, parameter, "type parameter has no name"))?;
            let mut bounds = Vec::new();
            let mut parameter_cursor = parameter.walk();
            for part in parameter.named_children(&mut parameter_cursor) {
                if part.id() == name_node.id() {
                    continue;
                }
                if part.kind() != "constraint" {
                    return Err(location(
                        file,
                        part,
                        "type parameter defaults are unsupported",
                    ));
                }
                // `T extends Shape`: the bound must name a user interface.
                let bound = part
                    .named_child(0)
                    .ok_or_else(|| location(file, part, "type parameter constraint has no type"))?;
                if !matches!(bound.kind(), "type_identifier" | "identifier") {
                    return Err(location(
                        file,
                        bound,
                        "only an interface name is supported as a type parameter constraint",
                    ));
                }
                let bound_name = text(file, bound).trim();
                let symbol = resolve_type_symbol(
                    bound_name,
                    context.types,
                    context.imports,
                    context.global_types,
                )
                .ok_or_else(|| {
                    location(
                        file,
                        bound,
                        format!("unresolved type parameter constraint `{bound_name}`"),
                    )
                })?;
                bounds.push(symbol.declaration_id);
            }
            let name = text(file, name_node).trim().to_string();
            let id = format!("{declaration_id}::type_param::{name}");
            local_types.insert(
                name.clone(),
                TypeSymbol {
                    declaration_id: id.clone(),
                    is_enum: false,
                },
            );
            type_parameters.push(TypeParameter {
                id,
                name,
                bounds,
                span: source_span(&file.path, parameter),
            });
        }
    }
    Ok((type_parameters, local_types))
}

fn lower_function(
    file: &ParsedFile,
    node: tree_sitter::Node<'_>,
    declaration_id: &str,
    context: LoweringContext<'_>,
    this_type: Option<&TypeRef>,
) -> Result<FunctionDeclaration, ProjectError> {
    let parameters_node = node
        .child_by_field_name("parameters")
        .ok_or_else(|| location(file, node, "function has no parameters"))?;
    // Unconstrained generic parameters become type symbols visible to this function only.
    let (type_parameters, local_types) =
        lower_type_parameters(file, node, declaration_id, context)?;
    let is_async = node
        .children(&mut node.walk())
        .any(|child| child.kind() == "async");
    let return_type = match node.child_by_field_name("return_type") {
        // `async f(): Promise<T>` is modeled as an async function returning `T`.
        Some(annotation) if is_async && promise_argument(file, annotation).is_some() => lower_type(
            file,
            promise_argument(file, annotation).expect("checked above"),
            &local_types,
            context.imports,
            context.global_types,
        )?,
        Some(node) => lower_type(
            file,
            node,
            &local_types,
            context.imports,
            context.global_types,
        )?,
        None => TypeRef {
            span: source_span(&file.path, node),
            kind: TypeRefKind::Primitive(PrimitiveType::Unit),
        },
    };
    let body = node.child_by_field_name("body");

    let mut lowering = FunctionLowering {
        classes: context.classes,
        file,
        function_id: declaration_id,
        types: &local_types,
        imports: context.imports,
        global_types: context.global_types,
        functions: context.functions,
        scopes: vec![BTreeMap::new()],
        next_local: 0,
    };
    let mut parameters = Vec::new();
    let mut cursor = parameters_node.walk();
    for (index, parameter) in parameters_node.named_children(&mut cursor).enumerate() {
        if !matches!(
            parameter.kind(),
            "required_parameter" | "optional_parameter"
        ) {
            return Err(location(
                file,
                parameter,
                "only simple typed parameters are supported",
            ));
        }
        if parameter.kind() == "optional_parameter" {
            return Err(location(
                file,
                parameter,
                "optional parameters are unsupported",
            ));
        }
        let pattern = parameter
            .child_by_field_name("pattern")
            .ok_or_else(|| location(file, parameter, "parameter has no name"))?;
        if pattern.kind() != "identifier" {
            return Err(location(
                file,
                pattern,
                "only simple identifier parameters are supported",
            ));
        }
        // A default value is evaluated by the callee when the argument is
        // omitted/undefined; the IR has no default and dropping it changes the
        // function's contract, so it is refused like the Python frontend does.
        if parameter.child_by_field_name("value").is_some() {
            return Err(location(
                file,
                parameter,
                "default parameter values are unsupported",
            ));
        }
        let name = text(file, pattern).trim().to_string();
        let ty = parameter.child_by_field_name("type").ok_or_else(|| {
            location(
                file,
                parameter,
                format!("parameter `{name}` requires an explicit type annotation"),
            )
        })?;
        let ty = lower_type(
            file,
            ty,
            &local_types,
            context.imports,
            context.global_types,
        )?;
        let id = format!("{declaration_id}::param::{index}::{name}");
        lowering
            .scopes
            .last_mut()
            .expect("function scope exists")
            .insert(name.clone(), (id.clone(), ty.clone()));
        parameters.push(Parameter {
            id,
            name,
            span: source_span(&file.path, pattern),
            ty,
        });
    }
    if let Some(parameter_type) = this_type {
        let id = format!("{declaration_id}::this");
        lowering
            .scopes
            .last_mut()
            .expect("function scope exists")
            .insert("this".to_string(), (id.clone(), parameter_type.clone()));
        parameters.push(Parameter {
            id,
            name: "this".to_string(),
            span: parameter_type.span.clone(),
            ty: parameter_type.clone(),
        });
    }
    let body = match body {
        Some(body) => Some(lowering.lower_statement(body)?),
        None if node.kind() == "method_signature"
            || node
                .children(&mut node.walk())
                .any(|child| child.kind() == "abstract") =>
        {
            None
        }
        None => return Err(location(file, node, "function has no body")),
    };
    if node.child_by_field_name("return_type").is_none()
        && body
            .as_ref()
            .is_some_and(universal_core::statement_returns_value)
    {
        return Err(location(
            file,
            node,
            "function returns a value but has no return type annotation",
        ));
    }
    Ok(FunctionDeclaration {
        type_parameters,
        async_: node
            .children(&mut node.walk())
            .any(|child| child.kind() == "async"),
        parameters,
        return_type,
        body,
    })
}

fn visibility_of(file: &ParsedFile, node: tree_sitter::Node<'_>) -> Visibility {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "accessibility_modifier" {
            return match text(file, child).trim() {
                "private" => Visibility::Private,
                "protected" => Visibility::Protected,
                _ => Visibility::Public,
            };
        }
    }
    Visibility::Public
}

fn lower_class(
    file: &ParsedFile,
    node: tree_sitter::Node<'_>,
    declaration_id: &str,
    context: LoweringContext<'_>,
) -> Result<ClassDeclaration, ProjectError> {
    let (type_parameters, class_types) =
        lower_type_parameters(file, node, declaration_id, context)?;
    let context = LoweringContext {
        types: &class_types,
        ..context
    };
    let mut extends = Vec::new();
    let mut implements = Vec::new();
    let mut heritage_cursor = node.walk();
    for child in node.children(&mut heritage_cursor) {
        if child.kind() != "class_heritage" {
            continue;
        }
        let mut cursor = child.walk();
        for clause in child.children(&mut cursor) {
            match clause.kind() {
                "extends_clause" => {
                    let base = clause
                        .child_by_field_name("value")
                        .or_else(|| clause.named_child(0));
                    if let Some(base) = base {
                        if !matches!(base.kind(), "identifier" | "type_identifier") {
                            return Err(location(
                                file,
                                base,
                                "only named base classes are supported",
                            ));
                        }
                        let name = text(file, base).trim();
                        let symbol = resolve_type_symbol(
                            name,
                            context.types,
                            context.imports,
                            context.global_types,
                        )
                        .ok_or_else(|| {
                            location(file, base, format!("unresolved base class `{name}`"))
                        })?;
                        extends.push(symbol.declaration_id);
                    }
                }
                "implements_clause" => {
                    let mut clause_cursor = clause.walk();
                    for base in clause.named_children(&mut clause_cursor) {
                        let name = text(file, base).trim();
                        let symbol = resolve_type_symbol(
                            name,
                            context.types,
                            context.imports,
                            context.global_types,
                        )
                        .ok_or_else(|| {
                            location(file, base, format!("unresolved implemented type `{name}`"))
                        })?;
                        implements.push(symbol.declaration_id);
                    }
                }
                _ => {}
            }
        }
    }
    let abstract_ = node
        .children(&mut node.walk())
        .any(|child| child.kind() == "abstract");

    let body = node
        .child_by_field_name("body")
        .ok_or_else(|| location(file, node, "class has no body"))?;
    let mut members = Vec::new();
    let mut cursor = body.walk();
    for member in body.named_children(&mut cursor) {
        match member.kind() {
            "method_definition" => {
                let name_node = member
                    .child_by_field_name("name")
                    .ok_or_else(|| location(file, member, "method has no name"))?;
                let name = text(file, name_node).trim().to_string();
                let visibility = visibility_of(file, member);
                let member_id = format!("{declaration_id}::member::{name}");
                let this_type = TypeRef {
                    span: source_span(&file.path, member),
                    kind: TypeRefKind::Named(declaration_id.to_string()),
                };
                let function = lower_function(file, member, &member_id, context, Some(&this_type))?;
                if !function.type_parameters.is_empty() {
                    return Err(location(
                        file,
                        member,
                        "generic methods are unsupported; only the class itself may be generic",
                    ));
                }
                if name == "constructor" {
                    let parameters = member
                        .child_by_field_name("parameters")
                        .ok_or_else(|| location(file, member, "constructor has no parameters"))?;
                    let mut parameter_cursor = parameters.walk();
                    for parameter in parameters.named_children(&mut parameter_cursor) {
                        let has_accessibility = parameter
                            .children(&mut parameter.walk())
                            .any(|child| child.kind() == "accessibility_modifier");
                        if parameter
                            .children(&mut parameter.walk())
                            .any(|child| child.kind() == "readonly")
                        {
                            return Err(location(
                                file,
                                parameter,
                                "readonly constructor parameter properties are unsupported",
                            ));
                        }
                        if !has_accessibility {
                            return Err(location(
                                file,
                                parameter,
                                "constructor parameters must be parameter properties with an accessibility modifier",
                            ));
                        }
                        let pattern = parameter
                            .child_by_field_name("pattern")
                            .ok_or_else(|| location(file, parameter, "parameter has no name"))?;
                        let name = text(file, pattern).trim().to_string();
                        let ty = parameter.child_by_field_name("type").ok_or_else(|| {
                            location(
                                file,
                                parameter,
                                format!("parameter property `{name}` requires a type annotation"),
                            )
                        })?;
                        let ty = lower_type(
                            file,
                            ty,
                            context.types,
                            context.imports,
                            context.global_types,
                        )?;
                        members.push(ClassMember {
                            id: format!("{declaration_id}::field::{name}"),
                            name,
                            span: source_span(&file.path, parameter),
                            visibility: visibility_of(file, parameter),
                            kind: ClassMemberKind::Field {
                                ty,
                                optional: false,
                            },
                        });
                    }
                    if function.body.as_ref().is_some_and(|body| {
                        !matches!(&body.kind, StatementKind::Block { statements } if statements.is_empty())
                    }) {
                        return Err(location(
                            file,
                            member,
                            "constructor bodies are unsupported; use typed parameter properties",
                        ));
                    }
                    members.push(ClassMember {
                        id: member_id,
                        name,
                        span: source_span(&file.path, member),
                        visibility,
                        kind: ClassMemberKind::Constructor(function),
                    });
                } else {
                    members.push(ClassMember {
                        id: member_id,
                        name,
                        span: source_span(&file.path, member),
                        visibility,
                        kind: ClassMemberKind::Method(function),
                    });
                }
            }
            "public_field_definition" => {
                let name_node = member
                    .child_by_field_name("name")
                    .ok_or_else(|| location(file, member, "field has no name"))?;
                let name = text(file, name_node).trim().to_string();
                // The IR field carries a type but no initializer; dropping one
                // would silently change the constructed value.
                if member.child_by_field_name("value").is_some() {
                    return Err(location(
                        file,
                        member,
                        format!(
                            "field `{name}` has an initializer; assign it in the constructor instead"
                        ),
                    ));
                }
                let ty = member.child_by_field_name("type").ok_or_else(|| {
                    location(
                        file,
                        member,
                        format!("field `{name}` requires an explicit type annotation"),
                    )
                })?;
                let ty = lower_type(
                    file,
                    ty,
                    context.types,
                    context.imports,
                    context.global_types,
                )?;
                let optional = member
                    .children(&mut member.walk())
                    .any(|child| child.kind() == "?");
                members.push(ClassMember {
                    id: format!("{declaration_id}::field::{name}"),
                    name,
                    span: source_span(&file.path, member),
                    visibility: visibility_of(file, member),
                    kind: ClassMemberKind::Field { ty, optional },
                });
            }
            "comment" => {}
            other if member.is_named() => {
                return Err(location(
                    file,
                    member,
                    format!("unsupported class member `{other}`"),
                ))
            }
            _ => {}
        }
    }
    Ok(ClassDeclaration {
        type_parameters,
        abstract_,
        extends,
        implements,
        members,
    })
}

/// Field types of a class without lowering method bodies (for member-chain typing).
fn scan_class_fields(
    file: &ParsedFile,
    node: tree_sitter::Node<'_>,
    declaration_id: &str,
    context: LoweringContext<'_>,
) -> Result<BTreeMap<String, TypeRef>, ProjectError> {
    let (_, class_types) = lower_type_parameters(file, node, declaration_id, context)?;
    let mut fields = BTreeMap::new();
    let Some(body) = node.child_by_field_name("body") else {
        return Ok(fields);
    };
    let mut cursor = body.walk();
    for member in body.named_children(&mut cursor) {
        match member.kind() {
            "public_field_definition" => {
                let (Some(name), Some(ty)) = (
                    member.child_by_field_name("name"),
                    member.child_by_field_name("type"),
                ) else {
                    continue;
                };
                let ty = lower_type(
                    file,
                    ty,
                    &class_types,
                    context.imports,
                    context.global_types,
                )?;
                fields.insert(text(file, name).trim().to_string(), ty);
            }
            "method_definition" => {
                let is_constructor = member
                    .child_by_field_name("name")
                    .is_some_and(|name| text(file, name).trim() == "constructor");
                let Some(parameters) = member.child_by_field_name("parameters") else {
                    continue;
                };
                if !is_constructor {
                    continue;
                }
                let mut parameter_cursor = parameters.walk();
                for parameter in parameters.named_children(&mut parameter_cursor) {
                    let (Some(pattern), Some(ty)) = (
                        parameter.child_by_field_name("pattern"),
                        parameter.child_by_field_name("type"),
                    ) else {
                        continue;
                    };
                    let ty = lower_type(
                        file,
                        ty,
                        &class_types,
                        context.imports,
                        context.global_types,
                    )?;
                    fields.insert(text(file, pattern).trim().to_string(), ty);
                }
            }
            _ => {}
        }
    }
    Ok(fields)
}

/// Read TypeScript/TSX sources under `path` for the semantic frontend.
/// Bounded project configuration read from a `tsconfig.json` next to the sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TypeScriptProjectConfig {
    /// `compilerOptions.allowJs`; TypeScript's default is `false`, so plain
    /// JavaScript is only part of the project when the config opts in.
    allow_javascript: bool,
}

impl Default for TypeScriptProjectConfig {
    fn default() -> Self {
        Self {
            allow_javascript: true,
        }
    }
}

const MAX_TSCONFIG_BYTES: u64 = 2 * 1024 * 1024;

/// Reads `tsconfig.json` (JSON with comments, as TypeScript allows) and models
/// the options that change what this converter reads.
///
/// Options that only affect type checking or emit (`strict`, `target`,
/// `module`, `lib`, `types`, `declaration`, ...) are deliberately ignored: the
/// frontend neither type-checks nor emits, and relative module specifiers are
/// resolved by the same file-name probing either way. Options that *would*
/// change which file an import means, or which files are part of the project,
/// are refused explicitly instead of being silently ignored.
fn read_typescript_project_config(
    root: &std::path::Path,
) -> Result<TypeScriptProjectConfig, ProjectError> {
    let path = root.join("tsconfig.json");
    if !path.is_file() {
        return Ok(TypeScriptProjectConfig::default());
    }
    let metadata = std::fs::metadata(&path)?;
    if metadata.len() > MAX_TSCONFIG_BYTES {
        return Err(ProjectError::Scan(format!(
            "tsconfig.json exceeds the {MAX_TSCONFIG_BYTES}-byte limit"
        )));
    }
    let text = std::fs::read_to_string(&path)?;
    let value: serde_json::Value =
        serde_json::from_str(&strip_json_comments_and_trailing_commas(&text)).map_err(|error| {
            ProjectError::Unsupported(format!("tsconfig.json is not readable JSON: {error}"))
        })?;
    let object = value.as_object().ok_or_else(|| {
        ProjectError::Unsupported("tsconfig.json must contain a JSON object".to_string())
    })?;
    for key in ["extends", "files"] {
        if object.contains_key(key) {
            return Err(ProjectError::Unsupported(format!(
                "tsconfig.json `{key}` is not modeled; the converter reads this project's own configuration and every TypeScript file under the root"
            )));
        }
    }
    let allow_javascript = match object.get("compilerOptions") {
        None => false,
        Some(options) => {
            let options = options.as_object().ok_or_else(|| {
                ProjectError::Unsupported(
                    "tsconfig.json `compilerOptions` must be an object".to_string(),
                )
            })?;
            for (option, effect) in [
                ("baseUrl", "non-relative module resolution"),
                ("paths", "path-alias module resolution"),
                ("rootDirs", "merged virtual directories"),
                ("moduleSuffixes", "custom module suffix resolution"),
                ("noResolve", "imports are always resolved"),
            ] {
                if options.contains_key(option) {
                    return Err(ProjectError::Unsupported(format!(
                        "tsconfig.json compiler option `{option}` is not honored ({effect}); remove it or convert a project that does not rely on it"
                    )));
                }
            }
            options
                .get("allowJs")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
        }
    };
    Ok(TypeScriptProjectConfig { allow_javascript })
}

/// Strips `//` and `/* */` comments and trailing commas outside of strings, so
/// a JSONC `tsconfig.json` can be read by the strict JSON parser.
fn strip_json_comments_and_trailing_commas(text: &str) -> String {
    let mut without_comments = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;
    while let Some(character) = characters.next() {
        if in_string {
            without_comments.push(character);
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }
        match character {
            '"' => {
                in_string = true;
                without_comments.push(character);
            }
            '/' if characters.peek() == Some(&'/') => {
                for next in characters.by_ref() {
                    if next == '\n' {
                        without_comments.push('\n');
                        break;
                    }
                }
            }
            '/' if characters.peek() == Some(&'*') => {
                characters.next();
                let mut previous = '\0';
                for next in characters.by_ref() {
                    if previous == '*' && next == '/' {
                        break;
                    }
                    previous = next;
                }
            }
            _ => without_comments.push(character),
        }
    }
    // Remove trailing commas: `,` followed only by whitespace and `}`/`]`.
    let mut result = String::with_capacity(without_comments.len());
    let mut characters = without_comments.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;
    while let Some(character) = characters.next() {
        if in_string {
            result.push(character);
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }
        if character == '"' {
            in_string = true;
            result.push(character);
            continue;
        }
        if character == ',' {
            let mut lookahead = characters.clone();
            if let Some(next) = lookahead.by_ref().find(|next| !next.is_whitespace()) {
                if matches!(next, '}' | ']') {
                    continue;
                }
            }
        }
        result.push(character);
    }
    result
}

pub fn read_typescript_sources(
    path: &std::path::Path,
) -> Result<Vec<(String, Vec<u8>)>, ProjectError> {
    let root = crate::canonicalize_root(path)?;
    let config = read_typescript_project_config(&root)?;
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
                "TypeScript scan exceeds the {MAX_FILES} directory-entry limit"
            )));
        }
        let entry = entry.map_err(|error| ProjectError::Scan(error.to_string()))?;
        if entry.file_type().is_symlink() || !entry.file_type().is_file() {
            continue;
        }
        let extension = entry.path().extension().and_then(|value| value.to_str());
        if !matches!(extension, Some("ts" | "tsx" | "js" | "mjs")) {
            continue;
        }
        if matches!(extension, Some("js" | "mjs")) && !config.allow_javascript {
            // tsc does not include JavaScript unless `allowJs` is enabled.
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

/// Extract a bounded semantic IR from TypeScript/TSX sources.
pub fn extract_typescript_semantic_ir(
    sources: &[(String, Vec<u8>)],
) -> Result<SemanticIr, ProjectError> {
    let files = parse_sources(sources)?;
    if files.is_empty() {
        return Err(ProjectError::Scan(
            "no TypeScript or TSX source files were provided".to_string(),
        ));
    }
    check_module_forms(&files)?;
    let source_paths = files
        .iter()
        .map(|file| file.path.clone())
        .collect::<BTreeSet<_>>();
    let planned = plan_declarations(&files);

    // Register every exported declaration before lowering references.
    let mut symbols = BTreeMap::<String, BTreeMap<String, TypeSymbol>>::new();
    let mut function_symbols = BTreeMap::<String, BTreeMap<String, FunctionSymbol>>::new();
    let mut file_symbols = BTreeMap::<String, FileSymbols>::new();
    for file in &files {
        let imports = imports_for_file(file, &source_paths);
        let module = module_id(&file.path);
        let mut types = BTreeMap::new();
        let mut functions = BTreeMap::new();
        if let Some(entries) = planned.get(&file.path) {
            for (name, plan) in entries {
                match plan {
                    DeclarationPlan::Interface(_)
                    | DeclarationPlan::Alias(_)
                    | DeclarationPlan::Enum(_) => {
                        types.insert(
                            name.clone(),
                            TypeSymbol {
                                declaration_id: declaration_id(&module, "type", name),
                                is_enum: matches!(plan, DeclarationPlan::Enum(_)),
                            },
                        );
                    }
                    DeclarationPlan::Function(_) => {
                        functions.insert(
                            name.clone(),
                            FunctionSymbol {
                                declaration_id: declaration_id(&module, "function", name),
                            },
                        );
                    }
                    DeclarationPlan::Class(_) => {
                        types.insert(
                            name.clone(),
                            TypeSymbol {
                                declaration_id: declaration_id(&module, "class", name),
                                is_enum: false,
                            },
                        );
                    }
                }
            }
        }
        symbols.insert(file.path.clone(), types);
        function_symbols.insert(file.path.clone(), functions);
        file_symbols.insert(file.path.clone(), FileSymbols { imports });
    }
    let global_types = symbols
        .iter()
        .flat_map(|(source, types)| {
            types
                .iter()
                .map(move |(name, symbol)| ((source.clone(), name.clone()), symbol.clone()))
        })
        .collect::<BTreeMap<_, _>>();
    let global_functions = function_symbols
        .iter()
        .flat_map(|(source, functions)| {
            functions
                .iter()
                .map(move |(name, symbol)| ((source.clone(), name.clone()), symbol.clone()))
        })
        .collect::<BTreeMap<_, _>>();

    // Pre-pass: field types of every class, so member chains can be typed.
    let mut class_table = ClassTable::default();
    for file in &files {
        let file_types = symbols.get(&file.path).cloned().unwrap_or_default();
        let imports = file_symbols
            .get(&file.path)
            .map(|symbols| &symbols.imports)
            .cloned()
            .unwrap_or_default();
        let empty_functions = BTreeMap::new();
        let empty_table = ClassTable::default();
        if let Some(entries) = planned.get(&file.path) {
            for (name, plan) in entries {
                if let DeclarationPlan::Function(node) = plan {
                    let is_async = node
                        .children(&mut node.walk())
                        .any(|child| child.kind() == "async");
                    if is_async || node.child_by_field_name("type_parameters").is_some() {
                        continue;
                    }
                    if let Some(annotation) = node.child_by_field_name("return_type") {
                        // Annotation nodes wrap the type; unwrap `: T`.
                        let inner = if annotation.kind() == "type_annotation" {
                            annotation.named_child(0)
                        } else {
                            Some(annotation)
                        };
                        if let Some(inner) = inner {
                            if let Ok(ty) =
                                lower_type(file, inner, &file_types, &imports, &global_types)
                            {
                                class_table.returns.insert(
                                    declaration_id(&module_id(&file.path), "function", name),
                                    ty,
                                );
                            }
                        }
                    }
                }
                if let DeclarationPlan::Class(node) = plan {
                    let id = declaration_id(&module_id(&file.path), "class", name);
                    let fields = scan_class_fields(
                        file,
                        *node,
                        &id,
                        LoweringContext {
                            classes: &empty_table,
                            types: &file_types,
                            imports: &imports,
                            global_types: &global_types,
                            functions: &empty_functions,
                        },
                    )?;
                    class_table.fields.insert(id, fields);
                }
            }
        }
    }

    let mut modules = Vec::new();
    for file in &files {
        let file_types = symbols.get(&file.path).cloned().unwrap_or_default();
        let imports = file_symbols
            .get(&file.path)
            .map(|symbols| &symbols.imports)
            .cloned()
            .unwrap_or_default();
        let mut file_functions = function_symbols
            .get(&file.path)
            .cloned()
            .unwrap_or_default();
        for (local_name, import) in &imports {
            if let Some(source) = &import.resolved_source_id {
                if let Some(symbol) =
                    global_functions.get(&(source.clone(), import.imported_name.clone()))
                {
                    file_functions.insert(local_name.clone(), symbol.clone());
                }
            }
        }
        let mut declarations = Vec::new();
        if let Some(entries) = planned.get(&file.path) {
            for (name, plan) in entries {
                match plan {
                    DeclarationPlan::Interface(node) if interface_has_methods(*node) => {
                        let id = declaration_id(&module_id(&file.path), "type", name);
                        let interface = lower_interface_methods(
                            file,
                            *node,
                            &id,
                            LoweringContext {
                                classes: &class_table,
                                types: &file_types,
                                imports: &imports,
                                global_types: &global_types,
                                functions: &file_functions,
                            },
                        )?;
                        declarations.push(Declaration {
                            id,
                            name: name.clone(),
                            span: source_span(&file.path, *node),
                            kind: DeclarationKind::Interface(Box::new(interface)),
                        });
                    }
                    DeclarationPlan::Interface(node) => {
                        let id = declaration_id(&module_id(&file.path), "type", name);
                        let fields = lower_interface_fields(
                            file,
                            *node,
                            &id,
                            &file_types,
                            &imports,
                            &global_types,
                        )?;
                        declarations.push(Declaration {
                            id,
                            name: name.clone(),
                            span: source_span(&file.path, *node),
                            kind: DeclarationKind::Type(TypeDeclaration {
                                definition: TypeDefinition::Struct { fields },
                            }),
                        });
                    }
                    DeclarationPlan::Alias(node) => {
                        let value = node
                            .child_by_field_name("value")
                            .ok_or_else(|| location(file, *node, "type alias has no value"))?;
                        let target = lower_type(file, value, &file_types, &imports, &global_types)?;
                        let id = declaration_id(&module_id(&file.path), "type", name);
                        declarations.push(Declaration {
                            id,
                            name: name.clone(),
                            span: source_span(&file.path, *node),
                            kind: DeclarationKind::Type(TypeDeclaration {
                                definition: TypeDefinition::Alias { target },
                            }),
                        });
                    }
                    DeclarationPlan::Enum(node) => {
                        let id = declaration_id(&module_id(&file.path), "type", name);
                        let variants = lower_enum_variants(file, *node, &id)?;
                        declarations.push(Declaration {
                            id,
                            name: name.clone(),
                            span: source_span(&file.path, *node),
                            kind: DeclarationKind::Type(TypeDeclaration {
                                definition: TypeDefinition::Enum { variants },
                            }),
                        });
                    }
                    DeclarationPlan::Function(node) => {
                        let id = declaration_id(&module_id(&file.path), "function", name);
                        let function = lower_function(
                            file,
                            *node,
                            &id,
                            LoweringContext {
                                classes: &class_table,
                                types: &file_types,
                                imports: &imports,
                                global_types: &global_types,
                                functions: &file_functions,
                            },
                            None,
                        )?;
                        declarations.push(Declaration {
                            id,
                            name: name.clone(),
                            span: source_span(&file.path, *node),
                            kind: DeclarationKind::Function(Box::new(function)),
                        });
                    }
                    DeclarationPlan::Class(node) => {
                        let id = declaration_id(&module_id(&file.path), "class", name);
                        let class = lower_class(
                            file,
                            *node,
                            &id,
                            LoweringContext {
                                classes: &class_table,
                                types: &file_types,
                                imports: &imports,
                                global_types: &global_types,
                                functions: &file_functions,
                            },
                        )?;
                        declarations.push(Declaration {
                            id,
                            name: name.clone(),
                            span: source_span(&file.path, *node),
                            kind: DeclarationKind::Class(Box::new(class)),
                        });
                    }
                }
            }
        }
        if declarations.is_empty() {
            continue;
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
        modules.push(SemanticModule {
            id: module_id(&file.path),
            name: file.path.clone(),
            span,
            declarations,
        });
    }

    let ir = SemanticIr {
        metadata: SemanticIrMetadata {
            schema_version: SEMANTIC_IR_SCHEMA_VERSION,
            ir_version: SEMANTIC_IR_VERSION.to_string(),
            source_language: "typescript".to_string(),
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
            "TypeScript frontend produced invalid semantic IR: {messages}"
        )));
    }
    Ok(ir)
}

fn interface_has_methods(node: tree_sitter::Node<'_>) -> bool {
    node.children(&mut node.walk())
        .any(|child| child.kind() == "extends_type_clause")
        || node.child_by_field_name("body").is_some_and(|body| {
            let mut cursor = body.walk();
            let found = body
                .children(&mut cursor)
                .any(|member| member.kind() == "method_signature");
            found
        })
}

fn lower_interface_methods(
    file: &ParsedFile,
    node: tree_sitter::Node<'_>,
    declaration_id: &str,
    context: LoweringContext<'_>,
) -> Result<InterfaceDeclaration, ProjectError> {
    let (type_parameters, local_types) =
        lower_type_parameters(file, node, declaration_id, context)?;
    let context = LoweringContext {
        classes: context.classes,
        types: &local_types,
        imports: context.imports,
        global_types: context.global_types,
        functions: context.functions,
    };
    let mut extends = Vec::new();
    for child in node.children(&mut node.walk()) {
        match child.kind() {
            "type_parameters" => {}
            "extends_type_clause" => {
                for base in child.named_children(&mut child.walk()) {
                    let name = text(file, base).trim();
                    let symbol = resolve_type_symbol(
                        name,
                        context.types,
                        context.imports,
                        context.global_types,
                    )
                    .ok_or_else(|| {
                        location(
                            file,
                            base,
                            format!("unresolved extended interface `{name}`"),
                        )
                    })?;
                    extends.push(symbol.declaration_id);
                }
            }
            _ => {}
        }
    }
    let body = node
        .child_by_field_name("body")
        .ok_or_else(|| location(file, node, "interface has no body"))?;
    let mut members = Vec::new();
    let mut cursor = body.walk();
    for member in body.children(&mut cursor) {
        match member.kind() {
            "comment" | "{" | "}" | ";" | "," => {}
            "method_signature" => {
                let name_node = member
                    .child_by_field_name("name")
                    .ok_or_else(|| location(file, member, "method has no name"))?;
                if name_node.kind() != "property_identifier" {
                    return Err(location(
                        file,
                        name_node,
                        "only plain method names are supported",
                    ));
                }
                let name = text(file, name_node).trim().to_string();
                if member
                    .children(&mut member.walk())
                    .any(|child| child.kind() == "?")
                {
                    return Err(location(file, member, "optional methods are unsupported"));
                }
                let member_id = format!("{declaration_id}::member::{name}");
                let function = lower_function(file, member, &member_id, context, None)?;
                members.push(ClassMember {
                    id: member_id,
                    name,
                    span: source_span(&file.path, member),
                    visibility: Visibility::Public,
                    kind: ClassMemberKind::Method(function),
                });
            }
            other => {
                return Err(location(
                    file,
                    member,
                    format!(
                        "interface member `{other}` cannot be mixed with method signatures; \
                         split data and behavior into separate interfaces"
                    ),
                ));
            }
        }
    }
    Ok(InterfaceDeclaration {
        type_parameters,
        extends,
        members,
    })
}

fn lower_interface_fields(
    file: &ParsedFile,
    node: tree_sitter::Node<'_>,
    declaration_id: &str,
    types: &BTreeMap<String, TypeSymbol>,
    imports: &BTreeMap<String, ImportSymbol>,
    global_types: &BTreeMap<(String, String), TypeSymbol>,
) -> Result<Vec<Field>, ProjectError> {
    let mut declaration_cursor = node.walk();
    for child in node.children(&mut declaration_cursor) {
        if matches!(child.kind(), "extends_type_clause" | "type_parameters") {
            return Err(location(
                file,
                child,
                format!("interface feature `{}` is unsupported", child.kind()),
            ));
        }
    }
    let body = node
        .child_by_field_name("body")
        .ok_or_else(|| location(file, node, "interface has no body"))?;
    let mut fields = Vec::new();
    let mut cursor = body.walk();
    for (index, member) in body.children(&mut cursor).enumerate() {
        if member.kind() == "comment"
            || member.kind() == "{"
            || member.kind() == "}"
            || member.kind() == ";"
        {
            continue;
        }
        if member.kind() != "property_signature" {
            return Err(location(
                file,
                member,
                format!("interface member `{}` is unsupported", member.kind()),
            ));
        }
        let name_node = member
            .child_by_field_name("name")
            .ok_or_else(|| location(file, member, "property has no name"))?;
        if name_node.kind() != "property_identifier" {
            return Err(location(
                file,
                name_node,
                "only plain property names are supported",
            ));
        }
        let name = text(file, name_node).trim().to_string();
        let optional = member
            .children(&mut member.walk())
            .any(|child| child.kind() == "?");
        if member
            .children(&mut member.walk())
            .any(|child| child.kind() == "readonly")
        {
            return Err(location(
                file,
                member,
                "readonly properties are unsupported",
            ));
        }
        let ty = member
            .child_by_field_name("type")
            .ok_or_else(|| location(file, member, "property has no type annotation"))?;
        let ty = lower_type(file, ty, types, imports, global_types)?;
        fields.push(Field {
            id: format!("{declaration_id}::field::{index}::{name}"),
            name,
            span: source_span(&file.path, member),
            ty,
            optional,
        });
    }
    Ok(fields)
}

fn lower_enum_variants(
    file: &ParsedFile,
    node: tree_sitter::Node<'_>,
    declaration_id: &str,
) -> Result<Vec<universal_core::EnumVariant>, ProjectError> {
    let body = node
        .child_by_field_name("body")
        .ok_or_else(|| location(file, node, "enum has no body"))?;
    let mut variants = Vec::new();
    let mut cursor = body.walk();
    for (index, member) in body.named_children(&mut cursor).enumerate() {
        if member.kind() != "property_identifier" && member.kind() != "enum_assignment" {
            return Err(location(
                file,
                member,
                format!("enum member `{}` is unsupported", member.kind()),
            ));
        }
        if member.kind() == "enum_assignment" {
            return Err(location(
                file,
                member,
                "explicit enum values are unsupported",
            ));
        }
        let name = text(file, member).trim().to_string();
        variants.push(universal_core::EnumVariant {
            id: format!("{declaration_id}::variant::{index}::{name}"),
            name,
            span: source_span(&file.path, member),
            fields: Vec::new(),
        });
    }
    Ok(variants)
}

/// Re-labels every node id with `suffix` so a second lowering of the same source node
/// (a compound assignment reads its target) keeps IR ids unique. Only the plain
/// place/value shapes a target can take are supported.
fn reid(mut expression: Expression, suffix: &str) -> Option<Expression> {
    expression.id.push_str(suffix);
    match &mut expression.kind {
        ExpressionKind::Identifier { .. } | ExpressionKind::Literal { .. } => {}
        ExpressionKind::Member { target, .. } => {
            let inner = std::mem::replace(&mut **target, placeholder());
            **target = reid(inner, suffix)?;
        }
        ExpressionKind::Index { target, index } => {
            let inner = std::mem::replace(&mut **target, placeholder());
            **target = reid(inner, suffix)?;
            let inner = std::mem::replace(&mut **index, placeholder());
            **index = reid(inner, suffix)?;
        }
        ExpressionKind::Binary { left, right, .. } => {
            let inner = std::mem::replace(&mut **left, placeholder());
            **left = reid(inner, suffix)?;
            let inner = std::mem::replace(&mut **right, placeholder());
            **right = reid(inner, suffix)?;
        }
        _ => return None,
    }
    Some(expression)
}

fn placeholder() -> Expression {
    Expression {
        id: String::new(),
        span: SourceSpan {
            source_id: String::new(),
            start_byte: 0,
            end_byte: 0,
        },
        kind: ExpressionKind::Literal {
            value: LiteralValue::Unit,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sources(files: &[(&str, &str)]) -> Vec<(String, Vec<u8>)> {
        files
            .iter()
            .map(|(path, contents)| ((*path).to_string(), contents.as_bytes().to_vec()))
            .collect()
    }

    #[test]
    fn extracts_interfaces_aliases_enums_and_functions_into_valid_ir() {
        let ir = extract_typescript_semantic_ir(&sources(&[(
            "models.ts",
            r#"export interface User { id: number; name: string; active?: boolean; }
export type Names = string[];
export enum Direction { Up, Down }
export function greet(user: User, times: number): string {
  const message: string = "hello";
  if (times > 0) {
    return message;
  }
  return message;
}
"#,
        )]))
        .unwrap();

        assert!(ir.validate().is_valid());
        let declarations = &ir.modules[0].declarations;
        assert_eq!(declarations.len(), 4);
        let user = declarations
            .iter()
            .find(|item| item.name == "User")
            .unwrap();
        match &user.kind {
            DeclarationKind::Type(TypeDeclaration {
                definition: TypeDefinition::Struct { fields },
            }) => assert_eq!(fields.len(), 3),
            other => panic!("unexpected User declaration: {other:?}"),
        }
        let names = declarations
            .iter()
            .find(|item| item.name == "Names")
            .unwrap();
        match &names.kind {
            DeclarationKind::Type(TypeDeclaration {
                definition: TypeDefinition::Alias { target },
            }) => assert!(matches!(target.kind, TypeRefKind::Array(_))),
            other => panic!("unexpected Names declaration: {other:?}"),
        }
        let direction = declarations
            .iter()
            .find(|item| item.name == "Direction")
            .unwrap();
        match &direction.kind {
            DeclarationKind::Type(TypeDeclaration {
                definition: TypeDefinition::Enum { variants },
            }) => assert_eq!(variants.len(), 2),
            other => panic!("unexpected Direction declaration: {other:?}"),
        }
        let greet = declarations
            .iter()
            .find(|item| item.name == "greet")
            .unwrap();
        let DeclarationKind::Function(function) = &greet.kind else {
            panic!("greet should be a function");
        };
        assert_eq!(function.parameters.len(), 2);
        assert!(function.body.is_some());

        let json = serde_json::to_value(&ir).unwrap();
        assert_eq!(SemanticIr::from_json_value(&json).unwrap(), ir);
    }

    #[test]
    fn resolves_imported_types_and_reports_unresolved_ones() {
        let ir = extract_typescript_semantic_ir(&sources(&[
            (
                "models.ts",
                "import type { Profile } from \"./profile\";\nexport function describe(profile: Profile): string {\n  return \"ok\";\n}\n",
            ),
            ("profile.ts", "export interface Profile { name: string; }\n"),
        ]))
        .unwrap();

        assert!(ir.validate().is_valid());
        let models = ir
            .modules
            .iter()
            .find(|module| module.name == "models.ts")
            .unwrap();
        let DeclarationKind::Function(function) = &models
            .declarations
            .iter()
            .find(|item| item.name == "describe")
            .unwrap()
            .kind
        else {
            panic!("describe should be a function");
        };
        assert!(matches!(
            &function.parameters[0].ty.kind,
            TypeRefKind::Named(id) if id == "module::profile.ts::type::Profile"
        ));

        let error = extract_typescript_semantic_ir(&sources(&[(
            "broken.ts",
            "export function f(value: Missing): string {\n  return \"x\";\n}\n",
        )]))
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("unresolved TypeScript type `Missing`"),
            "{error}"
        );
    }

    #[test]
    fn rejects_untyped_parameters_and_unsupported_statements_explicitly() {
        let error = extract_typescript_semantic_ir(&sources(&[(
            "untyped.ts",
            "export function f(value): string {\n  return \"x\";\n}\n",
        )]))
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("requires an explicit type annotation"),
            "{error}"
        );

        let error = extract_typescript_semantic_ir(&sources(&[(
            "loop.ts",
            "export function f(value: string): string {\n  do {} while (false);\n  return value;\n}\n",
        )]))
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("unsupported TypeScript statement"),
            "{error}"
        );
        assert!(error.contains("loop.ts:"), "{error}");
    }

    #[test]
    fn lowers_unions_for_each_assignment_unary_and_indexing() {
        let ir = extract_typescript_semantic_ir(&sources(&[(
            "extended.ts",
            r#"export interface Mixed { value: string | number; }
export function total(values: number[]): number {
  let sum: number = 0;
  for (const item of values) {
    sum = sum + item;
  }
  if (!(sum > 0)) {
    return 0 - sum;
  }
  return values[0];
}
"#,
        )]))
        .unwrap();

        assert!(ir.validate().is_valid());
        let declarations = &ir.modules[0].declarations;
        let mixed = declarations
            .iter()
            .find(|item| item.name == "Mixed")
            .unwrap();
        match &mixed.kind {
            DeclarationKind::Type(TypeDeclaration {
                definition: TypeDefinition::Struct { fields },
            }) => assert!(matches!(fields[0].ty.kind, TypeRefKind::Union(_))),
            other => panic!("unexpected Mixed declaration: {other:?}"),
        }
        let total = declarations
            .iter()
            .find(|item| item.name == "total")
            .unwrap();
        let DeclarationKind::Function(function) = &total.kind else {
            panic!("total should be a function");
        };
        let body = function.body.as_ref().unwrap();
        let StatementKind::Block { statements } = &body.kind else {
            panic!("function body should be a block");
        };
        assert!(statements
            .iter()
            .any(|statement| matches!(statement.kind, StatementKind::ForEach { .. })));
        assert!(statements
            .iter()
            .any(|statement| matches!(statement.kind, StatementKind::If { .. })));

        let json = serde_json::to_value(&ir).unwrap();
        assert_eq!(SemanticIr::from_json_value(&json).unwrap(), ir);
    }

    #[test]
    fn reads_tsconfig_allow_js_and_refuses_unhonored_options() {
        let root = std::env::temp_dir().join(format!(
            "universal-tsconfig-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("main.ts"),
            "export function f(n: number): number { return n; }\n",
        )
        .unwrap();
        std::fs::write(
            root.join("helper.js"),
            "/** @param {number} n */\nexport function g(n) { return n; }\n",
        )
        .unwrap();

        // No tsconfig: JavaScript is read as before.
        assert_eq!(read_typescript_sources(&root).unwrap().len(), 2);

        // A tsconfig is JSONC (comments, trailing commas); without `allowJs`
        // the .js file is not part of the project, matching tsc's default.
        std::fs::write(
            root.join("tsconfig.json"),
            "{\n  // a comment\n  \"compilerOptions\": { \"strict\": true, },\n}\n",
        )
        .unwrap();
        let sources = read_typescript_sources(&root).unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].0, "main.ts");

        // `allowJs` opts JavaScript back in.
        std::fs::write(
            root.join("tsconfig.json"),
            "{ \"compilerOptions\": { \"allowJs\": true } }\n",
        )
        .unwrap();
        assert_eq!(read_typescript_sources(&root).unwrap().len(), 2);

        // Path aliases would change which file an import means: refused.
        std::fs::write(
            root.join("tsconfig.json"),
            "{ \"compilerOptions\": { \"paths\": { \"@/*\": [\"src/*\"] } } }\n",
        )
        .unwrap();
        let error = read_typescript_sources(&root).unwrap_err();
        assert!(error.to_string().contains("paths"), "{error}");

        // An extended configuration is not resolved: refused, not ignored.
        std::fs::write(
            root.join("tsconfig.json"),
            "{ \"extends\": \"./base.json\" }\n",
        )
        .unwrap();
        let error = read_typescript_sources(&root).unwrap_err();
        assert!(error.to_string().contains("extends"), "{error}");

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn incremental_parse_reuse_never_changes_the_ir() {
        let first = "export function f(n: number): number {\n  return n + 1;\n}\n";
        let second = "export function f(n: number): number {\n  return n + 2;\n}\n\nexport function g(): number { return 1; }\n";
        let parse = |source: &str| {
            extract_typescript_semantic_ir(&sources(&[("m.ts", source)]))
                .map(|ir| serde_json::to_string(&ir).unwrap())
        };
        crate::clear_cached_parse_trees();
        parse(first).unwrap();
        // Same path, changed text: this parse starts from the first tree.
        let reused = parse(second).unwrap();
        crate::clear_cached_parse_trees();
        let cold = parse(second).unwrap();
        assert_eq!(reused, cold, "incremental reuse changed the IR");
        // Parsing again with the identical tree cached is also identical.
        assert_eq!(parse(second).unwrap(), cold);
    }

    #[test]
    fn changing_an_export_invalidates_dependent_modules() {
        let project = |shape: &str| {
            sources(&[
                ("shape.ts", shape),
                (
                    "main.ts",
                    "import { Shape } from \"./shape\";\nexport function f(s: Shape): number { return s.area(); }\n",
                ),
            ])
        };
        crate::clear_cached_parse_trees();
        let ok = extract_typescript_semantic_ir(&project(
            "export interface Shape { area(): number; }\n",
        ))
        .unwrap();
        // main.ts is unchanged, but the export it imports no longer exists.
        let error = extract_typescript_semantic_ir(&project(
            "export interface Renamed { area(): number; }\n",
        ))
        .unwrap_err();
        assert!(error.to_string().contains("Shape"), "{error}");
        // Restoring the export restores the identical IR.
        let restored = extract_typescript_semantic_ir(&project(
            "export interface Shape { area(): number; }\n",
        ))
        .unwrap();
        assert_eq!(
            serde_json::to_string(&ok).unwrap(),
            serde_json::to_string(&restored).unwrap()
        );
    }

    #[test]
    fn extracts_classes_with_members_heritage_and_this_resolution() {
        let ir = extract_typescript_semantic_ir(&sources(&[(
            "classes.ts",
            r#"export class Base { public id: number; }
export class Derived extends Base {
  private label: string;
  constructor(public count: number) {
  }
  public total(extra: number): number {
    const sum: number = extra + this.count;
    return sum;
  }
}
"#,
        )]))
        .unwrap();

        assert!(ir.validate().is_valid(), "{:?}", ir.validate().diagnostics);
        let declarations = &ir.modules[0].declarations;
        let derived = declarations
            .iter()
            .find(|item| item.name == "Derived")
            .unwrap();
        let DeclarationKind::Class(class) = &derived.kind else {
            panic!("Derived should be a class");
        };
        assert_eq!(class.extends.len(), 1);
        assert!(class.extends[0].ends_with("::class::Base"));
        assert!(class
            .members
            .iter()
            .any(|member| member.name == "count"
                && matches!(member.kind, ClassMemberKind::Field { .. })));
        assert!(class
            .members
            .iter()
            .any(|member| matches!(member.kind, ClassMemberKind::Constructor(_))));
        let method = class
            .members
            .iter()
            .find(|member| member.name == "total")
            .unwrap();
        let ClassMemberKind::Method(function) = &method.kind else {
            panic!("total should be a method");
        };
        assert!(function
            .parameters
            .iter()
            .any(|parameter| parameter.name == "this"));

        let json = serde_json::to_value(&ir).unwrap();
        assert_eq!(SemanticIr::from_json_value(&json).unwrap(), ir);
    }

    #[test]
    fn lowers_try_switch_collections_and_await() {
        let ir = extract_typescript_semantic_ir(&sources(&[(
            "control.ts",
            r#"export async function compute(value: number): number {
  return value;
}
export async function classify(value: number): number {
  const items: number[] = [1, 2];
  try {
    switch (value) {
      case 1:
        return items[0];
      default:
        return value;
    }
  } catch (error) {
    return -1;
  }
  return await compute(value);
}
"#,
        )]))
        .unwrap();

        assert!(ir.validate().is_valid(), "{:?}", ir.validate().diagnostics);
        let declarations = &ir.modules[0].declarations;
        let classify = declarations
            .iter()
            .find(|item| item.name == "classify")
            .unwrap();
        let DeclarationKind::Function(function) = &classify.kind else {
            panic!("classify should be a function");
        };
        assert!(function.async_);
        let body = function.body.as_ref().unwrap();
        let StatementKind::Block { statements } = &body.kind else {
            panic!("function body should be a block");
        };
        assert!(statements
            .iter()
            .any(|statement| matches!(statement.kind, StatementKind::Try { .. })));
        assert!(statements.iter().any(|statement| matches!(
            statement.kind,
            StatementKind::Return {
                value: Some(universal_core::Expression {
                    kind: universal_core::ExpressionKind::Await { .. },
                    ..
                })
            }
        )));
    }
}
