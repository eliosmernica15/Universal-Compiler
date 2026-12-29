//! Bounded Scala-to-semantic-IR frontend.
//!
//! Scala is parsed with the MIT-licensed `tree-sitter-scala` grammar; no
//! Scala/JVM runtime is invoked. The accepted subset is the part whose
//! meaning survives the Python, Rust and Go backends unchanged:
//!
//! * a single top-level `object` per file holding functions and
//!   `val` constants with literal initializers,
//! * typed functions with an explicit return type, `Unit`, `Int`/`Long`,
//!   `Double`, `Boolean`, `String` (inferred `val`/`var` locals included),
//! * `val` immutable / `var` mutable locals with initializers, `=` and
//!   `+=`, `-=`, `*=`, `/=`, `%=` assignments, `if`/`else` (statement and
//!   expression forms), `while`, range loops `for (i <- a to b)` /
//!   `for (i <- a until b)`, `return`, and block tail expressions,
//! * arithmetic, comparison, equality, `&&`, `||` and `!` over matching
//!   operand types, string concatenation with `+`, calls to defined
//!   functions by bare name, and object `val` reads.
//!
//! Everything else (packages, imports, classes/traits, multiple objects,
//! generics, lambdas, collections, `Float`/`Char`/`Any`, pattern
//! matching, `null`, string interpolation, for-comprehensions with
//! guards/filters, default and vararg parameters, integer division,
//! string comparison, mixed int/float operands and calls to undefined
//! functions) is refused with file, line, column and a reason. Scala
//! `Int` wraps on overflow while the backends fail loudly; programs
//! that stay in range behave identically.

use std::collections::{BTreeMap, BTreeSet};
use universal_core::{
    BinaryOperator, Declaration, DeclarationKind, Expression, ExpressionKind, FunctionDeclaration,
    LiteralValue, LocalBinding, Parameter, PrimitiveType, SemanticIr, SemanticIrMetadata,
    SemanticModule, SourceSpan, Statement, StatementKind, TypeRef, TypeRefKind, UnaryOperator,
    VariableDeclaration, SEMANTIC_IR_SCHEMA_VERSION, SEMANTIC_IR_VERSION,
};

use crate::ProjectError;

const MAX_FILES: usize = 500_000;

struct ScFile {
    path: String,
    source: Vec<u8>,
    tree: tree_sitter::Tree,
}

fn span_of(file: &ScFile, node: tree_sitter::Node<'_>) -> SourceSpan {
    SourceSpan {
        source_id: file.path.clone(),
        start_byte: node.start_byte() as u64,
        end_byte: node.end_byte() as u64,
    }
}

fn refuse<T>(
    file: &ScFile,
    node: tree_sitter::Node<'_>,
    message: impl AsRef<str>,
) -> Result<T, ProjectError> {
    let position = node.start_position();
    Err(ProjectError::Unsupported(format!(
        "unsupported Scala construct in {}:{}:{}: {}",
        file.path,
        position.row + 1,
        position.column + 1,
        message.as_ref()
    )))
}

fn text<'a>(file: &'a ScFile, node: tree_sitter::Node<'_>) -> &'a str {
    node.utf8_text(&file.source).unwrap_or("").trim()
}

fn raw_text<'a>(file: &'a ScFile, node: tree_sitter::Node<'_>) -> &'a str {
    node.utf8_text(&file.source).unwrap_or("")
}

fn module_id(path: &str) -> String {
    format!("module::{path}")
}

fn declaration_id(module: &str, kind: &str, name: &str) -> String {
    format!("{module}::{kind}::{name}")
}

