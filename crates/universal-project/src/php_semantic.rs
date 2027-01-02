//! Bounded PHP-to-semantic-IR frontend.
//!
//! PHP is parsed with the MIT-licensed `tree-sitter-php` grammar
//! (pure-PHP mode); no PHP runtime is invoked. The accepted subset is
//! the part whose meaning survives the Python, Rust and Go backends
//! unchanged:
//!
//! * top-level typed functions and file-scope `const` constants with
//!   literal initializers,
//! * types `int`, `float`, `string`, `bool`, `void` (locals are inferred
//!   from their first assignment, as in PHP itself),
//! * assignments (`=` declares a local on first use, `+=`, `-=`, `*=`,
//!   `/=`, `%=`), `++`/`--` as statements, `if`/`elseif`/`else`,
//!   `while`, three-clause `for`, `return`, `break`, `continue`,
//! * arithmetic, comparison, `==`/`!=`, `&&`, `||` and `!` over matching
//!   operand types, string concatenation with `.`, ternary expressions,
//!   calls to defined top-level functions by bare name, and `const`
//!   reads. PHP parameters and locals are reassignable variables.
//!
//! Everything else (classes, interfaces, traits, namespaces, `use`
//! imports, closures, closures-as-values, arrays, objects, `mixed`/
//! `null`/ unions / references (`&$x`) / variadics / default values,
//! string interpolation, heredocs, `echo`/`print`, integer division
//! (PHP `/` always yields float, which the targets do not reproduce),
//! float `%`, bitwise/shift operators, string comparison, loose
//! comparison (`==` is accepted only on matching non-string types),
//! mixed int/float operands and calls to undefined functions) is
//! refused with file, line, column and a reason. PHP integers overflow
//! to float while the backends use fixed-width integers; programs that
//! stay in range behave identically.

use std::collections::{BTreeMap, BTreeSet};
use universal_core::{
    BinaryOperator, Declaration, DeclarationKind, Expression, ExpressionKind, FunctionDeclaration,
    LiteralValue, LocalBinding, Parameter, PrimitiveType, SemanticIr, SemanticIrMetadata,
    SemanticModule, SourceSpan, Statement, StatementKind, TypeRef, TypeRefKind, UnaryOperator,
    VariableDeclaration, SEMANTIC_IR_SCHEMA_VERSION, SEMANTIC_IR_VERSION,
};

use crate::ProjectError;

const MAX_FILES: usize = 500_000;

struct PhpFile {
    path: String,
    source: Vec<u8>,
    tree: tree_sitter::Tree,
}

fn span_of(file: &PhpFile, node: tree_sitter::Node<'_>) -> SourceSpan {
    SourceSpan {
        source_id: file.path.clone(),
        start_byte: node.start_byte() as u64,
        end_byte: node.end_byte() as u64,
    }
}

fn refuse<T>(
    file: &PhpFile,
    node: tree_sitter::Node<'_>,
    message: impl AsRef<str>,
) -> Result<T, ProjectError> {
    let position = node.start_position();
    Err(ProjectError::Unsupported(format!(
        "unsupported PHP construct in {}:{}:{}: {}",
        file.path,
        position.row + 1,
        position.column + 1,
        message.as_ref()
    )))
}

fn text<'a>(file: &'a PhpFile, node: tree_sitter::Node<'_>) -> &'a str {
    node.utf8_text(&file.source).unwrap_or("").trim()
}

fn raw_text<'a>(file: &'a PhpFile, node: tree_sitter::Node<'_>) -> &'a str {
    node.utf8_text(&file.source).unwrap_or("")
}

fn module_id(path: &str) -> String {
    format!("module::{path}")
}

fn declaration_id(module: &str, kind: &str, name: &str) -> String {
    format!("{module}::{kind}::{name}")
}

