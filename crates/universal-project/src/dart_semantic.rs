//! Bounded Dart-to-semantic-IR frontend.
//!
//! Dart is parsed with the MIT-licensed `tree-sitter-dart` grammar; no Dart
//! SDK runtime is invoked. The accepted subset is the part whose meaning
//! survives the Python, Rust and Go backends unchanged:
//!
//! * top-level functions and file-scope `const` constants with literal
//!   initializers,
//! * types `void`, `int`, `double`, `bool`, `String`, and nullable `T?`
//!   (inferred `var`/`final` locals included),
//! * typed locals with initializers, `=`, `+=`, `-=`, `*=`, `/=`, `%=`
//!   assignments, `++`/`--` as statements or loop updates, `if`/`else`,
//!   `while`, three-clause `for`, `return`, `break`, `continue`,
//! * arithmetic, comparison, `==`/`!=`, `&&`, `||` and `!` over matching
//!   operand types, string concatenation with `+`, `?:` expressions,
//!   calls to defined top-level functions by bare name, and `const` reads
//!   (arrow-bodied functions carried over from the grammar's
//!   `function_body`).
//!
//! Everything else (libraries, imports, classes, extensions, mixins,
//! generics, lambdas/closures, cascades, collections, `num`/`dynamic`/
//! `Object`, casts, `switch`, string interpolation, integer division,
//! string comparison, mixed int/float operands and calls to undefined
//! functions) is refused with file, line, column and a reason. Dart
//! integers are arbitrary precision while the backends use fixed-width
//! integers; programs that stay in range behave identically.

use std::collections::{BTreeMap, BTreeSet};
use universal_core::{
    BinaryOperator, Declaration, DeclarationKind, Expression, ExpressionKind, FunctionDeclaration,
    LiteralValue, LocalBinding, Parameter, PrimitiveType, SemanticIr, SemanticIrMetadata,
    SemanticModule, SourceSpan, Statement, StatementKind, TypeRef, TypeRefKind, UnaryOperator,
    VariableDeclaration, SEMANTIC_IR_SCHEMA_VERSION, SEMANTIC_IR_VERSION,
};

use crate::ProjectError;

const MAX_FILES: usize = 500_000;

struct DartFile {
    path: String,
    source: Vec<u8>,
    tree: tree_sitter::Tree,
}

fn span_of(file: &DartFile, node: tree_sitter::Node<'_>) -> SourceSpan {
    SourceSpan {
        source_id: file.path.clone(),
        start_byte: node.start_byte() as u64,
        end_byte: node.end_byte() as u64,
    }
}

fn refuse<T>(
    file: &DartFile,
    node: tree_sitter::Node<'_>,
    message: impl AsRef<str>,
) -> Result<T, ProjectError> {
    let position = node.start_position();
    Err(ProjectError::Unsupported(format!(
        "unsupported Dart construct in {}:{}:{}: {}",
        file.path,
        position.row + 1,
        position.column + 1,
        message.as_ref()
    )))
}

fn text<'a>(file: &'a DartFile, node: tree_sitter::Node<'_>) -> &'a str {
    node.utf8_text(&file.source).unwrap_or("").trim()
}

fn raw_text<'a>(file: &'a DartFile, node: tree_sitter::Node<'_>) -> &'a str {
    node.utf8_text(&file.source).unwrap_or("")
}

fn module_id(path: &str) -> String {
    format!("module::{path}")
}

fn declaration_id(module: &str, kind: &str, name: &str) -> String {
    format!("{module}::{kind}::{name}")
}

fn primitive(file: &DartFile, node: tree_sitter::Node<'_>, kind: PrimitiveType) -> TypeRef {
    TypeRef {
        span: span_of(file, node),
        kind: TypeRefKind::Primitive(kind),
    }
}

fn same_kind(left: &TypeRef, right: &TypeRef) -> bool {
    match (&left.kind, &right.kind) {
        (TypeRefKind::Primitive(a), TypeRefKind::Primitive(b)) => a == b,
        (TypeRefKind::Named(a), TypeRefKind::Named(b)) => a == b,
        (TypeRefKind::Array(a), TypeRefKind::Array(b)) => same_kind(a, b),
        (TypeRefKind::Optional(a), TypeRefKind::Optional(b)) => same_kind(a, b),
        _ => false,
    }
}

fn assignable(ty: &TypeRef, expected: &TypeRef) -> bool {
    // A non-null value may be assigned where a nullable is expected.
    same_kind(ty, expected)
        || matches!(
            &expected.kind,
            TypeRefKind::Optional(inner) if same_kind(ty, inner)
        )
}

fn is_numeric(ty: &TypeRef) -> bool {
    matches!(
        ty.kind,
        TypeRefKind::Primitive(PrimitiveType::Integer | PrimitiveType::Float)
    )
}

fn is_integer(ty: &TypeRef) -> bool {
    matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Integer))
}

fn is_float(ty: &TypeRef) -> bool {
    matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Float))
}

fn is_boolean(ty: &TypeRef) -> bool {
    matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Boolean))
}

fn is_string(ty: &TypeRef) -> bool {
    matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::String))
}

fn is_unit(ty: &TypeRef) -> bool {
    matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Unit))
}

fn type_name(ty: &TypeRef) -> String {
    match &ty.kind {
        TypeRefKind::Primitive(p) => format!("{p:?}").to_lowercase(),
        TypeRefKind::Named(id) => id.rsplit("::").next().unwrap_or(id).to_string(),
        TypeRefKind::Array(inner) => format!("[]{}", type_name(inner)),
        TypeRefKind::Optional(inner) => format!("{}?", type_name(inner)),
        _ => "?".to_string(),
    }
}

fn is_comment(node: tree_sitter::Node<'_>) -> bool {
    matches!(node.kind(), "comment" | "documentation_comment")
}

fn named_children<'t>(node: tree_sitter::Node<'t>) -> Vec<tree_sitter::Node<'t>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).collect()
}

fn direct_child_kinds(node: tree_sitter::Node<'_>) -> Vec<String> {
    (0..node.child_count())
        .filter_map(|index| node.child(index))
        .map(|child| child.kind().to_string())
        .collect()
}

fn lower_type_name(
    file: &DartFile,
    node: tree_sitter::Node<'_>,
    raw: &str,
) -> Result<TypeRef, ProjectError> {
    let kind = match raw {
        "void" => PrimitiveType::Unit,
        "int" => PrimitiveType::Integer,
        "double" => PrimitiveType::Float,
        "bool" => PrimitiveType::Boolean,
        "String" => PrimitiveType::String,
        other => return refuse(file, node, format!("unsupported type `{other}`")),
    };
    Ok(primitive(file, node, kind))
}

