//! Bounded VB.NET-to-semantic-IR frontend.
//!
//! VB.NET is parsed with the MIT-licensed `tree-sitter-vbnet` grammar; no
//! .NET runtime is invoked. The accepted subset is the part whose meaning
//! survives the Python, Rust and Go backends unchanged:
//!
//! * a single `Module` holding `Function`s and `Const` fields with literal
//!   initializers,
//! * types `Integer`/`Long` and narrower/unsigned spellings, `Double`,
//!   `Boolean`, `String` (inferred `Dim` locals included),
//! * `Dim` locals with initializers, `=`, `+=`, `-=`, `*=`, `/=`, `Mod=`
//!   assignments, `If`/`ElseIf`/`Else`, `While`, inclusive
//!   `For i = a To b`, `Return`, `Exit For`/`Exit While`, `Continue For`/
//!   `Continue While`,
//! * arithmetic, comparison, `=`/`<>` equality, `AndAlso`/`OrElse`/`Not`
//!   over matching operand types, string concatenation with `&`, the
//!   `If(...)` ternary form, `Mod` remainder, calls to defined functions
//!   by bare name, and `Const` reads. VB identifiers are case-insensitive;
//!   names are preserved as written.
//!
//! Everything else (classes, namespaces, properties, `Sub` procedures in
//! the subset, generics, lambdas, arrays, collections, `Single`/`Decimal`/
//! `Char`/`Object`/`Date`, casts, `Select Case`, `Try`, `With`, string
//! interpolation, non-short-circuit `And`/`Or`/`Xor`, integer division
//! via `\`, float `Mod`, string comparison, mixed int/float operands and
//! calls to undefined functions) is refused with file, line, column and
//! a reason. VB `Integer` overflow wraps in unchecked contexts while the
//! backends fail loudly; programs that stay in range behave identically.

use std::collections::{BTreeMap, BTreeSet};
use universal_core::{
    BinaryOperator, Declaration, DeclarationKind, Expression, ExpressionKind, FunctionDeclaration,
    LiteralValue, LocalBinding, Parameter, PrimitiveType, SemanticIr, SemanticIrMetadata,
    SemanticModule, SourceSpan, Statement, StatementKind, TypeRef, TypeRefKind, UnaryOperator,
    VariableDeclaration, SEMANTIC_IR_SCHEMA_VERSION, SEMANTIC_IR_VERSION,
};

use crate::ProjectError;

const MAX_FILES: usize = 500_000;

struct VbFile {
    path: String,
    source: Vec<u8>,
    tree: tree_sitter::Tree,
}

fn span_of(file: &VbFile, node: tree_sitter::Node<'_>) -> SourceSpan {
    SourceSpan {
        source_id: file.path.clone(),
        start_byte: node.start_byte() as u64,
        end_byte: node.end_byte() as u64,
    }
}

fn refuse<T>(
    file: &VbFile,
    node: tree_sitter::Node<'_>,
    message: impl AsRef<str>,
) -> Result<T, ProjectError> {
    let position = node.start_position();
    Err(ProjectError::Unsupported(format!(
        "unsupported VB.NET construct in {}:{}:{}: {}",
        file.path,
        position.row + 1,
        position.column + 1,
        message.as_ref()
    )))
}

fn text<'a>(file: &'a VbFile, node: tree_sitter::Node<'_>) -> &'a str {
    node.utf8_text(&file.source).unwrap_or("").trim()
}

fn raw_text<'a>(file: &'a VbFile, node: tree_sitter::Node<'_>) -> &'a str {
    node.utf8_text(&file.source).unwrap_or("")
}

fn module_id(path: &str) -> String {
    format!("module::{path}")
}

fn declaration_id(module: &str, kind: &str, name: &str) -> String {
    format!("{module}::{kind}::{name}")
}