fn primitive(file: &ScFile, node: tree_sitter::Node<'_>, kind: PrimitiveType) -> TypeRef {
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

fn lower_type_name(
    file: &ScFile,
    node: tree_sitter::Node<'_>,
    raw: &str,
) -> Result<TypeRef, ProjectError> {
    let kind = match raw {
        "Unit" => PrimitiveType::Unit,
        "Int" | "Long" | "Short" | "Byte" => PrimitiveType::Integer,
        "Double" => PrimitiveType::Float,
        "Boolean" => PrimitiveType::Boolean,
        "String" => PrimitiveType::String,
        other => return refuse(file, node, format!("unsupported type `{other}`")),
    };
    Ok(primitive(file, node, kind))
}

fn lower_type(file: &ScFile, node: tree_sitter::Node<'_>) -> Result<TypeRef, ProjectError> {
    match node.kind() {
        "type_identifier" => lower_type_name(file, node, text(file, node)),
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
    file: &ScFile,
    node: tree_sitter::Node<'_>,
) -> Result<(LiteralValue, TypeRef), ProjectError> {
    match node.kind() {
        "integer_literal" => {
            let raw_full = text(file, node);
            let raw = raw_full.trim_end_matches(['l', 'L']).replace('_', "");
            match raw.parse::<i128>() {
                Ok(value) => Ok((
                    LiteralValue::Integer(value.to_string()),
                    primitive(file, node, PrimitiveType::Integer),
                )),
                Err(_) => refuse(file, node, format!("invalid integer literal `{raw_full}`")),
            }
        }
        "floating_point_literal" => {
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
        "string" => {
            let raw = raw_text(file, node);
            if raw.starts_with("\"\"\"") {
                return refuse(
                    file,
                    node,
                    "triple-quoted strings are unsupported in this subset",
                );
            }
            let inner = raw
                .strip_prefix('"')
                .and_then(|rest| rest.strip_suffix('"'))
                .ok_or_else(|| ProjectError::Scan("string literal is malformed".into()))?;
            let mut value = String::new();
            let mut chars = inner.chars().peekable();
            while let Some(ch) = chars.next() {
                if ch != '\\' {
                    if ch == '"' {
                        return refuse(file, node, "string literal is malformed");
                    }
                    value.push(ch);
                    continue;
                }
                match chars.next() {
                    Some('n') => value.push('\n'),
                    Some('r') => value.push('\r'),
                    Some('t') => value.push('\t'),
                    Some('b') => value.push('\u{0008}'),
                    Some('f') => value.push('\u{000c}'),
                    Some('\\') => value.push('\\'),
                    Some('"') => value.push('"'),
                    Some('\'') => value.push('\''),
                    Some('u') => {
                        let hex: String = chars.by_ref().take(4).collect();
                        let code = u32::from_str_radix(&hex, 16).map_err(|_| {
                            ProjectError::Unsupported(format!(
                                "unsupported Scala construct in {}:{}:{}: invalid unicode escape",
                                file.path,
                                node.start_position().row + 1,
                                node.start_position().column + 1
                            ))
                        })?;
                        let decoded = char::from_u32(code).ok_or_else(|| {
                            ProjectError::Unsupported(format!(
                                "unsupported Scala construct in {}:{}:{}: invalid unicode escape",
                                file.path,
                                node.start_position().row + 1,
                                node.start_position().column + 1
                            ))
                        })?;
                        value.push(decoded);
                    }
                    Some(other) => {
                        return refuse(file, node, format!("unsupported string escape `\\{other}`"))
                    }
                    None => return refuse(file, node, "string literal is malformed"),
                }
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
    file: &ScFile,
    node: tree_sitter::Node<'_>,
    project: &mut Project,
) -> Result<(), ProjectError> {
    let module = module_id(&file.path);
    for child in named_children(node) {
        if child.kind().contains("type_parameter") {
            return refuse(
                file,
                child,
                "generic functions are unsupported in this subset",
            );
        }
    }
    let param_lists: Vec<_> = named_children(node)
        .into_iter()
        .filter(|child| child.kind() == "parameters")
        .collect();
    if param_lists.len() > 1 {
        return refuse(
            file,
            node,
            "curried parameter lists are unsupported in this subset",
        );
    }
    let name_node = node
        .child_by_field_name("name")
        .ok_or_else(|| ProjectError::Scan("function definition has no name".into()))?;
    if name_node.kind() != "identifier" {
        return refuse(file, name_node, "unsupported function name");
    }
    let name = text(file, name_node).to_string();
    let mut parameters = Vec::new();
    let mut param_names = Vec::new();
    if let Some(params_node) = param_lists.first() {
        for param in named_children(*params_node) {
            if param.kind() != "parameter" {
                continue;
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
            // parts[1] is the type node.
            parameters.push(lower_type(file, parts[1])?);
            param_names.push((
                text(file, param_name_node).to_string(),
                span_of(file, param_name_node),
            ));
        }
    }
    let result_node = node.child_by_field_name("return_type").ok_or_else(|| {
        ProjectError::Scan("function definition has no explicit return type".to_string())
    })?;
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

fn definition_pattern<'t>(
    file: &ScFile,
    node: tree_sitter::Node<'t>,
) -> Result<(String, tree_sitter::Node<'t>), ProjectError> {
    let name_node = node
        .child_by_field_name("pattern")
        .ok_or_else(|| ProjectError::Scan("definition has no pattern".into()))?;
    if name_node.kind() != "identifier" {
        return refuse(
            file,
            name_node,
            "only plain identifier definitions are supported in this subset",
        );
    }
    Ok((text(file, name_node).to_string(), name_node))
}

fn object_body<'t>(
    file: &ScFile,
    root: tree_sitter::Node<'t>,
) -> Result<tree_sitter::Node<'t>, ProjectError> {
    let mut object: Option<tree_sitter::Node<'t>> = None;
    for item in named_children(root) {
        match item.kind() {
            "comment" => {}
            "object_definition" => {
                if object.is_some() {
                    return refuse(
                        file,
                        item,
                        "only one top-level object per file is supported in this subset",
                    );
                }
                object = Some(item);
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
    let object = object.ok_or_else(|| {
        ProjectError::Scan("no top-level object definition was found".to_string())
    })?;
    object
        .child_by_field_name("body")
        .ok_or_else(|| ProjectError::Scan("object definition has no body".into()))
}

fn collect_file(file: &ScFile, project: &mut Project) -> Result<(), ProjectError> {
    let module = module_id(&file.path);
    let body = object_body(file, file.tree.root_node())?;
    for item in named_children(body) {
        match item.kind() {
            "comment" => {}
            "function_definition" => signature_of(file, item, project)?,
            "val_definition" => {
                let (name, name_node) = definition_pattern(file, item)?;
                let value_node = item
                    .child_by_field_name("value")
                    .ok_or_else(|| ProjectError::Scan("const definition has no value".into()))?;
                let (value, value_ty) = literal_of(file, value_node)?;
                let ty = match item.child_by_field_name("type") {
                    Some(type_node) => {
                        let ty = lower_type(file, type_node)?;
                        if !same_kind(&value_ty, &ty) {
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
            "var_definition" => {
                return refuse(
                    file,
                    item,
                    "only object-level `val` constants are supported in this subset",
                )
            }
            kind => return refuse(file, item, format!("unsupported object member `{kind}`")),
        }
    }
    Ok(())
}

fn collect_project(files: &[ScFile]) -> Result<Project, ProjectError> {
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
    file: &'a ScFile,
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

    fn infix_operator(&self, node: tree_sitter::Node<'_>) -> Result<String, ProjectError> {
        let operator_node = node
            .child_by_field_name("operator")
            .ok_or_else(|| ProjectError::Scan("infix expression has no operator".into()))?;
        Ok(text(self.file, operator_node).to_string())
    }

    fn is_compound_assignment(node: tree_sitter::Node<'_>, file: &ScFile) -> bool {
        if node.kind() != "infix_expression" {
            return false;
        }
        match node.child_by_field_name("operator") {
            Some(operator) => matches!(text(file, operator), "+=" | "-=" | "*=" | "/=" | "%="),
            None => false,
        }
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

    fn expression(
        &self,
        node: tree_sitter::Node<'_>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        match node.kind() {
            "identifier" => self.typed_identifier(node),
            "integer_literal" | "floating_point_literal" | "string" | "true" | "false" => {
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
            "infix_expression" => {
                let operator = self.infix_operator(node)?;
                if matches!(operator.as_str(), "+=" | "-=" | "*=" | "/=" | "%=") {
                    return refuse(
                        self.file,
                        node,
                        "assignments are supported as statements, not nested expressions",
                    );
                }
                let left_node = node
                    .child_by_field_name("left")
                    .ok_or_else(|| ProjectError::Scan("infix expression has no left".into()))?;
                let right_node = node
                    .child_by_field_name("right")
                    .ok_or_else(|| ProjectError::Scan("infix expression has no right".into()))?;
                let (left, lt) = self.expression(left_node)?;
                let (right, rt) = self.expression(right_node)?;
                self.binary_result(node, &operator, left, &lt, right, &rt)
            }
            "prefix_expression" => {
                // No fields in this grammar: first leaf is the operator,
                // last named child is the operand.
                let operator = (0..node.child_count())
                    .filter_map(|index| node.child(index))
                    .find(|child| child.child_count() == 0)
                    .ok_or_else(|| {
                        ProjectError::Scan("prefix expression has no operator".into())
                    })?;
                let operator_text = text(self.file, operator).to_string();
                let operand_node = named_children(node)
                    .into_iter()
                    .last()
                    .ok_or_else(|| ProjectError::Scan("prefix expression has no operand".into()))?;
                let (operand, ty) = self.expression(operand_node)?;
                match operator_text.as_str() {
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
                        operator,
                        format!("unsupported prefix operator `{operator_text}`"),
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
                    if arg_node.kind() == "assignment_expression" {
                        return refuse(
                            self.file,
                            *arg_node,
                            "named arguments are unsupported in this subset",
                        );
                    }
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
            "if_expression" => {
                let condition_node = node
                    .child_by_field_name("condition")
                    .ok_or_else(|| ProjectError::Scan("if expression has no condition".into()))?;
                let condition = self.boolean_condition(condition_node, "if")?;
                let then_node = node
                    .child_by_field_name("consequence")
                    .ok_or_else(|| ProjectError::Scan("if expression has no consequence".into()))?;
                let else_node = node
                    .child_by_field_name("alternative")
                    .ok_or_else(|| ProjectError::Scan("if expression has no alternative".into()))?;
                if then_node.kind() == "block" || else_node.kind() == "block" {
                    return refuse(
                        self.file,
                        node,
                        "block branches in an if expression are unsupported; use if statements",
                    );
                }
                let (then_value, then_ty) = self.expression(then_node)?;
                let (else_value, else_ty) = self.expression(else_node)?;
                if !same_kind(&then_ty, &else_ty) {
                    return refuse(
                        self.file,
                        node,
                        "if expression branches must have the same type",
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
                format!("{what} condition must be Boolean (compare explicitly)"),
            );
        }
        Ok(expr)
    }

    fn branch_statement(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        match node.kind() {
            "block" => self.block(node, false),
            _ => self.statement(node),
        }
    }

    fn statement(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        let id = self.fresh(node.kind());
        match node.kind() {
            "block" => self.block(node, false),
            "val_definition" | "var_definition" => self.local_definition(node),
            "assignment_expression" => self.assignment_statement(node),
            "infix_expression" if Self::is_compound_assignment(node, self.file) => {
                self.compound_assignment_statement(node)
            }
            "if_expression" => {
                let condition_node = node
                    .child_by_field_name("condition")
                    .ok_or_else(|| ProjectError::Scan("if statement has no condition".into()))?;
                let condition = self.boolean_condition(condition_node, "if")?;
                let then_node = node
                    .child_by_field_name("consequence")
                    .ok_or_else(|| ProjectError::Scan("if statement has no consequence".into()))?;
                let then_branch = self.branch_statement(then_node)?;
                let else_branch = match node.child_by_field_name("alternative") {
                    Some(alt) => Some(Box::new(self.branch_statement(alt)?)),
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
            "while_expression" => {
                let condition_node = node
                    .child_by_field_name("condition")
                    .ok_or_else(|| ProjectError::Scan("while statement has no condition".into()))?;
                let condition = self.boolean_condition(condition_node, "while")?;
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
            "for_expression" => self.for_statement(node),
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

    fn block(
        &mut self,
        node: tree_sitter::Node<'_>,
        tail_return: bool,
    ) -> Result<Statement, ProjectError> {
        self.scopes.push(BTreeMap::new());
        let children: Vec<_> = named_children(node)
            .into_iter()
            .filter(|child| !is_comment(*child))
            .collect();
        let mut statements = Vec::new();
        for (index, child) in children.iter().enumerate() {
            let is_last = index + 1 == children.len();
            let lowered = if is_last && tail_return && is_tail_expression(self.file, *child) {
                self.tail_statement(*child)
            } else {
                self.statement(*child)
            };
            match lowered {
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

    fn tail_statement(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        let (expr, ty) = self.expression(node)?;
        if is_unit(&self.result) {
            return Ok(Statement {
                id: self.fresh(node.kind()),
                span: span_of(self.file, node),
                kind: StatementKind::Expression { expression: expr },
            });
        }
        if !same_kind(&ty, &self.result) {
            return refuse(
                self.file,
                node,
                format!(
                    "return type mismatch (expected {}, got {})",
                    type_name(&self.result),
                    type_name(&ty)
                ),
            );
        }
        Ok(Statement {
            id: self.fresh(node.kind()),
            span: span_of(self.file, node),
            kind: StatementKind::Return { value: Some(expr) },
        })
    }

    fn local_definition(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        let mutable = node.kind() == "var_definition";
        let (name, name_node) = definition_pattern(self.file, node)?;
        let value_node = node.child_by_field_name("value").ok_or_else(|| {
            ProjectError::Scan("locals need an initializer in this subset".into())
        })?;
        let (initializer, initializer_ty) = self.expression(value_node)?;
        let ty = match node.child_by_field_name("type") {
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
        let right_node = node
            .child_by_field_name("right")
            .ok_or_else(|| ProjectError::Scan("assignment has no value".into()))?;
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
        Ok(Statement {
            id: self.fresh(node.kind()),
            span: span_of(self.file, node),
            kind: StatementKind::Assignment {
                target: self.identifier_expr(left_node, &binding),
                value: expr,
            },
        })
    }

    fn compound_assignment_statement(
        &self,
        node: tree_sitter::Node<'_>,
    ) -> Result<Statement, ProjectError> {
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
        let operator = self.infix_operator(node)?;
        let binary_op = match operator.as_str() {
            "+=" => "+",
            "-=" => "-",
            "*=" => "*",
            "/=" => "/",
            "%=" => "%",
            _ => {
                return refuse(
                    self.file,
                    node,
                    format!("unsupported assignment operator `{operator}`"),
                )
            }
        };
        let right_node = node
            .child_by_field_name("right")
            .ok_or_else(|| ProjectError::Scan("assignment has no value".into()))?;
        let current = self.identifier_expr(left_node, &binding);
        let (expr, ty) = self.expression(right_node)?;
        let (combined, _) = self.binary_result(node, binary_op, current, &binding.ty, expr, &ty)?;
        Ok(Statement {
            id: self.fresh(node.kind()),
            span: span_of(self.file, node),
            kind: StatementKind::Assignment {
                target: self.identifier_expr(left_node, &binding),
                value: combined,
            },
        })
    }

    fn for_statement(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        // `for (i <- a to b)` / `for (i <- a until b)` desugar to
        // `{ var i = a; while (i <= b) { body; i = i + 1 } }` (or `<`).
        self.scopes.push(BTreeMap::new());
        let result = (|| {
            let enumerators_node = named_children(node)
                .into_iter()
                .find(|child| child.kind() == "enumerators")
                .ok_or_else(|| ProjectError::Scan("for expression has no enumerators".into()))?;
            let enumerators = named_children(enumerators_node);
            if enumerators.len() != 1 || enumerators[0].kind() != "enumerator" {
                return refuse(
                    self.file,
                    enumerators_node,
                    "only a single range enumerator is supported in this subset",
                );
            }
            let parts = named_children(enumerators[0]);
            if parts.len() != 2 {
                return refuse(
                    self.file,
                    enumerators[0],
                    "only simple `i <- a to b` ranges are supported in this subset",
                );
            }
            let (name_node, range_node) = (parts[0], parts[1]);
            if name_node.kind() != "identifier" {
                return refuse(self.file, name_node, "unsupported loop variable name");
            }
            if range_node.kind() != "infix_expression" {
                return refuse(
                    self.file,
                    range_node,
                    "only integer ranges (`a to b`, `a until b`) are supported in this subset",
                );
            }
            let op_name_node = range_node
                .child_by_field_name("operator")
                .ok_or_else(|| ProjectError::Scan("range has no operator".into()))?;
            let inclusive = match text(self.file, op_name_node) {
                "to" => true,
                "until" => false,
                other => {
                    return refuse(
                        self.file,
                        range_node,
                        format!("unsupported range operator `{other}`; use `to` or `until`"),
                    )
                }
            };
            let start_node = range_node
                .child_by_field_name("left")
                .ok_or_else(|| ProjectError::Scan("range has no start".into()))?;
            let end_node = range_node
                .child_by_field_name("right")
                .ok_or_else(|| ProjectError::Scan("range has no end".into()))?;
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
            let body_node = node
                .child_by_field_name("body")
                .ok_or_else(|| ProjectError::Scan("for expression has no body".into()))?;
            let name = text(self.file, name_node).to_string();
            let loop_ty = primitive(self.file, name_node, PrimitiveType::Integer);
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
                span: span_of(self.file, name_node),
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

fn is_tail_expression(file: &ScFile, node: tree_sitter::Node<'_>) -> bool {
    // Compound assignments appear as infix expressions; they are
    // statements, never tail values.
    !Lowering::is_compound_assignment(node, file)
        && matches!(
            node.kind(),
            "identifier"
                | "integer_literal"
                | "floating_point_literal"
                | "string"
                | "true"
                | "false"
                | "infix_expression"
                | "prefix_expression"
                | "call_expression"
                | "if_expression"
                | "parenthesized_expression"
        )
}

fn lower_function(
    file: &ScFile,
    node: tree_sitter::Node<'_>,
    project: &Project,
    reserved: &BTreeSet<String>,
) -> Result<(String, FunctionDeclaration), ProjectError> {
    let name_node = node
        .child_by_field_name("name")
        .ok_or_else(|| ProjectError::Scan("function definition has no name".into()))?;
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
        .ok_or_else(|| ProjectError::Scan("function definition has no body".into()))?;
    let body = if body_node.kind() == "block" {
        lowering.block(body_node, true)?
    } else {
        let (expr, ty) = lowering.expression(body_node)?;
        let statement = if is_unit(&sig.result) {
            Statement {
                id: lowering.fresh("expression_body"),
                span: span_of(file, body_node),
                kind: StatementKind::Expression { expression: expr },
            }
        } else {
            if !same_kind(&ty, &sig.result) {
                return refuse(
                    file,
                    body_node,
                    format!(
                        "return type mismatch (expected {}, got {})",
                        type_name(&sig.result),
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
            return_type: sig.result.clone(),
            body: Some(body),
        },
    ))
}

fn lower_file(
    file: &ScFile,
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
    let body = object_body(file, file.tree.root_node())?;
    for item in named_children(body) {
        if item.kind() != "function_definition" {
            continue;
        }
        let name_node = item
            .child_by_field_name("name")
            .ok_or_else(|| ProjectError::Scan("function definition has no name".into()))?;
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

fn parse_sources(sources: &[(String, Vec<u8>)]) -> Result<Vec<ScFile>, ProjectError> {
    if sources.len() > MAX_FILES {
        return Err(ProjectError::Scan(format!(
            "Scala input exceeds the {MAX_FILES} file limit"
        )));
    }
    let mut files = Vec::new();
    for (path, source) in sources {
        if !path.ends_with(".scala") && !path.ends_with(".sc") {
            continue;
        }
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_scala::LANGUAGE.into())
            .map_err(|error| ProjectError::Scan(error.to_string()))?;
        let tree = crate::parse_with_cached_tree(&mut parser, "scala", path, source)
            .ok_or_else(|| ProjectError::Scan("Tree-sitter produced no syntax tree".to_string()))?;
        if crate::syntax_depth_exceeded(tree.root_node()) {
            return Err(ProjectError::Unsupported(format!(
                "Scala nesting deeper than {} levels is unsupported: {path}",
                crate::MAX_SYNTAX_DEPTH
            )));
        }
        if tree.root_node().has_error() {
            return Err(ProjectError::Scan(format!(
                "Scala syntax errors block semantic extraction: {path}"
            )));
        }
        files.push(ScFile {
            path: path.clone(),
            source: source.clone(),
            tree,
        });
    }
    Ok(files)
}

pub fn extract_scala_semantic_ir(
    sources: &[(String, Vec<u8>)],
) -> Result<SemanticIr, ProjectError> {
    let files = parse_sources(sources)?;
    if files.is_empty() {
        return Err(ProjectError::Scan(
            "no Scala source files were provided".to_string(),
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
            source_language: "scala".to_string(),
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
            "Scala frontend produced invalid semantic IR: {messages}"
        )));
    }
    Ok(ir)
}

pub fn read_scala_sources(path: &std::path::Path) -> Result<Vec<(String, Vec<u8>)>, ProjectError> {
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
                "Scala scan exceeds the {MAX_FILES} directory-entry limit"
            )));
        }
        let entry = entry.map_err(|error| ProjectError::Scan(error.to_string()))?;
        if entry.file_type().is_symlink() || !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if !name.ends_with(".scala") && !name.ends_with(".sc") {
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