fn lower_type(file: &DartFile, node: tree_sitter::Node<'_>) -> Result<TypeRef, ProjectError> {
    match node.kind() {
        "void_type" => Ok(primitive(file, node, PrimitiveType::Unit)),
        "type" => {
            let raw = text(file, node);
            if let Some(base) = raw.strip_suffix('?') {
                let inner = lower_type_name(file, node, base.trim())?;
                return Ok(TypeRef {
                    span: span_of(file, node),
                    kind: TypeRefKind::Optional(Box::new(inner)),
                });
            }
            let inner = named_children(node)
                .into_iter()
                .next()
                .ok_or_else(|| ProjectError::Scan("type node is empty".into()))?;
            match inner.kind() {
                "type_identifier" => lower_type_name(file, node, text(file, inner)),
                other => refuse(file, inner, format!("unsupported type construct `{other}`")),
            }
        }
        _ => refuse(
            file,
            node,
            format!("unsupported type `{}`", text(file, node)),
        ),
    }
}

#[derive(Clone)]
struct FnSig {
    id: String,
    parameters: Vec<TypeRef>,
    result: TypeRef,
}

#[derive(Clone)]
struct ConstDef {
    id: String,
    ty: TypeRef,
    value: LiteralValue,
    span: SourceSpan,
}

#[derive(Default)]
struct Project {
    functions: BTreeMap<String, FnSig>,
    constants: BTreeMap<String, ConstDef>,
    param_names: BTreeMap<String, Vec<(String, SourceSpan)>>,
}

fn literal_of(
    file: &DartFile,
    node: tree_sitter::Node<'_>,
) -> Result<(LiteralValue, TypeRef), ProjectError> {
    match node.kind() {
        "decimal_integer_literal" | "hex_integer_literal" => {
            let raw_full = text(file, node);
            let raw = raw_full.replace('_', "");
            let parsed =
                if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
                    i128::from_str_radix(hex, 16)
                } else {
                    raw.parse::<i128>()
                };
            match parsed {
                Ok(value) => Ok((
                    LiteralValue::Integer(value.to_string()),
                    primitive(file, node, PrimitiveType::Integer),
                )),
                Err(_) => refuse(file, node, format!("invalid integer literal `{raw_full}`")),
            }
        }
        "decimal_floating_point_literal" | "hex_float_literal" => {
            let raw = text(file, node);
            let cleaned = raw.replace('_', "");
            if cleaned.parse::<f64>().is_err() {
                return refuse(file, node, format!("invalid float literal `{raw}`"));
            }
            Ok((
                LiteralValue::Float(cleaned.to_string()),
                primitive(file, node, PrimitiveType::Float),
            ))
        }
        "string_literal" => {
            let mut value = String::new();
            let mut saw_template = false;
            for child in named_children(node) {
                match child.kind() {
                    starts if starts.starts_with("string_literal_") => {
                        for part in named_children(child) {
                            match part.kind() {
                                "template_chars_double_single"
                                | "template_chars_single_single"
                                | "template_chars_double_multi"
                                | "template_chars_single_multi"
                                | "string_content" => {
                                    value.push_str(raw_text(file, part));
                                }
                                "escape_sequence" => {
                                    let escaped = raw_text(file, part);
                                    match escaped {
                                        "\\n" => value.push('\n'),
                                        "\\r" => value.push('\r'),
                                        "\\t" => value.push('\t'),
                                        "\\b" => value.push('\u{0008}'),
                                        "\\f" => value.push('\u{000c}'),
                                        "\\v" => value.push('\u{000b}'),
                                        "\\0" => value.push('\0'),
                                        "\\\\" => value.push('\\'),
                                        "\\\"" => value.push('"'),
                                        "\\'" => value.push('\''),
                                        "\\$" => value.push('$'),
                                        other
                                            if other.starts_with("\\u{")
                                                && other.ends_with('}') =>
                                        {
                                            let hex = &other[3..other.len() - 1];
                                            let code =
                                                u32::from_str_radix(hex, 16).map_err(|_| {
                                                    ProjectError::Unsupported(format!(
                                                        "unsupported Dart construct in {}:{}:{}: invalid unicode escape `{escaped}`",
                                                        file.path,
                                                        part.start_position().row + 1,
                                                        part.start_position().column + 1
                                                    ))
                                                })?;
                                            let ch = char::from_u32(code).ok_or_else(|| {
                                                ProjectError::Unsupported(format!(
                                                    "unsupported Dart construct in {}:{}:{}: invalid unicode escape `{escaped}`",
                                                    file.path,
                                                    part.start_position().row + 1,
                                                    part.start_position().column + 1
                                                ))
                                            })?;
                                            value.push(ch);
                                        }
                                        other if other.starts_with("\\u") && other.len() == 6 => {
                                            let hex = &other[2..];
                                            let code =
                                                u32::from_str_radix(hex, 16).map_err(|_| {
                                                    ProjectError::Unsupported(format!(
                                                        "unsupported Dart construct in {}:{}:{}: invalid unicode escape `{escaped}`",
                                                        file.path,
                                                        part.start_position().row + 1,
                                                        part.start_position().column + 1
                                                    ))
                                                })?;
                                            let ch = char::from_u32(code).ok_or_else(|| {
                                                ProjectError::Unsupported(format!(
                                                    "unsupported Dart construct in {}:{}:{}: invalid unicode escape `{escaped}`",
                                                    file.path,
                                                    part.start_position().row + 1,
                                                    part.start_position().column + 1
                                                ))
                                            })?;
                                            value.push(ch);
                                        }
                                        other => {
                                            return refuse(
                                                file,
                                                part,
                                                format!("unsupported string escape `{other}`"),
                                            )
                                        }
                                    }
                                }
                                "template_substitution" => {
                                    saw_template = true;
                                }
                                other => {
                                    return refuse(
                                        file,
                                        part,
                                        format!("unsupported string literal part `{other}`"),
                                    )
                                }
                            }
                        }
                    }
                    _ => return refuse(file, child, "unsupported string literal part"),
                }
            }
            if saw_template {
                return refuse(file, node, "string interpolation is unsupported");
            }
            Ok((
                LiteralValue::String(value),
                primitive(file, node, PrimitiveType::String),
            ))
        }
        "true" => Ok((
            LiteralValue::Boolean(true),
            primitive(file, node, PrimitiveType::Boolean),
        )),
        "false" => Ok((
            LiteralValue::Boolean(false),
            primitive(file, node, PrimitiveType::Boolean),
        )),
        _ => refuse(file, node, "expected a literal initializer"),
    }
}

