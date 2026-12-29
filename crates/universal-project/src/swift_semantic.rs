//! Bounded Swift-to-semantic-IR frontend.
//!
//! Swift is parsed with the MIT-licensed `tree-sitter-swift` grammar; no
//! Swift/Xcode runtime is invoked. The accepted subset is the part whose
//! meaning survives the Python, Rust and Go backends unchanged:
//!
//! * top-level functions and file-scope `let` constants with literal
//!   initializers,
//! * types `Void`, `Int` (and fixed-width spellings), `Double`, `Bool`,
//!   `String`, and optional `T?` (inferred `let`/`var` locals included),
//! * `let`/`var` locals with initializers, `=`, `+=`, `-=`, `*=`, `/=`,
//!   `%=` assignments, `if`/`else`, `while`, `for i in a...b` /
//!   `for i in a..<b`, `return`, `break`, `continue`,
//! * arithmetic, comparison, equality, `&&`, `||` and `!` over matching
//!   operand types, string concatenation with `+`, `?:` expressions,
//!   calls to defined top-level functions by bare name with unlabeled
//!   (`_`) or matching arguments, and file-scope `let` reads.
//!
//! Everything else (imports, types/classes/structs/enums/protocols,
//! extensions, generics, closures, `Float`/`Character`/`Any`, optional
//! binding and unwrapping, `guard`/`switch`/`do`, string interpolation,
//! integer division, string comparison, mixed int/float operands and
//! calls to undefined functions) is refused with file, line, column and
//! a reason. Swift `Int` traps on overflow like the backends fail
//! loudly; programs that stay in range behave identically.

use std::collections::{BTreeMap, BTreeSet};
use universal_core::{
    BinaryOperator, Declaration, DeclarationKind, Expression, ExpressionKind, FunctionDeclaration,
    LiteralValue, LocalBinding, Parameter, PrimitiveType, SemanticIr, SemanticIrMetadata,
    SemanticModule, SourceSpan, Statement, StatementKind, TypeRef, TypeRefKind, UnaryOperator,
    VariableDeclaration, SEMANTIC_IR_SCHEMA_VERSION, SEMANTIC_IR_VERSION,
};

use crate::ProjectError;

const MAX_FILES: usize = 500_000;

struct SwFile {
    path: String,
    source: Vec<u8>,
    tree: tree_sitter::Tree,
}

fn span_of(file: &SwFile, node: tree_sitter::Node<'_>) -> SourceSpan {
    SourceSpan {
        source_id: file.path.clone(),
        start_byte: node.start_byte() as u64,
        end_byte: node.end_byte() as u64,
    }
}

fn refuse<T>(
    file: &SwFile,
    node: tree_sitter::Node<'_>,
    message: impl AsRef<str>,
) -> Result<T, ProjectError> {
    let position = node.start_position();
    Err(ProjectError::Unsupported(format!(
        "unsupported Swift construct in {}:{}:{}: {}",
        file.path,
        position.row + 1,
        position.column + 1,
        message.as_ref()
    )))
}

fn text<'a>(file: &'a SwFile, node: tree_sitter::Node<'_>) -> &'a str {
    node.utf8_text(&file.source).unwrap_or("").trim()
}

fn raw_text<'a>(file: &'a SwFile, node: tree_sitter::Node<'_>) -> &'a str {
    node.utf8_text(&file.source).unwrap_or("")
}

fn module_id(path: &str) -> String {
    format!("module::{path}")
}

fn declaration_id(module: &str, kind: &str, name: &str) -> String {
    format!("{module}::{kind}::{name}")
}

fn primitive(file: &SwFile, node: tree_sitter::Node<'_>, kind: PrimitiveType) -> TypeRef {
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
    matches!(node.kind(), "comment" | "multiline_comment")
}

fn named_children<'t>(node: tree_sitter::Node<'t>) -> Vec<tree_sitter::Node<'t>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).collect()
}

