//! Bounded Kotlin-to-semantic-IR frontend.
//!
//! Kotlin is parsed with the MIT-licensed `tree-sitter-kotlin-ng` grammar; no
//! Kotlin/JVM runtime is invoked. The accepted subset is the part whose
//! meaning survives the Python, Rust and Go backends unchanged:
//!
//! * top-level functions and file-scope `const val` constants,
//! * types `Unit`, `Int`/`Long` (and unsigned spellings), `Double`,
//!   `Boolean`, `String`, and nullable `T?` (inferred locals included),
//! * `val`/`var` locals with initializers, `=`, `+=`, `-=`, `*=`, `/=` and
//!   `%=` assignments, `++`/`--` as statements, `if`/`else` (statement and
//!   expression forms), `while`, `for (i in a..b)` / `for (i in a until b)`,
//!   `return`, `break`, `continue`,
//! * arithmetic, comparison, `&&`, `||` and `!` over matching operand types,
//!   string concatenation with `+`, calls to defined top-level functions by
//!   bare name, and `const` reads.
//!
//! Everything else (packages, imports, classes, objects, interfaces, enums,
//! generics, lambdas, arrays, `Float`/`Char`/`Any`, casts, `when`, labels,
//! string templates, integer division, string comparison, mixed int/float
//! operands and calls to undefined functions) is refused with file, line,
//! column and a reason. Kotlin `Int` wraps on overflow while the backends
//! fail loudly; programs that stay in range behave identically.

use std::collections::{BTreeMap, BTreeSet};
use universal_core::{
    BinaryOperator, Declaration, DeclarationKind, Expression, ExpressionKind, FunctionDeclaration,
    LiteralValue, LocalBinding, Parameter, PrimitiveType, SemanticIr, SemanticIrMetadata,
    SemanticModule, SourceSpan, Statement, StatementKind, TypeRef, TypeRefKind, UnaryOperator,
    VariableDeclaration, SEMANTIC_IR_SCHEMA_VERSION, SEMANTIC_IR_VERSION,
};

use crate::ProjectError;

const MAX_FILES: usize = 500_000;

struct KtFile {
    path: String,
    source: Vec<u8>,
    tree: tree_sitter::Tree,
}

fn span_of(file: &KtFile, node: tree_sitter::Node<'_>) -> SourceSpan {
    SourceSpan {
        source_id: file.path.clone(),
        start_byte: node.start_byte() as u64,
        end_byte: node.end_byte() as u64,
    }
}

fn refuse<T>(
    file: &KtFile,
    node: tree_sitter::Node<'_>,
    message: impl AsRef<str>,
) -> Result<T, ProjectError> {
    let position = node.start_position();
    Err(ProjectError::Unsupported(format!(
        "unsupported Kotlin construct in {}:{}:{}: {}",
        file.path,
        position.row + 1,
        position.column + 1,
        message.as_ref()
    )))
}

fn text<'a>(file: &'a KtFile, node: tree_sitter::Node<'_>) -> &'a str {
    node.utf8_text(&file.source).unwrap_or("").trim()
}

fn raw_text<'a>(file: &'a KtFile, node: tree_sitter::Node<'_>) -> &'a str {
    node.utf8_text(&file.source).unwrap_or("")
}

fn module_id(path: &str) -> String {
    format!("module::{path}")
}

fn declaration_id(module: &str, kind: &str, name: &str) -> String {
    format!("{module}::{kind}::{name}")
}

fn primitive(file: &KtFile, node: tree_sitter::Node<'_>, kind: PrimitiveType) -> TypeRef {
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
    matches!(node.kind(), "comment")
}

fn named_children<'t>(node: tree_sitter::Node<'t>) -> Vec<tree_sitter::Node<'t>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).collect()
}

fn leaf_kinds(node: tree_sitter::Node<'_>) -> Vec<String> {
    if node.child_count() == 0 {
        return vec![node.kind().to_string()];
    }
    let mut kinds = Vec::new();
    for index in 0..node.child_count() {
        if let Some(child) = node.child(index) {
            kinds.extend(leaf_kinds(child));
        }
    }
    kinds
}

fn contains_token(node: tree_sitter::Node<'_>, token: &str) -> bool {
    leaf_kinds(node).iter().any(|kind| kind == token)
}

fn direct_child_kinds(node: tree_sitter::Node<'_>) -> Vec<String> {
    (0..node.child_count())
        .filter_map(|index| node.child(index))
        .map(|child| child.kind().to_string())
        .collect()
}

fn assignable(ty: &TypeRef, expected: &TypeRef) -> bool {
    // A non-null value may be assigned where a nullable is expected.
    same_kind(ty, expected)
        || matches!(
            &expected.kind,
            TypeRefKind::Optional(inner) if same_kind(ty, inner)
        )
}