fn formal_parameters<'t>(
    file: &DartFile,
    list: tree_sitter::Node<'t>,
) -> Result<Vec<(String, SourceSpan, TypeRef)>, ProjectError> {
    let mut parameters = Vec::new();
    for child in named_children(list) {
        match child.kind() {
            "formal_parameter" => {
                let parts = named_children(child);
                if parts.len() != 2 {
                    return refuse(
                        file,
                        child,
                        "parameters must be a single typed name without a default value in this subset",
                    );
                }
                let name_node = parts[1];
                if name_node.kind() != "identifier" {
                    return refuse(file, name_node, "unsupported parameter name");
                }
                parameters.push((
                    text(file, name_node).to_string(),
                    span_of(file, name_node),
                    lower_type(file, parts[0])?,
                ));
            }
            "optional_formal_parameters" | "default_formal_parameter" => {
                return refuse(
                    file,
                    child,
                    "optional and default parameters are unsupported in this subset",
                )
            }
            _ => {
                return refuse(
                    file,
                    child,
                    "only plain typed parameters are supported in this subset",
                )
            }
        }
    }
    Ok(parameters)
}

fn signature_of(
    file: &DartFile,
    node: tree_sitter::Node<'_>,
    project: &mut Project,
) -> Result<(), ProjectError> {
    let module = module_id(&file.path);
    if direct_child_kinds(node)
        .iter()
        .any(|kind| kind == "async" || kind == "async_star")
    {
        return refuse(file, node, "async functions are unsupported in this subset");
    }
    let signature = node
        .child_by_field_name("signature")
        .ok_or_else(|| ProjectError::Scan("function declaration has no signature".into()))?;
    if named_children(signature)
        .iter()
        .any(|child| child.kind().contains("type_parameter") || child.kind() == "type_parameters")
    {
        return refuse(
            file,
            signature,
            "generic functions are unsupported in this subset",
        );
    }
    let name_node = signature
        .child_by_field_name("name")
        .ok_or_else(|| ProjectError::Scan("function declaration has no name".into()))?;
    if name_node.kind() != "identifier" {
        return refuse(file, name_node, "unsupported function name");
    }
    let name = text(file, name_node).to_string();
    let result = match signature.child_by_field_name("return_type") {
        Some(return_node) => lower_type(file, return_node)?,
        None => primitive(file, node, PrimitiveType::Unit),
    };
    let params_node = signature
        .child_by_field_name("parameters")
        .ok_or_else(|| ProjectError::Scan("function declaration has no parameters".into()))?;
    let params = formal_parameters(file, params_node)?;
    let parameters: Vec<TypeRef> = params.iter().map(|(_, _, ty)| ty.clone()).collect();
    let param_names: Vec<(String, SourceSpan)> = params
        .into_iter()
        .map(|(name, span, _)| (name, span))
        .collect();
    let id = declaration_id(&module, "function", &name);
    if project
        .functions
        .insert(
            name.clone(),
            FnSig {
                id,
                parameters,
                result,
            },
        )
        .is_some()
    {
        return refuse(
            file,
            name_node,
            format!("duplicate function definition `{name}`"),
        );
    }
    project.param_names.insert(name.clone(), param_names);
    Ok(())
}

fn parse_const_value<'t>(
    file: &DartFile,
    declarator: tree_sitter::Node<'t>,
) -> Result<
    (
        String,
        TypeRef,
        LiteralValue,
        SourceSpan,
        tree_sitter::Node<'t>,
    ),
    ProjectError,
> {
    let name_node = declarator
        .child_by_field_name("name")
        .ok_or_else(|| ProjectError::Scan("const declarator has no name".into()))?;
    if name_node.kind() != "identifier" {
        return refuse(file, name_node, "unsupported const name");
    }
    let value_node = declarator
        .child_by_field_name("value")
        .ok_or_else(|| ProjectError::Scan("const declarator has no value".into()))?;
    let (value, value_ty) = literal_of(file, value_node)?;
    let name = text(file, name_node).to_string();
    Ok((name, value_ty, value, span_of(file, declarator), name_node))
}

fn collect_file(file: &DartFile, project: &mut Project) -> Result<(), ProjectError> {
    let module = module_id(&file.path);
    for item in named_children(file.tree.root_node()) {
        match item.kind() {
            "comment" | "documentation_comment" => {}
            "function_declaration" => signature_of(file, item, project)?,
            "top_level_variable_declaration" => {
                let is_const = direct_child_kinds(item).iter().any(|kind| kind == "const");
                if !is_const {
                    return refuse(
                        file,
                        item,
                        "only top-level `const` constants are supported in this subset",
                    );
                }
                let type_node = item.child_by_field_name("type");
                let declared_ty = match type_node {
                    Some(type_node) => Some(lower_type(file, type_node)?),
                    None => None,
                };
                let list = named_children(item)
                    .into_iter()
                    .find(|child| child.kind() == "static_final_declaration_list")
                    .ok_or_else(|| {
                        ProjectError::Scan("const declaration has no declarators".into())
                    })?;
                let declarators: Vec<_> = named_children(list)
                    .into_iter()
                    .filter(|child| child.kind() == "static_final_declaration")
                    .collect();
                if declarators.len() != 1 {
                    return refuse(
                        file,
                        item,
                        "only single-variable const declarations are supported in this subset",
                    );
                }
                let (name, value_ty, value, span, name_node) =
                    parse_const_value(file, declarators[0])?;
                let ty = match declared_ty {
                    Some(ty) => {
                        if !assignable(&value_ty, &ty) {
                            return refuse(
                                file,
                                item,
                                "const initializer type does not match its declared type",
                            );
                        }
                        ty
                    }
                    None => value_ty,
                };
                if project.constants.contains_key(&name) {
                    return refuse(
                        file,
                        name_node,
                        format!("duplicate const definition `{name}`"),
                    );
                }
                project.constants.insert(
                    name.clone(),
                    ConstDef {
                        id: declaration_id(&module, "variable", &name),
                        ty,
                        value,
                        span,
                    },
                );
            }
            kind => {
                return refuse(
                    file,
                    item,
                    format!("unsupported top-level construct `{kind}`"),
                )
            }
        }
    }
    Ok(())
}

fn collect_project(files: &[DartFile]) -> Result<Project, ProjectError> {
    let mut project = Project::default();
    for file in files {
        collect_file(file, &mut project)?;
    }
    Ok(project)
}

#[derive(Clone)]
struct Binding {
    id: String,
    ty: TypeRef,
    mutable: bool,
}