fn lower_type_name(
    file: &SwFile,
    node: tree_sitter::Node<'_>,
    raw: &str,
) -> Result<TypeRef, ProjectError> {
    let kind = match raw {
        "Void" => PrimitiveType::Unit,
        "Int" | "Int8" | "Int16" | "Int32" | "Int64" | "UInt" | "UInt8" | "UInt16" | "UInt32"
        | "UInt64" => PrimitiveType::Integer,
        "Double" => PrimitiveType::Float,
        "Bool" => PrimitiveType::Boolean,
        "String" => PrimitiveType::String,
        other => return refuse(file, node, format!("unsupported type `{other}`")),
    };
    Ok(primitive(file, node, kind))
}

fn lower_type(file: &SwFile, node: tree_sitter::Node<'_>) -> Result<TypeRef, ProjectError> {
    match node.kind() {
        "optional_type" => {
            let inner_node = node
                .child_by_field_name("wrapped")
                .ok_or_else(|| ProjectError::Scan("optional type has no wrapped type".into()))?;
            let inner = lower_type(file, inner_node)?;
            Ok(TypeRef {
                span: span_of(file, node),
                kind: TypeRefKind::Optional(Box::new(inner)),
            })
        }
        "user_type" => {
            let parts = named_children(node);
            if parts.iter().any(|child| child.kind() == "type_arguments") {
                return refuse(file, node, "generic types are unsupported in this subset");
            }
            let raw = text(file, node);
            if let Some(base) = raw.strip_suffix('?') {
                let inner = lower_type_name(file, node, base.trim())?;
                return Ok(TypeRef {
                    span: span_of(file, node),
                    kind: TypeRefKind::Optional(Box::new(inner)),
                });
            }
            let type_node = parts
                .iter()
                .find(|child| child.kind() == "type_identifier")
                .ok_or_else(|| ProjectError::Scan("user type has no identifier".into()))?;
            lower_type_name(file, *type_node, text(file, *type_node))
        }
        "type_annotation" => {
            let inner = named_children(node)
                .into_iter()
                .next()
                .ok_or_else(|| ProjectError::Scan("type annotation is empty".into()))?;
            lower_type(file, inner)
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
    file: &SwFile,
    node: tree_sitter::Node<'_>,
) -> Result<(LiteralValue, TypeRef), ProjectError> {
    match node.kind() {
        "integer_literal" => {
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
        "real_literal" => {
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
        "line_string_literal" | "multi_line_string_literal" => {
            if node.child_by_field_name("interpolation").is_some() {
                return refuse(file, node, "string interpolation is unsupported");
            }
            let mut value = String::new();
            let parts = named_children(node);
            for part in parts {
                match part.kind() {
                    // The `text` field holds the content parts; quotes are
                    // unnamed leaves and are not visited here.
                    _ if part.kind().contains("str_text") => {
                        value.push_str(raw_text(file, part));
                    }
                    "escape_sequence" => {
                        let escaped = raw_text(file, part);
                        match escaped {
                            "\\n" => value.push('\n'),
                            "\\r" => value.push('\r'),
                            "\\t" => value.push('\t'),
                            "\\0" => value.push('\0'),
                            "\\\\" => value.push('\\'),
                            "\\\"" => value.push('"'),
                            "\\'" => value.push('\''),
                            other if other.starts_with("\\u{") && other.ends_with('}') => {
                                let hex = &other[3..other.len() - 1];
                                let code = u32::from_str_radix(hex, 16).map_err(|_| {
                                    ProjectError::Unsupported(format!(
                                        "unsupported Swift construct in {}:{}:{}: invalid unicode escape `{escaped}`",
                                        file.path,
                                        part.start_position().row + 1,
                                        part.start_position().column + 1
                                    ))
                                })?;
                                let ch = char::from_u32(code).ok_or_else(|| {
                                    ProjectError::Unsupported(format!(
                                        "unsupported Swift construct in {}:{}:{}: invalid unicode escape `{escaped}`",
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
                    other => {
                        return refuse(
                            file,
                            part,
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
        "boolean_literal" => {
            let raw = text(file, node);
            Ok((
                LiteralValue::Boolean(raw == "true"),
                primitive(file, node, PrimitiveType::Boolean),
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
    file: &SwFile,
    node: tree_sitter::Node<'_>,
    project: &mut Project,
) -> Result<(), ProjectError> {
    let module = module_id(&file.path);
    for child in named_children(node) {
        match child.kind() {
            "modifiers"
            | "member_modifier"
            | "attribute"
            | "type_parameters"
            | "generic_type_parameters" => return refuse(
                file,
                child,
                "function modifiers, attributes and type parameters are unsupported in this subset",
            ),
            "throws" | "throws_clause" => {
                return refuse(
                    file,
                    child,
                    "throwing functions are unsupported in this subset",
                )
            }
            _ => {}
        }
    }
    let name_node = node
        .child_by_field_name("name")
        .ok_or_else(|| ProjectError::Scan("function declaration has no name".into()))?;
    if name_node.kind() != "simple_identifier" {
        return refuse(file, name_node, "unsupported function name");
    }
    let name = text(file, name_node).to_string();
    let mut parameters = Vec::new();
    let mut param_names = Vec::new();
    for param in named_children(node) {
        if param.kind() != "parameter" {
            continue;
        }
        let parts = named_children(param);
        if parts.len() > 3 {
            return refuse(
                file,
                param,
                "parameters must be a single typed name without a default value in this subset",
            );
        }
        let param_name_node = param
            .child_by_field_name("name")
            .ok_or_else(|| ProjectError::Scan("parameter has no name".into()))?;
        if param_name_node.kind() != "simple_identifier" {
            return refuse(file, param_name_node, "unsupported parameter name");
        }
        let type_node = param
            .child_by_field_name("type")
            .ok_or_else(|| ProjectError::Scan("parameter has no type".into()))?;
        parameters.push(lower_type(file, type_node)?);
        param_names.push((
            text(file, param_name_node).to_string(),
            span_of(file, param_name_node),
        ));
    }
    let result = match node.child_by_field_name("return_type") {
        Some(return_node) => lower_type(file, return_node)?,
        None => primitive(file, node, PrimitiveType::Unit),
    };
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

fn binding_of<'t>(
    file: &SwFile,
    node: tree_sitter::Node<'t>,
) -> Result<(String, bool, tree_sitter::Node<'t>), ProjectError> {
    // Returns (name, mutable, name_node) for a let/var property declaration.
    let pattern_node = node
        .child_by_field_name("name")
        .ok_or_else(|| ProjectError::Scan("property declaration has no name".into()))?;
    let name_node = pattern_node
        .child_by_field_name("bound_identifier")
        .ok_or_else(|| ProjectError::Scan("property declaration has no bound identifier".into()))?;
    if name_node.kind() != "simple_identifier" {
        return refuse(file, name_node, "unsupported binding name");
    }
    let binding_pattern = named_children(node)
        .into_iter()
        .find(|child| child.kind() == "value_binding_pattern")
        .ok_or_else(|| ProjectError::Scan("property declaration has no binding pattern".into()))?;
    let mutable = (0..binding_pattern.child_count())
        .filter_map(|index| binding_pattern.child(index))
        .any(|child| child.kind() == "var");
    if node.child_by_field_name("computed_value").is_some() {
        return refuse(
            file,
            node,
            "computed properties are unsupported in this subset",
        );
    }
    Ok((text(file, name_node).to_string(), mutable, name_node))
}

fn collect_file(file: &SwFile, project: &mut Project) -> Result<(), ProjectError> {
    let module = module_id(&file.path);
    for item in named_children(file.tree.root_node()) {
        match item.kind() {
            "comment" | "multiline_comment" => {}
            "function_declaration" => signature_of(file, item, project)?,
            "property_declaration" => {
                let (name, mutable, name_node) = binding_of(file, item)?;
                if mutable {
                    return refuse(
                        file,
                        item,
                        "only file-scope `let` constants are supported in this subset",
                    );
                }
                let value_node = item
                    .child_by_field_name("value")
                    .ok_or_else(|| ProjectError::Scan("const declaration has no value".into()))?;
                let (value, value_ty) = literal_of(file, value_node)?;
                let ty = match item.child_by_field_name("type_annotation") {
                    Some(annotation) => {
                        let ty = lower_type(file, annotation)?;
                        if !assignable(&value_ty, &ty) {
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

fn collect_project(files: &[SwFile]) -> Result<Project, ProjectError> {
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
    file: &'a SwFile,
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
                        format!("operator {operator} needs Bool operands"),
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
    ) -> Result<(Expression, TypeRef), ProjectError> {
        let left_node = node
            .child_by_field_name("lhs")
            .ok_or_else(|| ProjectError::Scan("binary expression has no left".into()))?;
        let right_node = node
            .child_by_field_name("rhs")
            .ok_or_else(|| ProjectError::Scan("binary expression has no right".into()))?;
        let operator_node = node
            .child_by_field_name("op")
            .ok_or_else(|| ProjectError::Scan("binary expression has no operator".into()))?;
        let operator = text(self.file, operator_node).to_string();
        let (left, lt) = self.expression(left_node)?;
        let (right, rt) = self.expression(right_node)?;
        self.binary_result(node, &operator, left, &lt, right, &rt)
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
            "simple_identifier" => self.typed_identifier(node),
            "integer_literal"
            | "real_literal"
            | "line_string_literal"
            | "multi_line_string_literal"
            | "boolean_literal"
            | "true"
            | "false" => {
                let (value, ty) = literal_of(self.file, node)?;
                Ok((self.expr(node, ExpressionKind::Literal { value }), ty))
            }
            "nil_literal" => refuse(
                self.file,
                node,
                "nil literals are unsupported in this subset",
            ),
            "parenthesized_expression" => {
                let inner = named_children(node).into_iter().next().ok_or_else(|| {
                    ProjectError::Scan("parenthesized expression is empty".into())
                })?;
                self.expression(inner)
            }
            "additive_expression"
            | "multiplicative_expression"
            | "comparison_expression"
            | "equality_expression"
            | "conjunction_expression"
            | "disjunction_expression" => self.binary_parts(node),
            "prefix_expression" => {
                let operator_node = node.child_by_field_name("operation").ok_or_else(|| {
                    ProjectError::Scan("prefix expression has no operator".into())
                })?;
                let operator = text(self.file, operator_node).to_string();
                let operand_node = node
                    .child_by_field_name("target")
                    .ok_or_else(|| ProjectError::Scan("prefix expression has no operand".into()))?;
                let (operand, ty) = self.expression(operand_node)?;
                match operator.as_str() {
                    "!" => {
                        if !is_boolean(&ty) {
                            return refuse(self.file, node, "operator ! needs a Bool operand");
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
                        format!("unsupported prefix operator `{operator}`"),
                    ),
                }
            }
            "call_expression" => {
                let parts = named_children(node);
                let callee_node = parts
                    .first()
                    .copied()
                    .ok_or_else(|| ProjectError::Scan("call expression has no callee".into()))?;
                if callee_node.kind() != "simple_identifier" {
                    return refuse(
                        self.file,
                        callee_node,
                        "only direct calls to defined top-level functions are supported",
                    );
                }
                if parts.len() != 2 || parts[1].kind() != "call_suffix" {
                    return refuse(
                        self.file,
                        node,
                        "only direct calls with plain arguments are supported",
                    );
                }
                let suffix_parts = named_children(parts[1]);
                if suffix_parts.len() != 1 || suffix_parts[0].kind() != "value_arguments" {
                    return refuse(
                        self.file,
                        node,
                        "trailing closures and type arguments are unsupported in this subset",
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
                let arg_nodes: Vec<_> = named_children(suffix_parts[0])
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
                    if arg_node.child_by_field_name("name").is_some() {
                        return refuse(
                            self.file,
                            *arg_node,
                            "labeled arguments are unsupported; use `_` parameter labels in this subset",
                        );
                    }
                    let inner = arg_node
                        .child_by_field_name("value")
                        .ok_or_else(|| ProjectError::Scan("argument is empty".into()))?;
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
                        "conditional expression needs a Bool condition",
                    );
                }
                let then_node = node.child_by_field_name("if_true").ok_or_else(|| {
                    ProjectError::Scan("conditional expression has no consequence".into())
                })?;
                let else_node = node.child_by_field_name("if_false").ok_or_else(|| {
                    ProjectError::Scan("conditional expression has no alternative".into())
                })?;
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
                format!("{what} condition must be Bool (compare explicitly)"),
            );
        }
        Ok(expr)
    }

    fn statements_block(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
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

    fn branch_statement(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        match node.kind() {
            "statements" => self.statements_block(node),
            _ => self.statement(node),
        }
    }

    fn statement(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        let id = self.fresh(node.kind());
        match node.kind() {
            "statements" => self.statements_block(node),
            "property_declaration" => self.local_declaration(node),
            "assignment" => self.assignment_statement(node),
            "if_statement" => {
                if node.child_by_field_name("bound_identifier").is_some() {
                    return refuse(
                        self.file,
                        node,
                        "optional binding (`if let`) is unsupported in this subset",
                    );
                }
                let condition_node = node
                    .child_by_field_name("condition")
                    .ok_or_else(|| ProjectError::Scan("if statement has no condition".into()))?;
                let condition = self.boolean_condition(condition_node, "if")?;
                let branches: Vec<_> = named_children(node)
                    .into_iter()
                    .filter(|child| {
                        !child.eq(&condition_node)
                            && matches!(child.kind(), "statements" | "if_statement")
                    })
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
                if node.child_by_field_name("bound_identifier").is_some() {
                    return refuse(
                        self.file,
                        node,
                        "optional binding (`while let`) is unsupported in this subset",
                    );
                }
                let condition_node = node
                    .child_by_field_name("condition")
                    .ok_or_else(|| ProjectError::Scan("while statement has no condition".into()))?;
                let condition = self.boolean_condition(condition_node, "while")?;
                let body_node = named_children(node)
                    .into_iter()
                    .find(|child| child.kind() == "statements")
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
            "control_transfer_statement" => {
                let keyword = (0..node.child_count())
                    .filter_map(|index| node.child(index))
                    .find(|child| matches!(child.kind(), "return" | "break" | "continue"))
                    .ok_or_else(|| ProjectError::Scan("control transfer has no keyword".into()))?;
                match keyword.kind() {
                    "return" => {
                        let inner = node.child_by_field_name("result");
                        let value = match (is_unit(&self.result), inner) {
                            (true, None) => None,
                            (true, Some(child)) => {
                                return refuse(
                                    self.file,
                                    child,
                                    "Void function must not return a value",
                                )
                            }
                            (false, None) => {
                                return refuse(
                                    self.file,
                                    node,
                                    "non-Void function must return a value",
                                )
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
                    "break" => Ok(Statement {
                        id,
                        span: span_of(self.file, node),
                        kind: StatementKind::Break,
                    }),
                    _ => Ok(Statement {
                        id,
                        span: span_of(self.file, node),
                        kind: StatementKind::Continue,
                    }),
                }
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

    fn local_declaration(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<Statement, ProjectError> {
        let (name, mutable, name_node) = binding_of(self.file, node)?;
        let value_node = node.child_by_field_name("value").ok_or_else(|| {
            ProjectError::Scan("locals need an initializer in this subset".into())
        })?;
        let (initializer, initializer_ty) = self.expression(value_node)?;
        let ty = match node.child_by_field_name("type_annotation") {
            Some(annotation) => {
                let ty = lower_type(self.file, annotation)?;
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
        let target_node = node
            .child_by_field_name("target")
            .ok_or_else(|| ProjectError::Scan("assignment has no target".into()))?;
        let name_node = if target_node.kind() == "directly_assignable_expression" {
            named_children(target_node)
                .into_iter()
                .next()
                .ok_or_else(|| ProjectError::Scan("assignment has no target".into()))?
        } else {
            target_node
        };
        if name_node.kind() != "simple_identifier" {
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
            .child_by_field_name("result")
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
        // `for i in a...b` / `for i in a..<b` desugar to
        // `{ var i = a; while (i <= b) { body; i = i + 1 } }` (or `<`).
        self.scopes.push(BTreeMap::new());
        let result = (|| {
            let item_node = node
                .child_by_field_name("item")
                .ok_or_else(|| ProjectError::Scan("for statement has no loop variable".into()))?;
            let name_node = item_node
                .child_by_field_name("bound_identifier")
                .ok_or_else(|| ProjectError::Scan("loop variable has no name".into()))?;
            if name_node.kind() != "simple_identifier" {
                return refuse(self.file, name_node, "unsupported loop variable name");
            }
            let collection = node
                .child_by_field_name("collection")
                .ok_or_else(|| ProjectError::Scan("for statement has no collection".into()))?;
            if collection.kind() != "range_expression" {
                return refuse(
                    self.file,
                    collection,
                    "only integer ranges (`a...b`, `a..<b`) are supported in this subset",
                );
            }
            let start_node = collection
                .child_by_field_name("start")
                .ok_or_else(|| ProjectError::Scan("range has no start".into()))?;
            let end_node = collection
                .child_by_field_name("end")
                .ok_or_else(|| ProjectError::Scan("range has no end".into()))?;
            let op_node = collection
                .child_by_field_name("op")
                .ok_or_else(|| ProjectError::Scan("range has no operator".into()))?;
            let inclusive = match text(self.file, op_node) {
                "..." => true,
                "..<" => false,
                other => {
                    return refuse(
                        self.file,
                        op_node,
                        format!("unsupported range operator `{other}`; use `...` or `..<`"),
                    )
                }
            };
            let (start, start_ty) = self.expression(start_node)?;
            let (end, end_ty) = self.expression(end_node)?;
            if !is_integer(&start_ty) || !is_integer(&end_ty) {
                return refuse(
                    self.file,
                    collection,
                    format!(
                        "range bounds must be Int (got {} and {})",
                        type_name(&start_ty),
                        type_name(&end_ty)
                    ),
                );
            }
            let body_node = named_children(node)
                .into_iter()
                .find(|child| child.kind() == "statements")
                .ok_or_else(|| ProjectError::Scan("for statement has no body".into()))?;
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

fn lower_function(
    file: &SwFile,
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
    let body = match body_node.kind() {
        "function_body" => {
            let statements = named_children(body_node)
                .into_iter()
                .find(|child| child.kind() == "statements")
                .ok_or_else(|| ProjectError::Scan("function body has no statements".into()))?;
            lowering.statements_block(statements)?
        }
        _ => refusing_body(file, body_node)?,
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

fn refusing_body<T>(file: &SwFile, node: tree_sitter::Node<'_>) -> Result<T, ProjectError> {
    refuse(
        file,
        node,
        "only block-bodied functions are supported in this subset",
    )
}

fn lower_file(
    file: &SwFile,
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

fn parse_sources(sources: &[(String, Vec<u8>)]) -> Result<Vec<SwFile>, ProjectError> {
    if sources.len() > MAX_FILES {
        return Err(ProjectError::Scan(format!(
            "Swift input exceeds the {MAX_FILES} file limit"
        )));
    }
    let mut files = Vec::new();
    for (path, source) in sources {
        if !path.ends_with(".swift") {
            continue;
        }
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_swift::LANGUAGE.into())
            .map_err(|error| ProjectError::Scan(error.to_string()))?;
        let tree = crate::parse_with_cached_tree(&mut parser, "swift", path, source)
            .ok_or_else(|| ProjectError::Scan("Tree-sitter produced no syntax tree".to_string()))?;
        if crate::syntax_depth_exceeded(tree.root_node()) {
            return Err(ProjectError::Unsupported(format!(
                "Swift nesting deeper than {} levels is unsupported: {path}",
                crate::MAX_SYNTAX_DEPTH
            )));
        }
        if tree.root_node().has_error() {
            return Err(ProjectError::Scan(format!(
                "Swift syntax errors block semantic extraction: {path}"
            )));
        }
        files.push(SwFile {
            path: path.clone(),
            source: source.clone(),
            tree,
        });
    }
    Ok(files)
}

pub fn extract_swift_semantic_ir(
    sources: &[(String, Vec<u8>)],
) -> Result<SemanticIr, ProjectError> {
    let files = parse_sources(sources)?;
    if files.is_empty() {
        return Err(ProjectError::Scan(
            "no Swift source files were provided".to_string(),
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
            source_language: "swift".to_string(),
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
            "Swift frontend produced invalid semantic IR: {messages}"
        )));
    }
    Ok(ir)
}

pub fn read_swift_sources(path: &std::path::Path) -> Result<Vec<(String, Vec<u8>)>, ProjectError> {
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
                "Swift scan exceeds the {MAX_FILES} directory-entry limit"
            )));
        }
        let entry = entry.map_err(|error| ProjectError::Scan(error.to_string()))?;
        if entry.file_type().is_symlink() || !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if !name.ends_with(".swift") {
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
