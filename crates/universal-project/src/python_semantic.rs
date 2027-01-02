//! Bounded Python-to-semantic-IR frontend.
//!
//! Python source is parsed directly with the MIT-licensed Tree-sitter Python
//! grammar; no Python interpreter is invoked for parsing. The supported subset
//! is statically analyzable: modules and packages, relative and resolvable
//! absolute imports, typed functions, classes with annotated fields,
//! `__init__`, instance methods, dataclasses, `Enum` classes, typed locals,
//! assignments, `if`/`elif`/`else`, `while`, `for ... in`, `break`, `continue`,
//! `return`, `raise`, literal `match`/`case` patterns, and expressions over
//! primitives, strings, lists, dictionaries with string keys, optionals, unions
//! and named types.
//!
//! Unsupported dynamic constructs (`eval`, `exec`, metaclasses, arbitrary
//! decorators, monkey-patching, descriptors, comprehensions, generators,
//! dynamic imports, untyped parameters, defaults, `*args`, keyword arguments)
//! are rejected with file, line, column and a reason rather than being dropped.

use std::collections::{BTreeMap, BTreeSet};
use universal_core::{
    BinaryOperator, CatchClause, ClassDeclaration, ClassMember, ClassMemberKind, Declaration,
    DeclarationKind, EnumVariant, Expression, ExpressionKind, FunctionDeclaration,
    InterfaceDeclaration, LiteralValue, LocalBinding, MapEntry, ObjectEntry, Parameter,
    PrimitiveType, SemanticIr, SemanticIrMetadata, SemanticModule, SourceSpan, Statement,
    StatementKind, SwitchCase, TypeDeclaration, TypeDefinition, TypeRef, TypeRefKind,
    UnaryOperator, Visibility, SEMANTIC_IR_SCHEMA_VERSION, SEMANTIC_IR_VERSION,
};

use crate::ProjectError;

const MAX_FILES: usize = 500_000;

struct PythonFile {
    path: String,
    source: Vec<u8>,
    tree: tree_sitter::Tree,
}

#[derive(Clone)]
struct TypeSymbol {
    declaration_id: String,
    /// False for enums, whose call syntax is a value lookup, not construction.
    constructible: bool,
    /// True for `Protocol` classes (IR interfaces).
    protocol: bool,
    /// A module-level `T = TypeVar("T")`; replaced by a scoped symbol inside generic
    /// functions and classes.
    type_var: bool,
    /// For a TypeVar: the name of its `bound=` Protocol, resolved when scoped.
    type_var_bound: Option<String>,
}

#[derive(Clone)]
struct FunctionSymbol {
    declaration_id: String,
}

#[derive(Clone)]
struct ImportSymbol {
    imported_name: String,
    resolved_source_id: Option<String>,
}

fn source_span(source_id: &str, node: tree_sitter::Node<'_>) -> SourceSpan {
    SourceSpan {
        source_id: source_id.to_string(),
        start_byte: node.start_byte() as u64,
        end_byte: node.end_byte() as u64,
    }
}

fn python_location(
    file: &PythonFile,
    node: tree_sitter::Node<'_>,
    message: impl AsRef<str>,
) -> ProjectError {
    let position = node.start_position();
    ProjectError::Unsupported(format!(
        "unsupported Python construct in {}:{}:{}: {}",
        file.path,
        position.row + 1,
        position.column + 1,
        message.as_ref()
    ))
}

fn text<'a>(file: &'a PythonFile, node: tree_sitter::Node<'_>) -> &'a str {
    node.utf8_text(&file.source).unwrap_or("")
}

fn module_id(path: &str) -> String {
    format!("module::{path}")
}

fn declaration_id(module: &str, kind: &str, name: &str) -> String {
    format!("{module}::{kind}::{name}")
}

fn parse_sources(sources: &[(String, Vec<u8>)]) -> Result<Vec<PythonFile>, ProjectError> {
    if sources.len() > MAX_FILES {
        return Err(ProjectError::Scan(format!(
            "Python input exceeds the {MAX_FILES} file limit"
        )));
    }
    let mut seen = BTreeSet::new();
    let mut files = Vec::new();
    for (path, source) in sources {
        if !seen.insert(path.to_lowercase()) {
            return Err(ProjectError::Scan(format!(
                "duplicate case-insensitive Python path: {path}"
            )));
        }
        if std::path::Path::new(path)
            .extension()
            .and_then(|value| value.to_str())
            != Some("py")
        {
            continue;
        }
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_python::LANGUAGE.into())
            .map_err(|error| ProjectError::Scan(error.to_string()))?;
        // Re-parse incrementally from this file's previous tree when cached.
        let tree = crate::parse_with_cached_tree(&mut parser, "python", path, source)
            .ok_or_else(|| ProjectError::Scan("Tree-sitter produced no syntax tree".to_string()))?;
        if crate::syntax_depth_exceeded(tree.root_node()) {
            return Err(ProjectError::Unsupported(format!(
                "Python nesting deeper than {} levels is unsupported: {path}",
                crate::MAX_SYNTAX_DEPTH
            )));
        }
        if tree.root_node().has_error() {
            return Err(ProjectError::Scan(format!(
                "Python syntax errors block semantic extraction: {path}"
            )));
        }
        files.push(PythonFile {
            path: path.clone(),
            source: source.clone(),
            tree,
        });
    }
    Ok(files)
}

fn resolve_module_file(module_path: &str, source_paths: &BTreeSet<String>) -> Option<String> {
    if module_path.is_empty() {
        return None;
    }
    let base = module_path.replace('.', "/");
    let candidates = if base.is_empty() {
        vec!["__init__.py".to_string(), "main.py".to_string()]
    } else {
        vec![format!("{base}.py"), format!("{base}/__init__.py")]
    };
    let mut matches = candidates
        .into_iter()
        .filter(|candidate| source_paths.contains(candidate));
    let resolved = matches.next()?;
    matches.next().is_none().then_some(resolved)
}

fn imports_for_file(
    file: &PythonFile,
    source_paths: &BTreeSet<String>,
) -> BTreeMap<String, ImportSymbol> {
    let mut imports = BTreeMap::new();
    let mut cursor = file.tree.root_node().walk();
    for statement in file.tree.root_node().children(&mut cursor) {
        match statement.kind() {
            "import_statement" => {
                let mut inner = statement.walk();
                for name in statement.named_children(&mut inner) {
                    if name.kind() != "dotted_name" {
                        continue;
                    }
                    let module_path = text(file, name).trim().to_string();
                    let local = module_path
                        .rsplit('.')
                        .next()
                        .unwrap_or(module_path.as_str())
                        .to_string();
                    imports.insert(
                        local,
                        ImportSymbol {
                            imported_name: module_path.clone(),
                            resolved_source_id: resolve_module_file(&module_path, source_paths),
                        },
                    );
                }
            }
            "import_from_statement" => {
                let Some(module_node) = statement.child_by_field_name("module_name") else {
                    continue;
                };
                let raw_module = text(file, module_node).trim().to_string();
                let relative = raw_module.starts_with('.');
                let module_path = if relative {
                    let file_directory = std::path::Path::new(&file.path)
                        .parent()
                        .map(|parent| parent.to_string_lossy().replace('\\', "/"))
                        .unwrap_or_default();
                    let dots = raw_module.chars().take_while(|c| *c == '.').count();
                    let rest = raw_module[dots..].trim_start_matches('.');
                    let mut components = file_directory
                        .split('/')
                        .filter(|part| !part.is_empty())
                        .map(str::to_string)
                        .collect::<Vec<_>>();
                    for _ in 1..dots {
                        components.pop();
                    }
                    if rest.is_empty() {
                        components.join(".")
                    } else {
                        components.push(rest.to_string());
                        components.join(".")
                    }
                } else {
                    raw_module.clone()
                };
                let resolved_source_id = resolve_module_file(&module_path, source_paths);
                let mut inner = statement.walk();
                for name in statement.named_children(&mut inner) {
                    if name.id() == module_node.id() || name.kind() != "dotted_name" {
                        continue;
                    }
                    let imported_name = text(file, name).trim().to_string();
                    let local_name = statement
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
            _ => {}
        }
    }
    imports
}

fn top_level_declarations(root: tree_sitter::Node<'_>) -> Vec<tree_sitter::Node<'_>> {
    let mut declarations = Vec::new();
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        match child.kind() {
            "function_definition" | "class_definition" => declarations.push(child),
            "decorated_definition" => {
                let mut inner = child.walk();
                for item in child.named_children(&mut inner) {
                    if matches!(item.kind(), "function_definition" | "class_definition") {
                        declarations.push(item);
                    }
                }
            }
            _ => {}
        }
    }
    declarations
}

fn declared_name(file: &PythonFile, declaration: tree_sitter::Node<'_>) -> Option<String> {
    declaration
        .child_by_field_name("name")
        .map(|name| text(file, name).trim().to_string())
}

fn annotation_name(
    file: &PythonFile,
    node: tree_sitter::Node<'_>,
    imports: &BTreeMap<String, ImportSymbol>,
) -> Option<String> {
    match node.kind() {
        "identifier" => {
            let name = text(file, node).trim();
            Some(
                imports
                    .get(name)
                    .map(|import| import.imported_name.clone())
                    .unwrap_or_else(|| name.to_string()),
            )
        }
        "attribute" => node
            .child_by_field_name("attribute")
            .map(|name| text(file, name).trim().to_string()),
        _ => None,
    }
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

fn union_members<'a>(node: tree_sitter::Node<'a>) -> Vec<tree_sitter::Node<'a>> {
    let mut members = Vec::new();
    if node.kind() == "binary_operator" {
        if let Some(left) = node.child_by_field_name("left") {
            members.extend(union_members(left));
        }
        if let Some(right) = node.child_by_field_name("right") {
            members.extend(union_members(right));
        }
    } else {
        members.push(node);
    }
    members
}

fn lower_type(
    file: &PythonFile,
    node: tree_sitter::Node<'_>,
    types: &BTreeMap<String, TypeSymbol>,
    imports: &BTreeMap<String, ImportSymbol>,
    global_types: &BTreeMap<(String, String), TypeSymbol>,
) -> Result<TypeRef, ProjectError> {
    let span = source_span(&file.path, node);
    let kind = match node.kind() {
        "type" => {
            let inner = node
                .named_child(0)
                .ok_or_else(|| python_location(file, node, "empty type annotation"))?;
            return lower_type(file, inner, types, imports, global_types);
        }
        "identifier" | "attribute" => {
            let name = annotation_name(file, node, imports)
                .ok_or_else(|| python_location(file, node, "type name is not resolvable"))?;
            match name.as_str() {
                "int" => TypeRefKind::Primitive(PrimitiveType::Integer),
                "float" => TypeRefKind::Primitive(PrimitiveType::Float),
                "bool" => TypeRefKind::Primitive(PrimitiveType::Boolean),
                "str" => TypeRefKind::Primitive(PrimitiveType::String),
                "bytes" => TypeRefKind::Primitive(PrimitiveType::Bytes),
                "None" => TypeRefKind::Primitive(PrimitiveType::Unit),
                "Any" | "object" => {
                    return Err(python_location(
                        file,
                        node,
                        "`Any` and `object` do not provide a statically known type",
                    ))
                }
                other => {
                    let symbol = resolve_type_symbol(other, types, imports, global_types)
                        .ok_or_else(|| {
                            python_location(file, node, format!("unresolved Python type `{other}`"))
                        })?;
                    TypeRefKind::Named(symbol.declaration_id)
                }
            }
        }
        "none" => TypeRefKind::Primitive(PrimitiveType::Unit),
        "subscript" | "generic_type" => {
            // Newer grammars parse `list[int]` in an annotation as `generic_type`
            // (name + `type_parameter`); expression-style annotations use `subscript`.
            let (value, slice) = if node.kind() == "generic_type" {
                let mut cursor = node.walk();
                let mut children = node.named_children(&mut cursor);
                (children.next(), children.next())
            } else {
                (
                    node.child_by_field_name("value"),
                    node.child_by_field_name("subscript"),
                )
            };
            let value =
                value.ok_or_else(|| python_location(file, node, "generic type has no name"))?;
            let slice = slice
                .ok_or_else(|| python_location(file, node, "generic type has no arguments"))?;
            let name = annotation_name(file, value, imports).ok_or_else(|| {
                python_location(file, value, "generic type name is not resolvable")
            })?;
            let arguments = {
                let mut cursor = slice.walk();
                let children = slice.named_children(&mut cursor).collect::<Vec<_>>();
                if children.is_empty() {
                    vec![slice]
                } else if slice.kind() == "tuple" || slice.kind() == "type_parameter" {
                    children
                } else {
                    vec![slice]
                }
            };
            match name.as_str() {
                "list" | "List" | "Sequence" | "Iterable" => {
                    if arguments.len() != 1 {
                        return Err(python_location(
                            file,
                            node,
                            "list[] requires one type argument",
                        ));
                    }
                    TypeRefKind::Array(Box::new(lower_type(
                        file,
                        arguments[0],
                        types,
                        imports,
                        global_types,
                    )?))
                }
                "set" | "Set" | "FrozenSet" => {
                    if arguments.len() != 1 {
                        return Err(python_location(
                            file,
                            node,
                            "set[] requires one type argument",
                        ));
                    }
                    TypeRefKind::Set(Box::new(lower_type(
                        file,
                        arguments[0],
                        types,
                        imports,
                        global_types,
                    )?))
                }
                "dict" | "Dict" | "Mapping" => {
                    if arguments.len() != 2 {
                        return Err(python_location(
                            file,
                            node,
                            "dict[] requires key and value type arguments",
                        ));
                    }
                    TypeRefKind::Map {
                        key: Box::new(lower_type(
                            file,
                            arguments[0],
                            types,
                            imports,
                            global_types,
                        )?),
                        value: Box::new(lower_type(
                            file,
                            arguments[1],
                            types,
                            imports,
                            global_types,
                        )?),
                    }
                }
                "Optional" => {
                    if arguments.len() != 1 {
                        return Err(python_location(
                            file,
                            node,
                            "Optional[] requires one type argument",
                        ));
                    }
                    TypeRefKind::Optional(Box::new(lower_type(
                        file,
                        arguments[0],
                        types,
                        imports,
                        global_types,
                    )?))
                }
                "Union" => {
                    let lowered = arguments
                        .into_iter()
                        .map(|argument| lower_type(file, argument, types, imports, global_types))
                        .collect::<Result<Vec<_>, _>>()?;
                    union_kind(file, node, lowered)?
                }
                "tuple" | "Tuple" => TypeRefKind::Tuple(
                    arguments
                        .into_iter()
                        .map(|argument| lower_type(file, argument, types, imports, global_types))
                        .collect::<Result<Vec<_>, _>>()?,
                ),
                other => match resolve_type_symbol(other, types, imports, global_types) {
                    Some(symbol) if !symbol.type_var && symbol.constructible => {
                        let value_span = source_span(&file.path, value);
                        TypeRefKind::Generic {
                            base: Box::new(TypeRef {
                                span: value_span,
                                kind: TypeRefKind::Named(symbol.declaration_id),
                            }),
                            arguments: arguments
                                .into_iter()
                                .map(|argument| {
                                    lower_type(file, argument, types, imports, global_types)
                                })
                                .collect::<Result<Vec<_>, _>>()?,
                        }
                    }
                    _ => {
                        return Err(python_location(
                            file,
                            node,
                            format!("unsupported generic type `{other}`"),
                        ))
                    }
                },
            }
        }
        "binary_operator" => {
            let operator = node
                .child_by_field_name("operator")
                .ok_or_else(|| python_location(file, node, "union has no operator"))?;
            if operator.kind() != "|" {
                return Err(python_location(
                    file,
                    operator,
                    "only `|` is supported in type expressions",
                ));
            }
            let members = union_members(node)
                .into_iter()
                .map(|member| lower_type(file, member, types, imports, global_types))
                .collect::<Result<Vec<_>, _>>()?;
            union_kind(file, node, members)?
        }
        "string" => {
            return Err(python_location(
                file,
                node,
                "string (forward-reference) annotations are unsupported",
            ))
        }
        other => {
            return Err(python_location(
                file,
                node,
                format!("unsupported Python type annotation `{other}`"),
            ))
        }
    };
    Ok(TypeRef { span, kind })
}

fn union_kind(
    file: &PythonFile,
    node: tree_sitter::Node<'_>,
    members: Vec<TypeRef>,
) -> Result<TypeRefKind, ProjectError> {
    let mut nullable = false;
    let mut values = Vec::new();
    for member in members {
        if matches!(member.kind, TypeRefKind::Primitive(PrimitiveType::Unit)) {
            nullable = true;
        } else {
            values.push(member);
        }
    }
    if values.is_empty() {
        return Err(python_location(file, node, "union has no supported member"));
    }
    let value = if values.len() == 1 {
        values.remove(0)
    } else {
        TypeRef {
            span: source_span(&file.path, node),
            kind: TypeRefKind::Union(values),
        }
    };
    Ok(if nullable {
        TypeRefKind::Optional(Box::new(value))
    } else {
        value.kind
    })
}

/// Field types per class declaration id, for typing `a.b.method()` receivers.
#[derive(Default)]
struct PyClassTable {
    fields: BTreeMap<String, BTreeMap<String, TypeRef>>,
    /// Return types of non-generic top-level functions by declaration id.
    returns: BTreeMap<String, TypeRef>,
}

struct PythonLowering<'a> {
    classes: &'a PyClassTable,
    file: &'a PythonFile,
    function_id: &'a str,
    types: &'a BTreeMap<String, TypeSymbol>,
    imports: &'a BTreeMap<String, ImportSymbol>,
    global_types: &'a BTreeMap<(String, String), TypeSymbol>,
    functions: &'a BTreeMap<String, FunctionSymbol>,
    scopes: Vec<BTreeMap<String, (String, TypeRef)>>,
    next_local: usize,
    /// IDs of locals that were assigned again after their declaration; their
    /// `LocalBinding.mutable` is set after the body is lowered.
    rebound: std::collections::HashSet<String>,
}