struct Lowering<'a> {
    file: &'a DartFile,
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
        self.project.constants.get(name).map(|constant| Binding {
            id: constant.id.clone(),
            ty: constant.ty.clone(),
            mutable: false,
        })
    }

    fn declare(&mut self, name: &str, ty: &TypeRef, mutable: bool) -> (String, String) {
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
                mutable,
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

    fn identifier_expr(&self, node: tree_sitter::Node<'_>, binding: &Binding) -> Expression {
        self.expr(
            node,
            ExpressionKind::Identifier {
                declaration_id: binding.id.clone(),
            },
        )
    }

    fn typed_identifier(
        &self,
        node: tree_sitter::Node<'_>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        let name = text(self.file, node);
        if let Some(binding) = self.resolve(name) {
            let ty = binding.ty.clone();
            return Ok((self.identifier_expr(node, &binding), ty));
        }
        match name {
            "true" | "false" => Ok((
                self.expr(
                    node,
                    ExpressionKind::Literal {
                        value: LiteralValue::Boolean(name == "true"),
                    },
                ),
                primitive(self.file, node, PrimitiveType::Boolean),
            )),
            _ if self.project.functions.contains_key(name) => refuse(
                self.file,
                node,
                format!("function `{name}` used as a value is unsupported"),
            ),
            _ => refuse(self.file, node, format!("unresolved identifier `{name}`")),
        }
    }

    fn binary_result(
        &self,
        node: tree_sitter::Node<'_>,
        operator: &str,
        left: Expression,
        lt: &TypeRef,
        right: Expression,
        rt: &TypeRef,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        let make = |op: BinaryOperator, ty: TypeRef| {
            Ok((
                self.expr(
                    node,
                    ExpressionKind::Binary {
                        operator: op,
                        left: Box::new(left),
                        right: Box::new(right),
                    },
                ),
                ty,
            ))
        };
        match operator {
            "+" if is_string(lt) && is_string(rt) => make(BinaryOperator::Add, lt.clone()),
            "+" | "-" | "*" => {
                if !is_numeric(lt) || !same_kind(lt, rt) {
                    return refuse(
                        self.file,
                        node,
                        format!(
                            "operator {operator} needs two operands of the same numeric type (got {} and {})",
                            type_name(lt),
                            type_name(rt)
                        ),
                    );
                }
                let op = match operator {
                    "+" => BinaryOperator::Add,
                    "-" => BinaryOperator::Subtract,
                    _ => BinaryOperator::Multiply,
                };
                make(op, lt.clone())
            }
            "/" => {
                if is_float(lt) && same_kind(lt, rt) {
                    make(BinaryOperator::Divide, lt.clone())
                } else if is_integer(lt) && is_integer(rt) {
                    refuse(
                        self.file,
                        node,
                        "integer division is unsupported (backends disagree on rounding)",
                    )
                } else {
                    refuse(self.file, node, "operator / needs two double operands")
                }
            }
            "%" => {
                if is_integer(lt) && is_integer(rt) {
                    make(BinaryOperator::Remainder, lt.clone())
                } else {
                    refuse(self.file, node, "operator % needs two int operands")
                }
            }
            "<" | "<=" | ">" | ">=" => {
                if !is_numeric(lt) || !same_kind(lt, rt) {
                    return refuse(
                        self.file,
                        node,
                        format!(
                            "operator {operator} needs two operands of the same numeric type (got {} and {})",
                            type_name(lt),
                            type_name(rt)
                        ),
                    );
                }
                let op = match operator {
                    "<" => BinaryOperator::LessThan,
                    "<=" => BinaryOperator::LessThanOrEqual,
                    ">" => BinaryOperator::GreaterThan,
                    _ => BinaryOperator::GreaterThanOrEqual,
                };
                make(op, primitive(self.file, node, PrimitiveType::Boolean))
            }
            "==" | "!=" => {
                if is_string(lt) || !same_kind(lt, rt) {
                    return refuse(
                        self.file,
                        node,
                        "equality needs matching non-string operand types",
                    );
                }
                let op = if operator == "==" {
                    BinaryOperator::Equal
                } else {
                    BinaryOperator::NotEqual
                };
                make(op, primitive(self.file, node, PrimitiveType::Boolean))
            }
            "&&" | "||" => {
                if !is_boolean(lt) || !is_boolean(rt) {
                    return refuse(
                        self.file,
                        node,
                        format!("operator {operator} needs bool operands"),
                    );
                }
                let op = if operator == "&&" {
                    BinaryOperator::And
                } else {
                    BinaryOperator::Or
                };
                make(op, primitive(self.file, node, PrimitiveType::Boolean))
            }
            _ => refuse(
                self.file,
                node,
                format!("unsupported operator `{operator}`"),
            ),
        }
    }

    fn binary_parts<'t>(
        &self,
        node: tree_sitter::Node<'t>,
    ) -> Result<(tree_sitter::Node<'t>, String, tree_sitter::Node<'t>), ProjectError> {
        let parts = named_children(node);
        if parts.len() != 3 {
            return Err(ProjectError::Scan(format!(
                "binary expression `{}` has {} operands",
                node.kind(),
                parts.len()
            )));
        }
        let operator = text(self.file, parts[1]).to_string();
        Ok((parts[0], operator, parts[2]))
    }

    fn update_operator(&self, node: tree_sitter::Node<'_>) -> Option<BinaryOperator> {
        let operator = node.child_by_field_name("operator")?;
        match text(self.file, operator) {
            "++" => Some(BinaryOperator::Add),
            "--" => Some(BinaryOperator::Subtract),
            _ => None,
        }
    }

    fn update_parts<'t>(
        &self,
        node: tree_sitter::Node<'t>,
    ) -> Result<(Binding, BinaryOperator, tree_sitter::Node<'t>), ProjectError> {
        let argument = node
            .child_by_field_name("argument")
            .ok_or_else(|| ProjectError::Scan("update expression has no argument".into()))?;
        let name_node = if argument.kind() == "assignable_expression" {
            named_children(argument)
                .into_iter()
                .next()
                .ok_or_else(|| ProjectError::Scan("update expression has no argument".into()))?
        } else {
            argument
        };
        if name_node.kind() != "identifier" {
            return refuse(self.file, name_node, "++/-- needs a plain identifier");
        }
        let name = text(self.file, name_node);
        let Some(binding) = self.resolve(name) else {
            return refuse(
                self.file,
                name_node,
                format!("unresolved identifier `{name}`"),
            );
        };
        if !binding.mutable {
            return refuse(self.file, name_node, format!("`{name}` is not mutable"));
        }
        if !is_numeric(&binding.ty) {
            return refuse(self.file, name_node, "++/-- needs a numeric operand");
        }
        let op = self
            .update_operator(node)
            .ok_or_else(|| ProjectError::Scan("update expression has no operator".into()))?;
        Ok((binding, op, name_node))
    }

    fn update_binary(
        &self,
        node: tree_sitter::Node<'_>,
        binding: &Binding,
        op: BinaryOperator,
        argument: tree_sitter::Node<'_>,
    ) -> Expression {
        let one = self.expr(
            node,
            ExpressionKind::Literal {
                value: if is_float(&binding.ty) {
                    LiteralValue::Float("1.0".to_string())
                } else {
                    LiteralValue::Integer("1".to_string())
                },
            },
        );
        self.expr(
            node,
            ExpressionKind::Binary {
                operator: op,
                left: Box::new(self.identifier_expr(argument, binding)),
                right: Box::new(one),
            },
        )
    }

    fn update_statement(&self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        let (binding, op, argument) = self.update_parts(node)?;
        let value = self.update_binary(node, &binding, op, argument);
        Ok(Statement {
            id: self.fresh(node.kind()),
            span: span_of(self.file, node),
            kind: StatementKind::Assignment {
                target: self.identifier_expr(argument, &binding),
                value,
            },
        })
    }

    fn expression(
        &self,
        node: tree_sitter::Node<'_>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        match node.kind() {
            "identifier" => self.typed_identifier(node),
            "decimal_integer_literal"
            | "hex_integer_literal"
            | "decimal_floating_point_literal"
            | "hex_float_literal"
            | "string_literal"
            | "true"
            | "false" => {
                let (value, ty) = literal_of(self.file, node)?;
                Ok((self.expr(node, ExpressionKind::Literal { value }), ty))
            }
            "null" => refuse(
                self.file,
                node,
                "null literals are unsupported in this subset",
            ),
            "parenthesized_expression" => {
                let inner = named_children(node).into_iter().next().ok_or_else(|| {
                    ProjectError::Scan("parenthesized expression is empty".into())
                })?;
                self.expression(inner)
            }
            "additive_expression"
            | "multiplicative_expression"
            | "relational_expression"
            | "equality_expression"
            | "logical_and_expression"
            | "logical_or_expression" => {
                let (left_node, operator, right_node) = self.binary_parts(node)?;
                let (left, lt) = self.expression(left_node)?;
                let (right, rt) = self.expression(right_node)?;
                self.binary_result(node, &operator, left, &lt, right, &rt)
            }
            "unary_expression" => {
                let operator_node = node
                    .child_by_field_name("operator")
                    .ok_or_else(|| ProjectError::Scan("unary expression has no operator".into()))?;
                let operator = text(self.file, operator_node).to_string();
                let operand_node = named_children(node)
                    .into_iter()
                    .find(|child| !child.eq(&operator_node))
                    .ok_or_else(|| ProjectError::Scan("unary expression has no operand".into()))?;
                if operator == "++" || operator == "--" {
                    return refuse(
                        self.file,
                        node,
                        "++/-- are supported as statements and loop updates, not nested expressions",
                    );
                }
                let (operand, ty) = self.expression(operand_node)?;
                match operator.as_str() {
                    "!" => {
                        if !is_boolean(&ty) {
                            return refuse(self.file, node, "operator ! needs a bool operand");
                        }
                        Ok((
                            self.expr(
                                node,
                                ExpressionKind::Unary {
                                    operator: UnaryOperator::Not,
                                    operand: Box::new(operand),
                                },
                            ),
                            ty,
                        ))
                    }
                    "-" => {
                        if !is_numeric(&ty) {
                            return refuse(self.file, node, "unary - needs a numeric operand");
                        }
                        Ok((
                            self.expr(
                                node,
                                ExpressionKind::Unary {
                                    operator: UnaryOperator::Negate,
                                    operand: Box::new(operand),
                                },
                            ),
                            ty,
                        ))
                    }
                    "+" => {
                        if !is_numeric(&ty) {
                            return refuse(self.file, node, "unary + needs a numeric operand");
                        }
                        Ok((operand, ty))
                    }
                    _ => refuse(
                        self.file,
                        operator_node,
                        format!("unsupported unary operator `{operator}`"),
                    ),
                }
            }
            "call_expression" => {
                let function_node = node
                    .child_by_field_name("function")
                    .ok_or_else(|| ProjectError::Scan("call expression has no callee".into()))?;
                if function_node.kind() != "identifier" {
                    return refuse(
                        self.file,
                        function_node,
                        "only direct calls to defined top-level functions are supported",
                    );
                }
                let method_name = text(self.file, function_node).to_string();
                let Some(sig) = self.project.functions.get(&method_name) else {
                    return refuse(
                        self.file,
                        function_node,
                        format!("call to undefined function `{method_name}`"),
                    );
                };
                let sig = sig.clone();
                let arguments_node = node
                    .child_by_field_name("arguments")
                    .ok_or_else(|| ProjectError::Scan("call expression has no arguments".into()))?;
                let arg_nodes = named_children(arguments_node);
                if arg_nodes.len() != sig.parameters.len() {
                    return refuse(
                        self.file,
                        node,
                        format!(
                            "function `{method_name}` takes {} argument(s) but {} were given",
                            sig.parameters.len(),
                            arg_nodes.len()
                        ),
                    );
                }
                let mut arguments = Vec::new();
                for (arg_node, expected) in arg_nodes.iter().zip(&sig.parameters) {
                    if text(self.file, *arg_node).contains(':')
                        && !text(self.file, *arg_node).contains('?')
                    {
                        return refuse(
                            self.file,
                            *arg_node,
                            "named arguments are unsupported in this subset",
                        );
                    }
                    let (expr, ty) = self.expression(*arg_node)?;
                    if !assignable(&ty, expected) {
                        return refuse(
                            self.file,
                            *arg_node,
                            format!(
                                "argument type mismatch calling `{method_name}` (expected {}, got {})",
                                type_name(expected),
                                type_name(&ty)
                            ),
                        );
                    }
                    arguments.push(expr);
                }
                let callee = self.expr(
                    function_node,
                    ExpressionKind::Identifier {
                        declaration_id: sig.id.clone(),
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
                    sig.result.clone(),
                ))
            }
            "conditional_expression" => {
                let parts = named_children(node);
                if parts.len() != 3 {
                    return Err(ProjectError::Scan(
                        "conditional expression has an unexpected shape".into(),
                    ));
                }
                let (condition, condition_ty) = self.expression(parts[0])?;
                if !is_boolean(&condition_ty) {
                    return refuse(
                        self.file,
                        parts[0],
                        "conditional expression needs a bool condition",
                    );
                }
                let (then_value, then_ty) = self.expression(parts[1])?;
                let (else_value, else_ty) = self.expression(parts[2])?;
                let result_ty = if same_kind(&then_ty, &else_ty) {
                    then_ty.clone()
                } else if assignable(&then_ty, &else_ty) {
                    else_ty.clone()
                } else if assignable(&else_ty, &then_ty) {
                    then_ty.clone()
                } else {
                    return refuse(
                        self.file,
                        node,
                        "conditional branches must have the same type",
                    );
                };
                Ok((
                    self.expr(
                        node,
                        ExpressionKind::Conditional {
                            condition: Box::new(condition),
                            then_value: Box::new(then_value),
                            else_value: Box::new(else_value),
                        },
                    ),
                    result_ty,
                ))
            }
            "postfix_expression" => refuse(
                self.file,
                node,
                "++/-- are supported as statements and loop updates, not nested expressions",
            ),
            "assignment_expression" => refuse(
                self.file,
                node,
                "assignments are supported as statements, not nested expressions",
            ),
            kind => refuse(
                self.file,
                node,
                format!("unsupported expression construct `{kind}`"),
            ),
        }
    }

    fn boolean_condition(
        &self,
        node: tree_sitter::Node<'_>,
        what: &str,
    ) -> Result<Expression, ProjectError> {
        let (expr, ty) = self.expression(node)?;
        if !is_boolean(&ty) {
            return refuse(
                self.file,
                node,
                format!("{what} condition must be bool (compare explicitly)"),
            );
        }
        Ok(expr)
    }

    fn statement(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        let id = self.fresh(node.kind());
        match node.kind() {
            "block" => self.block(node),
            "local_variable_declaration" => self.local_declaration(node),
            "expression_statement" => {
                let inner = named_children(node)
                    .into_iter()
                    .next()
                    .ok_or_else(|| ProjectError::Scan("expression statement is empty".into()))?;
                match inner.kind() {
                    "assignment_expression" => self.assignment_statement(inner),
                    "postfix_expression" | "unary_expression"
                        if self.update_operator(inner).is_some() =>
                    {
                        self.update_statement(inner)
                    }
                    _ => {
                        let (expression, _) = self.expression(inner)?;
                        Ok(Statement {
                            id,
                            span: span_of(self.file, node),
                            kind: StatementKind::Expression { expression },
                        })
                    }
                }
            }
            "if_statement" => {
                let condition_node = node
                    .child_by_field_name("condition")
                    .ok_or_else(|| ProjectError::Scan("if statement has no condition".into()))?;
                let condition = self.boolean_condition(condition_node, "if")?;
                let consequence = node
                    .child_by_field_name("consequence")
                    .ok_or_else(|| ProjectError::Scan("if statement has no consequence".into()))?;
                let then_branch = self.statement(consequence)?;
                let else_branch = match node.child_by_field_name("alternative") {
                    Some(alt) => Some(Box::new(self.statement(alt)?)),
                    None => None,
                };
                Ok(Statement {
                    id,
                    span: span_of(self.file, node),
                    kind: StatementKind::If {
                        condition,
                        then_branch: Box::new(then_branch),
                        else_branch,
                    },
                })
            }
            "while_statement" => {
                let condition_node = node
                    .child_by_field_name("condition")
                    .ok_or_else(|| ProjectError::Scan("while statement has no condition".into()))?;
                let condition = self.boolean_condition(condition_node, "while")?;
                let body_node = node
                    .child_by_field_name("body")
                    .ok_or_else(|| ProjectError::Scan("while statement has no body".into()))?;
                let body = self.statement(body_node)?;
                Ok(Statement {
                    id,
                    span: span_of(self.file, node),
                    kind: StatementKind::While {
                        condition,
                        body: Box::new(body),
                    },
                })
            }
            "for_statement" => self.for_statement(node),
            "return_statement" => {
                let inner = named_children(node).into_iter().next();
                let value = match (is_unit(&self.result), inner) {
                    (true, None) => None,
                    (true, Some(child)) => {
                        return refuse(self.file, child, "void function must not return a value")
                    }
                    (false, None) => {
                        return refuse(self.file, node, "non-void function must return a value")
                    }
                    (false, Some(child)) => {
                        let (expr, ty) = self.expression(child)?;
                        if !assignable(&ty, &self.result) {
                            return refuse(
                                self.file,
                                child,
                                format!(
                                    "return type mismatch (expected {}, got {})",
                                    type_name(&self.result),
                                    type_name(&ty)
                                ),
                            );
                        }
                        Some(expr)
                    }
                };
                Ok(Statement {
                    id,
                    span: span_of(self.file, node),
                    kind: StatementKind::Return { value },
                })
            }
            "break_statement" => Ok(Statement {
                id,
                span: span_of(self.file, node),
                kind: StatementKind::Break,
            }),
            "continue_statement" => Ok(Statement {
                id,
                span: span_of(self.file, node),
                kind: StatementKind::Continue,
            }),
            kind => refuse(
                self.file,
                node,
                format!("unsupported statement construct `{kind}`"),
            ),
        }
    }

    fn block(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        self.scopes.push(BTreeMap::new());
        let mut statements = Vec::new();
        for child in named_children(node) {
            if is_comment(child) {
                continue;
            }
            match self.statement(child) {
                Ok(statement) => statements.push(statement),
                Err(error) => {
                    self.scopes.pop();
                    return Err(error);
                }
            }
        }
        self.scopes.pop();
        Ok(Statement {
            id: self.fresh(node.kind()),
            span: span_of(self.file, node),
            kind: StatementKind::Block { statements },
        })
    }

    fn local_declaration(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<Statement, ProjectError> {
        let declarator = named_children(node)
            .into_iter()
            .find(|child| child.kind() == "initialized_variable_declaration")
            .ok_or_else(|| {
                ProjectError::Scan("local declaration has no initialized declarator".into())
            })?;
        let is_final = direct_child_kinds(node).iter().any(|kind| kind == "final");
        let name_node = declarator
            .child_by_field_name("name")
            .ok_or_else(|| ProjectError::Scan("local declarator has no name".into()))?;
        if name_node.kind() != "identifier" {
            return refuse(self.file, name_node, "unsupported local declarator");
        }
        let value_node = declarator.child_by_field_name("value").ok_or_else(|| {
            ProjectError::Scan("locals need an initializer in this subset".into())
        })?;
        let (initializer, initializer_ty) = self.expression(value_node)?;
        let type_node = named_children(node)
            .into_iter()
            .find(|child| child.kind() == "type");
        let ty = match type_node {
            Some(type_node) => {
                let ty = lower_type(self.file, type_node)?;
                if !assignable(&initializer_ty, &ty) {
                    return refuse(
                        self.file,
                        value_node,
                        format!(
                            "initializer type mismatch (expected {}, got {})",
                            type_name(&ty),
                            type_name(&initializer_ty)
                        ),
                    );
                }
                ty
            }
            None => initializer_ty,
        };
        let mutable = !is_final;
        let name = text(self.file, name_node).to_string();
        let (binding_id, emitted) = self.declare(&name, &ty, mutable);
        Ok(Statement {
            id: self.fresh(node.kind()),
            span: span_of(self.file, node),
            kind: StatementKind::Let {
                binding: LocalBinding {
                    id: binding_id,
                    name: emitted,
                    span: span_of(self.file, name_node),
                    ty: Some(ty),
                    mutable,
                },
                initializer: Some(initializer),
            },
        })
    }

    fn assignment_statement(&self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        let left_node = node
            .child_by_field_name("left")
            .ok_or_else(|| ProjectError::Scan("assignment has no target".into()))?;
        let name_node = if left_node.kind() == "assignable_expression" {
            named_children(left_node)
                .into_iter()
                .next()
                .ok_or_else(|| ProjectError::Scan("assignment has no target".into()))?
        } else {
            left_node
        };
        if name_node.kind() != "identifier" {
            return refuse(
                self.file,
                name_node,
                "only plain identifier assignment targets are supported",
            );
        }
        let name = text(self.file, name_node).to_string();
        let Some(binding) = self.resolve(&name) else {
            return refuse(
                self.file,
                name_node,
                format!("unresolved identifier `{name}`"),
            );
        };
        if !binding.mutable {
            return refuse(self.file, name_node, format!("`{name}` is not mutable"));
        }
        let operator_node = node
            .child_by_field_name("operator")
            .ok_or_else(|| ProjectError::Scan("assignment has no operator".into()))?;
        let operator = text(self.file, operator_node).to_string();
        let right_node = node
            .child_by_field_name("right")
            .ok_or_else(|| ProjectError::Scan("assignment has no value".into()))?;
        let target = self.identifier_expr(name_node, &binding);
        let value = if operator == "=" {
            let (expr, ty) = self.expression(right_node)?;
            if !assignable(&ty, &binding.ty) {
                return refuse(
                    self.file,
                    right_node,
                    format!(
                        "assignment type mismatch (expected {}, got {})",
                        type_name(&binding.ty),
                        type_name(&ty)
                    ),
                );
            }
            expr
        } else {
            let binary_op = match operator.as_str() {
                "+=" => "+",
                "-=" => "-",
                "*=" => "*",
                "/=" => "/",
                "%=" => "%",
                _ => {
                    return refuse(
                        self.file,
                        operator_node,
                        format!("unsupported assignment operator `{operator}`"),
                    )
                }
            };
            let current = self.identifier_expr(name_node, &binding);
            let (expr, ty) = self.expression(right_node)?;
            let (combined, _) =
                self.binary_result(node, binary_op, current, &binding.ty, expr, &ty)?;
            combined
        };
        Ok(Statement {
            id: self.fresh(node.kind()),
            span: span_of(self.file, node),
            kind: StatementKind::Assignment { target, value },
        })
    }

    fn for_statement(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        // Same encoding as the C/Java/C# frontends: initializer + `while`
        // with the update appended to the body; `continue` there is refused.
        self.scopes.push(BTreeMap::new());
        let result = (|| {
            let initializer = match node.child_by_field_name("init") {
                Some(init) if init.kind() == "local_variable_declaration" => {
                    Some(self.local_declaration(init)?)
                }
                Some(init) => {
                    return refuse(
                        self.file,
                        init,
                        "only a variable declaration initializer is supported in a `for` loop",
                    );
                }
                None => None,
            };
            let condition_node =
                match node.child_by_field_name("condition") {
                    Some(cond) => cond,
                    None => return refuse(
                        self.file,
                        node,
                        "a `for` loop without a condition is unsupported; use `while` with a break",
                    ),
                };
            let condition = self.boolean_condition(condition_node, "for")?;
            let body_node = node
                .child_by_field_name("body")
                .ok_or_else(|| ProjectError::Scan("for statement has no body".into()))?;
            let mut body = self.statement(body_node)?;
            let update_node = node.child_by_field_name("update");
            if let Some(update_node) = update_node {
                if universal_core::statement_contains_loop_continue(&body) {
                    return refuse(
                        self.file,
                        update_node,
                        "`continue` in a `for` with an update would skip the update in the targets",
                    );
                }
                let update_statement = match update_node.kind() {
                    "postfix_expression" | "unary_expression" => {
                        self.update_statement(update_node)?
                    }
                    "assignment_expression" => self.assignment_statement(update_node)?,
                    other => {
                        return refuse(
                            self.file,
                            update_node,
                            format!("`{other}` is unsupported in a `for` update"),
                        )
                    }
                };
                if matches!(body.kind, StatementKind::Block { .. }) {
                    if let StatementKind::Block { statements } = &mut body.kind {
                        statements.push(update_statement);
                    }
                } else {
                    body = Statement {
                        id: self.fresh("for_body"),
                        span: span_of(self.file, body_node),
                        kind: StatementKind::Block {
                            statements: vec![body, update_statement],
                        },
                    };
                }
            }
            let while_statement = Statement {
                id: self.fresh(node.kind()),
                span: span_of(self.file, node),
                kind: StatementKind::While {
                    condition,
                    body: Box::new(body),
                },
            };
            let mut statements = Vec::new();
            if let Some(init) = initializer {
                statements.push(init);
            }
            statements.push(while_statement);
            if statements.len() == 1 {
                Ok(statements.remove(0))
            } else {
                Ok(Statement {
                    id: self.fresh("for_statement"),
                    span: span_of(self.file, node),
                    kind: StatementKind::Block { statements },
                })
            }
        })();
        self.scopes.pop();
        result
    }
}