fn primitive(file: &PhpFile, node: tree_sitter::Node<'_>, kind: PrimitiveType) -> TypeRef {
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

fn lower_type(file: &PhpFile, node: tree_sitter::Node<'_>) -> Result<TypeRef, ProjectError> {
    match node.kind() {
        "primitive_type" => {
            let kind = match text(file, node) {
                "int" => PrimitiveType::Integer,
                "float" => PrimitiveType::Float,
                "string" => PrimitiveType::String,
                "bool" => PrimitiveType::Boolean,
                "void" => PrimitiveType::Unit,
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

/// The variable name of a `$name` node (without the `$`), if it is a
/// plain variable rather than a variable-variable or interpolation form.
fn variable_name(file: &PhpFile, node: tree_sitter::Node<'_>) -> Option<String> {
    if node.kind() != "variable_name" {
        return None;
    }
    let name_node = named_children(node)
        .into_iter()
        .find(|child| child.kind() == "name")?;
    let name = text(file, name_node);
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    Some(name.to_string())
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
    file: &PhpFile,
    node: tree_sitter::Node<'_>,
) -> Result<(LiteralValue, TypeRef), ProjectError> {
    match node.kind() {
        "integer" => {
            let raw_full = text(file, node);
            let raw = raw_full.replace('_', "");
            let parsed = if let Some(hex) =
                raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X"))
            {
                i128::from_str_radix(hex, 16)
            } else if let Some(oct) = raw.strip_prefix("0o").or_else(|| raw.strip_prefix("0O")) {
                i128::from_str_radix(oct, 8)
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
        "float" => {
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
        "string" | "encapsed_string" => {
            let single_quoted = node.kind() == "string";
            let mut value = String::new();
            for child in named_children(node) {
                match child.kind() {
                    "string_content" => {
                        let part = raw_text(file, child);
                        if single_quoted {
                            // In single-quoted PHP strings only \\ and \'
                            // are escapes; other backslashes are literal.
                            let mut chars = part.chars().peekable();
                            while let Some(ch) = chars.next() {
                                if ch == '\\' {
                                    match chars.peek() {
                                        Some('\\') => {
                                            chars.next();
                                            value.push('\\');
                                        }
                                        Some('\'') => {
                                            chars.next();
                                            value.push('\'');
                                        }
                                        _ => value.push('\\'),
                                    }
                                } else {
                                    value.push(ch);
                                }
                            }
                        } else if part.contains('$') {
                            return refuse(file, child, "string interpolation is unsupported");
                        } else {
                            value.push_str(part);
                        }
                    }
                    "escape_sequence" => {
                        let escaped = raw_text(file, child);
                        match escaped {
                            "\\n" => value.push('\n'),
                            "\\r" => value.push('\r'),
                            "\\t" => value.push('\t'),
                            "\\v" => value.push('\u{000b}'),
                            "\\e" => value.push('\u{001b}'),
                            "\\f" => value.push('\u{000c}'),
                            "\\\\" => value.push('\\'),
                            "\\\"" => value.push('"'),
                            "\\$" => value.push('$'),
                            "\\0" => value.push('\0'),
                            other if other.starts_with("\\x") => {
                                let hex = &other[2..];
                                let code = u32::from_str_radix(hex, 16).map_err(|_| {
                                    ProjectError::Unsupported(format!(
                                        "unsupported PHP construct in {}:{}:{}: invalid hex escape `{escaped}`",
                                        file.path,
                                        child.start_position().row + 1,
                                        child.start_position().column + 1
                                    ))
                                })?;
                                let ch = char::from_u32(code).ok_or_else(|| {
                                    ProjectError::Unsupported(format!(
                                        "unsupported PHP construct in {}:{}:{}: invalid hex escape `{escaped}`",
                                        file.path,
                                        child.start_position().row + 1,
                                        child.start_position().column + 1
                                    ))
                                })?;
                                value.push(ch);
                            }
                            other if other.starts_with("\\u{") && other.ends_with('}') => {
                                let hex = &other[3..other.len() - 1];
                                let code = u32::from_str_radix(hex, 16).map_err(|_| {
                                    ProjectError::Unsupported(format!(
                                        "unsupported PHP construct in {}:{}:{}: invalid unicode escape `{escaped}`",
                                        file.path,
                                        child.start_position().row + 1,
                                        child.start_position().column + 1
                                    ))
                                })?;
                                let ch = char::from_u32(code).ok_or_else(|| {
                                    ProjectError::Unsupported(format!(
                                        "unsupported PHP construct in {}:{}:{}: invalid unicode escape `{escaped}`",
                                        file.path,
                                        child.start_position().row + 1,
                                        child.start_position().column + 1
                                    ))
                                })?;
                                value.push(ch);
                            }
                            other
                                if other.len() >= 2
                                    && other[1..].chars().all(|c| ('0'..='7').contains(&c)) =>
                            {
                                let code = u32::from_str_radix(&other[1..], 8).unwrap_or(0);
                                let ch = char::from_u32(code).ok_or_else(|| {
                                    ProjectError::Unsupported(format!(
                                        "unsupported PHP construct in {}:{}:{}: invalid octal escape `{escaped}`",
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
                    other => {
                        return refuse(
                            file,
                            child,
                            format!("unsupported string literal part `{other}`"),
                        )
                    }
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
    file: &PhpFile,
    node: tree_sitter::Node<'_>,
    project: &mut Project,
) -> Result<(), ProjectError> {
    let module = module_id(&file.path);
    let name_node = node
        .child_by_field_name("name")
        .ok_or_else(|| ProjectError::Scan("function definition has no name".into()))?;
    if name_node.kind() != "name" {
        return refuse(file, name_node, "unsupported function name");
    }
    let name = text(file, name_node).to_string();
    let params_node = node
        .child_by_field_name("parameters")
        .ok_or_else(|| ProjectError::Scan("function definition has no parameters".into()))?;
    let mut parameters = Vec::new();
    let mut param_names = Vec::new();
    for param in named_children(params_node) {
        if param.kind() != "simple_parameter" {
            return refuse(
                file,
                param,
                "only plain typed parameters are supported in this subset",
            );
        }
        let parts = named_children(param);
        if parts.len() != 2 {
            return refuse(
                file,
                param,
                "parameters must be a single typed variable without a default value in this subset",
            );
        }
        let type_node = param
            .child_by_field_name("type")
            .ok_or_else(|| ProjectError::Scan("parameter has no type".into()))?;
        let var_node = param
            .child_by_field_name("name")
            .ok_or_else(|| ProjectError::Scan("parameter has no name".into()))?;
        let Some(param_name) = variable_name(file, var_node) else {
            return refuse(file, var_node, "unsupported parameter name");
        };
        parameters.push(lower_type(file, type_node)?);
        param_names.push((param_name, span_of(file, var_node)));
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

fn collect_file(file: &PhpFile, project: &mut Project) -> Result<(), ProjectError> {
    let module = module_id(&file.path);
    for item in named_children(file.tree.root_node()) {
        match item.kind() {
            "comment" | "php_tag" => {}
            "function_definition" => signature_of(file, item, project)?,
            "const_declaration" => {
                let elements: Vec<_> = named_children(item)
                    .into_iter()
                    .filter(|child| child.kind() == "const_element")
                    .collect();
                if elements.len() != 1 {
                    return refuse(
                        file,
                        item,
                        "only single-variable const declarations are supported in this subset",
                    );
                }
                let element = elements[0];
                let name_node = named_children(element)
                    .into_iter()
                    .find(|child| child.kind() == "name")
                    .ok_or_else(|| ProjectError::Scan("const element has no name".into()))?;
                let value_node = named_children(element)
                    .into_iter()
                    .last()
                    .ok_or_else(|| ProjectError::Scan("const element has no value".into()))?;
                if value_node.eq(&name_node) {
                    return Err(ProjectError::Scan("const element has no value".into()));
                }
                let (value, ty) = literal_of(file, value_node)?;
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

fn collect_project(files: &[PhpFile]) -> Result<Project, ProjectError> {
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
}

struct Lowering<'a> {
    file: &'a PhpFile,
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

    fn declare(&mut self, name: &str, ty: &TypeRef) -> (String, String) {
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
        let Some(name) = variable_name(self.file, node) else {
            return refuse(self.file, node, "unsupported variable form");
        };
        if let Some(binding) = self.resolve(&name) {
            let ty = binding.ty.clone();
            return Ok((self.identifier_expr(node, &binding), ty));
        }
        match name.as_str() {
            "true" | "false" => Ok((
                self.expr(
                    node,
                    ExpressionKind::Literal {
                        value: LiteralValue::Boolean(name == "true"),
                    },
                ),
                primitive(self.file, node, PrimitiveType::Boolean),
            )),
            _ if self.project.functions.contains_key(&name) => refuse(
                self.file,
                node,
                format!("function `{name}` used as a value is unsupported"),
            ),
            _ => refuse(self.file, node, format!("unresolved variable `${name}`")),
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
            "." if is_string(lt) && is_string(rt) => make(BinaryOperator::Add, lt.clone()),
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
                        "integer division is unsupported (PHP `/` yields float, which the targets do not reproduce)",
                    )
                } else {
                    refuse(self.file, node, "operator / needs two float operands")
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
            "==" | "!=" | "===" | "!==" => {
                if is_string(lt) || !same_kind(lt, rt) {
                    return refuse(
                        self.file,
                        node,
                        "equality needs matching non-string operand types",
                    );
                }
                let op = if matches!(operator, "==" | "===") {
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

    fn expression(
        &self,
        node: tree_sitter::Node<'_>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        match node.kind() {
            "variable_name" => self.typed_identifier(node),
            "name" => {
                // Bare names are constants (or function references as values).
                let name = text(self.file, node);
                if let Some(constant) = self.project.constants.get(name) {
                    let ty = constant.ty.clone();
                    return Ok((
                        self.expr(
                            node,
                            ExpressionKind::Identifier {
                                declaration_id: constant.id.clone(),
                            },
                        ),
                        ty,
                    ));
                }
                if self.project.functions.contains_key(name) {
                    return refuse(
                        self.file,
                        node,
                        format!("function `{name}` used as a value is unsupported"),
                    );
                }
                refuse(self.file, node, format!("unresolved constant `{name}`"))
            }
            "integer" | "float" | "string" | "encapsed_string" | "true" | "false" => {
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
            "unary_op_expression" => {
                let operator_node = node
                    .child_by_field_name("operator")
                    .ok_or_else(|| ProjectError::Scan("unary expression has no operator".into()))?;
                let operator = text(self.file, operator_node).to_string();
                let operand_node = node
                    .child_by_field_name("argument")
                    .ok_or_else(|| ProjectError::Scan("unary expression has no operand".into()))?;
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
            "function_call_expression" => {
                let function_node = node
                    .child_by_field_name("function")
                    .ok_or_else(|| ProjectError::Scan("call expression has no callee".into()))?;
                if function_node.kind() != "name" {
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
                let arg_nodes: Vec<_> = named_children(arguments_node)
                    .into_iter()
                    .filter(|child| child.kind() == "argument")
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
                    let inner = named_children(*arg_node)
                        .into_iter()
                        .next()
                        .ok_or_else(|| ProjectError::Scan("argument is empty".into()))?;
                    let (expr, ty) = self.expression(inner)?;
                    if !same_kind(&ty, expected) {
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
                let condition_node = node.child_by_field_name("condition").ok_or_else(|| {
                    ProjectError::Scan("conditional expression has no condition".into())
                })?;
                let (condition, condition_ty) = self.expression(condition_node)?;
                if !is_boolean(&condition_ty) {
                    return refuse(
                        self.file,
                        condition_node,
                        "conditional expression needs a bool condition",
                    );
                }
                let then_node = node.child_by_field_name("body").ok_or_else(|| {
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
            "assignment_expression" | "augmented_assignment_expression" | "update_expression" => {
                refuse(
                    self.file,
                    node,
                    "assignments are supported as statements, not nested expressions",
                )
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
                format!("{what} condition must be bool (compare explicitly)"),
            );
        }
        Ok(expr)
    }

    fn branch_statement(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        match node.kind() {
            "compound_statement" => self.block(node),
            _ => self.statement(node),
        }
    }

    fn else_branch_statement(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<Statement, ProjectError> {
        match node.kind() {
            "else_if_clause" => self.if_from_parts(
                node.child_by_field_name("condition")
                    .ok_or_else(|| ProjectError::Scan("elseif clause has no condition".into()))?,
                node.child_by_field_name("body")
                    .ok_or_else(|| ProjectError::Scan("elseif clause has no body".into()))?,
                node.child_by_field_name("alternative"),
                node,
            ),
            "else_clause" => {
                let body_node = node
                    .child_by_field_name("body")
                    .ok_or_else(|| ProjectError::Scan("else clause has no body".into()))?;
                self.branch_statement(body_node)
            }
            _ => self.statement(node),
        }
    }

    fn if_from_parts(
        &mut self,
        condition_node: tree_sitter::Node<'_>,
        body_node: tree_sitter::Node<'_>,
        alternative: Option<tree_sitter::Node<'_>>,
        whole: tree_sitter::Node<'_>,
    ) -> Result<Statement, ProjectError> {
        let condition = self.boolean_condition(condition_node, "if")?;
        let then_branch = self.branch_statement(body_node)?;
        let else_branch = match alternative {
            Some(alt) => Some(Box::new(self.else_branch_statement(alt)?)),
            None => None,
        };
        Ok(Statement {
            id: self.fresh(whole.kind()),
            span: span_of(self.file, whole),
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
            "compound_statement" => self.block(node),
            "expression_statement" => {
                let inner = named_children(node)
                    .into_iter()
                    .next()
                    .ok_or_else(|| ProjectError::Scan("expression statement is empty".into()))?;
                match inner.kind() {
                    "assignment_expression" => self.assignment_statement(inner),
                    "augmented_assignment_expression" => self.compound_assignment_statement(inner),
                    "update_expression" => self.update_statement(inner),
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
            "assignment_expression" => self.assignment_statement(node),
            "augmented_assignment_expression" => self.compound_assignment_statement(node),
            "update_expression" => self.update_statement(node),
            "if_statement" => {
                let condition_node = node
                    .child_by_field_name("condition")
                    .ok_or_else(|| ProjectError::Scan("if statement has no condition".into()))?;
                let body_node = node
                    .child_by_field_name("body")
                    .ok_or_else(|| ProjectError::Scan("if statement has no body".into()))?;
                self.if_from_parts(
                    condition_node,
                    body_node,
                    node.child_by_field_name("alternative"),
                    node,
                )
            }
            "while_statement" => {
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

    /// PHP assignment: declares a local on first use (type inferred from
    /// the value), reassigns an existing local/parameter afterwards, and
    /// refuses assignment to a `const`.
    fn assignment_statement(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<Statement, ProjectError> {
        let left_node = node
            .child_by_field_name("left")
            .ok_or_else(|| ProjectError::Scan("assignment has no target".into()))?;
        let Some(name) = variable_name(self.file, left_node) else {
            return refuse(
                self.file,
                left_node,
                "only plain `$variable` assignment targets are supported",
            );
        };
        let right_node = node
            .child_by_field_name("right")
            .ok_or_else(|| ProjectError::Scan("assignment has no value".into()))?;
        let (value, value_ty) = self.expression(right_node)?;
        if let Some(binding) = self.resolve_local(&name) {
            if !same_kind(&value_ty, &binding.ty) {
                return refuse(
                    self.file,
                    right_node,
                    format!(
                        "assignment type mismatch (expected {}, got {})",
                        type_name(&binding.ty),
                        type_name(&value_ty)
                    ),
                );
            }
            return Ok(Statement {
                id: self.fresh(node.kind()),
                span: span_of(self.file, node),
                kind: StatementKind::Assignment {
                    target: self.identifier_expr(left_node, &binding),
                    value,
                },
            });
        }
        if self.project.constants.contains_key(&name) {
            return refuse(
                self.file,
                left_node,
                format!("`{name}` is a const and cannot be assigned"),
            );
        }
        let (binding_id, emitted) = self.declare(&name, &value_ty);
        Ok(Statement {
            id: self.fresh(node.kind()),
            span: span_of(self.file, node),
            kind: StatementKind::Let {
                binding: LocalBinding {
                    id: binding_id,
                    name: emitted,
                    span: span_of(self.file, left_node),
                    ty: Some(value_ty),
                    mutable: true,
                },
                initializer: Some(value),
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
        let Some(name) = variable_name(self.file, left_node) else {
            return refuse(
                self.file,
                left_node,
                "only plain `$variable` assignment targets are supported",
            );
        };
        let Some(binding) = self.resolve_local(&name) else {
            return refuse(
                self.file,
                left_node,
                format!("unresolved variable `${name}`"),
            );
        };
        let operator_node = node
            .child_by_field_name("operator")
            .ok_or_else(|| ProjectError::Scan("assignment has no operator".into()))?;
        let operator = text(self.file, operator_node).to_string();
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

    fn update_statement(&self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        let argument_node = node
            .child_by_field_name("argument")
            .ok_or_else(|| ProjectError::Scan("update expression has no argument".into()))?;
        let Some(name) = variable_name(self.file, argument_node) else {
            return refuse(self.file, argument_node, "++/-- needs a plain `$variable`");
        };
        let Some(binding) = self.resolve_local(&name) else {
            return refuse(
                self.file,
                argument_node,
                format!("unresolved variable `${name}`"),
            );
        };
        if !is_numeric(&binding.ty) {
            return refuse(self.file, argument_node, "++/-- needs a numeric operand");
        }
        let operator_node = node
            .child_by_field_name("operator")
            .ok_or_else(|| ProjectError::Scan("update expression has no operator".into()))?;
        let op = match text(self.file, operator_node) {
            "++" => BinaryOperator::Add,
            "--" => BinaryOperator::Subtract,
            other => {
                return refuse(
                    self.file,
                    operator_node,
                    format!("unsupported update operator `{other}`"),
                )
            }
        };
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
        let value = self.expr(
            node,
            ExpressionKind::Binary {
                operator: op,
                left: Box::new(self.identifier_expr(argument_node, &binding)),
                right: Box::new(one),
            },
        );
        Ok(Statement {
            id: self.fresh(node.kind()),
            span: span_of(self.file, node),
            kind: StatementKind::Assignment {
                target: self.identifier_expr(argument_node, &binding),
                value,
            },
        })
    }

    fn for_statement(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        // Same encoding as the C/Java/C# frontends: initializer + `while`
        // with the update appended to the body; `continue` there is refused.
        self.scopes.push(BTreeMap::new());
        let result =
            (|| {
                let initializer =
                    match node.child_by_field_name("initialize") {
                        Some(init) if init.kind() == "assignment_expression" => {
                            Some(self.assignment_statement(init)?)
                        }
                        Some(init) => return refuse(
                            self.file,
                            init,
                            "only a variable assignment initializer is supported in a `for` loop",
                        ),
                        None => None,
                    };
                let condition_node = match node.child_by_field_name("condition") {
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
                let mut body = self.branch_statement(body_node)?;
                if let Some(update_node) = node.child_by_field_name("update") {
                    if universal_core::statement_contains_loop_continue(&body) {
                        return refuse(
                        self.file,
                        update_node,
                        "`continue` in a `for` with an update would skip the update in the targets",
                    );
                    }
                    let update_statement = match update_node.kind() {
                        "update_expression" => self.update_statement(update_node)?,
                        "assignment_expression" => self.assignment_statement(update_node)?,
                        "augmented_assignment_expression" => {
                            self.compound_assignment_statement(update_node)?
                        }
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
    file: &PhpFile,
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
    file: &PhpFile,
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
    for item in named_children(file.tree.root_node()) {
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

fn parse_sources(sources: &[(String, Vec<u8>)]) -> Result<Vec<PhpFile>, ProjectError> {
    if sources.len() > MAX_FILES {
        return Err(ProjectError::Scan(format!(
            "PHP input exceeds the {MAX_FILES} file limit"
        )));
    }
    let mut files = Vec::new();
    for (path, source) in sources {
        if !path.ends_with(".php") {
            continue;
        }
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_php::LANGUAGE_PHP_ONLY.into())
            .map_err(|error| ProjectError::Scan(error.to_string()))?;
        let tree = crate::parse_with_cached_tree(&mut parser, "php", path, source)
            .ok_or_else(|| ProjectError::Scan("Tree-sitter produced no syntax tree".to_string()))?;
        if crate::syntax_depth_exceeded(tree.root_node()) {
            return Err(ProjectError::Unsupported(format!(
                "PHP nesting deeper than {} levels is unsupported: {path}",
                crate::MAX_SYNTAX_DEPTH
            )));
        }
        if tree.root_node().has_error() {
            return Err(ProjectError::Scan(format!(
                "PHP syntax errors block semantic extraction: {path}"
            )));
        }
        files.push(PhpFile {
            path: path.clone(),
            source: source.clone(),
            tree,
        });
    }
    Ok(files)
}

pub fn extract_php_semantic_ir(sources: &[(String, Vec<u8>)]) -> Result<SemanticIr, ProjectError> {
    let files = parse_sources(sources)?;
    if files.is_empty() {
        return Err(ProjectError::Scan(
            "no PHP source files were provided".to_string(),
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
            source_language: "php".to_string(),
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
            "PHP frontend produced invalid semantic IR: {messages}"
        )));
    }
    Ok(ir)
}

pub fn read_php_sources(path: &std::path::Path) -> Result<Vec<(String, Vec<u8>)>, ProjectError> {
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
                "PHP scan exceeds the {MAX_FILES} directory-entry limit"
            )));
        }
        let entry = entry.map_err(|error| ProjectError::Scan(error.to_string()))?;
        if entry.file_type().is_symlink() || !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if !name.ends_with(".php") {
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