fn primitive(file: &VbFile, node: tree_sitter::Node<'_>, kind: PrimitiveType) -> TypeRef {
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

fn lower_type(file: &VbFile, node: tree_sitter::Node<'_>) -> Result<TypeRef, ProjectError> {
    match node.kind() {
        "primitive_type" => {
            let kind = match text(file, node) {
                "Integer" | "Long" | "Short" | "Byte" | "UInteger" | "ULong" | "UShort"
                | "UByte" => PrimitiveType::Integer,
                "Double" => PrimitiveType::Float,
                "Boolean" => PrimitiveType::Boolean,
                "String" => PrimitiveType::String,
                other => return refuse(file, node, format!("unsupported type `{other}`")),
            };
            Ok(primitive(file, node, kind))
        }
        _ => refuse(
            file,
            node,
            format!("unsupported type `{}`", text(file, node)),
        ),
    }
}

fn modifier_texts(file: &VbFile, node: tree_sitter::Node<'_>) -> Vec<String> {
    let mut texts = Vec::new();
    for child in named_children(node) {
        if child.kind() == "modifiers" || child.kind() == "modifier" {
            texts.push(text(file, child).to_string());
            texts.extend(leaf_kinds(child));
        }
    }
    texts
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
    file: &VbFile,
    node: tree_sitter::Node<'_>,
) -> Result<(LiteralValue, TypeRef), ProjectError> {
    match node.kind() {
        "integer_literal" => {
            let raw_full = text(file, node);
            let raw = raw_full
                .trim_end_matches(['%', '&', '@', '!'])
                .replace("_", "");
            let parsed = if let Some(hex) =
                raw.strip_prefix("&H").or_else(|| raw.strip_prefix("&h"))
            {
                i128::from_str_radix(hex, 16)
            } else if let Some(oct) = raw.strip_prefix("&O").or_else(|| raw.strip_prefix("&o")) {
                i128::from_str_radix(oct, 8)
            } else if let Some(bin) = raw.strip_prefix("&B").or_else(|| raw.strip_prefix("&b")) {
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
        "floating_literal" => {
            let raw = text(file, node);
            let cleaned = raw
                .trim_end_matches(['R', 'r', 'D', 'd', '!', '@'])
                .replace("_", "");
            if cleaned.parse::<f64>().is_err() {
                return refuse(file, node, format!("invalid float literal `{raw}`"));
            }
            Ok((
                LiteralValue::Float(cleaned.to_string()),
                primitive(file, node, PrimitiveType::Float),
            ))
        }
        "string_literal" => {
            let raw = raw_text(file, node).trim();
            let inner = raw
                .strip_prefix('"')
                .and_then(|rest| rest.strip_suffix('"'))
                .ok_or_else(|| ProjectError::Scan("string literal is malformed".into()))?;
            // VB escapes a quote by doubling it.
            Ok((
                LiteralValue::String(inner.replace("\"\"", "\"")),
                primitive(file, node, PrimitiveType::String),
            ))
        }
        "True" | "true" => Ok((
            LiteralValue::Boolean(true),
            primitive(file, node, PrimitiveType::Boolean),
        )),
        "False" | "false" => Ok((
            LiteralValue::Boolean(false),
            primitive(file, node, PrimitiveType::Boolean),
        )),
        _ => refuse(file, node, "expected a literal initializer"),
    }
}

fn signature_of(
    file: &VbFile,
    node: tree_sitter::Node<'_>,
    project: &mut Project,
) -> Result<(), ProjectError> {
    let module = module_id(&file.path);
    let result_node = node.child_by_field_name("return_type").ok_or_else(|| {
        ProjectError::Scan(
            "method declaration has no return type (only Function methods are supported)".into(),
        )
    })?;
    // Reject Shared/Static/etc. modifiers and generics-related children.
    for child in named_children(node) {
        match child.kind() {
            "modifiers" => {
                for token in modifier_texts(file, node) {
                    if !matches!(token.as_str(), "Public" | "Private" | "Friend" | "Shared") {
                        return refuse(
                            file,
                            child,
                            format!("method modifier `{token}` is unsupported in this subset"),
                        );
                    }
                }
            }
            "type_parameter_list" => {
                return refuse(
                    file,
                    child,
                    "generic functions are unsupported in this subset",
                )
            }
            _ => {}
        }
    }
    let name_node = node
        .child_by_field_name("name")
        .ok_or_else(|| ProjectError::Scan("method declaration has no name".into()))?;
    if name_node.kind() != "identifier" {
        return refuse(file, name_node, "unsupported function name");
    }
    let name = text(file, name_node).to_string();
    let params_node = node
        .child_by_field_name("parameters")
        .ok_or_else(|| ProjectError::Scan("method declaration has no parameters".into()))?;
    let mut parameters = Vec::new();
    let mut param_names = Vec::new();
    for param in named_children(params_node) {
        if param.kind() != "parameter" {
            continue;
        }
        let ptokens = leaf_kinds(param);
        if ptokens.iter().any(|t| t == "ByRef" || t == "ParamArray") {
            return refuse(
                file,
                param,
                "ByRef and ParamArray parameters are unsupported in this subset",
            );
        }
        if ptokens.iter().any(|t| t == "Optional") {
            return refuse(
                file,
                param,
                "optional parameters (with defaults) are unsupported in this subset",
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
        let param_name_node = parts[0];
        if param_name_node.kind() != "identifier" {
            return refuse(file, param_name_node, "unsupported parameter name");
        }
        parameters.push(lower_type(file, parts[1])?);
        param_names.push((
            text(file, param_name_node).to_string(),
            span_of(file, param_name_node),
        ));
    }
    let result = lower_type(file, result_node)?;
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

fn module_body<'t>(
    file: &VbFile,
    root: tree_sitter::Node<'t>,
) -> Result<tree_sitter::Node<'t>, ProjectError> {
    let mut module: Option<tree_sitter::Node<'t>> = None;
    for item in named_children(root) {
        match item.kind() {
            "comment" => {}
            "module_block" => {
                if module.is_some() {
                    return refuse(
                        file,
                        item,
                        "only one top-level Module per file is supported in this subset",
                    );
                }
                module = Some(item);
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
    module.ok_or_else(|| ProjectError::Scan("no top-level Module was found".to_string()))
}

fn collect_file(file: &VbFile, project: &mut Project) -> Result<(), ProjectError> {
    let module = module_id(&file.path);
    let body = module_body(file, file.tree.root_node())?;
    let name_node = body.child_by_field_name("name");
    for item in named_children(body) {
        if Some(item).is_some_and(|n| Some(n) == name_node) {
            continue;
        }
        match item.kind() {
            "comment" => {}
            "method_declaration" => signature_of(file, item, project)?,
            "field_declaration" => {
                let modifiers = modifier_texts(file, item);
                if !modifiers.iter().any(|m| m == "Const") {
                    return refuse(
                        file,
                        item,
                        "only Module-level `Const` fields are supported in this subset",
                    );
                }
                let declarator = item.child_by_field_name("declarator").ok_or_else(|| {
                    ProjectError::Scan("field declaration has no declarator".into())
                })?;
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
                let ty = match declarator.child_by_field_name("type") {
                    Some(type_node) => {
                        let ty = lower_type(file, type_node)?;
                        if !same_kind(&ty, &value_ty) {
                            return refuse(
                                file,
                                value_node,
                                "const initializer type does not match its declared type",
                            );
                        }
                        ty
                    }
                    None => value_ty,
                };
                let name = text(file, name_node).to_string();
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
                        span: span_of(file, item),
                    },
                );
            }
            kind => return refuse(file, item, format!("unsupported module member `{kind}`")),
        }
    }
    Ok(())
}

fn collect_project(files: &[VbFile]) -> Result<Project, ProjectError> {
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
    file: &'a VbFile,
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

    fn resolve_local(&self, name: &str) -> Option<Binding> {
        for scope in self.scopes.iter().rev() {
            if let Some(value) = scope.get(name) {
                return Some(value.clone());
            }
        }
        None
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
            "True" | "true" => Ok((
                self.expr(
                    node,
                    ExpressionKind::Literal {
                        value: LiteralValue::Boolean(true),
                    },
                ),
                primitive(self.file, node, PrimitiveType::Boolean),
            )),
            "False" | "false" => Ok((
                self.expr(
                    node,
                    ExpressionKind::Literal {
                        value: LiteralValue::Boolean(false),
                    },
                ),
                primitive(self.file, node, PrimitiveType::Boolean),
            )),
            "Nothing" => refuse(
                self.file,
                node,
                "Nothing literals are unsupported in this subset",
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
        // VB keyword operators are case-insensitive in source but the
        // grammar preserves spelling; normalize for dispatch.
        let op_lower = operator.to_ascii_lowercase();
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
            "&" if is_string(lt) && is_string(rt) => make(BinaryOperator::Add, lt.clone()),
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
                        "integer division is unsupported (VB `/` yields Double, which the targets do not reproduce on integers)",
                    )
                } else {
                    refuse(self.file, node, "operator / needs two Double operands")
                }
            }
            "\\" => refuse(
                self.file,
                node,
                "integer division (`\\`) is unsupported (backends disagree on rounding)",
            ),
            _ if op_lower == "mod" => {
                if is_integer(lt) && is_integer(rt) {
                    make(BinaryOperator::Remainder, lt.clone())
                } else {
                    refuse(self.file, node, "operator Mod needs two Integer operands")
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
            "=" | "<>" => {
                if is_string(lt) || !same_kind(lt, rt) {
                    return refuse(
                        self.file,
                        node,
                        "equality needs matching non-string operand types",
                    );
                }
                let op = if operator == "=" {
                    BinaryOperator::Equal
                } else {
                    BinaryOperator::NotEqual
                };
                make(op, primitive(self.file, node, PrimitiveType::Boolean))
            }
            _ if op_lower == "andalso" || op_lower == "orelse" => {
                if !is_boolean(lt) || !is_boolean(rt) {
                    return refuse(
                        self.file,
                        node,
                        format!("operator {operator} needs Boolean operands"),
                    );
                }
                let op = if op_lower == "andalso" {
                    BinaryOperator::And
                } else {
                    BinaryOperator::Or
                };
                make(op, primitive(self.file, node, PrimitiveType::Boolean))
            }
            _ if matches!(op_lower.as_str(), "and" | "or" | "xor") => refuse(
                self.file,
                node,
                format!(
                    "operator {operator} is not modeled (VB `{operator}` evaluates both sides; use AndAlso/OrElse)"
                ),
            ),
            _ => refuse(
                self.file,
                node,
                format!("unsupported operator `{operator}`"),
            ),
        }
    }

    fn expression(
        &self,
        node: tree_sitter::Node<'_>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        match node.kind() {
            "identifier" => self.typed_identifier(node),
            "integer_literal" | "floating_literal" | "string_literal" | "True" | "False"
            | "true" | "false" => {
                let (value, ty) = literal_of(self.file, node)?;
                Ok((self.expr(node, ExpressionKind::Literal { value }), ty))
            }
            "Nothing" => refuse(
                self.file,
                node,
                "Nothing literals are unsupported in this subset",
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
                let operand_node = node
                    .child_by_field_name("operand")
                    .ok_or_else(|| ProjectError::Scan("unary expression has no operand".into()))?;
                let operator = (0..node.child_count())
                    .filter_map(|index| node.child(index))
                    .find(|child| child.child_count() == 0 && !child.eq(&operand_node))
                    .ok_or_else(|| ProjectError::Scan("unary expression has no operator".into()))?;
                let operator_text = text(self.file, operator).to_string();
                let (operand, ty) = self.expression(operand_node)?;
                match operator_text.as_str() {
                    "Not" | "not" => {
                        if !is_boolean(&ty) {
                            return refuse(self.file, node, "operator Not needs a Boolean operand");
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
                        operator,
                        format!("unsupported unary operator `{operator_text}`"),
                    ),
                }
            }
            "invocation_expression" => {
                let function_node = node.child_by_field_name("function").ok_or_else(|| {
                    ProjectError::Scan("invocation expression has no callee".into())
                })?;
                if function_node.kind() != "identifier" {
                    return refuse(
                        self.file,
                        function_node,
                        "only direct calls to defined functions are supported",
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
                let arguments_node = node.child_by_field_name("arguments").ok_or_else(|| {
                    ProjectError::Scan("invocation expression has no arguments".into())
                })?;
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
                    let (expr, ty) = self.expression(*arg_node)?;
                    if !same_kind(&ty, expected) {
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
            "ternary_expression" => {
                let condition_node = node.child_by_field_name("condition").ok_or_else(|| {
                    ProjectError::Scan("conditional expression has no condition".into())
                })?;
                let (condition, condition_ty) = self.expression(condition_node)?;
                if !is_boolean(&condition_ty) {
                    return refuse(
                        self.file,
                        condition_node,
                        "conditional expression needs a Boolean condition",
                    );
                }
                let then_node = node.child_by_field_name("consequence").ok_or_else(|| {
                    ProjectError::Scan("conditional expression has no consequence".into())
                })?;
                let else_node = node.child_by_field_name("alternative").ok_or_else(|| {
                    ProjectError::Scan("conditional expression has no alternative".into())
                })?;
                let (then_value, then_ty) = self.expression(then_node)?;
                let (else_value, else_ty) = self.expression(else_node)?;
                if !same_kind(&then_ty, &else_ty) {
                    return refuse(
                        self.file,
                        node,
                        "conditional branches must have the same type",
                    );
                }
                Ok((
                    self.expr(
                        node,
                        ExpressionKind::Conditional {
                            condition: Box::new(condition),
                            then_value: Box::new(then_value),
                            else_value: Box::new(else_value),
                        },
                    ),
                    then_ty,
                ))
            }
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
            _ => self.statement(node),
        }
    }

    fn else_statement(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        match node.kind() {
            "elseif_clause" => {
                let condition_node = node
                    .child_by_field_name("condition")
                    .ok_or_else(|| ProjectError::Scan("ElseIf clause has no condition".into()))?;
                let condition = self.boolean_condition(condition_node, "ElseIf")?;
                let body_node = node
                    .child_by_field_name("body")
                    .ok_or_else(|| ProjectError::Scan("ElseIf clause has no body".into()))?;
                let then_branch = self.branch_statement(body_node)?;
                let alternatives: Vec<_> = named_children(node)
                    .into_iter()
                    .filter(|child| !child.eq(&condition_node) && !child.eq(&body_node))
                    .collect();
                let else_branch = match alternatives.first() {
                    Some(alt) => Some(Box::new(self.else_statement(*alt)?)),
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
            _ => {
                let body_node = node.child_by_field_name("body").or_else(|| {
                    named_children(node)
                        .into_iter()
                        .find(|child| child.kind() == "block")
                });
                match body_node {
                    Some(body_node) => self.branch_statement(body_node),
                    None => refuse(
                        self.file,
                        node,
                        format!("unsupported else construct `{}`", node.kind()),
                    ),
                }
            }
        }
    }

    fn statement(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        let id = self.fresh(node.kind());
        match node.kind() {
            "block" => self.block(node),
            "local_declaration" => self.local_declaration(node),
            "assignment_statement" => self.assignment_statement(node),
            "expression_statement" => {
                let inner = named_children(node)
                    .into_iter()
                    .next()
                    .ok_or_else(|| ProjectError::Scan("expression statement is empty".into()))?;
                let (expression, _) = self.expression(inner)?;
                Ok(Statement {
                    id,
                    span: span_of(self.file, node),
                    kind: StatementKind::Expression { expression },
                })
            }
            "if_statement" => {
                let condition_node = node
                    .child_by_field_name("condition")
                    .ok_or_else(|| ProjectError::Scan("if statement has no condition".into()))?;
                let condition = self.boolean_condition(condition_node, "If")?;
                let body_node = node
                    .child_by_field_name("body")
                    .ok_or_else(|| ProjectError::Scan("if statement has no body".into()))?;
                let then_branch = self.branch_statement(body_node)?;
                let alternatives: Vec<_> = named_children(node)
                    .into_iter()
                    .filter(|child| !child.eq(&condition_node) && !child.eq(&body_node))
                    .collect();
                let else_branch = match alternatives.first() {
                    Some(alt) => Some(Box::new(self.else_statement(*alt)?)),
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
                let condition = self.boolean_condition(condition_node, "While")?;
                let body_node = node
                    .child_by_field_name("body")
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
            "return_statement" => {
                let inner = named_children(node).into_iter().next();
                let value = match inner {
                    None => return refuse(self.file, node, "Function must return a value"),
                    Some(child) => {
                        let (expr, ty) = self.expression(child)?;
                        if !same_kind(&ty, &self.result) {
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
            kind if kind.starts_with("exit_")
                || kind == "continue_statement"
                || kind == "break_statement" =>
            {
                let lowered = text(self.file, node).to_ascii_lowercase();
                if lowered.starts_with("exit for") || lowered.starts_with("exit while") {
                    Ok(Statement {
                        id,
                        span: span_of(self.file, node),
                        kind: StatementKind::Break,
                    })
                } else if lowered.starts_with("continue for")
                    || lowered.starts_with("continue while")
                {
                    Ok(Statement {
                        id,
                        span: span_of(self.file, node),
                        kind: StatementKind::Continue,
                    })
                } else {
                    refuse(
                        self.file,
                        node,
                        format!("unsupported exit construct `{}`", text(self.file, node)),
                    )
                }
            }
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
        let declarator = node
            .child_by_field_name("declarator")
            .ok_or_else(|| ProjectError::Scan("local declaration has no declarator".into()))?;
        let modifiers = modifier_texts(self.file, node);
        if modifiers.iter().any(|m| m == "Static") {
            return refuse(
                self.file,
                node,
                "Static locals are unsupported in this subset",
            );
        }
        let mutable = !modifiers.iter().any(|m| m == "Const");
        let name_node = declarator
            .child_by_field_name("name")
            .ok_or_else(|| ProjectError::Scan("declarator has no name".into()))?;
        if name_node.kind() != "identifier" {
            return refuse(self.file, name_node, "unsupported local name");
        }
        let value_node = declarator.child_by_field_name("value").ok_or_else(|| {
            ProjectError::Scan("locals need an initializer in this subset".into())
        })?;
        let (initializer, initializer_ty) = self.expression(value_node)?;
        let ty = match declarator.child_by_field_name("type") {
            Some(type_node) => {
                let ty = lower_type(self.file, type_node)?;
                if !same_kind(&ty, &initializer_ty) {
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
        if left_node.kind() != "identifier" {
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
            if !same_kind(&ty, &binding.ty) {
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
                _ if operator.eq_ignore_ascii_case("Mod=") => "Mod",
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
        // `For i = a To b` (inclusive) desugars to
        // `{ i = a; while (i <= b) { body; i = i + 1 } }`, declaring `i`
        // if it is not already a local. `Continue For` would skip the
        // increment in the targets and is refused.
        self.scopes.push(BTreeMap::new());
        let result = (|| {
            let variable_node = node
                .child_by_field_name("variable")
                .ok_or_else(|| ProjectError::Scan("for statement has no loop variable".into()))?;
            // `For i As Integer = ...` parses the variable differently; only
            // a plain identifier loop variable is modeled.
            let name_node = if variable_node.kind() == "identifier" {
                variable_node
            } else {
                return refuse(
                    self.file,
                    variable_node,
                    "only a plain identifier loop variable is supported in this subset",
                );
            };
            let start_node = node
                .child_by_field_name("start")
                .ok_or_else(|| ProjectError::Scan("for statement has no start".into()))?;
            let end_node = node
                .child_by_field_name("end")
                .ok_or_else(|| ProjectError::Scan("for statement has no end".into()))?;
            let body_node = node
                .child_by_field_name("body")
                .ok_or_else(|| ProjectError::Scan("for statement has no body".into()))?;
            let (start, start_ty) = self.expression(start_node)?;
            let (end, end_ty) = self.expression(end_node)?;
            if !is_integer(&start_ty) || !is_integer(&end_ty) {
                return refuse(
                    self.file,
                    node,
                    format!(
                        "loop bounds must be Integer (got {} and {})",
                        type_name(&start_ty),
                        type_name(&end_ty)
                    ),
                );
            }
            let name = text(self.file, name_node).to_string();
            let existing = self.resolve_local(&name);
            let (binding, declaration) = match existing {
                Some(binding) => {
                    if !is_integer(&binding.ty) {
                        return refuse(
                            self.file,
                            variable_node,
                            "the loop variable must be Integer in this subset",
                        );
                    }
                    (binding, None)
                }
                None => {
                    let loop_ty = primitive(self.file, name_node, PrimitiveType::Integer);
                    let (binding_id, emitted) = self.declare(&name, &loop_ty, true);
                    let binding = Binding {
                        id: binding_id.clone(),
                        ty: loop_ty.clone(),
                        mutable: true,
                    };
                    let declaration = Statement {
                        id: self.fresh("for_declaration"),
                        span: span_of(self.file, name_node),
                        kind: StatementKind::Let {
                            binding: LocalBinding {
                                id: binding_id,
                                name: emitted,
                                span: span_of(self.file, name_node),
                                ty: Some(loop_ty),
                                mutable: true,
                            },
                            initializer: Some(start.clone()),
                        },
                    };
                    (binding, Some(declaration))
                }
            };
            let condition = self.expr(
                node,
                ExpressionKind::Binary {
                    operator: BinaryOperator::LessThanOrEqual,
                    left: Box::new(self.identifier_expr(name_node, &binding)),
                    right: Box::new(end),
                },
            );
            let mut body = self.branch_statement(body_node)?;
            if universal_core::statement_contains_loop_continue(&body) {
                return refuse(
                    self.file,
                    body_node,
                    "`Continue For` would skip the loop increment in the targets; restructure the loop",
                );
            }
            let one = self.expr(
                node,
                ExpressionKind::Literal {
                    value: LiteralValue::Integer("1".to_string()),
                },
            );
            let increment = Statement {
                id: self.fresh("for_increment"),
                span: span_of(self.file, node),
                kind: StatementKind::Assignment {
                    target: self.identifier_expr(name_node, &binding),
                    value: self.expr(
                        node,
                        ExpressionKind::Binary {
                            operator: BinaryOperator::Add,
                            left: Box::new(self.identifier_expr(name_node, &binding)),
                            right: Box::new(one),
                        },
                    ),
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
            let mut statements = Vec::new();
            if let Some(declaration) = declaration {
                statements.push(declaration);
            } else {
                statements.push(Statement {
                    id: self.fresh("for_assignment"),
                    span: span_of(self.file, node),
                    kind: StatementKind::Assignment {
                        target: self.identifier_expr(name_node, &binding),
                        value: start,
                    },
                });
            }
            statements.push(while_statement);
            Ok(Statement {
                id: self.fresh("for_statement"),
                span: span_of(self.file, node),
                kind: StatementKind::Block { statements },
            })
        })();
        self.scopes.pop();
        result
    }
}

fn lower_function(
    file: &VbFile,
    node: tree_sitter::Node<'_>,
    project: &Project,
    reserved: &BTreeSet<String>,
) -> Result<(String, FunctionDeclaration), ProjectError> {
    let name_node = node
        .child_by_field_name("name")
        .ok_or_else(|| ProjectError::Scan("method declaration has no name".into()))?;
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
                mutable: true,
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
        .ok_or_else(|| ProjectError::Scan("method declaration has no body".into()))?;
    let body = lowering.block(body_node)?;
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
    file: &VbFile,
    project: &Project,
    reserved: &BTreeSet<String>,
) -> Result<SemanticModule, ProjectError> {
    let module = module_id(&file.path);
    let mut declarations = Vec::new();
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
    let body = module_body(file, file.tree.root_node())?;
    let name_node = body.child_by_field_name("name");
    for item in named_children(body) {
        if Some(item).is_some_and(|n| Some(n) == name_node) {
            continue;
        }
        if item.kind() != "method_declaration" {
            continue;
        }
        let name_node = item
            .child_by_field_name("name")
            .ok_or_else(|| ProjectError::Scan("method declaration has no name".into()))?;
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

fn parse_sources(sources: &[(String, Vec<u8>)]) -> Result<Vec<VbFile>, ProjectError> {
    if sources.len() > MAX_FILES {
        return Err(ProjectError::Scan(format!(
            "VB.NET input exceeds the {MAX_FILES} file limit"
        )));
    }
    let mut files = Vec::new();
    for (path, source) in sources {
        if !path.ends_with(".vb") {
            continue;
        }
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_vbnet::LANGUAGE.into())
            .map_err(|error| ProjectError::Scan(error.to_string()))?;
        let tree = crate::parse_with_cached_tree(&mut parser, "vbnet", path, source)
            .ok_or_else(|| ProjectError::Scan("Tree-sitter produced no syntax tree".to_string()))?;
        if crate::syntax_depth_exceeded(tree.root_node()) {
            return Err(ProjectError::Unsupported(format!(
                "VB.NET nesting deeper than {} levels is unsupported: {path}",
                crate::MAX_SYNTAX_DEPTH
            )));
        }
        if tree.root_node().has_error() {
            return Err(ProjectError::Scan(format!(
                "VB.NET syntax errors block semantic extraction: {path}"
            )));
        }
        files.push(VbFile {
            path: path.clone(),
            source: source.clone(),
            tree,
        });
    }
    Ok(files)
}

pub fn extract_vbnet_semantic_ir(
    sources: &[(String, Vec<u8>)],
) -> Result<SemanticIr, ProjectError> {
    let files = parse_sources(sources)?;
    if files.is_empty() {
        return Err(ProjectError::Scan(
            "no VB.NET source files were provided".to_string(),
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
            source_language: "vbnet".to_string(),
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
            "VB.NET frontend produced invalid semantic IR: {messages}"
        )));
    }
    Ok(ir)
}

pub fn read_vbnet_sources(path: &std::path::Path) -> Result<Vec<(String, Vec<u8>)>, ProjectError> {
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
                "VB.NET scan exceeds the {MAX_FILES} directory-entry limit"
            )));
        }
        let entry = entry.map_err(|error| ProjectError::Scan(error.to_string()))?;
        if entry.file_type().is_symlink() || !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if !name.ends_with(".vb") {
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