fn lower_function(
    file: &DartFile,
    node: tree_sitter::Node<'_>,
    project: &Project,
    reserved: &BTreeSet<String>,
) -> Result<(String, FunctionDeclaration), ProjectError> {
    let signature = node
        .child_by_field_name("signature")
        .ok_or_else(|| ProjectError::Scan("function declaration has no signature".into()))?;
    let name_node = signature
        .child_by_field_name("name")
        .ok_or_else(|| ProjectError::Scan("function declaration has no name".into()))?;
    let name = text(file, name_node).to_string();
    let sig = project
        .functions
        .get(&name)
        .ok_or_else(|| ProjectError::Scan(format!("missing signature for `{name}`")))?
        .clone();
    let function_id = sig.id.clone();
    let mut lowering = Lowering {
        file,
        project,
        function_id: function_id.clone(),
        result: sig.result.clone(),
        scopes: vec![BTreeMap::new()],
        next_local: 0,
        ids: std::cell::Cell::new(0),
        reserved,
        used_names: BTreeSet::new(),
    };
    let param_names = project.param_names.get(&name).cloned().unwrap_or_default();
    let mut parameters = Vec::new();
    for ((param_name, param_span), ty) in param_names.iter().zip(&sig.parameters) {
        let parameter_id = format!("{function_id}::param::{param_name}");
        lowering.used_names.insert(param_name.clone());
        lowering.scopes[0].insert(
            param_name.clone(),
            Binding {
                id: parameter_id.clone(),
                ty: ty.clone(),
                mutable: false,
            },
        );
        parameters.push(Parameter {
            id: parameter_id,
            name: param_name.clone(),
            span: param_span.clone(),
            ty: ty.clone(),
        });
    }
    let body_node = node
        .child_by_field_name("body")
        .ok_or_else(|| ProjectError::Scan("function declaration has no body".into()))?;
    let body_parts = named_children(body_node);
    let first = body_parts
        .into_iter()
        .next()
        .ok_or_else(|| ProjectError::Scan("function body is empty".into()))?;
    let body = if first.kind() == "block" {
        lowering.block(first)?
    } else {
        let (expr, ty) = lowering.expression(first)?;
        let statement = if is_unit(&sig.result) {
            Statement {
                id: lowering.fresh("arrow_body"),
                span: span_of(file, body_node),
                kind: StatementKind::Expression { expression: expr },
            }
        } else {
            if !assignable(&ty, &sig.result) {
                return refuse(file, first, "arrow-bodied function return type mismatch");
            }
            Statement {
                id: lowering.fresh("arrow_body"),
                span: span_of(file, body_node),
                kind: StatementKind::Return { value: Some(expr) },
            }
        };
        Statement {
            id: lowering.fresh("arrow_body_block"),
            span: span_of(file, body_node),
            kind: StatementKind::Block {
                statements: vec![statement],
            },
        }
    };
    Ok((
        name,
        FunctionDeclaration {
            async_: false,
            type_parameters: Vec::new(),
            parameters,
            return_type: sig.result.clone(),
            body: Some(body),
        },
    ))
}