fn lower_type(file: &KtFile, node: tree_sitter::Node<'_>) -> Result<TypeRef, ProjectError> {
    match node.kind() {
        "user_type" => lower_type_name(file, node, text(file, node)),
        "nullable_type" => {
            let inner_node = named_children(node)
                .into_iter()
                .next()
                .ok_or_else(|| ProjectError::Scan("nullable type has no base type".into()))?;
            let inner = lower_type(file, inner_node)?;
            Ok(TypeRef {
                span: span_of(file, node),
                kind: TypeRefKind::Optional(Box::new(inner)),
            })
        }
        "type" => {
            let inner = named_children(node)
                .into_iter()
                .next()
                .ok_or_else(|| ProjectError::Scan("type node is empty".into()))?;
            lower_type(file, inner)
        }
        _ => refuse(
            file,
            node,
            format!("unsupported type `{}`", text(file, node)),
        ),
    }
}

fn lower_type_name(
    file: &KtFile,
    node: tree_sitter::Node<'_>,
    raw: &str,
) -> Result<TypeRef, ProjectError> {
    let kind = match raw {
        "Unit" => PrimitiveType::Unit,
        "Int" | "Long" | "UInt" | "ULong" | "UShort" | "UByte" | "Byte" | "Short" => {
            PrimitiveType::Integer
        }
        "Double" => PrimitiveType::Float,
        "Boolean" => PrimitiveType::Boolean,
        "String" => PrimitiveType::String,
        other => return refuse(file, node, format!("unsupported type `{other}`")),
    };
    Ok(primitive(file, node, kind))
}