impl<'a> PythonLowering<'a> {
    fn resolve_value(&self, name: &str) -> Option<(String, TypeRef)> {
        for scope in self.scopes.iter().rev() {
            if let Some(value) = scope.get(name) {
                return Some(value.clone());
            }
        }
        self.functions.get(name).map(|function| {
            (
                function.declaration_id.clone(),
                TypeRef {
                    span: SourceSpan {
                        source_id: self.file.path.clone(),
                        start_byte: 0,
                        end_byte: 0,
                    },
                    kind: TypeRefKind::Primitive(PrimitiveType::Unit),
                },
            )
        })
    }

    /// True when a simple expression is statically a `str`. Used to reject
    /// operations whose Python semantics (string repetition, mixing `str` and
    /// non-`str` with `+`) no target represents. Unknown types answer false.
    fn is_string_typed(&self, node: tree_sitter::Node<'_>) -> bool {
        match node.kind() {
            "string" | "concatenated_string" => true,
            "identifier" => self
                .resolve_value(text(self.file, node).trim())
                .is_some_and(|(_, ty)| {
                    matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::String))
                }),
            "attribute" | "call" => self
                .receiver_type(node)
                .is_some_and(|ty| matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::String))),
            "parenthesized_expression" => node
                .named_child(0)
                .is_some_and(|child| self.is_string_typed(child)),
            "binary_operator" => {
                let (Some(left), Some(right)) = (
                    node.child_by_field_name("left"),
                    node.child_by_field_name("right"),
                ) else {
                    return false;
                };
                if node
                    .child_by_field_name("operator")
                    .is_some_and(|operator| operator.kind() == "+")
                {
                    self.is_string_typed(left) || self.is_string_typed(right)
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    /// True when a simple expression is statically a `bool`. Only literals and
    /// annotated identifiers are known; unknown types answer false. Used to
    /// reject arithmetic whose boolean-as-integer semantics no target preserves.
    fn is_boolean_typed(&self, node: tree_sitter::Node<'_>) -> bool {
        match node.kind() {
            "true" | "false" => true,
            "identifier" => self
                .resolve_value(text(self.file, node).trim())
                .is_some_and(|(_, ty)| {
                    matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Boolean))
                }),
            "parenthesized_expression" => node
                .named_child(0)
                .is_some_and(|child| self.is_boolean_typed(child)),
            _ => false,
        }
    }

    /// `receiver.method(args)` where the receiver is a local, parameter or `self`
    /// whose declared type is a user class. Calls on builtin objects (`list.append`,
    /// `str.upper`, ...) have different semantics in every target and are refused.
    /// Static type of a method-call receiver: a variable, `self`, or an attribute
    /// chain resolved through the class field table.
    fn receiver_type(&self, node: tree_sitter::Node<'_>) -> Option<TypeRef> {
        match node.kind() {
            "identifier" => self
                .resolve_value(text(self.file, node).trim())
                .map(|(_, ty)| ty),
            "call" => {
                let callee = node.child_by_field_name("function")?;
                if callee.kind() != "identifier" {
                    return None;
                }
                let symbol = self.functions.get(text(self.file, callee).trim())?;
                self.classes.returns.get(&symbol.declaration_id).cloned()
            }
            "attribute" => {
                let owner = self.receiver_type(node.child_by_field_name("object")?)?;
                let class_id = match owner.kind {
                    TypeRefKind::Named(id) => id,
                    TypeRefKind::Generic { base, .. } => match base.kind {
                        TypeRefKind::Named(id) => id,
                        _ => return None,
                    },
                    _ => return None,
                };
                let attribute = node.child_by_field_name("attribute")?;
                self.classes
                    .fields
                    .get(&class_id)?
                    .get(text(self.file, attribute).trim())
                    .cloned()
            }
            _ => None,
        }
    }

    fn lower_method_call(
        &mut self,
        node: tree_sitter::Node<'_>,
        function: tree_sitter::Node<'_>,
    ) -> Result<Expression, ProjectError> {
        let span = source_span(&self.file.path, node);
        let object = function
            .child_by_field_name("object")
            .ok_or_else(|| python_location(self.file, function, "method call has no receiver"))?;
        let attribute = function
            .child_by_field_name("attribute")
            .ok_or_else(|| python_location(self.file, function, "method call has no name"))?;
        let receiver_is_user_class = self.receiver_type(object).is_some_and(|ty| match ty.kind {
            TypeRefKind::Named(_) => true,
            TypeRefKind::Generic { base, .. } => matches!(base.kind, TypeRefKind::Named(_)),
            _ => false,
        });
        // `dict.get(key)`: missing keys yield `None`, modeled by `MapGet`
        // (a default-argument form is not modeled).
        let attribute_name = text(self.file, attribute).trim().to_string();
        let receiver_is_map = self
            .receiver_type(object)
            .is_some_and(|ty| matches!(ty.kind, TypeRefKind::Map { .. }));
        if receiver_is_map && attribute_name == "get" {
            let arguments_node = node
                .child_by_field_name("arguments")
                .ok_or_else(|| python_location(self.file, node, "call has no arguments"))?;
            let mut cursor = arguments_node.walk();
            let arguments = arguments_node
                .named_children(&mut cursor)
                .filter(|child| child.kind() != "comment")
                .collect::<Vec<_>>();
            if arguments.iter().any(|argument| {
                matches!(
                    argument.kind(),
                    "keyword_argument" | "list_splat" | "dictionary_splat"
                )
            }) {
                return Err(python_location(
                    self.file,
                    function,
                    "keyword and splat arguments are unsupported",
                ));
            }
            let [argument] = arguments.as_slice() else {
                return Err(python_location(
                    self.file,
                    node,
                    "`get` takes exactly one argument in this subset (a default value is not modeled)",
                ));
            };
            return Ok(Expression {
                id: format!("{span:?}::map-get"),
                span,
                kind: ExpressionKind::MapGet {
                    collection: Box::new(self.lower_expression(object)?),
                    key: Box::new(self.lower_expression(*argument)?),
                },
            });
        }
        // `collection.clear()`: no arguments in either language.
        let receiver_is_collection = self
            .receiver_type(object)
            .is_some_and(|ty| matches!(ty.kind, TypeRefKind::Map { .. } | TypeRefKind::Set(_)));
        if receiver_is_collection && attribute_name == "clear" {
            let arguments_node = node
                .child_by_field_name("arguments")
                .ok_or_else(|| python_location(self.file, node, "call has no arguments"))?;
            let mut cursor = arguments_node.walk();
            let arguments = arguments_node
                .named_children(&mut cursor)
                .filter(|child| child.kind() != "comment")
                .collect::<Vec<_>>();
            if !arguments.is_empty() {
                return Err(python_location(
                    self.file,
                    node,
                    "`clear` takes no arguments",
                ));
            }
            return Ok(Expression {
                id: format!("{span:?}::collection-clear"),
                span,
                kind: ExpressionKind::CollectionClear {
                    collection: Box::new(self.lower_expression(object)?),
                },
            });
        }
        // `set.add(value)`: duplicate insertion is a no-op in both languages.
        let receiver_is_set = self
            .receiver_type(object)
            .is_some_and(|ty| matches!(ty.kind, TypeRefKind::Set(_)));
        if receiver_is_set && attribute_name == "add" {
            let arguments_node = node
                .child_by_field_name("arguments")
                .ok_or_else(|| python_location(self.file, node, "call has no arguments"))?;
            let mut cursor = arguments_node.walk();
            let arguments = arguments_node
                .named_children(&mut cursor)
                .filter(|child| child.kind() != "comment")
                .collect::<Vec<_>>();
            if arguments.iter().any(|argument| {
                matches!(
                    argument.kind(),
                    "keyword_argument" | "list_splat" | "dictionary_splat"
                )
            }) {
                return Err(python_location(
                    self.file,
                    function,
                    "keyword and splat arguments are unsupported",
                ));
            }
            let [argument] = arguments.as_slice() else {
                return Err(python_location(
                    self.file,
                    node,
                    "`add` takes exactly one argument",
                ));
            };
            return Ok(Expression {
                id: format!("{span:?}::set-insert"),
                span,
                kind: ExpressionKind::SetInsert {
                    collection: Box::new(self.lower_expression(object)?),
                    value: Box::new(self.lower_expression(*argument)?),
                },
            });
        }
        if !receiver_is_user_class {
            return Err(python_location(
                self.file,
                function,
                "method calls are supported only on variables typed as a user class",
            ));
        }
        let target = self.lower_expression(object)?;
        let arguments_node = node
            .child_by_field_name("arguments")
            .ok_or_else(|| python_location(self.file, node, "call has no arguments"))?;
        let mut cursor = arguments_node.walk();
        let mut arguments = Vec::new();
        for argument in arguments_node.named_children(&mut cursor) {
            if matches!(
                argument.kind(),
                "keyword_argument" | "list_splat" | "dictionary_splat"
            ) {
                return Err(python_location(
                    self.file,
                    argument,
                    "keyword and splat arguments are unsupported",
                ));
            }
            arguments.push(self.lower_expression(argument)?);
        }
        Ok(Expression {
            id: format!("{span:?}::call"),
            span: span.clone(),
            kind: ExpressionKind::Call {
                callee: Box::new(Expression {
                    id: format!("{span:?}::callee"),
                    span,
                    kind: ExpressionKind::Member {
                        target: Box::new(target),
                        member: text(self.file, attribute).trim().to_string(),
                    },
                }),
                arguments,
            },
        })
    }

    fn lower_expression(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<Expression, ProjectError> {
        let span = source_span(&self.file.path, node);
        let id = format!("{span:?}::{}", node.kind());
        let kind = match node.kind() {
            "parenthesized_expression" => {
                let child = node.named_child(0).ok_or_else(|| {
                    python_location(self.file, node, "empty parenthesized expression")
                })?;
                return self.lower_expression(child);
            }
            "integer" => ExpressionKind::Literal {
                value: LiteralValue::Integer(text(self.file, node).trim().to_string()),
            },
            "float" => ExpressionKind::Literal {
                value: LiteralValue::Float(text(self.file, node).trim().to_string()),
            },
            "string" => {
                let value = parse_python_string(text(self.file, node)).ok_or_else(|| {
                    python_location(self.file, node, "unsupported string literal")
                })?;
                ExpressionKind::Literal {
                    value: LiteralValue::String(value),
                }
            }
            "true" => ExpressionKind::Literal {
                value: LiteralValue::Boolean(true),
            },
            "false" => ExpressionKind::Literal {
                value: LiteralValue::Boolean(false),
            },
            "none" => ExpressionKind::Literal {
                value: LiteralValue::Unit,
            },
            "identifier" => {
                let name = text(self.file, node).trim();
                let (declaration_id, _) = self.resolve_value(name).ok_or_else(|| {
                    python_location(self.file, node, format!("unresolved identifier `{name}`"))
                })?;
                ExpressionKind::Identifier { declaration_id }
            }
            "attribute" => {
                let object = node
                    .child_by_field_name("object")
                    .ok_or_else(|| python_location(self.file, node, "attribute has no object"))?;
                let attribute = node
                    .child_by_field_name("attribute")
                    .ok_or_else(|| python_location(self.file, node, "attribute has no name"))?;
                let member = text(self.file, attribute).trim().to_string();
                // `Color.RED`: the object names an enum type, not a value.
                let enum_type = (object.kind() == "identifier")
                    .then(|| text(self.file, object).trim().to_string())
                    .filter(|name| self.resolve_value(name).is_none())
                    .and_then(|name| {
                        resolve_type_symbol(&name, self.types, self.imports, self.global_types)
                    })
                    .filter(|symbol| !symbol.constructible);
                let target = match enum_type {
                    Some(symbol) => Expression {
                        id: format!("{span:?}::enum"),
                        span: span.clone(),
                        kind: ExpressionKind::Identifier {
                            declaration_id: symbol.declaration_id,
                        },
                    },
                    None => self.lower_expression(object)?,
                };
                ExpressionKind::Member {
                    target: Box::new(target),
                    member,
                }
            }
            "subscript" => {
                let value = node
                    .child_by_field_name("value")
                    .ok_or_else(|| python_location(self.file, node, "subscript has no value"))?;
                let index = node
                    .child_by_field_name("subscript")
                    .ok_or_else(|| python_location(self.file, node, "subscript has no index"))?;
                if index.kind() == "slice" {
                    return Err(python_location(self.file, index, "slices are unsupported"));
                }
                ExpressionKind::Index {
                    target: Box::new(self.lower_expression(value)?),
                    index: Box::new(self.lower_expression(index)?),
                }
            }
            "call" => {
                let function = node
                    .child_by_field_name("function")
                    .ok_or_else(|| python_location(self.file, node, "call has no function"))?;
                if function.kind() == "attribute" {
                    return self.lower_method_call(node, function);
                }
                if function.kind() != "identifier" {
                    return Err(python_location(
                        self.file,
                        function,
                        "only calls to known named declarations are supported",
                    ));
                }
                let name = text(self.file, function).trim();
                if name == "len" && self.resolve_value("len").is_none() {
                    // `len(xs)` on a list-typed value; strings/dicts differ per target.
                    let arguments_node = node
                        .child_by_field_name("arguments")
                        .ok_or_else(|| python_location(self.file, node, "call has no arguments"))?;
                    let mut cursor = arguments_node.walk();
                    let arguments = arguments_node
                        .named_children(&mut cursor)
                        .filter(|child| child.kind() != "comment")
                        .collect::<Vec<_>>();
                    let [argument] = arguments.as_slice() else {
                        return Err(python_location(self.file, node, "`len` takes one argument"));
                    };
                    let is_list = self
                        .receiver_type(*argument)
                        .is_some_and(|ty| matches!(ty.kind, TypeRefKind::Array(_)));
                    if !is_list {
                        return Err(python_location(
                            self.file,
                            node,
                            "`len` is only supported on values statically typed as `list[T]`",
                        ));
                    }
                    let value = self.lower_expression(*argument)?;
                    return Ok(Expression {
                        id: format!("{:?}::length", source_span(&self.file.path, node)),
                        span: source_span(&self.file.path, node),
                        kind: ExpressionKind::Length {
                            value: Box::new(value),
                            float: false,
                        },
                    });
                }
                let constructed = if self.resolve_value(name).is_none() {
                    resolve_type_symbol(name, self.types, self.imports, self.global_types)
                        .filter(|symbol| symbol.constructible)
                } else {
                    None
                };
                let (declaration_id, _) = match &constructed {
                    Some(symbol) => (symbol.declaration_id.clone(), None),
                    None => {
                        let (id, ty) = self.resolve_value(name).ok_or_else(|| {
                            python_location(
                                self.file,
                                function,
                                format!("unresolved function `{name}`"),
                            )
                        })?;
                        (id, Some(ty))
                    }
                };
                let arguments_node = node
                    .child_by_field_name("arguments")
                    .ok_or_else(|| python_location(self.file, node, "call has no arguments"))?;
                let mut cursor = arguments_node.walk();
                let mut arguments = Vec::new();
                for argument in arguments_node.named_children(&mut cursor) {
                    if matches!(
                        argument.kind(),
                        "keyword_argument" | "list_splat" | "dictionary_splat"
                    ) {
                        return Err(python_location(
                            self.file,
                            argument,
                            "keyword and splat arguments are unsupported",
                        ));
                    }
                    arguments.push(self.lower_expression(argument)?);
                }
                let callee = Box::new(Expression {
                    id: format!("{span:?}::callee"),
                    span: span.clone(),
                    kind: ExpressionKind::Identifier { declaration_id },
                });
                if constructed.is_some() {
                    ExpressionKind::New { callee, arguments }
                } else {
                    ExpressionKind::Call { callee, arguments }
                }
            }
            "binary_operator" => {
                let left = node.child_by_field_name("left").ok_or_else(|| {
                    python_location(self.file, node, "binary operator has no left operand")
                })?;
                let right = node.child_by_field_name("right").ok_or_else(|| {
                    python_location(self.file, node, "binary operator has no right operand")
                })?;
                let operator = node.child_by_field_name("operator").ok_or_else(|| {
                    python_location(self.file, node, "binary operator has no operator")
                })?;
                let operator = match operator.kind() {
                    "+" => BinaryOperator::Add,
                    "-" => BinaryOperator::Subtract,
                    "*" => BinaryOperator::Multiply,
                    "/" => BinaryOperator::Divide,
                    "//" => BinaryOperator::FloorDivide,
                    "%" => BinaryOperator::Modulo,
                    "**" | "&" | "|" | "^" | "<<" | ">>" | "@" => {
                        return Err(python_location(
                            self.file,
                            operator,
                            format!(
                                "operator `{}` has no semantics-preserving IR representation",
                                operator.kind()
                            ),
                        ))
                    }
                    other => {
                        return Err(python_location(
                            self.file,
                            operator,
                            format!("unsupported binary operator `{other}`"),
                        ))
                    }
                };
                // Python repeats strings with `*` and raises TypeError when `+`
                // mixes `str` with another type. No target IR operator represents
                // repetition, and Rust's concatenation would silently succeed on
                // the invalid mix, so both are refused instead of mistranslated.
                match operator {
                    BinaryOperator::Multiply
                        if self.is_string_typed(left) || self.is_string_typed(right) =>
                    {
                        return Err(python_location(
                            self.file,
                            node,
                            "string repetition has no semantics-preserving IR representation",
                        ))
                    }
                    BinaryOperator::Add
                        if self.is_string_typed(left) != self.is_string_typed(right) =>
                    {
                        return Err(python_location(
                            self.file,
                            node,
                            "concatenation of a string with a non-string value is unsupported",
                        ))
                    }
                    BinaryOperator::Modulo
                        if self.is_string_typed(left)
                            || self.is_string_typed(right)
                            || self.is_boolean_typed(left)
                            || self.is_boolean_typed(right) =>
                    {
                        return Err(python_location(
                            self.file,
                            node,
                            "`%` on strings or booleans has no semantics-preserving IR representation",
                        ))
                    }
                    _ => {}
                }
                ExpressionKind::Binary {
                    operator,
                    left: Box::new(self.lower_expression(left)?),
                    right: Box::new(self.lower_expression(right)?),
                }
            }
            "comparison_operator" => {
                let mut cursor = node.walk();
                let operands = node
                    .children(&mut cursor)
                    .filter(|child| child.is_named())
                    .collect::<Vec<_>>();
                if operands.len() != 2 {
                    return Err(python_location(
                        self.file,
                        node,
                        "chained comparisons are unsupported",
                    ));
                }
                let operator = node.child(1).ok_or_else(|| {
                    python_location(self.file, node, "comparison has no operator")
                })?;
                // Membership on a Map/Set is an order-independent query that the
                // IR represents; other collections keep the explicit refusal.
                if matches!(operator.kind(), "in" | "not in") {
                    let collection_kind =
                        self.receiver_type(operands[1])
                            .and_then(|ty| match ty.kind {
                                TypeRefKind::Map { .. } => Some(false),
                                TypeRefKind::Set(_) => Some(true),
                                _ => None,
                            });
                    let Some(is_set) = collection_kind else {
                        return Err(python_location(
                            self.file,
                            node,
                            "membership comparisons are supported only for Map/Set collections",
                        ));
                    };
                    let span = source_span(&self.file.path, node);
                    let contains = ExpressionKind::Contains {
                        collection: Box::new(self.lower_expression(operands[1])?),
                        value: Box::new(self.lower_expression(operands[0])?),
                        set: is_set,
                    };
                    return Ok(Expression {
                        id: format!("{span:?}"),
                        span,
                        kind: if operator.kind() == "not in" {
                            ExpressionKind::Unary {
                                operator: UnaryOperator::Not,
                                operand: Box::new(Expression {
                                    id: format!(
                                        "{:?}::membership",
                                        source_span(&self.file.path, node)
                                    ),
                                    span: source_span(&self.file.path, node),
                                    kind: contains,
                                }),
                            }
                        } else {
                            contains
                        },
                    });
                }
                let operator = match operator.kind() {
                    "==" => BinaryOperator::Equal,
                    "!=" => BinaryOperator::NotEqual,
                    "<" => BinaryOperator::LessThan,
                    "<=" => BinaryOperator::LessThanOrEqual,
                    ">" => BinaryOperator::GreaterThan,
                    ">=" => BinaryOperator::GreaterThanOrEqual,
                    // `x is None` / `x is not None` is the only identity test with a
                    // defined meaning in every target.
                    "is" | "is not"
                        if operands.iter().filter(|o| o.kind() == "none").count() == 1 =>
                    {
                        if operator.kind() == "is" {
                            BinaryOperator::Equal
                        } else {
                            BinaryOperator::NotEqual
                        }
                    }
                    "is" | "is not" | "in" | "not in" => {
                        return Err(python_location(
                            self.file,
                            operator,
                            "identity comparisons other than `is None` and membership comparisons are unsupported",
                        ))
                    }
                    other => {
                        return Err(python_location(
                            self.file,
                            operator,
                            format!("unsupported comparison operator `{other}`"),
                        ))
                    }
                };
                // Python compares str with non-str by raising (ordering) or
                // answering False (equality); the Rust target would not compile.
                if matches!(
                    operator,
                    BinaryOperator::Equal
                        | BinaryOperator::NotEqual
                        | BinaryOperator::LessThan
                        | BinaryOperator::LessThanOrEqual
                        | BinaryOperator::GreaterThan
                        | BinaryOperator::GreaterThanOrEqual
                ) && self.is_string_typed(operands[0]) != self.is_string_typed(operands[1])
                {
                    return Err(python_location(
                        self.file,
                        node,
                        "comparison of a string with a non-string value is unsupported",
                    ));
                }
                ExpressionKind::Binary {
                    operator,
                    left: Box::new(self.lower_expression(operands[0])?),
                    right: Box::new(self.lower_expression(operands[1])?),
                }
            }
            "boolean_operator" => {
                let left = node
                    .child_by_field_name("left")
                    .or_else(|| node.named_child(0));
                let right = node
                    .child_by_field_name("right")
                    .or_else(|| node.named_child(1));
                let operator = node
                    .child_by_field_name("operator")
                    .or_else(|| node.child(1));
                let (Some(left), Some(right), Some(operator)) = (left, right, operator) else {
                    return Err(python_location(
                        self.file,
                        node,
                        "boolean operator is malformed",
                    ));
                };
                let operator = match operator.kind() {
                    "and" => BinaryOperator::And,
                    "or" => BinaryOperator::Or,
                    other => {
                        return Err(python_location(
                            self.file,
                            operator,
                            format!("unsupported boolean operator `{other}`"),
                        ))
                    }
                };
                ExpressionKind::Binary {
                    operator,
                    left: Box::new(self.lower_expression(left)?),
                    right: Box::new(self.lower_expression(right)?),
                }
            }
            "not_operator" => {
                // In some positions tree-sitter-python exposes `not x` as a bare
                // `not_operator` node rather than a `unary_operator`.
                let argument = node
                    .named_child(0)
                    .ok_or_else(|| python_location(self.file, node, "`not` has no operand"))?;
                ExpressionKind::Unary {
                    operator: UnaryOperator::Not,
                    operand: Box::new(self.lower_expression(argument)?),
                }
            }
            "unary_operator" => {
                let operator = node
                    .child_by_field_name("operator")
                    .ok_or_else(|| python_location(self.file, node, "unary has no operator"))?;
                let argument = node
                    .child_by_field_name("argument")
                    .or_else(|| node.named_child(0))
                    .ok_or_else(|| python_location(self.file, node, "unary has no argument"))?;
                let operator = match operator.kind() {
                    "-" => UnaryOperator::Negate,
                    // The Python grammar names the `not` token `not_operator`.
                    "not" | "not_operator" => UnaryOperator::Not,
                    "+" => return self.lower_expression(argument),
                    "~" => {
                        return Err(python_location(
                            self.file,
                            operator,
                            "bitwise negation is unsupported",
                        ))
                    }
                    other => {
                        return Err(python_location(
                            self.file,
                            operator,
                            format!("unsupported unary operator `{other}`"),
                        ))
                    }
                };
                ExpressionKind::Unary {
                    operator,
                    operand: Box::new(self.lower_expression(argument)?),
                }
            }
            "list" => {
                let mut cursor = node.walk();
                let elements = node
                    .named_children(&mut cursor)
                    .map(|element| self.lower_expression(element))
                    .collect::<Result<Vec<_>, _>>()?;
                ExpressionKind::Array { elements }
            }
            "dictionary" => {
                let mut cursor = node.walk();
                let mut pairs = Vec::new();
                for pair in node.named_children(&mut cursor) {
                    if pair.kind() != "pair" {
                        return Err(python_location(
                            self.file,
                            pair,
                            "dictionary unpacking is unsupported",
                        ));
                    }
                    let key = pair.child_by_field_name("key").ok_or_else(|| {
                        python_location(self.file, pair, "dictionary entry has no key")
                    })?;
                    let value = pair.child_by_field_name("value").ok_or_else(|| {
                        python_location(self.file, pair, "dictionary entry has no value")
                    })?;
                    pairs.push((key, value));
                }
                if pairs.iter().all(|(key, _)| key.kind() == "string") {
                    let mut entries = Vec::new();
                    for (key, value) in pairs {
                        let key = parse_python_string(text(self.file, key)).ok_or_else(|| {
                            python_location(self.file, key, "unsupported dictionary key")
                        })?;
                        entries.push(ObjectEntry {
                            key,
                            value: self.lower_expression(value)?,
                        });
                    }
                    ExpressionKind::Object { entries }
                } else {
                    // Non-string keys are general mappings; Python dicts preserve
                    // insertion order, which the ordered `Map` node records.
                    let mut entries = Vec::new();
                    for (key, value) in pairs {
                        entries.push(MapEntry {
                            key: self.lower_expression(key)?,
                            value: self.lower_expression(value)?,
                        });
                    }
                    ExpressionKind::Map { entries }
                }
            }
            "set" => {
                let mut cursor = node.walk();
                let elements = node
                    .named_children(&mut cursor)
                    .map(|element| self.lower_expression(element))
                    .collect::<Result<Vec<_>, _>>()?;
                ExpressionKind::Set { elements }
            }
            "conditional_expression" => {
                let condition = node.child_by_field_name("condition");
                let consequence = node.child_by_field_name("consequence");
                let alternative = node.child_by_field_name("alternative");
                let (Some(condition), Some(consequence), Some(alternative)) =
                    (condition, consequence, alternative)
                else {
                    return Err(python_location(
                        self.file,
                        node,
                        "conditional expression is malformed",
                    ));
                };
                ExpressionKind::Conditional {
                    condition: Box::new(self.lower_expression(condition)?),
                    then_value: Box::new(self.lower_expression(consequence)?),
                    else_value: Box::new(self.lower_expression(alternative)?),
                }
            }
            "await" => {
                let value = node
                    .named_child(0)
                    .ok_or_else(|| python_location(self.file, node, "await has no operand"))?;
                ExpressionKind::Await {
                    value: Box::new(self.lower_expression(value)?),
                }
            }
            other => {
                return Err(python_location(
                    self.file,
                    node,
                    format!("unsupported Python expression `{other}`"),
                ))
            }
        };
        Ok(Expression { id, span, kind })
    }

    fn lower_statement(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<Option<Statement>, ProjectError> {
        let span = source_span(&self.file.path, node);
        let id = format!("{span:?}::{}::stmt", node.kind());
        let kind = match node.kind() {
            "comment" => return Ok(None),
            "expression_statement" => {
                let Some(child) = node.named_child(0) else {
                    return Ok(None);
                };
                if child.kind() == "string" {
                    // A bare string expression is a docstring or no-op.
                    return Ok(None);
                }
                if child.kind() == "assignment" {
                    if child.child_by_field_name("type").is_some() {
                        return self.lower_annotated_assignment(child).map(Some);
                    }
                    return self.lower_assignment(child).map(Some);
                }
                if child.kind() == "augmented_assignment" {
                    return Err(python_location(
                        self.file,
                        child,
                        "augmented assignment is unsupported; write the expanded assignment",
                    ));
                }
                if child.kind() == "call" {
                    StatementKind::Expression {
                        expression: self.lower_expression(child)?,
                    }
                } else {
                    return Err(python_location(
                        self.file,
                        child,
                        format!(
                            "only call and assignment expression statements are supported, found `{}`",
                            child.kind()
                        ),
                    ));
                }
            }
            "block" => {
                let mut statements = Vec::new();
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if let Some(statement) = self.lower_statement(child)? {
                        statements.push(statement);
                    }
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
            "if_statement" => {
                let condition = node.child_by_field_name("condition").ok_or_else(|| {
                    python_location(self.file, node, "if statement has no condition")
                })?;
                let consequence = node
                    .child_by_field_name("consequence")
                    .ok_or_else(|| python_location(self.file, node, "if statement has no body"))?;
                let alternative = node.child_by_field_name("alternative");
                self.scopes.push(BTreeMap::new());
                let then_branch = self.lower_statement(consequence)?;
                self.scopes.pop();
                let then_branch = Box::new(then_branch.unwrap_or(Statement {
                    id: format!("{id}::then"),
                    span: span.clone(),
                    kind: StatementKind::Block {
                        statements: Vec::new(),
                    },
                }));
                let else_branch = match alternative {
                    Some(alternative) => {
                        self.scopes.push(BTreeMap::new());
                        let lowered = self.lower_alternative(alternative)?;
                        self.scopes.pop();
                        lowered.map(Box::new)
                    }
                    None => None,
                };
                StatementKind::If {
                    condition: self.lower_expression(condition)?,
                    then_branch,
                    else_branch,
                }
            }
            "while_statement" => {
                if node.child_by_field_name("alternative").is_some() {
                    return Err(python_location(
                        self.file,
                        node,
                        "loop `else` clauses are unsupported",
                    ));
                }
                let condition = node.child_by_field_name("condition").ok_or_else(|| {
                    python_location(self.file, node, "while statement has no condition")
                })?;
                let body = node.child_by_field_name("body").ok_or_else(|| {
                    python_location(self.file, node, "while statement has no body")
                })?;
                self.scopes.push(BTreeMap::new());
                let body = self.lower_statement(body)?;
                self.scopes.pop();
                StatementKind::While {
                    condition: self.lower_expression(condition)?,
                    body: Box::new(body.unwrap_or(Statement {
                        id: format!("{id}::body"),
                        span: span.clone(),
                        kind: StatementKind::Block {
                            statements: Vec::new(),
                        },
                    })),
                }
            }
            "for_statement" => {
                if node.child_by_field_name("alternative").is_some() {
                    return Err(python_location(
                        self.file,
                        node,
                        "loop `else` clauses are unsupported",
                    ));
                }
                let left = node
                    .child_by_field_name("left")
                    .ok_or_else(|| python_location(self.file, node, "for loop has no binding"))?;
                if left.kind() != "identifier" {
                    return Err(python_location(
                        self.file,
                        left,
                        "only simple identifier loop bindings are supported",
                    ));
                }
                let right = node
                    .child_by_field_name("right")
                    .ok_or_else(|| python_location(self.file, node, "for loop has no iterable"))?;
                let body = node
                    .child_by_field_name("body")
                    .ok_or_else(|| python_location(self.file, node, "for loop has no body"))?;
                let name = text(self.file, left).trim().to_string();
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
                self.scopes.last_mut().expect("function scope").insert(
                    name.clone(),
                    (
                        binding_id.clone(),
                        element_type.clone().unwrap_or(TypeRef {
                            span: span.clone(),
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
                        span: source_span(&self.file.path, left),
                        ty: element_type,
                        mutable: false,
                    },
                    iterable,
                    body: Box::new(body.unwrap_or(Statement {
                        id: format!("{id}::body"),
                        span: span.clone(),
                        kind: StatementKind::Block {
                            statements: Vec::new(),
                        },
                    })),
                }
            }
            "break_statement" => StatementKind::Break,
            "continue_statement" => StatementKind::Continue,
            "pass_statement" => return Ok(None),
            "raise_statement" => {
                let value = node.named_child(0).ok_or_else(|| {
                    python_location(self.file, node, "bare `raise` is unsupported")
                })?;
                if node.named_child(1).is_some() {
                    return Err(python_location(
                        self.file,
                        node,
                        "`raise ... from ...` is unsupported; the cause chain is not modeled",
                    ));
                }
                StatementKind::Throw {
                    value: self.lower_expression(value)?,
                }
            }
            "try_statement" => {
                let body = node
                    .child_by_field_name("body")
                    .ok_or_else(|| python_location(self.file, node, "try statement has no body"))?;
                let body = self.lower_statement(body)?;
                let mut cursor = node.walk();
                let handlers = node
                    .named_children(&mut cursor)
                    .filter(|child| child.kind() == "except_clause")
                    .collect::<Vec<_>>();
                let finally = node
                    .named_children(&mut node.walk())
                    .find(|child| child.kind() == "finally_clause");
                if node
                    .named_children(&mut node.walk())
                    .any(|child| child.kind() == "else_clause")
                {
                    return Err(python_location(
                        self.file,
                        node,
                        "try/else clauses are unsupported",
                    ));
                }
                if handlers.len() > 1 {
                    return Err(python_location(
                        self.file,
                        node,
                        "multiple except handlers are unsupported; the IR represents one catch",
                    ));
                }
                let catch = match handlers.first() {
                    Some(handler) => {
                        // The IR has one untyped catch. A narrower source handler
                        // (`except ValueError`) would silently widen in the target.
                        let handler_type = handler
                            .named_child(0)
                            .filter(|child| child.kind() != "block");
                        if let Some(handler_type) = handler_type {
                            let type_node = if handler_type.kind() == "as_pattern" {
                                handler_type.named_child(0)
                            } else {
                                Some(handler_type)
                            };
                            let type_name =
                                type_node.map(|node| text(self.file, node).trim().to_string());
                            match type_name.as_deref() {
                                Some("Exception" | "BaseException") => {}
                                Some(other) => {
                                    return Err(python_location(
                                        self.file,
                                        handler_type,
                                        format!(
                                            "only catch-all `except Exception` is modeled; `except {other}` would become catch-all in the target"
                                        ),
                                    ))
                                }
                                None => {
                                    return Err(python_location(
                                        self.file,
                                        handler_type,
                                        "except type is malformed",
                                    ))
                                }
                            }
                        }
                        self.scopes.push(BTreeMap::new());
                        let binding = match handler.named_child(0) {
                            Some(parameter) if parameter.kind() == "as_pattern" => {
                                let alias = parameter
                                    .child_by_field_name("alias")
                                    .or_else(|| parameter.named_child(1));
                                let Some(alias) = alias else {
                                    return Err(python_location(
                                        self.file,
                                        parameter,
                                        "except binding is malformed",
                                    ));
                                };
                                let name = text(self.file, alias).trim().to_string();
                                let binding_id = format!("{}::catch::{name}", self.function_id);
                                self.scopes.last_mut().expect("function scope").insert(
                                    name.clone(),
                                    (
                                        binding_id.clone(),
                                        TypeRef {
                                            span: source_span(&self.file.path, alias),
                                            kind: TypeRefKind::Primitive(PrimitiveType::Unit),
                                        },
                                    ),
                                );
                                Some(LocalBinding {
                                    id: binding_id,
                                    name,
                                    span: source_span(&self.file.path, alias),
                                    ty: None,
                                    mutable: false,
                                })
                            }
                            _ => None,
                        };
                        let catch_body = handler
                            .child_by_field_name("body")
                            .or_else(|| handler.named_child(1))
                            .ok_or_else(|| {
                                python_location(self.file, *handler, "except has no body")
                            })?;
                        let catch_body = self.lower_statement(catch_body)?;
                        self.scopes.pop();
                        Some(CatchClause {
                            binding,
                            body: Box::new(catch_body.unwrap_or(Statement {
                                id: format!("{id}::catch"),
                                span: span.clone(),
                                kind: StatementKind::Block {
                                    statements: Vec::new(),
                                },
                            })),
                        })
                    }
                    None => None,
                };
                let finally = match finally {
                    Some(finally) => {
                        let finally_body = finally
                            .child_by_field_name("body")
                            .or_else(|| finally.named_child(0))
                            .ok_or_else(|| {
                                python_location(self.file, finally, "finally has no body")
                            })?;
                        self.scopes.push(BTreeMap::new());
                        let finally_body = self.lower_statement(finally_body)?;
                        self.scopes.pop();
                        finally_body.map(Box::new)
                    }
                    None => None,
                };
                StatementKind::Try {
                    body: Box::new(body.unwrap_or(Statement {
                        id: format!("{id}::try"),
                        span: span.clone(),
                        kind: StatementKind::Block {
                            statements: Vec::new(),
                        },
                    })),
                    catch,
                    finally,
                }
            }
            "annotated_assignment" => {
                let left = node
                    .child_by_field_name("left")
                    .ok_or_else(|| python_location(self.file, node, "annotation has no target"))?;
                if left.kind() != "identifier" {
                    return Err(python_location(
                        self.file,
                        left,
                        "only simple identifier annotations are supported",
                    ));
                }
                let name = text(self.file, left).trim().to_string();
                let ty_node = node
                    .child_by_field_name("type")
                    .ok_or_else(|| python_location(self.file, node, "annotation has no type"))?;
                let ty = lower_type(
                    self.file,
                    ty_node,
                    self.types,
                    self.imports,
                    self.global_types,
                )?;
                let initializer = match node.child_by_field_name("right") {
                    Some(right) => Some(self.lower_expression(right)?),
                    None => None,
                };
                let binding_id =
                    format!("{}::local::{}::{name}", self.function_id, self.next_local);
                self.next_local += 1;
                self.scopes
                    .last_mut()
                    .expect("function scope")
                    .insert(name.clone(), (binding_id.clone(), ty.clone()));
                StatementKind::Let {
                    binding: LocalBinding {
                        id: binding_id,
                        name,
                        span: source_span(&self.file.path, left),
                        ty: Some(ty),
                        mutable: false,
                    },
                    initializer,
                }
            }
            "function_definition" | "class_definition" | "decorated_definition" => {
                return Err(python_location(
                    self.file,
                    node,
                    "nested function and class definitions are unsupported",
                ))
            }
            "global_statement" | "nonlocal_statement" => {
                return Err(python_location(
                    self.file,
                    node,
                    "global and nonlocal declarations are unsupported",
                ))
            }
            "with_statement" => {
                return Err(python_location(
                    self.file,
                    node,
                    "with statements are unsupported",
                ))
            }
            "match_statement" => self.lower_match(node)?,
            "assert_statement" => {
                return Err(python_location(
                    self.file,
                    node,
                    "assert statements are unsupported",
                ))
            }
            "delete_statement" => {
                return Err(python_location(
                    self.file,
                    node,
                    "del statements are unsupported",
                ))
            }
            other => {
                return Err(python_location(
                    self.file,
                    node,
                    format!("unsupported Python statement `{other}`"),
                ))
            }
        };
        Ok(Some(Statement { id, span, kind }))
    }

    /// Lowers the subset of Python `match` that maps exactly onto a literal
    /// `switch`: one integer, float or string literal pattern per case, or the
    /// `_` wildcard (which must come last). Guards, captures, sequence/class
    /// patterns, or-patterns and singleton patterns (`None`/`True`/`False`, whose
    /// match uses identity rather than equality) are refused.
    fn lower_match(&mut self, node: tree_sitter::Node<'_>) -> Result<StatementKind, ProjectError> {
        let subject = node
            .child_by_field_name("subject")
            .ok_or_else(|| python_location(self.file, node, "match statement has no subject"))?;
        let discriminant = self.lower_expression(subject)?;
        let body = node
            .child_by_field_name("body")
            .ok_or_else(|| python_location(self.file, node, "match statement has no body"))?;
        let mut cases = Vec::new();
        let mut seen_wildcard = false;
        let mut cursor = body.walk();
        for clause in body.named_children(&mut cursor) {
            if clause.kind() != "case_clause" {
                return Err(python_location(
                    self.file,
                    clause,
                    "unsupported match body entry",
                ));
            }
            if seen_wildcard {
                return Err(python_location(
                    self.file,
                    clause,
                    "unreachable case after the `_` wildcard",
                ));
            }
            if clause.child_by_field_name("guard").is_some() {
                return Err(python_location(
                    self.file,
                    clause,
                    "match guards are unsupported",
                ));
            }
            let patterns = clause
                .children(&mut clause.walk())
                .filter(|child| child.kind() == "case_pattern")
                .collect::<Vec<_>>();
            let [pattern] = patterns.as_slice() else {
                return Err(python_location(
                    self.file,
                    clause,
                    "sequence patterns are unsupported",
                ));
            };
            let test = if text(self.file, *pattern).trim() == "_" {
                seen_wildcard = true;
                None
            } else {
                let pattern_node = pattern.named_child(0).ok_or_else(|| {
                    python_location(self.file, *pattern, "case pattern has no content")
                })?;
                match pattern_node.kind() {
                    "integer" | "float" | "string" => Some(self.lower_expression(pattern_node)?),
                    other => {
                        return Err(python_location(
                            self.file,
                            pattern_node,
                            format!(
                                "match pattern `{other}` is unsupported; only integer, float, string and `_` patterns are modeled"
                            ),
                        ))
                    }
                }
            };
            let consequence = clause
                .child_by_field_name("consequence")
                .ok_or_else(|| python_location(self.file, clause, "case clause has no body"))?;
            self.scopes.push(BTreeMap::new());
            let lowered = self.lower_statement(consequence)?;
            self.scopes.pop();
            let statements = match lowered.map(|statement| statement.kind) {
                Some(StatementKind::Block { statements }) => statements,
                None => Vec::new(),
                Some(_) => {
                    return Err(python_location(
                        self.file,
                        consequence,
                        "case body did not lower to a block",
                    ))
                }
            };
            cases.push(SwitchCase { test, statements });
        }
        if cases.is_empty() {
            return Err(python_location(
                self.file,
                node,
                "match statement has no cases",
            ));
        }
        Ok(StatementKind::Switch {
            discriminant,
            cases,
        })
    }

    fn lower_elif(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<Option<Statement>, ProjectError> {
        let condition = node
            .child_by_field_name("condition")
            .ok_or_else(|| python_location(self.file, node, "elif has no condition"))?;
        let consequence = node
            .child_by_field_name("consequence")
            .ok_or_else(|| python_location(self.file, node, "elif has no body"))?;
        let alternative = node.child_by_field_name("alternative");
        let then_branch = self.lower_statement(consequence)?.unwrap_or(Statement {
            id: format!("{:?}::elif", source_span(&self.file.path, node)),
            span: source_span(&self.file.path, node),
            kind: StatementKind::Block {
                statements: Vec::new(),
            },
        });
        let else_branch = match alternative {
            Some(alternative) => {
                self.scopes.push(BTreeMap::new());
                let lowered = self.lower_alternative(alternative)?;
                self.scopes.pop();
                lowered.map(Box::new)
            }
            None => None,
        };
        Ok(Some(Statement {
            id: format!("{:?}::elif", source_span(&self.file.path, node)),
            span: source_span(&self.file.path, node),
            kind: StatementKind::If {
                condition: self.lower_expression(condition)?,
                then_branch: Box::new(then_branch),
                else_branch,
            },
        }))
    }

    /// Lowers an `if`/`elif` alternative: a chained `elif`, an `else` clause or a
    /// plain statement.
    fn lower_alternative(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<Option<Statement>, ProjectError> {
        match node.kind() {
            "elif_clause" => self.lower_elif(node),
            "else_clause" => {
                let body = node
                    .child_by_field_name("body")
                    .ok_or_else(|| python_location(self.file, node, "else has no body"))?;
                self.lower_statement(body)
            }
            _ => self.lower_statement(node),
        }
    }

    fn lower_annotated_assignment(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<Statement, ProjectError> {
        let left = node
            .child_by_field_name("left")
            .ok_or_else(|| python_location(self.file, node, "annotation has no target"))?;
        if left.kind() != "identifier" {
            return Err(python_location(
                self.file,
                left,
                "only simple identifier annotations are supported",
            ));
        }
        let name = text(self.file, left).trim().to_string();
        let ty_node = node
            .child_by_field_name("type")
            .ok_or_else(|| python_location(self.file, node, "annotation has no type"))?;
        let ty = lower_type(
            self.file,
            ty_node,
            self.types,
            self.imports,
            self.global_types,
        )?;
        let initializer = match node.child_by_field_name("right") {
            Some(right) => Some(self.lower_expression(right)?),
            None => None,
        };
        let binding_id = format!("{}::local::{}::{name}", self.function_id, self.next_local);
        self.next_local += 1;
        self.scopes
            .last_mut()
            .expect("function scope")
            .insert(name.clone(), (binding_id.clone(), ty.clone()));
        Ok(Statement {
            id: format!("{binding_id}::stmt"),
            span: source_span(&self.file.path, node),
            kind: StatementKind::Let {
                binding: LocalBinding {
                    id: binding_id,
                    name,
                    span: source_span(&self.file.path, left),
                    ty: Some(ty),
                    mutable: false,
                },
                initializer,
            },
        })
    }

    fn lower_assignment(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        let left = node
            .child_by_field_name("left")
            .ok_or_else(|| python_location(self.file, node, "assignment has no target"))?;
        let right = node
            .child_by_field_name("right")
            .ok_or_else(|| python_location(self.file, node, "assignment has no value"))?;
        if matches!(left.kind(), "pattern_list" | "tuple_pattern") {
            return Err(python_location(
                self.file,
                left,
                "tuple unpacking assignments are unsupported",
            ));
        }
        if node.child_by_field_name("type").is_some() {
            return Err(python_location(
                self.file,
                node,
                "type comments are unsupported",
            ));
        }
        // A second assignment to an existing local makes its declaration mutable;
        // the binding itself was already emitted, so it is marked afterwards.
        let rebound_id = if left.kind() == "identifier" {
            let name = text(self.file, left).trim();
            self.scopes
                .iter()
                .rev()
                .find_map(|scope| scope.get(name))
                .map(|(id, _)| id.clone())
        } else {
            None
        };
        if let Some(id) = rebound_id {
            self.rebound.insert(id);
        }
        Ok(Statement {
            id: format!("{:?}::assignment::stmt", source_span(&self.file.path, node)),
            span: source_span(&self.file.path, node),
            kind: StatementKind::Assignment {
                target: self.lower_expression(left)?,
                value: self.lower_expression(right)?,
            },
        })
    }
}

/// Marks `LocalBinding.mutable` on declarations whose ID was assigned again
/// after the declaration, so a backend that cares (Rust `let mut`) can see it.
fn mark_rebound_bindings(statement: &mut Statement, rebound: &std::collections::HashSet<String>) {
    match &mut statement.kind {
        StatementKind::Block { statements } => {
            for statement in statements {
                mark_rebound_bindings(statement, rebound);
            }
        }
        StatementKind::Let { binding, .. } => {
            if rebound.contains(&binding.id) {
                binding.mutable = true;
            }
        }
        StatementKind::If {
            then_branch,
            else_branch,
            ..
        } => {
            mark_rebound_bindings(then_branch, rebound);
            if let Some(branch) = else_branch {
                mark_rebound_bindings(branch, rebound);
            }
        }
        StatementKind::While { body, .. } => mark_rebound_bindings(body, rebound),
        StatementKind::For {
            initializer, body, ..
        } => {
            if let Some(initializer) = initializer {
                mark_rebound_bindings(initializer, rebound);
            }
            mark_rebound_bindings(body, rebound);
        }
        StatementKind::ForEach { binding, body, .. } => {
            if rebound.contains(&binding.id) {
                binding.mutable = true;
            }
            mark_rebound_bindings(body, rebound);
        }
        StatementKind::Try {
            body,
            catch,
            finally,
        } => {
            mark_rebound_bindings(body, rebound);
            if let Some(catch) = catch {
                if let Some(binding) = &mut catch.binding {
                    if rebound.contains(&binding.id) {
                        binding.mutable = true;
                    }
                }
                mark_rebound_bindings(&mut catch.body, rebound);
            }
            if let Some(finally) = finally {
                mark_rebound_bindings(finally, rebound);
            }
        }
        StatementKind::Switch { cases, .. } => {
            for case in cases {
                for statement in &mut case.statements {
                    mark_rebound_bindings(statement, rebound);
                }
            }
        }
        _ => {}
    }
}

fn parse_python_string(source: &str) -> Option<String> {
    let source = source.trim();
    let prefix_length = source
        .chars()
        .take_while(|character| character.is_ascii_alphabetic())
        .count();
    let prefix = &source[..prefix_length].to_ascii_lowercase();
    if prefix.contains('f') || prefix.contains('b') {
        return None;
    }
    let rest = &source[prefix_length..];
    let quote = rest.chars().next()?;
    if !matches!(quote, '\'' | '"') {
        return None;
    }
    let triple = rest.starts_with(&quote.to_string().repeat(3));
    let (body, raw) = if triple {
        (
            rest.strip_prefix(&quote.to_string().repeat(3))?
                .strip_suffix(&quote.to_string().repeat(3))?,
            true,
        )
    } else {
        (rest.strip_prefix(quote)?.strip_suffix(quote)?, false)
    };
    let _ = raw;
    if prefix.contains('r') {
        return Some(body.to_string());
    }
    let mut value = String::new();
    let mut characters = body.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            value.push(character);
            continue;
        }
        match characters.next()? {
            'n' => value.push('\n'),
            't' => value.push('\t'),
            'r' => value.push('\r'),
            '\\' => value.push('\\'),
            '\'' => value.push('\''),
            '"' => value.push('"'),
            other => {
                value.push('\\');
                value.push(other);
            }
        }
    }
    Some(value)
}

#[derive(Clone, Copy)]
struct PythonContext<'a> {
    classes: &'a PyClassTable,
    types: &'a BTreeMap<String, TypeSymbol>,
    imports: &'a BTreeMap<String, ImportSymbol>,
    global_types: &'a BTreeMap<(String, String), TypeSymbol>,
    functions: &'a BTreeMap<String, FunctionSymbol>,
}

fn lower_function(
    file: &PythonFile,
    node: tree_sitter::Node<'_>,
    declaration_id: &str,
    context: PythonContext<'_>,
    this_type: Option<&TypeRef>,
) -> Result<FunctionDeclaration, ProjectError> {
    lower_function_inner(file, node, declaration_id, context, this_type, false)
}

/// `stub` lowers a bodiless signature (a protocol method): the body is not read.
fn lower_function_inner(
    file: &PythonFile,
    node: tree_sitter::Node<'_>,
    declaration_id: &str,
    context: PythonContext<'_>,
    this_type: Option<&TypeRef>,
    stub: bool,
) -> Result<FunctionDeclaration, ProjectError> {
    let parameters_node = node
        .child_by_field_name("parameters")
        .ok_or_else(|| python_location(file, node, "function has no parameters"))?;
    let mut used_type_vars = Vec::new();
    type_vars_under(file, parameters_node, context.types, &mut used_type_vars);
    if let Some(annotation) = node.child_by_field_name("return_type") {
        type_vars_under(file, annotation, context.types, &mut used_type_vars);
    }
    let (type_parameters, scoped_types) =
        scope_type_vars(file, node, declaration_id, &used_type_vars, context.types);
    let (types, imports, global_types, functions) = (
        &scoped_types,
        context.imports,
        context.global_types,
        context.functions,
    );
    let return_type = match node.child_by_field_name("return_type") {
        Some(annotation) => lower_type(file, annotation, types, imports, global_types)?,
        None => TypeRef {
            span: source_span(&file.path, node),
            kind: TypeRefKind::Primitive(PrimitiveType::Unit),
        },
    };
    let async_ = node
        .children(&mut node.walk())
        .any(|child| child.kind() == "async");

    let mut lowering = PythonLowering {
        classes: context.classes,
        file,
        function_id: declaration_id,
        types,
        imports,
        global_types,
        functions,
        scopes: vec![BTreeMap::new()],
        next_local: 0,
        rebound: std::collections::HashSet::new(),
    };
    let mut parameters = Vec::new();
    let mut cursor = parameters_node.walk();
    for (index, parameter) in parameters_node.named_children(&mut cursor).enumerate() {
        match parameter.kind() {
            "identifier" => {
                let name = text(file, parameter).trim();
                if name == "self" {
                    continue;
                }
                return Err(python_location(
                    file,
                    parameter,
                    format!("parameter `{name}` requires a type annotation"),
                ));
            }
            "typed_parameter" => {
                let name = parameter
                    .child_by_field_name("name")
                    .or_else(|| parameter.named_child(0))
                    .ok_or_else(|| python_location(file, parameter, "parameter has no name"))?;
                if name.kind() != "identifier" {
                    return Err(python_location(
                        file,
                        name,
                        "only simple identifier parameters are supported",
                    ));
                }
                let parameter_name = text(file, name).trim().to_string();
                if parameter_name == "self" {
                    continue;
                }
                let annotation = parameter
                    .child_by_field_name("type")
                    .or_else(|| parameter.named_child(1))
                    .ok_or_else(|| {
                        python_location(file, parameter, "parameter has no type annotation")
                    })?;
                let ty = lower_type(file, annotation, types, imports, global_types)?;
                let id = format!("{declaration_id}::param::{index}::{parameter_name}");
                lowering
                    .scopes
                    .last_mut()
                    .expect("function scope")
                    .insert(parameter_name.clone(), (id.clone(), ty.clone()));
                parameters.push(Parameter {
                    id,
                    name: parameter_name,
                    span: source_span(&file.path, name),
                    ty,
                });
            }
            "default_parameter" | "typed_default_parameter" => {
                return Err(python_location(
                    file,
                    parameter,
                    "default parameter values are unsupported",
                ))
            }
            "list_splat_pattern" | "dictionary_splat_pattern" => {
                return Err(python_location(
                    file,
                    parameter,
                    "*args and **kwargs are unsupported",
                ))
            }
            other => {
                return Err(python_location(
                    file,
                    parameter,
                    format!("unsupported parameter `{other}`"),
                ))
            }
        }
    }
    if let Some(parameter_type) = this_type {
        let id = format!("{declaration_id}::this");
        lowering
            .scopes
            .last_mut()
            .expect("function scope")
            .insert("self".to_string(), (id.clone(), parameter_type.clone()));
        parameters.push(Parameter {
            id,
            name: "this".to_string(),
            span: parameter_type.span.clone(),
            ty: parameter_type.clone(),
        });
    }
    let body_node = node
        .child_by_field_name("body")
        .ok_or_else(|| python_location(file, node, "function has no body"))?;
    if stub {
        return Ok(FunctionDeclaration {
            type_parameters,
            async_,
            parameters,
            return_type,
            body: None,
        });
    }
    let block = lowering.lower_statement(body_node)?;
    let body = match block {
        Some(statement) => Some(statement),
        None => Some(Statement {
            id: format!("{declaration_id}::body"),
            span: source_span(&file.path, body_node),
            kind: StatementKind::Block {
                statements: Vec::new(),
            },
        }),
    };
    let mut body = body;
    if let Some(statement) = &mut body {
        mark_rebound_bindings(statement, &lowering.rebound);
    }
    if node.child_by_field_name("return_type").is_none()
        && body
            .as_ref()
            .is_some_and(universal_core::statement_returns_value)
    {
        return Err(python_location(
            file,
            node,
            "function returns a value but has no return type annotation",
        ));
    }
    Ok(FunctionDeclaration {
        type_parameters,
        async_,
        parameters,
        return_type,
        body,
    })
}

/// Names bound by `T = TypeVar("T")` at module level. Bounds, constraints and variance
/// are refused.
fn module_type_vars(file: &PythonFile) -> Result<BTreeMap<String, Option<String>>, ProjectError> {
    let mut names = BTreeMap::new();
    let root = file.tree.root_node();
    let mut cursor = root.walk();
    for statement in root.children(&mut cursor) {
        if statement.kind() != "expression_statement" {
            continue;
        }
        let Some(assignment) = statement.named_child(0) else {
            continue;
        };
        if assignment.kind() != "assignment" || assignment.child_by_field_name("type").is_some() {
            continue;
        }
        let (Some(left), Some(right)) = (
            assignment.child_by_field_name("left"),
            assignment.child_by_field_name("right"),
        ) else {
            continue;
        };
        if left.kind() != "identifier" || right.kind() != "call" {
            continue;
        }
        let callee = right
            .child_by_field_name("function")
            .map(|node| text(file, node).trim().to_string())
            .unwrap_or_default();
        if callee != "TypeVar" && callee != "typing.TypeVar" {
            continue;
        }
        let mut bound = None;
        if let Some(arguments) = right.child_by_field_name("arguments") {
            let mut arguments_cursor = arguments.walk();
            for (index, argument) in arguments.named_children(&mut arguments_cursor).enumerate() {
                let is_bound = argument.kind() == "keyword_argument"
                    && argument
                        .child_by_field_name("name")
                        .is_some_and(|name| text(file, name).trim() == "bound");
                if index == 0 && argument.kind() == "string" {
                    continue;
                }
                if is_bound {
                    let value = argument.child_by_field_name("value");
                    match value {
                        Some(value) if value.kind() == "identifier" => {
                            bound = Some(text(file, value).trim().to_string());
                            continue;
                        }
                        _ => {}
                    }
                }
                return Err(python_location(
                    file,
                    argument,
                    "only `bound=<Protocol>` is supported on a TypeVar; constraints and variance are unsupported",
                ));
            }
        }
        names.insert(text(file, left).trim().to_string(), bound);
    }
    Ok(names)
}

/// Names of module TypeVars mentioned under `node`, in first-use order.
fn type_vars_under(
    file: &PythonFile,
    node: tree_sitter::Node<'_>,
    types: &BTreeMap<String, TypeSymbol>,
    out: &mut Vec<String>,
) {
    if node.kind() == "identifier" {
        let name = text(file, node).trim();
        if types.get(name).is_some_and(|symbol| symbol.type_var) && !out.iter().any(|n| n == name) {
            out.push(name.to_string());
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        type_vars_under(file, child, types, out);
    }
}

/// Scoped copies of `names` as ordinary type symbols owned by `owner_id`.
fn scope_type_vars(
    file: &PythonFile,
    anchor: tree_sitter::Node<'_>,
    owner_id: &str,
    names: &[String],
    types: &BTreeMap<String, TypeSymbol>,
) -> (
    Vec<universal_core::TypeParameter>,
    BTreeMap<String, TypeSymbol>,
) {
    let mut scoped = types.clone();
    let mut parameters = Vec::new();
    for name in names {
        let id = format!("{owner_id}::type_param::{name}");
        let bounds = types
            .get(name)
            .and_then(|symbol| symbol.type_var_bound.as_ref())
            .and_then(|bound| types.get(bound))
            .filter(|symbol| symbol.protocol)
            .map(|symbol| vec![symbol.declaration_id.clone()])
            .unwrap_or_default();
        scoped.insert(
            name.clone(),
            TypeSymbol {
                declaration_id: id.clone(),
                constructible: false,
                protocol: false,
                type_var: false,
                type_var_bound: None,
            },
        );
        parameters.push(universal_core::TypeParameter {
            id,
            name: name.clone(),
            bounds,
            span: source_span(&file.path, anchor),
        });
    }
    (parameters, scoped)
}

/// True when a function body is only `...`, `pass` and/or a docstring.
fn is_stub_body(file: &PythonFile, body: tree_sitter::Node<'_>) -> bool {
    let mut cursor = body.walk();
    let stub = body.named_children(&mut cursor).all(|statement| {
        statement.kind() == "pass_statement"
            || (statement.kind() == "expression_statement"
                && statement
                    .named_child(0)
                    .is_some_and(|child| matches!(child.kind(), "ellipsis" | "string")))
    });
    let _ = file;
    stub
}

/// `class Shape(Protocol): def area(self) -> float: ...` becomes an IR interface.
fn lower_protocol_class(
    file: &PythonFile,
    node: tree_sitter::Node<'_>,
    declaration_id: &str,
    bases: Vec<String>,
    context: PythonContext<'_>,
) -> Result<DeclarationKind, ProjectError> {
    let body = node
        .child_by_field_name("body")
        .ok_or_else(|| python_location(file, node, "protocol has no body"))?;
    let mut members = Vec::new();
    let mut cursor = body.walk();
    for member in body.named_children(&mut cursor) {
        match member.kind() {
            "function_definition" => {
                let name = declared_name(file, member)
                    .ok_or_else(|| python_location(file, member, "method has no name"))?;
                let body_node = member
                    .child_by_field_name("body")
                    .ok_or_else(|| python_location(file, member, "method has no body"))?;
                if !is_stub_body(file, body_node) {
                    return Err(python_location(
                        file,
                        member,
                        "protocol methods must have a stub body (`...`)",
                    ));
                }
                let member_id = format!("{declaration_id}::member::{name}");
                let function = lower_function_inner(file, member, &member_id, context, None, true)?;
                if function.async_ {
                    return Err(python_location(
                        file,
                        member,
                        "async protocol methods are unsupported",
                    ));
                }
                members.push(ClassMember {
                    id: member_id,
                    name,
                    span: source_span(&file.path, member),
                    visibility: Visibility::Public,
                    kind: ClassMemberKind::Method(function),
                });
            }
            "expression_statement" | "pass_statement" => {
                let is_docstring_or_pass = member.kind() == "pass_statement"
                    || member
                        .named_child(0)
                        .is_some_and(|child| matches!(child.kind(), "string" | "ellipsis"));
                if !is_docstring_or_pass {
                    return Err(python_location(
                        file,
                        member,
                        "protocol data members cannot be mixed with methods; only methods are supported",
                    ));
                }
            }
            other => {
                return Err(python_location(
                    file,
                    member,
                    format!("protocol member `{other}` is unsupported"),
                ))
            }
        }
    }
    Ok(DeclarationKind::Interface(Box::new(InterfaceDeclaration {
        type_parameters: Vec::new(),
        extends: bases,
        members,
    })))
}

fn is_protocol_header(file: &PythonFile, node: tree_sitter::Node<'_>) -> bool {
    node.child_by_field_name("superclasses")
        .is_some_and(|superclasses| {
            let mut cursor = superclasses.walk();
            let found = superclasses
                .named_children(&mut cursor)
                .any(|base| text(file, base).trim().ends_with("Protocol"));
            found
        })
}

fn lower_class(
    file: &PythonFile,
    node: tree_sitter::Node<'_>,
    declaration_id: &str,
    context: PythonContext<'_>,
) -> Result<DeclarationKind, ProjectError> {
    let PythonContext {
        classes,
        types,
        imports,
        global_types,
        functions,
    } = context;
    let module = module_id(&file.path);
    let this_type = TypeRef {
        span: source_span(&file.path, node),
        kind: TypeRefKind::Named(declaration_id.to_string()),
    };
    let mut bases = Vec::new();
    let mut implements = Vec::new();
    let mut is_protocol = false;
    // `class Box(Generic[T])`: T becomes a type parameter scoped to this class.
    let mut class_type_vars = Vec::new();
    if let Some(superclasses) = node.child_by_field_name("superclasses") {
        let mut cursor = superclasses.walk();
        for base in superclasses.named_children(&mut cursor) {
            if matches!(base.kind(), "subscript" | "generic_type")
                && text(file, base).trim_start().starts_with("Generic[")
            {
                type_vars_under(file, base, types, &mut class_type_vars);
            }
        }
    }
    let (class_type_parameters, class_types) =
        scope_type_vars(file, node, declaration_id, &class_type_vars, types);
    let types = &class_types;
    if let Some(superclasses) = node.child_by_field_name("superclasses") {
        let mut cursor = superclasses.walk();
        for base in superclasses.named_children(&mut cursor) {
            if base.kind() == "keyword_argument" {
                return Err(python_location(
                    file,
                    base,
                    "class keyword arguments (metaclasses) are unsupported",
                ));
            }
            if matches!(base.kind(), "subscript" | "generic_type")
                && text(file, base).trim_start().starts_with("Generic[")
            {
                continue;
            }
            let name = annotation_name(file, base, imports)
                .ok_or_else(|| python_location(file, base, "base class name is not resolvable"))?;
            if name == "Enum" || name == "IntEnum" || name == "StrEnum" {
                return lower_enum_class(file, node, declaration_id);
            }
            if name == "Protocol" {
                is_protocol = true;
                continue;
            }
            if name == "ABC" {
                return Err(python_location(
                    file,
                    base,
                    "abstract base classes are unsupported; use a Protocol",
                ));
            }
            let symbol =
                resolve_type_symbol(&name, types, imports, global_types).ok_or_else(|| {
                    python_location(file, base, format!("unresolved base class `{name}`"))
                })?;
            if symbol.protocol && !is_protocol_header(file, node) {
                implements.push(symbol.declaration_id);
            } else {
                bases.push(symbol.declaration_id);
            }
        }
    }
    if is_protocol {
        return lower_protocol_class(
            file,
            node,
            declaration_id,
            bases,
            PythonContext {
                classes,
                types,
                imports,
                global_types,
                functions,
            },
        );
    }
    let body = node
        .child_by_field_name("body")
        .ok_or_else(|| python_location(file, node, "class has no body"))?;
    let mut members = Vec::new();
    let mut cursor = body.walk();
    for member in body.named_children(&mut cursor) {
        match member.kind() {
            "expression_statement" => {
                let Some(child) = member.named_child(0) else {
                    continue;
                };
                if child.kind() == "string" {
                    // Class docstrings are no-ops.
                    continue;
                }
                if child.kind() != "assignment" || child.child_by_field_name("type").is_none() {
                    return Err(python_location(
                        file,
                        member,
                        "class-level assignments are unsupported; declare annotated fields",
                    ));
                }
                let left = child
                    .child_by_field_name("left")
                    .ok_or_else(|| python_location(file, child, "field annotation has no name"))?;
                if left.kind() != "identifier" {
                    return Err(python_location(file, left, "unsupported field name"));
                }
                let name = text(file, left).trim().to_string();
                if child.child_by_field_name("right").is_some() {
                    return Err(python_location(
                        file,
                        child,
                        "field defaults are unsupported",
                    ));
                }
                let ty_node = child
                    .child_by_field_name("type")
                    .ok_or_else(|| python_location(file, child, "field annotation has no type"))?;
                let ty = lower_type(file, ty_node, types, imports, global_types)?;
                members.push(ClassMember {
                    id: format!("{declaration_id}::field::{name}"),
                    name,
                    span: source_span(&file.path, child),
                    visibility: Visibility::Public,
                    kind: ClassMemberKind::Field {
                        ty,
                        optional: false,
                    },
                });
            }
            "assignment" => {
                return Err(python_location(
                    file,
                    member,
                    "class-level assignments are unsupported; declare annotated fields",
                ))
            }
            "function_definition" => {
                let name_node = member
                    .child_by_field_name("name")
                    .ok_or_else(|| python_location(file, member, "method has no name"))?;
                let name = text(file, name_node).trim().to_string();
                if name.starts_with("__") && name != "__init__" {
                    return Err(python_location(
                        file,
                        member,
                        format!("dunder method `{name}` is unsupported"),
                    ));
                }
                let member_id = format!("{declaration_id}::member::{name}");
                let function = lower_function(
                    file,
                    member,
                    &member_id,
                    PythonContext {
                        classes,
                        types,
                        imports,
                        global_types,
                        functions,
                    },
                    Some(&this_type),
                )?;
                if name == "__init__" {
                    let (function, derived_fields) = fold_constructor(function, &member_id)?;
                    // `x: int` plus `self.x = x` describes one field, not two.
                    for derived in derived_fields {
                        if !members.iter().any(|existing| {
                            existing.name == derived.name
                                && matches!(existing.kind, ClassMemberKind::Field { .. })
                        }) {
                            members.push(derived);
                        }
                    }
                    members.push(ClassMember {
                        id: member_id,
                        name,
                        span: source_span(&file.path, member),
                        visibility: Visibility::Public,
                        kind: ClassMemberKind::Constructor(function),
                    });
                } else {
                    members.push(ClassMember {
                        id: member_id,
                        name,
                        span: source_span(&file.path, member),
                        visibility: Visibility::Public,
                        kind: ClassMemberKind::Method(function),
                    });
                }
            }
            "comment" => {}
            other if member.is_named() => {
                return Err(python_location(
                    file,
                    member,
                    format!("unsupported class member `{other}`"),
                ))
            }
            _ => {}
        }
    }
    let _ = module;
    Ok(DeclarationKind::Class(Box::new(ClassDeclaration {
        type_parameters: class_type_parameters,
        abstract_: false,
        extends: bases,
        implements,
        members,
    })))
}

/// Field types of a class (annotated fields plus `self.x = x` constructor folds)
/// without lowering other method bodies.
fn scan_class_fields(
    file: &PythonFile,
    node: tree_sitter::Node<'_>,
    declaration_id: &str,
    types: &BTreeMap<String, TypeSymbol>,
    imports: &BTreeMap<String, ImportSymbol>,
    global_types: &BTreeMap<(String, String), TypeSymbol>,
    functions: &BTreeMap<String, FunctionSymbol>,
) -> BTreeMap<String, TypeRef> {
    let mut fields = BTreeMap::new();
    let mut class_type_vars = Vec::new();
    if let Some(superclasses) = node.child_by_field_name("superclasses") {
        let mut cursor = superclasses.walk();
        for base in superclasses.named_children(&mut cursor) {
            if matches!(base.kind(), "subscript" | "generic_type")
                && text(file, base).trim_start().starts_with("Generic[")
            {
                type_vars_under(file, base, types, &mut class_type_vars);
            }
        }
    }
    let (_, class_types) = scope_type_vars(file, node, declaration_id, &class_type_vars, types);
    let Some(body) = node.child_by_field_name("body") else {
        return fields;
    };
    let empty = PyClassTable::default();
    let this_type = TypeRef {
        span: source_span(&file.path, node),
        kind: TypeRefKind::Named(declaration_id.to_string()),
    };
    let mut cursor = body.walk();
    for member in body.named_children(&mut cursor) {
        match member.kind() {
            "expression_statement" => {
                let Some(child) = member.named_child(0) else {
                    continue;
                };
                if child.kind() != "assignment" {
                    continue;
                }
                let (Some(left), Some(ty_node)) = (
                    child.child_by_field_name("left"),
                    child.child_by_field_name("type"),
                ) else {
                    continue;
                };
                if let Ok(ty) = lower_type(file, ty_node, &class_types, imports, global_types) {
                    fields.insert(text(file, left).trim().to_string(), ty);
                }
            }
            "function_definition" => {
                let is_init = member
                    .child_by_field_name("name")
                    .is_some_and(|name| text(file, name).trim() == "__init__");
                if !is_init {
                    continue;
                }
                let member_id = format!("{declaration_id}::member::__init__");
                let Ok(function) = lower_function(
                    file,
                    member,
                    &member_id,
                    PythonContext {
                        classes: &empty,
                        types: &class_types,
                        imports,
                        global_types,
                        functions,
                    },
                    Some(&this_type),
                ) else {
                    continue;
                };
                if let Ok((_, derived)) = fold_constructor(function, &member_id) {
                    for field in derived {
                        if let ClassMemberKind::Field { ty, .. } = field.kind {
                            fields.insert(field.name, ty);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    fields
}

fn fold_constructor(
    mut function: FunctionDeclaration,
    member_id: &str,
) -> Result<(FunctionDeclaration, Vec<ClassMember>), ProjectError> {
    let mut fields = Vec::new();
    let Some(body) = function.body.take() else {
        return Ok((function, fields));
    };
    let StatementKind::Block { statements } = body.kind else {
        return Err(ProjectError::Unsupported(
            "constructor body is not a block".to_string(),
        ));
    };
    let parameter_types = function
        .parameters
        .iter()
        .map(|parameter| (parameter.name.clone(), parameter.ty.clone()))
        .collect::<BTreeMap<_, _>>();
    let mut remaining = Vec::new();
    let mut pure_initialization = true;
    for statement in statements {
        match &statement.kind {
            StatementKind::Assignment { target, value } => {
                let ExpressionKind::Member { target, member } = &target.kind else {
                    pure_initialization = false;
                    remaining.push(statement);
                    continue;
                };
                let ExpressionKind::Identifier { declaration_id } = &target.kind else {
                    pure_initialization = false;
                    remaining.push(statement);
                    continue;
                };
                let ExpressionKind::Identifier {
                    declaration_id: value_id,
                } = &value.kind
                else {
                    pure_initialization = false;
                    remaining.push(statement);
                    continue;
                };
                let Some(parameter) = function
                    .parameters
                    .iter()
                    .find(|parameter| &parameter.id == value_id)
                else {
                    pure_initialization = false;
                    remaining.push(statement);
                    continue;
                };
                let _ = declaration_id;
                fields.push(ClassMember {
                    id: format!("{member_id}::field::{member}"),
                    name: member.clone(),
                    span: statement.span.clone(),
                    visibility: Visibility::Public,
                    kind: ClassMemberKind::Field {
                        ty: parameter_types
                            .get(&parameter.name)
                            .cloned()
                            .unwrap_or_else(|| parameter.ty.clone()),
                        optional: false,
                    },
                });
            }
            _ => {
                pure_initialization = false;
                remaining.push(statement);
            }
        }
    }
    if pure_initialization {
        function.body = Some(Statement {
            id: format!("{member_id}::body"),
            span: function
                .parameters
                .first()
                .map(|parameter| parameter.span.clone())
                .unwrap_or(SourceSpan {
                    source_id: String::new(),
                    start_byte: 0,
                    end_byte: 0,
                }),
            kind: StatementKind::Block {
                statements: Vec::new(),
            },
        });
    }
    Ok((function, fields))
}

fn lower_enum_class(
    file: &PythonFile,
    node: tree_sitter::Node<'_>,
    declaration_id: &str,
) -> Result<DeclarationKind, ProjectError> {
    let body = node
        .child_by_field_name("body")
        .ok_or_else(|| python_location(file, node, "enum has no body"))?;
    let mut variants = Vec::new();
    let mut cursor = body.walk();
    for (index, member) in body.named_children(&mut cursor).enumerate() {
        match member.kind() {
            "expression_statement" => {
                let Some(child) = member.named_child(0) else {
                    continue;
                };
                if child.kind() == "string" {
                    continue;
                }
                if child.kind() != "assignment" {
                    return Err(python_location(file, child, "unsupported enum member"));
                }
                let name = child
                    .child_by_field_name("left")
                    .ok_or_else(|| python_location(file, child, "enum member has no name"))?;
                let value = child
                    .child_by_field_name("right")
                    .ok_or_else(|| python_location(file, child, "enum member has no value"))?;
                let is_auto = value.kind() == "call"
                    && value
                        .child_by_field_name("function")
                        .is_some_and(|function| text(file, function).trim() == "auto");
                if !is_auto {
                    return Err(python_location(
                        file,
                        value,
                        "explicit enum values are unsupported; use auto()",
                    ));
                }
                let name = text(file, name).trim().to_string();
                variants.push(EnumVariant {
                    id: format!("{declaration_id}::variant::{index}::{name}"),
                    name,
                    span: source_span(&file.path, member),
                    fields: Vec::new(),
                });
            }
            other if member.is_named() => {
                return Err(python_location(
                    file,
                    member,
                    format!("unsupported enum member `{other}`"),
                ))
            }
            _ => {}
        }
    }
    Ok(DeclarationKind::Type(TypeDeclaration {
        definition: TypeDefinition::Enum { variants },
    }))
}

pub fn read_python_sources(path: &std::path::Path) -> Result<Vec<(String, Vec<u8>)>, ProjectError> {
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
                "Python scan exceeds the {MAX_FILES} directory-entry limit"
            )));
        }
        let entry = entry.map_err(|error| ProjectError::Scan(error.to_string()))?;
        if entry.file_type().is_symlink() || !entry.file_type().is_file() {
            continue;
        }
        if entry.path().extension().and_then(|value| value.to_str()) != Some("py") {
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

/// Extract a bounded semantic IR from Python sources.
pub fn extract_python_semantic_ir(
    sources: &[(String, Vec<u8>)],
) -> Result<SemanticIr, ProjectError> {
    let files = parse_sources(sources)?;
    if files.is_empty() {
        return Err(ProjectError::Scan(
            "no Python source files were provided".to_string(),
        ));
    }
    let source_paths = files
        .iter()
        .map(|file| file.path.clone())
        .collect::<BTreeSet<_>>();
    let imports = files
        .iter()
        .map(|file| (file.path.clone(), imports_for_file(file, &source_paths)))
        .collect::<BTreeMap<_, _>>();

    let mut symbols = BTreeMap::<String, BTreeMap<String, TypeSymbol>>::new();
    let mut function_symbols = BTreeMap::<String, BTreeMap<String, FunctionSymbol>>::new();
    for file in &files {
        let module = module_id(&file.path);
        let mut types = BTreeMap::new();
        let mut functions = BTreeMap::new();
        for declaration in top_level_declarations(file.tree.root_node()) {
            let Some(name) = declared_name(file, declaration) else {
                continue;
            };
            if declaration.kind() == "function_definition" {
                let symbol_id = declaration_id(&module, "function", &name);
                functions.insert(
                    name,
                    FunctionSymbol {
                        declaration_id: symbol_id,
                    },
                );
            } else {
                let symbol_id = declaration_id(&module, "type", &name);
                let header = text(file, declaration)
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_string();
                types.insert(
                    name,
                    TypeSymbol {
                        declaration_id: symbol_id,
                        constructible: !header.contains("Enum") && !header.contains("Protocol"),
                        protocol: header.contains("Protocol"),
                        type_var: false,
                        type_var_bound: None,
                    },
                );
            }
        }
        for (name, bound) in module_type_vars(file)? {
            types.insert(
                name,
                TypeSymbol {
                    declaration_id: format!("{module}::typevar"),
                    constructible: false,
                    protocol: false,
                    type_var: true,
                    type_var_bound: bound,
                },
            );
        }
        for (name, symbol) in &types {
            if let Some(bound) = &symbol.type_var_bound {
                if !types.get(bound).is_some_and(|target| target.protocol) {
                    return Err(ProjectError::Scan(format!(
                        "{}: TypeVar `{name}` is bound to `{bound}`, which is not a Protocol class in the same file",
                        file.path
                    )));
                }
            }
        }
        symbols.insert(file.path.clone(), types);
        function_symbols.insert(file.path.clone(), functions);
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

    // Pre-pass: field types of every class so attribute chains can be typed.
    let mut class_table = PyClassTable::default();
    for file in &files {
        let file_types = symbols.get(&file.path).cloned().unwrap_or_default();
        let file_imports = imports.get(&file.path).cloned().unwrap_or_default();
        let file_functions = function_symbols
            .get(&file.path)
            .cloned()
            .unwrap_or_default();
        let module = module_id(&file.path);
        let mut cursor = file.tree.root_node().walk();
        for statement in file.tree.root_node().children(&mut cursor) {
            if statement.kind() == "function_definition" {
                if let (Some(name), Some(annotation)) = (
                    declared_name(file, statement),
                    statement.child_by_field_name("return_type"),
                ) {
                    let mut used = Vec::new();
                    type_vars_under(file, annotation, &file_types, &mut used);
                    if used.is_empty() {
                        if let Ok(ty) =
                            lower_type(file, annotation, &file_types, &file_imports, &global_types)
                        {
                            class_table
                                .returns
                                .insert(declaration_id(&module, "function", &name), ty);
                        }
                    }
                }
                continue;
            }
            let definition = match statement.kind() {
                "class_definition" => Some(statement),
                "decorated_definition" => statement
                    .named_children(&mut statement.walk())
                    .find(|child| child.kind() == "class_definition"),
                _ => None,
            };
            let Some(definition) = definition else {
                continue;
            };
            let Some(name) = declared_name(file, definition) else {
                continue;
            };
            let id = declaration_id(&module, "type", &name);
            let fields = scan_class_fields(
                file,
                definition,
                &id,
                &file_types,
                &file_imports,
                &global_types,
                &file_functions,
            );
            class_table.fields.insert(id, fields);
        }
    }

    let mut modules = Vec::new();
    for file in &files {
        let file_types = symbols.get(&file.path).cloned().unwrap_or_default();
        let file_imports = imports.get(&file.path).cloned().unwrap_or_default();
        let mut file_functions = function_symbols
            .get(&file.path)
            .cloned()
            .unwrap_or_default();
        for (local_name, import) in &file_imports {
            if let Some(source) = &import.resolved_source_id {
                if let Some(symbol) =
                    global_functions.get(&(source.clone(), import.imported_name.clone()))
                {
                    file_functions.insert(local_name.clone(), symbol.clone());
                }
            }
        }
        let module = module_id(&file.path);
        let mut declarations = Vec::new();
        let mut cursor = file.tree.root_node().walk();
        for statement in file.tree.root_node().children(&mut cursor) {
            match statement.kind() {
                "function_definition" => {
                    let name = declared_name(file, statement)
                        .ok_or_else(|| python_location(file, statement, "function has no name"))?;
                    let id = declaration_id(&module, "function", &name);
                    let function = lower_function(
                        file,
                        statement,
                        &id,
                        PythonContext {
                            classes: &class_table,
                            types: &file_types,
                            imports: &file_imports,
                            global_types: &global_types,
                            functions: &file_functions,
                        },
                        None,
                    )?;
                    declarations.push(Declaration {
                        id,
                        name,
                        span: source_span(&file.path, statement),
                        kind: DeclarationKind::Function(Box::new(function)),
                    });
                }
                "class_definition" => {
                    let name = declared_name(file, statement)
                        .ok_or_else(|| python_location(file, statement, "class has no name"))?;
                    let id = declaration_id(&module, "type", &name);
                    let kind = lower_class(
                        file,
                        statement,
                        &id,
                        PythonContext {
                            classes: &class_table,
                            types: &file_types,
                            imports: &file_imports,
                            global_types: &global_types,
                            functions: &file_functions,
                        },
                    )?;
                    declarations.push(Declaration {
                        id,
                        name,
                        span: source_span(&file.path, statement),
                        kind,
                    });
                }
                "decorated_definition" => {
                    let decorators = statement
                        .named_children(&mut statement.walk())
                        .filter(|child| child.kind() == "decorator")
                        .collect::<Vec<_>>();
                    let definition = statement
                        .named_children(&mut statement.walk())
                        .find(|child| {
                            matches!(child.kind(), "function_definition" | "class_definition")
                        })
                        .ok_or_else(|| {
                            python_location(file, statement, "decorated definition is empty")
                        })?;
                    if definition.kind() != "class_definition" {
                        return Err(python_location(
                            file,
                            definition,
                            "decorated functions are unsupported",
                        ));
                    }
                    for decorator in decorators {
                        let supported = decorator
                            .named_child(0)
                            .is_some_and(|name| text(file, name).trim() == "dataclass");
                        if !supported {
                            return Err(python_location(
                                file,
                                decorator,
                                "only the @dataclass decorator is supported",
                            ));
                        }
                    }
                    let name = declared_name(file, definition)
                        .ok_or_else(|| python_location(file, definition, "class has no name"))?;
                    let id = declaration_id(&module, "type", &name);
                    let kind = lower_class(
                        file,
                        definition,
                        &id,
                        PythonContext {
                            classes: &class_table,
                            types: &file_types,
                            imports: &file_imports,
                            global_types: &global_types,
                            functions: &file_functions,
                        },
                    )?;
                    declarations.push(Declaration {
                        id,
                        name,
                        span: source_span(&file.path, statement),
                        kind,
                    });
                }
                "import_statement" | "import_from_statement" => {}
                "expression_statement" => {
                    let Some(child) = statement.named_child(0) else {
                        continue;
                    };
                    if child.kind() == "string" {
                        continue;
                    }
                    if child.kind() == "assignment" {
                        let left = child.child_by_field_name("left").ok_or_else(|| {
                            python_location(file, child, "module assignment has no target")
                        })?;
                        if left.kind() != "identifier" {
                            return Err(python_location(
                                file,
                                left,
                                "only simple module-level assignments are supported",
                            ));
                        }
                        let name = text(file, left).trim().to_string();
                        if file_types.get(&name).is_some_and(|symbol| symbol.type_var) {
                            continue;
                        }
                        return Err(python_location(
                            file,
                            child,
                            format!(
                                "module-level constant `{name}` is untyped; annotate it or move it into a function"
                            ),
                        ));
                    }
                    if child.kind() == "annotated_assignment" {
                        let left = child.child_by_field_name("left").ok_or_else(|| {
                            python_location(file, child, "module annotation has no target")
                        })?;
                        if left.kind() != "identifier" {
                            return Err(python_location(
                                file,
                                left,
                                "only simple module-level annotations are supported",
                            ));
                        }
                        let name = text(file, left).trim().to_string();
                        let ty_node = child.child_by_field_name("type").ok_or_else(|| {
                            python_location(file, child, "module annotation has no type")
                        })?;
                        let ty =
                            lower_type(file, ty_node, &file_types, &file_imports, &global_types)?;
                        let initializer = match child.child_by_field_name("right") {
                            Some(right) => {
                                let mut lowering = PythonLowering {
                                    classes: &class_table,
                                    file,
                                    function_id: &format!("{module}::module"),
                                    types: &file_types,
                                    imports: &file_imports,
                                    global_types: &global_types,
                                    functions: &file_functions,
                                    scopes: vec![BTreeMap::new()],
                                    next_local: 0,
                                    rebound: std::collections::HashSet::new(),
                                };
                                Some(lowering.lower_expression(right)?)
                            }
                            None => None,
                        };
                        declarations.push(Declaration {
                            id: format!("{module}::variable::{name}"),
                            name,
                            span: source_span(&file.path, statement),
                            kind: DeclarationKind::Variable(universal_core::VariableDeclaration {
                                ty,
                                mutable: false,
                                initializer,
                            }),
                        });
                        continue;
                    }
                    if child.kind() == "if_statement" {
                        return Err(python_location(
                            file,
                            child,
                            "module-level control flow (such as `if __name__ == \"__main__\"`) is unsupported",
                        ));
                    }
                    return Err(python_location(
                        file,
                        child,
                        format!("unsupported module-level statement `{}`", child.kind()),
                    ));
                }
                other => {
                    return Err(python_location(
                        file,
                        statement,
                        format!("unsupported module-level statement `{other}`"),
                    ))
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
            id: module,
            name: file.path.clone(),
            span,
            declarations,
        });
    }

    let ir = SemanticIr {
        metadata: SemanticIrMetadata {
            schema_version: SEMANTIC_IR_SCHEMA_VERSION,
            ir_version: SEMANTIC_IR_VERSION.to_string(),
            source_language: "python".to_string(),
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
            "Python frontend produced invalid semantic IR: {messages}"
        )));
    }
    Ok(ir)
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
    fn extracts_typed_python_modules_into_valid_ir() {
        let ir = extract_python_semantic_ir(&sources(&[(
            "models.py",
            "from dataclasses import dataclass\n\n@dataclass\nclass User:\n    id: int\n    name: str\n\ndef add(a: int, b: int) -> int:\n    total: int = a + b\n    return total\n\nclass Direction(Enum):\n    Up = auto()\n    Down = auto()\n",
        )]))
        .unwrap();

        assert!(ir.validate().is_valid(), "{:?}", ir.validate().diagnostics);
        assert_eq!(ir.metadata.source_language, "python");
        let declarations = &ir.modules[0].declarations;
        assert!(declarations.iter().any(|item| item.name == "User"));
        assert!(declarations.iter().any(|item| item.name == "add"));
        assert!(declarations.iter().any(|item| item.name == "Direction"));
        let add = declarations.iter().find(|item| item.name == "add").unwrap();
        let DeclarationKind::Function(function) = &add.kind else {
            panic!("add should be a function");
        };
        assert_eq!(function.parameters.len(), 2);

        let json = serde_json::to_value(&ir).unwrap();
        assert_eq!(SemanticIr::from_json_value(&json).unwrap(), ir);
    }

    #[test]
    fn rejects_dynamic_python_constructs_with_a_location() {
        let error =
            extract_python_semantic_ir(&sources(&[("bad.py", "def f(x):\n    return x\n")]))
                .unwrap_err()
                .to_string();
        assert!(error.contains("requires a type annotation"), "{error}");
        assert!(error.contains("bad.py:1"), "{error}");

        let error = extract_python_semantic_ir(&sources(&[(
            "dynamic.py",
            "def f(x: int) -> int:\n    return eval(\"x\")\n",
        )]))
        .unwrap_err()
        .to_string();
        assert!(error.contains("unresolved function `eval`"), "{error}");
    }
}