fn lower_file(
    file: &DartFile,
    project: &Project,
    reserved: &BTreeSet<String>,
) -> Result<SemanticModule, ProjectError> {
    let module = module_id(&file.path);
    let mut declarations = Vec::new();
    // File-scope `const` constants of this file become module variables.
    for (const_name, def) in &project.constants {
        if def.span.source_id != file.path {
            continue;
        }
        declarations.push(Declaration {
            id: def.id.clone(),
            name: const_name.clone(),
            span: def.span.clone(),
            kind: DeclarationKind::Variable(VariableDeclaration {
                ty: def.ty.clone(),
                mutable: false,
                initializer: Some(Expression {
                    id: format!("{}::const::{}", module, def.id),
                    span: def.span.clone(),
                    kind: ExpressionKind::Literal {
                        value: def.value.clone(),
                    },
                }),
            }),
        });
    }
    for item in named_children(file.tree.root_node()) {
        if item.kind() != "function_declaration" {
            continue;
        }
        let signature = item
            .child_by_field_name("signature")
            .ok_or_else(|| ProjectError::Scan("function declaration has no signature".into()))?;
        let name_node = signature
            .child_by_field_name("name")
            .ok_or_else(|| ProjectError::Scan("function declaration has no name".into()))?;
        let (name, function) = lower_function(file, item, project, reserved)?;
        declarations.push(Declaration {
            id: declaration_id(&module, "function", &name),
            name,
            span: span_of(file, name_node),
            kind: DeclarationKind::Function(Box::new(function)),
        });
    }
    Ok(SemanticModule {
        id: module.clone(),
        name: file.path.clone(),
        span: span_of(file, file.tree.root_node()),
        declarations,
    })
}