#[derive(Clone)]
struct FnSig {
    id: String,
    parameters: Vec<TypeRef>,
    result: Option<TypeRef>,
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
    file: &KtFile,
    node: tree_sitter::Node<'_>,
) -> Result<(LiteralValue, TypeRef), ProjectError> {
    match node.kind() {
        "number_literal" => {
            let raw_full = text(file, node);
            let raw = raw_full
                .trim_end_matches(['u', 'U', 'l', 'L'])
                .replace('_', "");
            let parsed = if let Some(hex) =
                raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X"))
            {
                i128::from_str_radix(hex, 16)
            } else if let Some(bin) = raw.strip_prefix("0b").or_else(|| raw.strip_prefix("0B")) {
                i128::from_str_radix(bin, 2)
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
        "float_literal" => {
            let raw = text(file, node);
            if raw.ends_with(['f', 'F']) {
                return refuse(file, node, "float literals are unsupported (use Double)");
            }
            let cleaned = raw.trim_end_matches(['d', 'D']).replace('_', "");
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
            for child in named_children(node) {
                match child.kind() {
                    // Tree-sitter-kotlin-ng uses these content kinds; the exact
                    // spellings are checked defensively below.
                    "string_content" => {
                        let part = raw_text(file, child);
                        if part.contains('$') {
                            return refuse(file, child, "string templates are unsupported");
                        }
                        value.push_str(part);
                    }
                    "escape_sequence" => {
                        let escaped = raw_text(file, child);
                        match escaped {
                            "\\n" => value.push('\n'),
                            "\\r" => value.push('\r'),
                            "\\t" => value.push('\t'),
                            "\\b" => value.push('\u{0008}'),
                            "\\0" => value.push('\0'),
                            "\\\\" => value.push('\\'),
                            "\\\"" => value.push('"'),
                            "\\'" => value.push('\''),
                            "\\$" => value.push('$'),
                            other if other.starts_with("\\u") && other.len() == 6 => {
                                let hex = &other[2..];
                                let code = u32::from_str_radix(hex, 16).map_err(|_| {
                                    ProjectError::Unsupported(format!(
                                        "unsupported Kotlin construct in {}:{}:{}: invalid unicode escape `{escaped}`",
                                        file.path,
                                        child.start_position().row + 1,
                                        child.start_position().column + 1
                                    ))
                                })?;
                                let ch = char::from_u32(code).ok_or_else(|| {
                                    ProjectError::Unsupported(format!(
                                        "unsupported Kotlin construct in {}:{}:{}: invalid unicode escape `{escaped}`",
                                        file.path,
                                        child.start_position().row + 1,
                                        child.start_position().column + 1
                                    ))
                                })?;
                                value.push(ch);
                            }
                            other => {
                                return refuse(
                                    file,
                                    child,
                                    format!("unsupported string escape `{other}`"),
                                )
                            }
                        }
                    }
                    _ => return refuse(file, child, "unsupported string literal part"),
                }
            }
            if value.contains('$') && !raw_text(file, node).contains("\\$") {
                return refuse(file, node, "string templates are unsupported");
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

fn signature_of(
    file: &KtFile,
    node: tree_sitter::Node<'_>,
    project: &mut Project,
) -> Result<(), ProjectError> {
    let module = module_id(&file.path);
    // Only visibility modifiers are modeled; suspend/inline/operator/etc. and
    // annotations are refused rather than silently dropped.
    for child in named_children(node) {
        if child.kind() == "modifiers" {
            for token in leaf_kinds(child) {
                if !matches!(
                    token.as_str(),
                    "public" | "private" | "internal" | "protected"
                ) {
                    return refuse(
                        file,
                        child,
                        format!("function modifier `{token}` is unsupported in this subset"),
                    );
                }
            }
        }
        if child.kind().starts_with("annotation") {
            return refuse(file, child, "function annotations are unsupported");
        }
        if child.kind().contains("type_parameter") {
            return refuse(
                file,
                child,
                "generic functions are unsupported in this subset",
            );
        }
    }
    let name_node = node
        .child_by_field_name("name")
        .ok_or_else(|| ProjectError::Scan("function declaration has no name".into()))?;
    if name_node.kind() != "identifier" && name_node.kind() != "simple_identifier" {
        return refuse(file, name_node, "unsupported function name");
    }
    let name = text(file, name_node).to_string();
    let params_node = named_children(node)
        .into_iter()
        .find(|child| child.kind() == "function_value_parameters")
        .ok_or_else(|| ProjectError::Scan("function declaration has no parameters".into()))?;
    // An extension-function receiver (`fun String.shout()`) is a type node
    // between the name and the parameter list; refuse it explicitly.
    for child in named_children(node) {
        if child.start_byte() >= name_node.end_byte()
            && child.end_byte() <= params_node.start_byte()
            && (child.kind() == "user_type" || child.kind() == "nullable_type")
        {
            return refuse(
                file,
                child,
                "extension functions are unsupported in this subset",
            );
        }
    }
    let mut parameters = Vec::new();
    let mut param_names = Vec::new();
    for param in named_children(params_node) {
        if param.kind() != "parameter" {
            continue;
        }
        let tokens = leaf_kinds(param);
        if tokens.iter().any(|token| token == "vararg") {
            return refuse(
                file,
                param,
                "vararg parameters are unsupported in this subset",
            );
        }
        if tokens.iter().any(|token| token == "val" || token == "var") {
            return refuse(
                file,
                param,
                "constructor-style parameters are unsupported in this subset",
            );
        }
        let parts = named_children(param);
        if parts.len() != 2 {
            return refuse(
                file,
                param,
                "parameters must be a single typed name without a default value in this subset",
            );
        }
        let (param_name_node, type_node) = (parts[0], parts[1]);
        if param_name_node.kind() != "identifier" && param_name_node.kind() != "simple_identifier" {
            return refuse(file, param_name_node, "unsupported parameter name");
        }
        parameters.push(lower_type(file, type_node)?);
        param_names.push((
            text(file, param_name_node).to_string(),
            span_of(file, param_name_node),
        ));
    }
    // Return type: an explicit `: Type` between params and body, if present.
    let result = explicit_return_type(file, node)?;
    // Expression-bodied functions need the explicit type: an inferred type
    // would only be known after lowering the body, possibly through calls.
    let body_node = named_children(node)
        .into_iter()
        .find(|child| child.kind() == "function_body")
        .ok_or_else(|| ProjectError::Scan("function declaration has no body".into()))?;
    let body_parts = named_children(body_node);
    let first = body_parts
        .into_iter()
        .next()
        .ok_or_else(|| ProjectError::Scan("function body is empty".into()))?;
    if first.kind() != "block" && result.is_none() {
        return refuse(
            file,
            body_node,
            "expression-bodied functions need an explicit return type in this subset",
        );
    }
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

fn explicit_return_type(
    file: &KtFile,
    node: tree_sitter::Node<'_>,
) -> Result<Option<TypeRef>, ProjectError> {
    let children = named_children(node);
    let params_index = children
        .iter()
        .position(|child| child.kind() == "function_value_parameters")
        .ok_or_else(|| ProjectError::Scan("function declaration has no parameters".into()))?;
    for child in children.iter().skip(params_index + 1) {
        match child.kind() {
            "user_type" | "nullable_type" => return Ok(Some(lower_type(file, *child)?)),
            "function_type" => {
                return refuse(
                    file,
                    *child,
                    "function-typed returns are unsupported in this subset",
                )
            }
            _ => {}
        }
    }
    Ok(None)
}

fn collect_file(file: &KtFile, project: &mut Project) -> Result<(), ProjectError> {
    let module = module_id(&file.path);
    for item in named_children(file.tree.root_node()) {
        match item.kind() {
            "comment" => {}
            "function_declaration" => signature_of(file, item, project)?,
            "property_declaration" => {
                // Only top-level `const val Name: Type = literal` is supported.
                let is_const = property_is_const(file, item);
                if !is_const {
                    return refuse(
                        file,
                        item,
                        "only top-level `const val` constants are supported in this subset",
                    );
                }
                let (name, ty, value, _span, name_node) = parse_const_property(file, item)?;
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
                        span: _span,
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

fn property_is_const(_file: &KtFile, node: tree_sitter::Node<'_>) -> bool {
    named_children(node)
        .iter()
        .find(|child| child.kind() == "modifiers")
        .is_some_and(|modifiers| contains_token(*modifiers, "const"))
}

fn parse_const_property<'t>(
    file: &KtFile,
    node: tree_sitter::Node<'t>,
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
    if !direct_child_kinds(node).iter().any(|kind| kind == "val") {
        return refuse(
            file,
            node,
            "file-scope constants must be declared with `const val`",
        );
    }
    let var_decl = named_children(node)
        .into_iter()
        .find(|child| child.kind() == "variable_declaration")
        .ok_or_else(|| ProjectError::Scan("const property has no variable declaration".into()))?;
    let decl_parts = named_children(var_decl);
    let name_node = decl_parts
        .into_iter()
        .find(|child| child.kind() == "identifier" || child.kind() == "simple_identifier")
        .ok_or_else(|| ProjectError::Scan("const property has no name".into()))?;
    let type_node = named_children(var_decl)
        .into_iter()
        .find(|child| child.kind() == "user_type" || child.kind() == "nullable_type");
    let children = named_children(node);
    let decl_index = children
        .iter()
        .position(|child| child.eq(&var_decl))
        .ok_or_else(|| ProjectError::Scan("const property structure is unexpected".into()))?;
    let value_node = children
        .iter()
        .skip(decl_index + 1)
        .last()
        .ok_or_else(|| ProjectError::Scan("const property has no initializer".into()))?;
    let (value, value_ty) = literal_of(file, *value_node)?;
    let ty = match type_node {
        Some(type_node) => {
            let ty = lower_type(file, type_node)?;
            if !assignable(&value_ty, &ty) {
                return refuse(
                    file,
                    *value_node,
                    "const initializer type does not match its declared type",
                );
            }
            ty
        }
        None => value_ty,
    };
    let name = text(file, name_node).to_string();
    Ok((name, ty, value, span_of(file, node), name_node))
}

fn collect_project(files: &[KtFile]) -> Result<Project, ProjectError> {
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
    file: &'a KtFile,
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
            "break" | "continue" => refuse(
                self.file,
                node,
                format!("`{name}` is supported only as a statement"),
            ),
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
                    refuse(self.file, node, "operator / needs two Double operands")
                }
            }
            "%" => {
                if is_integer(lt) && is_integer(rt) {
                    make(BinaryOperator::Remainder, lt.clone())
                } else {
                    refuse(self.file, node, "operator % needs two Int operands")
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
                        format!("operator {operator} needs Boolean operands"),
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
        if argument.kind() != "identifier" && argument.kind() != "simple_identifier" {
            return refuse(self.file, argument, "++/-- needs a plain identifier");
        }
        let name = text(self.file, argument);
        let Some(binding) = self.resolve(name) else {
            return refuse(
                self.file,
                argument,
                format!("unresolved identifier `{name}`"),
            );
        };
        if !binding.mutable {
            return refuse(self.file, argument, format!("`{name}` is not mutable"));
        }
        if !is_numeric(&binding.ty) {
            return refuse(self.file, argument, "++/-- needs a numeric operand");
        }
        let op = self
            .update_operator(node)
            .ok_or_else(|| ProjectError::Scan("update expression has no operator".into()))?;
        Ok((binding, op, argument))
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
            "identifier" | "simple_identifier" => self.typed_identifier(node),
            "number_literal" | "float_literal" | "string_literal" | "true" | "false" => {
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
            "binary_expression" => {
                let left_node = node
                    .child_by_field_name("left")
                    .ok_or_else(|| ProjectError::Scan("binary expression has no left".into()))?;
                let right_node = node
                    .child_by_field_name("right")
                    .ok_or_else(|| ProjectError::Scan("binary expression has no right".into()))?;
                let operator_node = node.child_by_field_name("operator").ok_or_else(|| {
                    ProjectError::Scan("binary expression has no operator".into())
                })?;
                let operator = text(self.file, operator_node).to_string();
                let (left, lt) = self.expression(left_node)?;
                let (right, rt) = self.expression(right_node)?;
                self.binary_result(node, &operator, left, &lt, right, &rt)
            }
            "unary_expression" => {
                let operator_node = node
                    .child_by_field_name("operator")
                    .ok_or_else(|| ProjectError::Scan("unary expression has no operator".into()))?;
                let operator = text(self.file, operator_node).to_string();
                let operand_node = node
                    .child_by_field_name("argument")
                    .ok_or_else(|| ProjectError::Scan("unary expression has no operand".into()))?;
                if operator == "++" || operator == "--" {
                    return refuse(
                        self.file,
                        node,
                        "++/-- are supported as statements, not nested expressions",
                    );
                }
                let (operand, ty) = self.expression(operand_node)?;
                match operator.as_str() {
                    "!" => {
                        if !is_boolean(&ty) {
                            return refuse(self.file, node, "operator ! needs a Boolean operand");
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
                let parts = named_children(node);
                let callee_node = parts
                    .first()
                    .copied()
                    .ok_or_else(|| ProjectError::Scan("call expression has no callee".into()))?;
                if callee_node.kind() != "identifier" && callee_node.kind() != "simple_identifier" {
                    return refuse(
                        self.file,
                        callee_node,
                        "only direct calls to defined top-level functions are supported",
                    );
                }
                if parts.len() != 2 || parts[1].kind() != "value_arguments" {
                    return refuse(
                        self.file,
                        node,
                        "only direct calls with plain arguments are supported",
                    );
                }
                let method_name = text(self.file, callee_node).to_string();
                let Some(sig) = self.project.functions.get(&method_name) else {
                    return refuse(
                        self.file,
                        callee_node,
                        format!("call to undefined function `{method_name}`"),
                    );
                };
                let sig = sig.clone();
                let arg_nodes: Vec<_> = named_children(parts[1])
                    .into_iter()
                    .filter(|child| child.kind() == "value_argument")
                    .collect();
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
                    let inner_parts = named_children(*arg_node);
                    if inner_parts.len() != 1 || contains_token(*arg_node, "*") {
                        return refuse(
                            self.file,
                            *arg_node,
                            "named and spread arguments are unsupported in this subset",
                        );
                    }
                    let inner = inner_parts[0];
                    let (expr, ty) = self.expression(inner)?;
                    if !assignable(&ty, expected) {
                        return refuse(
                            self.file,
                            inner,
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
                    callee_node,
                    ExpressionKind::Identifier {
                        declaration_id: sig.id.clone(),
                    },
                );
                let result = sig
                    .result
                    .clone()
                    .unwrap_or_else(|| primitive(self.file, node, PrimitiveType::Unit));
                Ok((
                    self.expr(
                        node,
                        ExpressionKind::Call {
                            callee: Box::new(callee),
                            arguments,
                        },
                    ),
                    result,
                ))
            }
            "if_expression" => {
                let condition_node = node
                    .child_by_field_name("condition")
                    .ok_or_else(|| ProjectError::Scan("if expression has no condition".into()))?;
                let condition = self.boolean_condition(condition_node, "if")?;
                let branches: Vec<_> = named_children(node)
                    .into_iter()
                    .filter(|child| !child.eq(&condition_node))
                    .collect();
                if branches.len() != 2 {
                    return refuse(
                        self.file,
                        node,
                        "an if expression needs both branches in this subset",
                    );
                }
                let (then_node, else_node) = (branches[0], branches[1]);
                if then_node.kind() == "block" || else_node.kind() == "block" {
                    return refuse(
                        self.file,
                        node,
                        "block branches in an if expression are unsupported; use if statements",
                    );
                }
                let (then_value, then_ty) = self.expression(then_node)?;
                let (else_value, else_ty) = self.expression(else_node)?;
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
                        "if expression branches must have the same type",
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
            "assignment" => refuse(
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
                format!("{what} condition must be Boolean (compare explicitly)"),
            );
        }
        Ok(expr)
    }

    fn branch_statement(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        match node.kind() {
            "block" => self.block(node),
            "if_expression" => self.statement(node),
            "identifier" | "simple_identifier"
                if matches!(text(self.file, node), "break" | "continue") =>
            {
                let kind = if text(self.file, node) == "break" {
                    StatementKind::Break
                } else {
                    StatementKind::Continue
                };
                Ok(Statement {
                    id: self.fresh(node.kind()),
                    span: span_of(self.file, node),
                    kind,
                })
            }
            _ => self.statement(node),
        }
    }

    fn if_statement(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        let condition_node = node
            .child_by_field_name("condition")
            .ok_or_else(|| ProjectError::Scan("if statement has no condition".into()))?;
        let condition = self.boolean_condition(condition_node, "if")?;
        let branches: Vec<_> = named_children(node)
            .into_iter()
            .filter(|child| !child.eq(&condition_node))
            .collect();
        let then_node = branches
            .first()
            .copied()
            .ok_or_else(|| ProjectError::Scan("if statement has no consequence".into()))?;
        let then_branch = self.branch_statement(then_node)?;
        let else_branch = match branches.get(1) {
            Some(else_node) => Some(Box::new(self.branch_statement(*else_node)?)),
            None => None,
        };
        Ok(Statement {
            id: self.fresh(node.kind()),
            span: span_of(self.file, node),
            kind: StatementKind::If {
                condition,
                then_branch: Box::new(then_branch),
                else_branch,
            },
        })
    }

    fn statement(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        let id = self.fresh(node.kind());
        match node.kind() {
            "block" => self.block(node),
            "property_declaration" => self.local_declaration(node),
            "assignment" => self.assignment_statement(node),
            "unary_expression" if self.update_operator(node).is_some() => {
                self.update_statement(node)
            }
            "if_expression" => self.if_statement(node),
            "while_statement" => {
                let condition_node = node
                    .child_by_field_name("condition")
                    .ok_or_else(|| ProjectError::Scan("while statement has no condition".into()))?;
                let condition = self.boolean_condition(condition_node, "while")?;
                let body_node = named_children(node)
                    .into_iter()
                    .rfind(|child| !child.eq(&condition_node))
                    .ok_or_else(|| ProjectError::Scan("while statement has no body".into()))?;
                let body = self.branch_statement(body_node)?;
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
            "return_expression" => {
                let inner = named_children(node).into_iter().next();
                let value = match (is_unit(&self.result), inner) {
                    (true, None) => None,
                    (true, Some(child)) => {
                        return refuse(self.file, child, "Unit function must not return a value")
                    }
                    (false, None) => {
                        return refuse(self.file, node, "non-Unit function must return a value")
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
            "identifier" | "simple_identifier"
                if matches!(text(self.file, node), "break" | "continue") =>
            {
                let kind = if text(self.file, node) == "break" {
                    StatementKind::Break
                } else {
                    StatementKind::Continue
                };
                Ok(Statement {
                    id,
                    span: span_of(self.file, node),
                    kind,
                })
            }
            _ => {
                let (expression, _) = self.expression(node)?;
                Ok(Statement {
                    id,
                    span: span_of(self.file, node),
                    kind: StatementKind::Expression { expression },
                })
            }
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
        let mutable = direct_child_kinds(node).iter().any(|kind| kind == "var");
        let var_decl = named_children(node)
            .into_iter()
            .find(|child| child.kind() == "variable_declaration")
            .ok_or_else(|| {
                ProjectError::Scan("local declaration has no variable declaration".into())
            })?;
        let name_node = named_children(var_decl)
            .into_iter()
            .find(|child| child.kind() == "identifier" || child.kind() == "simple_identifier")
            .ok_or_else(|| ProjectError::Scan("local declaration has no name".into()))?;
        let type_node = named_children(var_decl)
            .into_iter()
            .find(|child| child.kind() == "user_type" || child.kind() == "nullable_type");
        let children = named_children(node);
        let decl_index = children
            .iter()
            .position(|child| child.eq(&var_decl))
            .ok_or_else(|| {
                ProjectError::Scan("local declaration structure is unexpected".into())
            })?;
        let value_node = children.iter().skip(decl_index + 1).last().ok_or_else(|| {
            ProjectError::Scan("locals need an initializer in this subset".into())
        })?;
        let (initializer, initializer_ty) = self.expression(*value_node)?;
        let ty = match type_node {
            Some(type_node) => {
                let ty = lower_type(self.file, type_node)?;
                if !assignable(&initializer_ty, &ty) {
                    return refuse(
                        self.file,
                        *value_node,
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
        if left_node.kind() != "identifier" && left_node.kind() != "simple_identifier" {
            return refuse(
                self.file,
                left_node,
                "only plain identifier assignment targets are supported",
            );
        }
        let name = text(self.file, left_node).to_string();
        let Some(binding) = self.resolve(&name) else {
            return refuse(
                self.file,
                left_node,
                format!("unresolved identifier `{name}`"),
            );
        };
        if !binding.mutable {
            return refuse(self.file, left_node, format!("`{name}` is not mutable"));
        }
        let operator_node = node
            .child_by_field_name("operator")
            .ok_or_else(|| ProjectError::Scan("assignment has no operator".into()))?;
        let operator = text(self.file, operator_node).to_string();
        let right_node = node
            .child_by_field_name("right")
            .ok_or_else(|| ProjectError::Scan("assignment has no value".into()))?;
        let target = self.identifier_expr(left_node, &binding);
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
            let current = self.identifier_expr(left_node, &binding);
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
        // `for (i in a..b)` / `for (i in a until b)` desugar to
        // `{ var i = a; while (i <= b) { body; i = i + 1 } }` (or `<`).
        // The bounds are re-evaluated each iteration, so only pure bounds
        // keep the source meaning; a `continue` would skip the increment.
        self.scopes.push(BTreeMap::new());
        let result = (|| {
            let parts = named_children(node);
            let var_decl = parts
                .iter()
                .find(|child| child.kind() == "variable_declaration")
                .copied()
                .ok_or_else(|| ProjectError::Scan("for statement has no loop variable".into()))?;
            let name_node = named_children(var_decl)
                .into_iter()
                .find(|child| child.kind() == "identifier" || child.kind() == "simple_identifier")
                .ok_or_else(|| ProjectError::Scan("loop variable has no name".into()))?;
            let declared_ty = named_children(var_decl)
                .into_iter()
                .find(|child| child.kind() == "user_type" || child.kind() == "nullable_type")
                .map(|type_node| lower_type(self.file, type_node))
                .transpose()?;
            let range_node = parts
                .get(1)
                .copied()
                .ok_or_else(|| ProjectError::Scan("for statement has no range".into()))?;
            let body_node = parts
                .last()
                .copied()
                .ok_or_else(|| ProjectError::Scan("for statement has no body".into()))?;
            let (start_node, end_node, inclusive) =
                match range_node.kind() {
                    "range_expression" => {
                        let bounds = named_children(range_node);
                        if bounds.len() != 2 {
                            return refuse(
                                self.file,
                                range_node,
                                "only simple `a..b` ranges are supported in this subset",
                            );
                        }
                        (bounds[0], bounds[1], true)
                    }
                    "infix_expression" => {
                        let operands = named_children(range_node);
                        if operands.len() != 3 {
                            return refuse(
                                self.file,
                                range_node,
                                "only simple `a until b` ranges are supported in this subset",
                            );
                        }
                        let op = text(self.file, operands[1]);
                        if op != "until" {
                            return refuse(
                                self.file,
                                range_node,
                                format!("unsupported range operator `{op}`; use `..` or `until`"),
                            );
                        }
                        (operands[0], operands[2], false)
                    }
                    _ => return refuse(
                        self.file,
                        range_node,
                        "only integer ranges (`a..b`, `a until b`) are supported in this subset",
                    ),
                };
            let (start, start_ty) = self.expression(start_node)?;
            let (end, end_ty) = self.expression(end_node)?;
            if !is_integer(&start_ty) || !is_integer(&end_ty) {
                return refuse(
                    self.file,
                    range_node,
                    format!(
                        "range bounds must be Int (got {} and {})",
                        type_name(&start_ty),
                        type_name(&end_ty)
                    ),
                );
            }
            let loop_ty = declared_ty.unwrap_or(start_ty);
            if !is_integer(&loop_ty) {
                return refuse(
                    self.file,
                    var_decl,
                    "the loop variable must be Int in this subset",
                );
            }
            let name = text(self.file, name_node).to_string();
            let (binding_id, emitted) = self.declare(&name, &loop_ty, true);
            let binding = Binding {
                id: binding_id.clone(),
                ty: loop_ty.clone(),
                mutable: true,
            };
            let condition = self.expr(
                node,
                ExpressionKind::Binary {
                    operator: if inclusive {
                        BinaryOperator::LessThanOrEqual
                    } else {
                        BinaryOperator::LessThan
                    },
                    left: Box::new(self.identifier_expr(name_node, &binding)),
                    right: Box::new(end),
                },
            );
            let mut body = self.branch_statement(body_node)?;
            if universal_core::statement_contains_loop_continue(&body) {
                return refuse(
                    self.file,
                    body_node,
                    "`continue` in a range-for would skip the loop increment in the targets; restructure the loop",
                );
            }
            let increment = Statement {
                id: self.fresh("for_increment"),
                span: span_of(self.file, node),
                kind: StatementKind::Assignment {
                    target: self.identifier_expr(name_node, &binding),
                    value: self.update_binary(node, &binding, BinaryOperator::Add, name_node),
                },
            };
            if matches!(body.kind, StatementKind::Block { .. }) {
                if let StatementKind::Block { statements } = &mut body.kind {
                    statements.push(increment);
                }
            } else {
                body = Statement {
                    id: self.fresh("for_body"),
                    span: span_of(self.file, body_node),
                    kind: StatementKind::Block {
                        statements: vec![body, increment],
                    },
                };
            }
            let while_statement = Statement {
                id: self.fresh(node.kind()),
                span: span_of(self.file, node),
                kind: StatementKind::While {
                    condition,
                    body: Box::new(body),
                },
            };
            let declaration = Statement {
                id: self.fresh("for_declaration"),
                span: span_of(self.file, var_decl),
                kind: StatementKind::Let {
                    binding: LocalBinding {
                        id: binding_id,
                        name: emitted,
                        span: span_of(self.file, name_node),
                        ty: Some(loop_ty),
                        mutable: true,
                    },
                    initializer: Some(start),
                },
            };
            Ok(Statement {
                id: self.fresh("for_statement"),
                span: span_of(self.file, node),
                kind: StatementKind::Block {
                    statements: vec![declaration, while_statement],
                },
            })
        })();
        self.scopes.pop();
        result
    }
}

fn lower_function(
    file: &KtFile,
    node: tree_sitter::Node<'_>,
    project: &Project,
    reserved: &BTreeSet<String>,
) -> Result<(String, FunctionDeclaration), ProjectError> {
    let name_node = node
        .child_by_field_name("name")
        .ok_or_else(|| ProjectError::Scan("function declaration has no name".into()))?;
    let name = text(file, name_node).to_string();
    let sig = project
        .functions
        .get(&name)
        .ok_or_else(|| ProjectError::Scan(format!("missing signature for `{name}`")))?
        .clone();
    let function_id = sig.id.clone();
    let result = sig
        .result
        .clone()
        .unwrap_or_else(|| primitive(file, node, PrimitiveType::Unit));
    let mut lowering = Lowering {
        file,
        project,
        function_id: function_id.clone(),
        result: result.clone(),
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
    let body_node = named_children(node)
        .into_iter()
        .find(|child| child.kind() == "function_body")
        .ok_or_else(|| ProjectError::Scan("function declaration has no body".into()))?;
    let body_part = named_children(body_node)
        .into_iter()
        .next()
        .ok_or_else(|| ProjectError::Scan("function body is empty".into()))?;
    let body = if body_part.kind() == "block" {
        lowering.block(body_part)?
    } else {
        let (expr, ty) = lowering.expression(body_part)?;
        let statement = if is_unit(&result) {
            if !is_unit(&ty) {
                return refuse(
                    file,
                    body_part,
                    "expression-bodied Unit function must produce a Unit value",
                );
            }
            Statement {
                id: lowering.fresh("expression_body"),
                span: span_of(file, body_node),
                kind: StatementKind::Expression { expression: expr },
            }
        } else {
            if !assignable(&ty, &result) {
                return refuse(
                    file,
                    body_part,
                    format!(
                        "return type mismatch (expected {}, got {})",
                        type_name(&result),
                        type_name(&ty)
                    ),
                );
            }
            Statement {
                id: lowering.fresh("expression_body"),
                span: span_of(file, body_node),
                kind: StatementKind::Return { value: Some(expr) },
            }
        };
        Statement {
            id: lowering.fresh("expression_body_block"),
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
            return_type: result,
            body: Some(body),
        },
    ))
}

fn lower_file(
    file: &KtFile,
    project: &Project,
    reserved: &BTreeSet<String>,
) -> Result<SemanticModule, ProjectError> {
    let module = module_id(&file.path);
    let mut declarations = Vec::new();
    // File-scope `const val` constants of this file become module variables.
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
        let name_node = item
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

fn parse_sources(sources: &[(String, Vec<u8>)]) -> Result<Vec<KtFile>, ProjectError> {
    if sources.len() > MAX_FILES {
        return Err(ProjectError::Scan(format!(
            "Kotlin input exceeds the {MAX_FILES} file limit"
        )));
    }
    let mut files = Vec::new();
    for (path, source) in sources {
        if !path.ends_with(".kt") && !path.ends_with(".kts") {
            continue;
        }
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_kotlin_ng::LANGUAGE.into())
            .map_err(|error| ProjectError::Scan(error.to_string()))?;
        let tree = crate::parse_with_cached_tree(&mut parser, "kotlin", path, source)
            .ok_or_else(|| ProjectError::Scan("Tree-sitter produced no syntax tree".to_string()))?;
        if crate::syntax_depth_exceeded(tree.root_node()) {
            return Err(ProjectError::Unsupported(format!(
                "Kotlin nesting deeper than {} levels is unsupported: {path}",
                crate::MAX_SYNTAX_DEPTH
            )));
        }
        if tree.root_node().has_error() {
            return Err(ProjectError::Scan(format!(
                "Kotlin syntax errors block semantic extraction: {path}"
            )));
        }
        files.push(KtFile {
            path: path.clone(),
            source: source.clone(),
            tree,
        });
    }
    Ok(files)
}

pub fn extract_kotlin_semantic_ir(
    sources: &[(String, Vec<u8>)],
) -> Result<SemanticIr, ProjectError> {
    let files = parse_sources(sources)?;
    if files.is_empty() {
        return Err(ProjectError::Scan(
            "no Kotlin source files were provided".to_string(),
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
            source_language: "kotlin".to_string(),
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
            "Kotlin frontend produced invalid semantic IR: {messages}"
        )));
    }
    Ok(ir)
}

pub fn read_kotlin_sources(path: &std::path::Path) -> Result<Vec<(String, Vec<u8>)>, ProjectError> {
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
                "Kotlin scan exceeds the {MAX_FILES} directory-entry limit"
            )));
        }
        let entry = entry.map_err(|error| ProjectError::Scan(error.to_string()))?;
        if entry.file_type().is_symlink() || !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if !name.ends_with(".kt") && !name.ends_with(".kts") {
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