fn parse_sources(sources: &[(String, Vec<u8>)]) -> Result<Vec<DartFile>, ProjectError> {
    if sources.len() > MAX_FILES {
        return Err(ProjectError::Scan(format!(
            "Dart input exceeds the {MAX_FILES} file limit"
        )));
    }
    let mut files = Vec::new();
    for (path, source) in sources {
        if !path.ends_with(".dart") {
            continue;
        }
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_dart::LANGUAGE.into())
            .map_err(|error| ProjectError::Scan(error.to_string()))?;
        let tree = crate::parse_with_cached_tree(&mut parser, "dart", path, source)
            .ok_or_else(|| ProjectError::Scan("Tree-sitter produced no syntax tree".to_string()))?;
        if crate::syntax_depth_exceeded(tree.root_node()) {
            return Err(ProjectError::Unsupported(format!(
                "Dart nesting deeper than {} levels is unsupported: {path}",
                crate::MAX_SYNTAX_DEPTH
            )));
        }
        if tree.root_node().has_error() {
            return Err(ProjectError::Scan(format!(
                "Dart syntax errors block semantic extraction: {path}"
            )));
        }
        files.push(DartFile {
            path: path.clone(),
            source: source.clone(),
            tree,
        });
    }
    Ok(files)
}

pub fn extract_dart_semantic_ir(sources: &[(String, Vec<u8>)]) -> Result<SemanticIr, ProjectError> {
    let files = parse_sources(sources)?;
    if files.is_empty() {
        return Err(ProjectError::Scan(
            "no Dart source files were provided".to_string(),
        ));
    }
    let project = collect_project(&files)?;
    let mut reserved = BTreeSet::new();
    reserved.extend(project.functions.keys().cloned());
    reserved.extend(project.constants.keys().cloned());
    let mut modules = Vec::new();
    for file in &files {
        modules.push(lower_file(file, &project, &reserved)?);
    }
    let ir = SemanticIr {
        metadata: SemanticIrMetadata {
            schema_version: SEMANTIC_IR_SCHEMA_VERSION,
            ir_version: SEMANTIC_IR_VERSION.to_string(),
            source_language: "dart".to_string(),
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
            "Dart frontend produced invalid semantic IR: {messages}"
        )));
    }
    Ok(ir)
}

pub fn read_dart_sources(path: &std::path::Path) -> Result<Vec<(String, Vec<u8>)>, ProjectError> {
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
                "Dart scan exceeds the {MAX_FILES} directory-entry limit"
            )));
        }
        let entry = entry.map_err(|error| ProjectError::Scan(error.to_string()))?;
        if entry.file_type().is_symlink() || !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if !name.ends_with(".dart") {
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
