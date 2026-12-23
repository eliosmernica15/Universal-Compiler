//! Bounded Go-to-semantic-IR frontend.
//!
//! Go is parsed with the MIT-licensed Tree-sitter Go grammar; no Go toolchain is invoked.
//! The accepted subset is the part whose meaning survives the Python, Rust and Go
//! backends unchanged:
//!
//! * one package; package-level `func`, typed `const`, `struct` types and pointer-receiver
//!   methods (`func (s *T) m()`),
//! * types `int`/`int64`, `float64`, `string`, `bool`, `[]T`, and structs **only behind a
//!   pointer** (`*T`, built with `&T{...}`) because Go struct values are copied on
//!   assignment and the IR's classes are references,
//! * `var`, `:=` (types are inferred statically, never guessed), `=`, `op=`, `++`/`--`,
//!   tuple assignment, `if`/`else`, `for` (condition, three-clause, `range` over a slice
//!   without the index), tag and tagless `switch`, `break`, `continue`, `return` of one value,
//! * arithmetic, comparison, `&&`, `||`, `!`, unary minus, calls, field access, indexing,
//!   slice literals and the conversions `int64(..)`/`float64(..)` between same-typed or
//!   literal operands.
//!
//! Everything else (imports, goroutines, `defer`, multiple results, maps, interfaces,
//! integer `/` and `%`, value-typed structs, untyped locals it cannot infer) is refused
//! with file, line, column and a reason. Go integers wrap on overflow while the backends
//! fail loudly on overflow; programs that stay in range behave identically.

use std::collections::{BTreeMap, BTreeSet};
use universal_core::{
    BinaryOperator, ClassDeclaration, ClassMember, ClassMemberKind, Declaration, DeclarationKind,
    Expression, ExpressionKind, FunctionDeclaration, LiteralValue, LocalBinding, Parameter,
    PrimitiveType, SemanticIr, SemanticIrMetadata, SemanticModule, SourceSpan, Statement,
    StatementKind, SwitchCase, TypeRef, TypeRefKind, UnaryOperator, VariableDeclaration,
    Visibility, SEMANTIC_IR_SCHEMA_VERSION, SEMANTIC_IR_VERSION,
};

use crate::ProjectError;

const MAX_FILES: usize = 500_000;

struct GoFile {
    path: String,
    source: Vec<u8>,
    tree: tree_sitter::Tree,
}

fn span_of(file: &GoFile, node: tree_sitter::Node<'_>) -> SourceSpan {
    SourceSpan {
        source_id: file.path.clone(),
        start_byte: node.start_byte() as u64,
        end_byte: node.end_byte() as u64,
    }
}

fn refuse<T>(
    file: &GoFile,
    node: tree_sitter::Node<'_>,
    message: impl AsRef<str>,
) -> Result<T, ProjectError> {
    let position = node.start_position();
    Err(ProjectError::Unsupported(format!(
        "unsupported Go construct in {}:{}:{}: {}",
        file.path,
        position.row + 1,
        position.column + 1,
        message.as_ref()
    )))
}

fn text<'a>(file: &'a GoFile, node: tree_sitter::Node<'_>) -> &'a str {
    node.utf8_text(&file.source).unwrap_or("").trim()
}

fn module_id(path: &str) -> String {
    format!("module::{path}")
}

fn declaration_id(module: &str, kind: &str, name: &str) -> String {
    format!("{module}::{kind}::{name}")
}

fn primitive(file: &GoFile, node: tree_sitter::Node<'_>, kind: PrimitiveType) -> TypeRef {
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
        _ => false,
    }
}

fn is_numeric(ty: &TypeRef) -> bool {
    matches!(
        ty.kind,
        TypeRefKind::Primitive(PrimitiveType::Integer | PrimitiveType::Float)
    )
}

fn type_name(ty: &TypeRef) -> String {
    match &ty.kind {
        TypeRefKind::Primitive(p) => format!("{p:?}").to_lowercase(),
        TypeRefKind::Named(id) => id.rsplit("::").next().unwrap_or(id).to_string(),
        TypeRefKind::Array(inner) => format!("[]{}", type_name(inner)),
        _ => "?".to_string(),
    }
}

#[derive(Clone)]
struct FunctionSig {
    id: String,
    parameters: Vec<TypeRef>,
    result: TypeRef,
}

#[derive(Clone)]
struct StructInfo {
    id: String,
    fields: Vec<(String, TypeRef)>,
    methods: BTreeMap<String, FunctionSig>,
}

#[derive(Default)]
struct Package {
    functions: BTreeMap<String, FunctionSig>,
    structs: BTreeMap<String, StructInfo>,
    constants: BTreeMap<String, (String, TypeRef)>,
}

impl Package {
    fn struct_by_id(&self, id: &str) -> Option<&StructInfo> {
        self.structs.values().find(|info| info.id == id)
    }
}

/// Lowers a Go type. Structs are only allowed behind a pointer.
fn lower_type(
    file: &GoFile,
    node: tree_sitter::Node<'_>,
    package: &Package,
) -> Result<TypeRef, ProjectError> {
    match node.kind() {
        "type_identifier" => match text(file, node) {
            "int" | "int64" => Ok(primitive(file, node, PrimitiveType::Integer)),
            "float64" => Ok(primitive(file, node, PrimitiveType::Float)),
            "string" => Ok(primitive(file, node, PrimitiveType::String)),
            "bool" => Ok(primitive(file, node, PrimitiveType::Boolean)),
            name if package.structs.contains_key(name) => refuse(
                file,
                node,
                format!(
                    "struct `{name}` is used by value; Go copies struct values but the IR's classes are references, so only `*{name}` is supported"
                ),
            ),
            other => refuse(file, node, format!("type `{other}` is unsupported")),
        },
        "pointer_type" => {
            let inner = node
                .named_child(0)
                .ok_or_else(|| ProjectError::Scan("pointer type has no element".to_string()))?;
            if inner.kind() == "type_identifier" {
                if let Some(info) = package.structs.get(text(file, inner)) {
                    return Ok(TypeRef {
                        span: span_of(file, node),
                        kind: TypeRefKind::Named(info.id.clone()),
                    });
                }
            }
            refuse(file, node, "only pointers to package structs are supported")
        }
        "slice_type" => {
            let element = node
                .child_by_field_name("element")
                .or_else(|| node.named_child(0))
                .ok_or_else(|| ProjectError::Scan("slice type has no element".to_string()))?;
            Ok(TypeRef {
                span: span_of(file, node),
                kind: TypeRefKind::Array(Box::new(lower_type(file, element, package)?)),
            })
        }
        other => refuse(file, node, format!("type form `{other}` is unsupported")),
    }
}

/// `(a, b int64, s string)` -> `[(name_node, type_node)]`.
fn parameter_entries<'t>(
    file: &GoFile,
    list: tree_sitter::Node<'t>,
) -> Result<Vec<(tree_sitter::Node<'t>, tree_sitter::Node<'t>)>, ProjectError> {
    let mut entries = Vec::new();
    let mut cursor = list.walk();
    for declaration in list.named_children(&mut cursor) {
        if declaration.kind() != "parameter_declaration" {
            return refuse(
                file,
                declaration,
                "variadic or unnamed parameters are unsupported",
            );
        }
        let ty = declaration
            .child_by_field_name("type")
            .ok_or_else(|| ProjectError::Scan("parameter has no type".to_string()))?;
        let mut names = declaration.walk();
        let mut any = false;
        for name in declaration.children_by_field_name("name", &mut names) {
            any = true;
            entries.push((name, ty));
        }
        if !any {
            return refuse(file, declaration, "unnamed parameters are unsupported");
        }
    }
    Ok(entries)
}

fn result_type(
    file: &GoFile,
    node: tree_sitter::Node<'_>,
    package: &Package,
) -> Result<TypeRef, ProjectError> {
    match node.child_by_field_name("result") {
        None => Ok(primitive(file, node, PrimitiveType::Unit)),
        Some(result) if result.kind() == "parameter_list" => {
            refuse(file, result, "multiple or named results are unsupported")
        }
        Some(result) => lower_type(file, result, package),
    }
}

struct Lowering<'a> {
    file: &'a GoFile,
    package: &'a Package,
    function_id: String,
    result: TypeRef,
    scopes: Vec<BTreeMap<String, (String, TypeRef)>>,
    next_local: usize,
    ids: std::cell::Cell<usize>,
}

impl<'a> Lowering<'a> {
    fn fresh(&self, tag: &str) -> String {
        let n = self.ids.get();
        self.ids.set(n + 1);
        format!("{}::{tag}::{n}", self.function_id)
    }

    fn resolve(&self, name: &str) -> Option<(String, TypeRef)> {
        for scope in self.scopes.iter().rev() {
            if let Some(value) = scope.get(name) {
                return Some(value.clone());
            }
        }
        self.package.constants.get(name).cloned()
    }

    fn declare(&mut self, name: &str, ty: &TypeRef) -> String {
        let id = format!("{}::local::{}::{name}", self.function_id, self.next_local);
        self.next_local += 1;
        self.scopes
            .last_mut()
            .expect("function scope")
            .insert(name.to_string(), (id.clone(), ty.clone()));
        id
    }

    fn expr(&self, node: tree_sitter::Node<'_>, kind: ExpressionKind) -> Expression {
        let span = span_of(self.file, node);
        Expression {
            id: self.fresh(node.kind()),
            span,
            kind,
        }
    }

    fn is_untyped_constant(&self, node: tree_sitter::Node<'_>) -> bool {
        match node.kind() {
            "int_literal" | "float_literal" => true,
            "parenthesized_expression" => node
                .named_child(0)
                .is_some_and(|inner| self.is_untyped_constant(inner)),
            "unary_expression" => {
                text(self.file, node).starts_with('-')
                    && node
                        .child_by_field_name("operand")
                        .is_some_and(|inner| self.is_untyped_constant(inner))
            }
            _ => false,
        }
    }

    /// Lowers an expression and returns its static type. `expected` types untyped
    /// numeric constants (`var x float64 = 1`).
    fn lower_expr(
        &mut self,
        node: tree_sitter::Node<'_>,
        expected: Option<&TypeRef>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        let file = self.file;
        match node.kind() {
            "int_literal" => {
                let raw = text(file, node).replace('_', "");
                if !raw.chars().all(|c| c.is_ascii_digit()) {
                    return refuse(file, node, "only decimal integer literals are supported");
                }
                if expected.is_some_and(|ty| {
                    matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Float))
                }) {
                    let ty = primitive(file, node, PrimitiveType::Float);
                    return Ok((
                        self.expr(
                            node,
                            ExpressionKind::Literal {
                                value: LiteralValue::Float(format!("{raw}.0")),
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
                            value: LiteralValue::Integer(raw),
                        },
                    ),
                    ty,
                ))
            }
            "float_literal" => {
                let raw = text(file, node).replace('_', "");
                if raw.parse::<f64>().is_err() {
                    return refuse(file, node, "unsupported float literal");
                }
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
            "true" | "false" => {
                let ty = primitive(file, node, PrimitiveType::Boolean);
                Ok((
                    self.expr(
                        node,
                        ExpressionKind::Literal {
                            value: LiteralValue::Boolean(node.kind() == "true"),
                        },
                    ),
                    ty,
                ))
            }
            "interpreted_string_literal" | "raw_string_literal" => {
                let raw = text(file, node);
                let value = if node.kind() == "raw_string_literal" {
                    raw.trim_matches('`').to_string()
                } else if raw.contains('\\') {
                    match serde_json::from_str::<String>(raw) {
                        Ok(value) => value,
                        Err(_) => {
                            return refuse(file, node, "unsupported escape in string literal")
                        }
                    }
                } else {
                    raw[1..raw.len() - 1].to_string()
                };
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
            "identifier" => {
                let name = text(file, node);
                let Some((id, ty)) = self.resolve(name) else {
                    return refuse(file, node, format!("unresolved identifier `{name}`"));
                };
                Ok((
                    self.expr(node, ExpressionKind::Identifier { declaration_id: id }),
                    ty,
                ))
            }
            "parenthesized_expression" => {
                let inner = node
                    .named_child(0)
                    .ok_or_else(|| ProjectError::Scan("empty parentheses".to_string()))?;
                self.lower_expr(inner, expected)
            }
            "unary_expression" => self.lower_unary(node, expected),
            "binary_expression" => self.lower_binary(node),
            "call_expression" => self.lower_call(node),
            "selector_expression" => {
                let operand = node
                    .child_by_field_name("operand")
                    .ok_or_else(|| ProjectError::Scan("selector has no operand".to_string()))?;
                let field = node
                    .child_by_field_name("field")
                    .ok_or_else(|| ProjectError::Scan("selector has no field".to_string()))?;
                let (target, owner) = self.lower_expr(operand, None)?;
                let TypeRefKind::Named(class_id) = &owner.kind else {
                    return refuse(file, node, "field access needs a pointer-to-struct operand");
                };
                let info = self.package.struct_by_id(class_id).ok_or_else(|| {
                    ProjectError::Scan("selector on an unknown struct".to_string())
                })?;
                let name = text(file, field);
                let Some((_, ty)) = info.fields.iter().find(|(field, _)| field == name) else {
                    return refuse(file, node, format!("unknown field `{name}`"));
                };
                let ty = ty.clone();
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
            "index_expression" => {
                let operand = node
                    .child_by_field_name("operand")
                    .ok_or_else(|| ProjectError::Scan("index has no operand".to_string()))?;
                let index = node
                    .child_by_field_name("index")
                    .ok_or_else(|| ProjectError::Scan("index has no index".to_string()))?;
                let (target, owner) = self.lower_expr(operand, None)?;
                let TypeRefKind::Array(element) = &owner.kind else {
                    return refuse(file, node, "only slices can be indexed");
                };
                let element = (**element).clone();
                let integer = primitive(file, index, PrimitiveType::Integer);
                let (index, index_ty) = self.lower_expr(index, Some(&integer))?;
                if !same_type(&index_ty, &integer) {
                    return refuse(file, node, "slice index must be an integer");
                }
                Ok((
                    self.expr(
                        node,
                        ExpressionKind::Index {
                            target: Box::new(target),
                            index: Box::new(index),
                        },
                    ),
                    element,
                ))
            }
            "composite_literal" => self.lower_slice_literal(node),
            other => refuse(file, node, format!("expression `{other}` is unsupported")),
        }
    }

    fn lower_slice_literal(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        let file = self.file;
        let ty_node = node
            .child_by_field_name("type")
            .ok_or_else(|| ProjectError::Scan("literal has no type".to_string()))?;
        if ty_node.kind() != "slice_type" {
            return refuse(
                file,
                node,
                "composite literals other than slices must be written `&T{...}`",
            );
        }
        let ty = lower_type(file, ty_node, self.package)?;
        let TypeRefKind::Array(element) = &ty.kind else {
            unreachable!("slice type lowers to an array");
        };
        let element = (**element).clone();
        let mut elements = Vec::new();
        if let Some(body) = node.child_by_field_name("body") {
            let mut cursor = body.walk();
            for item in body.named_children(&mut cursor) {
                let value = if item.kind() == "literal_element" {
                    item.named_child(0)
                } else {
                    Some(item)
                };
                let Some(value) = value else { continue };
                if item.kind() == "keyed_element" {
                    return refuse(file, item, "keyed slice elements are unsupported");
                }
                let (expression, value_ty) = self.lower_expr(value, Some(&element))?;
                if !same_type(&value_ty, &element) {
                    return refuse(file, value, "slice element has the wrong type");
                }
                elements.push(expression);
            }
        }
        Ok((self.expr(node, ExpressionKind::Array { elements }), ty))
    }

    fn lower_unary(
        &mut self,
        node: tree_sitter::Node<'_>,
        expected: Option<&TypeRef>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        let file = self.file;
        let operand = node
            .child_by_field_name("operand")
            .ok_or_else(|| ProjectError::Scan("unary has no operand".to_string()))?;
        let operator = node
            .child_by_field_name("operator")
            .map(|operator| text(file, operator))
            .unwrap_or("");
        match operator {
            "&" => {
                if operand.kind() != "composite_literal" {
                    return refuse(file, node, "`&` is only supported on `T{...}` literals");
                }
                self.lower_struct_literal(operand)
            }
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
                if !matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Boolean)) {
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

    fn lower_struct_literal(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        let file = self.file;
        let ty_node = node
            .child_by_field_name("type")
            .ok_or_else(|| ProjectError::Scan("literal has no type".to_string()))?;
        let name = text(file, ty_node);
        let Some(info) = self.package.structs.get(name) else {
            return refuse(file, node, format!("`{name}` is not a package struct"));
        };
        let info = info.clone();
        let mut given: BTreeMap<String, tree_sitter::Node<'_>> = BTreeMap::new();
        if let Some(body) = node.child_by_field_name("body") {
            let mut cursor = body.walk();
            for element in body.named_children(&mut cursor) {
                if element.kind() != "keyed_element" {
                    return refuse(file, element, "struct literals must use `field: value`");
                }
                let mut parts = element.walk();
                let children = element.named_children(&mut parts).collect::<Vec<_>>();
                let [key, value] = children.as_slice() else {
                    return refuse(file, element, "malformed struct literal element");
                };
                let key_text = text(file, key.named_child(0).unwrap_or(*key)).to_string();
                let value = value.named_child(0).unwrap_or(*value);
                if given.insert(key_text.clone(), value).is_some() {
                    return refuse(file, element, format!("field `{key_text}` set twice"));
                }
            }
        }
        for key in given.keys() {
            if !info.fields.iter().any(|(field, _)| field == key) {
                return refuse(file, node, format!("unknown field `{key}`"));
            }
        }
        let mut arguments = Vec::new();
        for (field, field_ty) in &info.fields {
            match given.get(field) {
                Some(value) => {
                    let (expression, ty) = self.lower_expr(*value, Some(field_ty))?;
                    if !same_type(&ty, field_ty) {
                        return refuse(
                            file,
                            *value,
                            format!("field `{field}` expects {}", type_name(field_ty)),
                        );
                    }
                    arguments.push(expression);
                }
                None => arguments.push(self.zero_value(node, field_ty)?),
            }
        }
        let callee = self.expr(
            ty_node,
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

    fn zero_value(
        &self,
        node: tree_sitter::Node<'_>,
        ty: &TypeRef,
    ) -> Result<Expression, ProjectError> {
        let value = match &ty.kind {
            TypeRefKind::Primitive(PrimitiveType::Integer) => LiteralValue::Integer("0".into()),
            TypeRefKind::Primitive(PrimitiveType::Float) => LiteralValue::Float("0.0".into()),
            TypeRefKind::Primitive(PrimitiveType::String) => LiteralValue::String(String::new()),
            TypeRefKind::Primitive(PrimitiveType::Boolean) => LiteralValue::Boolean(false),
            _ => {
                return refuse(
                    self.file,
                    node,
                    "omitted fields of slice or struct type have no zero value in the IR; set them explicitly",
                )
            }
        };
        Ok(self.expr(node, ExpressionKind::Literal { value }))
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
            other => return refuse(file, node, format!("operator `{other}` is unsupported")),
        };
        let (mut left, mut left_ty) = self.lower_expr(left_node, None)?;
        let (mut right, mut right_ty) = self.lower_expr(right_node, None)?;
        if !same_type(&left_ty, &right_ty) {
            // Untyped constants adopt the other operand's type (`x * 2` with x float64).
            if self.is_untyped_constant(left_node) && is_numeric(&right_ty) {
                (left, left_ty) = self.lower_expr(left_node, Some(&right_ty))?;
            } else if self.is_untyped_constant(right_node) && is_numeric(&left_ty) {
                (right, right_ty) = self.lower_expr(right_node, Some(&left_ty))?;
            }
        }
        if !same_type(&left_ty, &right_ty) {
            return refuse(
                file,
                node,
                format!(
                    "operands have different types ({} and {}); Go requires explicit conversions",
                    type_name(&left_ty),
                    type_name(&right_ty)
                ),
            );
        }
        let result_ty = if boolean {
            if !matches!(left_ty.kind, TypeRefKind::Primitive(PrimitiveType::Boolean)) {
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
                    "integer division truncates in Go but not in the targets; only float division is supported",
                );
            }
            if operator == BinaryOperator::Remainder
                && !matches!(left_ty.kind, TypeRefKind::Primitive(PrimitiveType::Integer))
            {
                return refuse(file, node, "Go's `%` requires integer operands");
            }
            left_ty.clone()
        } else {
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
                return refuse(file, node, "only primitives can be compared");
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
    ) -> Result<(Expression, TypeRef), ProjectError> {
        let file = self.file;
        let function = node
            .child_by_field_name("function")
            .ok_or_else(|| ProjectError::Scan("call has no function".to_string()))?;
        match function.kind() {
            "identifier" => {
                let name = text(file, function);
                if name == "len" && !self.package.functions.contains_key("len") {
                    let list = node
                        .child_by_field_name("arguments")
                        .ok_or_else(|| ProjectError::Scan("call has no arguments".to_string()))?;
                    let mut cursor = list.walk();
                    let arguments = list.named_children(&mut cursor).collect::<Vec<_>>();
                    let [argument] = arguments.as_slice() else {
                        return refuse(file, node, "`len` takes one argument");
                    };
                    let (value, ty) = self.lower_expr(*argument, None)?;
                    if !matches!(ty.kind, TypeRefKind::Array(_)) {
                        return refuse(file, node, "`len` is only supported on slices");
                    }
                    let result = primitive(file, node, PrimitiveType::Integer);
                    return Ok((
                        self.expr(
                            node,
                            ExpressionKind::Length {
                                value: Box::new(value),
                                float: false,
                            },
                        ),
                        result,
                    ));
                }
                if matches!(name, "int" | "int64" | "float64") {
                    return self.lower_conversion(node, name);
                }
                let Some(signature) = self.package.functions.get(name).cloned() else {
                    return refuse(file, function, format!("call to unknown function `{name}`"));
                };
                let arguments = self.lower_arguments(node, &signature, name)?;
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
            "selector_expression" => {
                let operand = function
                    .child_by_field_name("operand")
                    .ok_or_else(|| ProjectError::Scan("selector has no operand".to_string()))?;
                let field = function
                    .child_by_field_name("field")
                    .ok_or_else(|| ProjectError::Scan("selector has no field".to_string()))?;
                let (target, owner) = self.lower_expr(operand, None)?;
                let TypeRefKind::Named(class_id) = &owner.kind else {
                    return refuse(
                        file,
                        function,
                        "method calls need a pointer-to-struct receiver",
                    );
                };
                let info = self.package.struct_by_id(class_id).ok_or_else(|| {
                    ProjectError::Scan("method call on an unknown struct".to_string())
                })?;
                let name = text(file, field);
                let Some(signature) = info.methods.get(name).cloned() else {
                    return refuse(file, function, format!("unknown method `{name}`"));
                };
                let arguments = self.lower_arguments(node, &signature, name)?;
                let callee = self.expr(
                    function,
                    ExpressionKind::Member {
                        target: Box::new(target),
                        member: name.to_string(),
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
            other => refuse(
                file,
                function,
                format!("call target `{other}` is unsupported"),
            ),
        }
    }

    /// `int64(x)` / `int(x)` / `float64(x)`: only conversions that do not change the value.
    fn lower_conversion(
        &mut self,
        node: tree_sitter::Node<'_>,
        name: &str,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        let file = self.file;
        let list = node
            .child_by_field_name("arguments")
            .ok_or_else(|| ProjectError::Scan("conversion has no argument".to_string()))?;
        let mut cursor = list.walk();
        let arguments = list.named_children(&mut cursor).collect::<Vec<_>>();
        let [argument] = arguments.as_slice() else {
            return refuse(file, node, "a conversion takes exactly one argument");
        };
        let target = if name == "float64" {
            primitive(file, node, PrimitiveType::Float)
        } else {
            primitive(file, node, PrimitiveType::Integer)
        };
        let (value, ty) = self.lower_expr(*argument, Some(&target))?;
        if same_type(&ty, &target) {
            return Ok((value, target));
        }
        refuse(
            file,
            node,
            format!(
                "conversion from {} to {name} changes the value (truncation or widening) and is unsupported",
                type_name(&ty)
            ),
        )
    }

    fn lower_condition(&mut self, node: tree_sitter::Node<'_>) -> Result<Expression, ProjectError> {
        let (expression, ty) = self.lower_expr(node, None)?;
        if !matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Boolean)) {
            return refuse(self.file, node, "condition must be a bool");
        }
        Ok(expression)
    }

    fn stmt(&self, node: tree_sitter::Node<'_>, kind: StatementKind) -> Statement {
        let span = span_of(self.file, node);
        Statement {
            id: self.fresh(&format!("{}::stmt", node.kind())),
            span,
            kind,
        }
    }

    fn block(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        self.scopes.push(BTreeMap::new());
        let result = self.block_in_current_scope(node);
        self.scopes.pop();
        result
    }

    fn block_in_current_scope(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<Statement, ProjectError> {
        let mut statements = Vec::new();
        let list = if node.kind() == "block" {
            node.named_child(0)
                .filter(|child| child.kind() == "statement_list")
        } else {
            Some(node)
        };
        if let Some(list) = list {
            let mut cursor = list.walk();
            for child in list.named_children(&mut cursor) {
                if child.kind() == "comment" {
                    continue;
                }
                statements.extend(self.lower_statement(child)?);
            }
        }
        Ok(self.stmt(node, StatementKind::Block { statements }))
    }

    fn make_let(
        &mut self,
        node: tree_sitter::Node<'_>,
        name_node: tree_sitter::Node<'_>,
        ty: TypeRef,
        initializer: Option<Expression>,
    ) -> Statement {
        let name = text(self.file, name_node).to_string();
        let id = self.declare(&name, &ty);
        self.stmt(
            node,
            StatementKind::Let {
                binding: LocalBinding {
                    id,
                    name,
                    span: span_of(self.file, name_node),
                    ty: Some(ty),
                    // `var` and `:=` bindings can be reassigned in Go.
                    mutable: true,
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
        let single = |statement: Statement| Ok(vec![statement]);
        match node.kind() {
            "var_declaration" => {
                let mut cursor = node.walk();
                let specs = node
                    .named_children(&mut cursor)
                    .filter(|child| child.kind() == "var_spec")
                    .collect::<Vec<_>>();
                let mut out = Vec::new();
                for spec in specs {
                    let mut names = spec.walk();
                    let names = spec
                        .children_by_field_name("name", &mut names)
                        .collect::<Vec<_>>();
                    let [name] = names.as_slice() else {
                        return refuse(file, spec, "declare one variable per `var`");
                    };
                    let declared = match spec.child_by_field_name("type") {
                        Some(ty) => Some(lower_type(file, ty, self.package)?),
                        None => None,
                    };
                    let value = spec
                        .child_by_field_name("value")
                        .and_then(|list| list.named_child(0));
                    let (initializer, ty) = match (value, declared) {
                        (Some(value), declared) => {
                            let (expression, ty) = self.lower_expr(value, declared.as_ref())?;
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
                            (Some(expression), declared.unwrap_or(ty))
                        }
                        (None, Some(declared)) => {
                            let zero = self.zero_value(spec, &declared)?;
                            (Some(zero), declared)
                        }
                        (None, None) => return refuse(file, spec, "variable has no type"),
                    };
                    out.push(self.make_let(spec, *name, ty, initializer));
                }
                Ok(out)
            }
            "short_var_declaration" => {
                let left = node
                    .child_by_field_name("left")
                    .ok_or_else(|| ProjectError::Scan("`:=` has no left".to_string()))?;
                let right = node
                    .child_by_field_name("right")
                    .ok_or_else(|| ProjectError::Scan("`:=` has no right".to_string()))?;
                if left.named_child_count() != 1 || right.named_child_count() != 1 {
                    return refuse(file, node, "declare one variable per `:=`");
                }
                let name = left.named_child(0).expect("one name");
                if name.kind() != "identifier" {
                    return refuse(file, name, "unsupported declaration target");
                }
                let value = right.named_child(0).expect("one value");
                let (expression, ty) = self.lower_expr(value, None)?;
                if matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Unit)) {
                    return refuse(file, value, "the expression has no value");
                }
                single(self.make_let(node, name, ty, Some(expression)))
            }
            "assignment_statement" => self.lower_assignment(node),
            "inc_statement" | "dec_statement" => {
                let target = node
                    .named_child(0)
                    .ok_or_else(|| ProjectError::Scan("inc/dec has no target".to_string()))?;
                let (target_expression, ty) = self.lower_expr(target, None)?;
                if !is_numeric(&ty) {
                    return refuse(file, node, "`++`/`--` need a number");
                }
                let one = if matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Float)) {
                    LiteralValue::Float("1.0".into())
                } else {
                    LiteralValue::Integer("1".into())
                };
                let value = Expression {
                    id: self.fresh("one"),
                    span: span_of(file, node),
                    kind: ExpressionKind::Binary {
                        operator: if node.kind() == "inc_statement" {
                            BinaryOperator::Add
                        } else {
                            BinaryOperator::Subtract
                        },
                        left: Box::new(self.lower_expr(target, None)?.0),
                        right: Box::new(Expression {
                            id: self.fresh("literal"),
                            span: span_of(file, node),
                            kind: ExpressionKind::Literal { value: one },
                        }),
                    },
                };
                single(self.stmt(
                    node,
                    StatementKind::Assignment {
                        target: target_expression,
                        value,
                    },
                ))
            }
            "if_statement" => {
                if node.child_by_field_name("initializer").is_some() {
                    return refuse(file, node, "`if` initializers are unsupported");
                }
                let condition = node
                    .child_by_field_name("condition")
                    .ok_or_else(|| ProjectError::Scan("`if` has no condition".to_string()))?;
                let condition = self.lower_condition(condition)?;
                let then_branch = Box::new(
                    self.block(
                        node.child_by_field_name("consequence")
                            .ok_or_else(|| ProjectError::Scan("`if` has no body".to_string()))?,
                    )?,
                );
                let else_branch = match node.child_by_field_name("alternative") {
                    None => None,
                    Some(alternative) if alternative.kind() == "if_statement" => {
                        let mut nested = self.lower_statement(alternative)?;
                        Some(Box::new(nested.remove(0)))
                    }
                    Some(alternative) => Some(Box::new(self.block(alternative)?)),
                };
                single(self.stmt(
                    node,
                    StatementKind::If {
                        condition,
                        then_branch,
                        else_branch,
                    },
                ))
            }
            "for_statement" => self.lower_for(node),
            "expression_switch_statement" => self.lower_switch(node),
            "return_statement" => {
                let value = match node.named_child(0) {
                    None => None,
                    Some(list) => {
                        if list.named_child_count() != 1 {
                            return refuse(file, node, "multiple return values are unsupported");
                        }
                        let value = list.named_child(0).expect("one value");
                        let expected = self.result.clone();
                        let (expression, ty) = self.lower_expr(value, Some(&expected))?;
                        if !same_type(&ty, &expected) {
                            return refuse(
                                file,
                                value,
                                format!(
                                    "returns {} but the function returns {}",
                                    type_name(&ty),
                                    type_name(&expected)
                                ),
                            );
                        }
                        Some(expression)
                    }
                };
                single(self.stmt(node, StatementKind::Return { value }))
            }
            "expression_statement" => {
                let call = node
                    .named_child(0)
                    .ok_or_else(|| ProjectError::Scan("empty expression statement".to_string()))?;
                if call.kind() != "call_expression" {
                    return refuse(file, node, "only call expressions can be statements");
                }
                let (expression, _) = self.lower_expr(call, None)?;
                single(self.stmt(node, StatementKind::Expression { expression }))
            }
            "break_statement" => {
                if node.named_child_count() > 0 {
                    return refuse(file, node, "labels are unsupported");
                }
                single(self.stmt(node, StatementKind::Break))
            }
            "continue_statement" => {
                if node.named_child_count() > 0 {
                    return refuse(file, node, "labels are unsupported");
                }
                single(self.stmt(node, StatementKind::Continue))
            }
            "block" => single(self.block(node)?),
            "empty_statement" | "comment" => Ok(Vec::new()),
            other => refuse(file, node, format!("statement `{other}` is unsupported")),
        }
    }

    fn lower_assignment(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<Vec<Statement>, ProjectError> {
        let file = self.file;
        let left = node
            .child_by_field_name("left")
            .ok_or_else(|| ProjectError::Scan("assignment has no left".to_string()))?;
        let right = node
            .child_by_field_name("right")
            .ok_or_else(|| ProjectError::Scan("assignment has no right".to_string()))?;
        let operator = node
            .child_by_field_name("operator")
            .map(|operator| text(file, operator))
            .unwrap_or("=");
        let mut cursor = left.walk();
        let targets = left.named_children(&mut cursor).collect::<Vec<_>>();
        let mut cursor = right.walk();
        let values = right.named_children(&mut cursor).collect::<Vec<_>>();
        if targets.len() != values.len() {
            return refuse(file, node, "assignment arity mismatch");
        }
        let binary = match operator {
            "=" => None,
            "+=" => Some(BinaryOperator::Add),
            "-=" => Some(BinaryOperator::Subtract),
            "*=" => Some(BinaryOperator::Multiply),
            "%=" => Some(BinaryOperator::Remainder),
            other => return refuse(file, node, format!("operator `{other}` is unsupported")),
        };
        if binary.is_some() && targets.len() != 1 {
            return refuse(file, node, "compound assignment takes one target");
        }
        let mut resolved = Vec::new();
        for target in &targets {
            if !matches!(
                target.kind(),
                "identifier" | "selector_expression" | "index_expression"
            ) {
                return refuse(file, *target, "unsupported assignment target");
            }
            let (expression, ty) = self.lower_expr(*target, None)?;
            resolved.push((expression, ty));
        }
        let mut lowered_values = Vec::new();
        for ((_, ty), value) in resolved.iter().zip(&values) {
            let (expression, value_ty) = self.lower_expr(*value, Some(ty))?;
            if !same_type(&value_ty, ty) {
                return refuse(
                    file,
                    *value,
                    format!("assigns {} to a {}", type_name(&value_ty), type_name(ty)),
                );
            }
            lowered_values.push(expression);
        }
        if let Some(operator) = binary {
            let (target, ty) = resolved.remove(0);
            if !is_numeric(&ty)
                && !(operator == BinaryOperator::Add
                    && matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::String)))
            {
                return refuse(
                    file,
                    node,
                    "compound assignment operand type is unsupported",
                );
            }
            let value = lowered_values.remove(0);
            let combined = Expression {
                id: self.fresh("compound"),
                span: span_of(file, node),
                kind: ExpressionKind::Binary {
                    operator,
                    left: Box::new(self.lower_expr(targets[0], None)?.0),
                    right: Box::new(value),
                },
            };
            return Ok(vec![self.stmt(
                node,
                StatementKind::Assignment {
                    target,
                    value: combined,
                },
            )]);
        }
        if resolved.len() == 1 {
            let (target, _) = resolved.remove(0);
            let value = lowered_values.remove(0);
            return Ok(vec![
                self.stmt(node, StatementKind::Assignment { target, value })
            ]);
        }
        // Tuple assignment: evaluate every right-hand side first, then assign.
        let mut out = Vec::new();
        let mut temporaries = Vec::new();
        for (index, ((_, ty), value)) in resolved.iter().zip(lowered_values).enumerate() {
            let name = format!("__tuple{index}");
            let id = format!("{}::local::{}::{name}", self.function_id, self.next_local);
            self.next_local += 1;
            out.push(self.stmt(
                node,
                StatementKind::Let {
                    binding: LocalBinding {
                        id: id.clone(),
                        name,
                        span: span_of(file, node),
                        ty: Some(ty.clone()),
                        // A compiler-generated temporary that is never reassigned.
                        mutable: false,
                    },
                    initializer: Some(value),
                },
            ));
            temporaries.push(id);
        }
        for ((target, _), id) in resolved.into_iter().zip(temporaries) {
            let value = Expression {
                id: format!("{id}::read"),
                span: span_of(file, node),
                kind: ExpressionKind::Identifier { declaration_id: id },
            };
            out.push(self.stmt(node, StatementKind::Assignment { target, value }));
        }
        Ok(out)
    }

    fn lower_for(&mut self, node: tree_sitter::Node<'_>) -> Result<Vec<Statement>, ProjectError> {
        let file = self.file;
        let body = node
            .child_by_field_name("body")
            .ok_or_else(|| ProjectError::Scan("`for` has no body".to_string()))?;
        let mut cursor = node.walk();
        let header = node
            .named_children(&mut cursor)
            .find(|child| child.id() != body.id() && child.kind() != "comment");
        match header {
            None => {
                let condition = self.expr(
                    node,
                    ExpressionKind::Literal {
                        value: LiteralValue::Boolean(true),
                    },
                );
                let body = Box::new(self.block(body)?);
                Ok(vec![
                    self.stmt(node, StatementKind::While { condition, body })
                ])
            }
            Some(header) if header.kind() == "for_clause" => {
                self.scopes.push(BTreeMap::new());
                let result = self.lower_for_clause(node, header, body);
                self.scopes.pop();
                result
            }
            Some(header) if header.kind() == "range_clause" => {
                let left = header.child_by_field_name("left");
                let right = header
                    .child_by_field_name("right")
                    .ok_or_else(|| ProjectError::Scan("range has no operand".to_string()))?;
                let Some(left) = left else {
                    return refuse(
                        file,
                        header,
                        "`for range xs` without a variable is unsupported",
                    );
                };
                let mut cursor = left.walk();
                let names = left.named_children(&mut cursor).collect::<Vec<_>>();
                let [index, value] = names.as_slice() else {
                    return refuse(
                        file,
                        header,
                        "range needs `_, v := range xs` (the index form is unsupported)",
                    );
                };
                if text(file, *index) != "_" {
                    return refuse(file, header, "the range index is unsupported; use `_`");
                }
                let (iterable, ty) = self.lower_expr(right, None)?;
                let TypeRefKind::Array(element) = &ty.kind else {
                    return refuse(file, right, "range is only supported over slices");
                };
                let element = (**element).clone();
                self.scopes.push(BTreeMap::new());
                let name = text(file, *value).to_string();
                let id = self.declare(&name, &element);
                let body = self.block(body);
                self.scopes.pop();
                let body = Box::new(body?);
                Ok(vec![self.stmt(
                    node,
                    StatementKind::ForEach {
                        binding: LocalBinding {
                            id,
                            name,
                            span: span_of(file, *value),
                            ty: Some(element),
                            // A range variable is reassigned on every iteration.
                            mutable: true,
                        },
                        iterable,
                        body,
                    },
                )])
            }
            Some(condition) => {
                let condition = self.lower_condition(condition)?;
                let body = Box::new(self.block(body)?);
                Ok(vec![
                    self.stmt(node, StatementKind::While { condition, body })
                ])
            }
        }
    }

    fn lower_for_clause(
        &mut self,
        node: tree_sitter::Node<'_>,
        clause: tree_sitter::Node<'_>,
        body: tree_sitter::Node<'_>,
    ) -> Result<Vec<Statement>, ProjectError> {
        let file = self.file;
        let mut statements = Vec::new();
        if let Some(initializer) = clause.child_by_field_name("initializer") {
            statements.extend(self.lower_statement(initializer)?);
        }
        let condition = match clause.child_by_field_name("condition") {
            Some(condition) => self.lower_condition(condition)?,
            None => self.expr(
                clause,
                ExpressionKind::Literal {
                    value: LiteralValue::Boolean(true),
                },
            ),
        };
        let mut loop_body = self.block(body)?;
        if let Some(update) = clause.child_by_field_name("update") {
            if universal_core::statement_contains_loop_continue(&loop_body) {
                return refuse(
                    file,
                    node,
                    "`continue` in a three-clause `for` would skip the update clause in the targets",
                );
            }
            let update = self.lower_statement(update)?;
            if let StatementKind::Block { statements } = &mut loop_body.kind {
                statements.extend(update);
            }
        }
        statements.push(self.stmt(
            node,
            StatementKind::While {
                condition,
                body: Box::new(loop_body),
            },
        ));
        // Scope the loop variable: wrap in a block.
        Ok(vec![self.stmt(node, StatementKind::Block { statements })])
    }

    fn lower_switch(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<Vec<Statement>, ProjectError> {
        let file = self.file;
        if node.child_by_field_name("initializer").is_some() {
            return refuse(file, node, "`switch` initializers are unsupported");
        }
        let Some(value) = node.child_by_field_name("value") else {
            return self.lower_tagless_switch(node);
        };
        let (discriminant, discriminant_ty) = self.lower_expr(value, None)?;
        if !matches!(
            discriminant_ty.kind,
            TypeRefKind::Primitive(PrimitiveType::Integer | PrimitiveType::String)
        ) {
            return refuse(file, value, "switch on integers or strings only");
        }
        let mut cases = Vec::new();
        let mut cursor = node.walk();
        let case_nodes = node
            .named_children(&mut cursor)
            .filter(|child| matches!(child.kind(), "expression_case" | "default_case"))
            .collect::<Vec<_>>();
        for case in case_nodes {
            self.scopes.push(BTreeMap::new());
            let mut statements = Vec::new();
            let mut case_cursor = case.walk();
            let list = case
                .named_children(&mut case_cursor)
                .find(|child| child.kind() == "statement_list");
            if let Some(list) = list {
                let mut list_cursor = list.walk();
                for child in list.named_children(&mut list_cursor) {
                    if child.kind() == "fallthrough_statement" {
                        self.scopes.pop();
                        return refuse(file, child, "`fallthrough` is unsupported");
                    }
                    match self.lower_statement(child) {
                        Ok(lowered) => statements.extend(lowered),
                        Err(error) => {
                            self.scopes.pop();
                            return Err(error);
                        }
                    }
                }
            }
            self.scopes.pop();
            // Go cases never fall through; the IR's switch needs an explicit terminator.
            let terminated = statements.last().is_some_and(|last| {
                matches!(
                    last.kind,
                    StatementKind::Break | StatementKind::Return { .. } | StatementKind::Continue
                )
            });
            if !terminated {
                statements.push(self.stmt(case, StatementKind::Break));
            }
            if case.kind() == "default_case" {
                cases.push(SwitchCase {
                    test: None,
                    statements,
                });
                continue;
            }
            let values = case
                .child_by_field_name("value")
                .ok_or_else(|| ProjectError::Scan("case has no value".to_string()))?;
            let mut value_cursor = values.walk();
            let tests = values.named_children(&mut value_cursor).collect::<Vec<_>>();
            let last = tests.len().saturating_sub(1);
            for (index, test) in tests.into_iter().enumerate() {
                let (expression, ty) = self.lower_expr(test, Some(&discriminant_ty))?;
                if !same_type(&ty, &discriminant_ty) {
                    return refuse(file, test, "case value type differs from the switch value");
                }
                cases.push(SwitchCase {
                    test: Some(expression),
                    // `case 1, 2:` becomes grouped empty cases followed by the body.
                    statements: if index == last {
                        std::mem::take(&mut statements)
                    } else {
                        Vec::new()
                    },
                });
            }
        }
        Ok(vec![self.stmt(
            node,
            StatementKind::Switch {
                discriminant,
                cases,
            },
        )])
    }

    /// `switch { case cond: ... }` is an ordered if/else-if chain, so it lowers
    /// to nested `if` statements. `case a, b:` (an implicit `a || b`), a
    /// non-final `default`, `fallthrough` and `break` are refused: they would
    /// change meaning in an if chain.
    fn lower_tagless_switch(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<Vec<Statement>, ProjectError> {
        let file = self.file;
        let mut cursor = node.walk();
        let case_nodes = node
            .named_children(&mut cursor)
            .filter(|child| matches!(child.kind(), "expression_case" | "default_case"))
            .collect::<Vec<_>>();
        if case_nodes.is_empty() {
            return refuse(file, node, "empty `switch`");
        }
        let mut branches = Vec::new();
        for case in case_nodes {
            self.scopes.push(BTreeMap::new());
            let mut statements = Vec::new();
            let mut outcome = Ok(());
            let mut case_cursor = case.walk();
            if let Some(list) = case
                .named_children(&mut case_cursor)
                .find(|child| child.kind() == "statement_list")
            {
                let mut list_cursor = list.walk();
                for child in list.named_children(&mut list_cursor) {
                    if child.kind() == "fallthrough_statement" {
                        outcome = refuse(file, child, "`fallthrough` is unsupported");
                        break;
                    }
                    // Go's `break` leaves the switch; in an if chain it would
                    // leave an enclosing loop instead.
                    if contains_kind(child, "break_statement") {
                        outcome = refuse(
                            file,
                            child,
                            "`break` inside a tagless `switch` is unsupported",
                        );
                        break;
                    }
                    match self.lower_statement(child) {
                        Ok(lowered) => statements.extend(lowered),
                        Err(error) => {
                            outcome = Err(error);
                            break;
                        }
                    }
                }
            }
            self.scopes.pop();
            outcome?;
            let condition = if case.kind() == "default_case" {
                None
            } else {
                let values = case
                    .child_by_field_name("value")
                    .ok_or_else(|| ProjectError::Scan("case has no value".to_string()))?;
                let mut value_cursor = values.walk();
                let tests = values.named_children(&mut value_cursor).collect::<Vec<_>>();
                let [test] = tests.as_slice() else {
                    return refuse(
                        file,
                        case,
                        "tagless `switch` supports one condition per case",
                    );
                };
                Some(self.lower_condition(*test)?)
            };
            branches.push((
                condition,
                self.stmt(case, StatementKind::Block { statements }),
            ));
        }
        // Build the ordered chain from the last branch backwards.
        let mut tail: Option<Statement> = None;
        for (condition, body) in branches.into_iter().rev() {
            match condition {
                Some(condition) => {
                    tail = Some(self.stmt(
                        node,
                        StatementKind::If {
                            condition,
                            then_branch: Box::new(body),
                            else_branch: tail.map(Box::new),
                        },
                    ));
                }
                None => {
                    if tail.is_some() {
                        return refuse(
                            file,
                            node,
                            "`default` must be the last case of a tagless `switch`",
                        );
                    }
                    tail = Some(body);
                }
            }
        }
        Ok(tail.into_iter().collect())
    }
}

fn contains_kind(node: tree_sitter::Node<'_>, kind: &str) -> bool {
    if node.kind() == kind {
        return true;
    }
    let mut cursor = node.walk();
    let found = node
        .children(&mut cursor)
        .any(|child| contains_kind(child, kind));
    found
}

fn parse_sources(sources: &[(String, Vec<u8>)]) -> Result<Vec<GoFile>, ProjectError> {
    if sources.len() > MAX_FILES {
        return Err(ProjectError::Scan(format!(
            "Go input exceeds the {MAX_FILES} file limit"
        )));
    }
    let mut files = Vec::new();
    for (path, source) in sources {
        if !path.ends_with(".go") || path.ends_with("_test.go") {
            continue;
        }
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_go::LANGUAGE.into())
            .map_err(|error| ProjectError::Scan(error.to_string()))?;
        // Re-parse incrementally from this file's previous tree when cached.
        let tree = crate::parse_with_cached_tree(&mut parser, "go", path, source)
            .ok_or_else(|| ProjectError::Scan("Tree-sitter produced no syntax tree".to_string()))?;
        if crate::syntax_depth_exceeded(tree.root_node()) {
            return Err(ProjectError::Unsupported(format!(
                "Go nesting deeper than {} levels is unsupported: {path}",
                crate::MAX_SYNTAX_DEPTH
            )));
        }
        if tree.root_node().has_error() {
            return Err(ProjectError::Scan(format!(
                "Go syntax errors block semantic extraction: {path}"
            )));
        }
        files.push(GoFile {
            path: path.clone(),
            source: source.clone(),
            tree,
        });
    }
    Ok(files)
}

/// First pass: struct names (so pointer types resolve), then signatures.
fn collect_package(files: &[GoFile]) -> Result<Package, ProjectError> {
    let mut package = Package::default();
    let mut package_names = BTreeSet::new();
    // Struct names first.
    for file in files {
        let root = file.tree.root_node();
        let mut cursor = root.walk();
        for item in root.named_children(&mut cursor) {
            match item.kind() {
                "package_clause" => {
                    package_names.insert(text(file, item).to_string());
                }
                "import_declaration" => {
                    return refuse(
                        file,
                        item,
                        "imports are unsupported (single self-contained package)",
                    )
                }
                "type_declaration" => {
                    let mut specs = item.walk();
                    for spec in item.named_children(&mut specs) {
                        if spec.kind() != "type_spec" {
                            return refuse(file, spec, "type aliases are unsupported");
                        }
                        let name = text(file, spec.child_by_field_name("name").expect("type name"));
                        let ty = spec.child_by_field_name("type").expect("type body");
                        if ty.kind() != "struct_type" {
                            return refuse(file, spec, "only struct types can be declared");
                        }
                        let id = declaration_id(&module_id(&file.path), "class", name);
                        if package
                            .structs
                            .insert(
                                name.to_string(),
                                StructInfo {
                                    id,
                                    fields: Vec::new(),
                                    methods: BTreeMap::new(),
                                },
                            )
                            .is_some()
                        {
                            return refuse(file, spec, format!("type `{name}` is declared twice"));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if package_names.len() > 1 {
        return Err(ProjectError::Unsupported(
            "several Go packages in one conversion are unsupported".to_string(),
        ));
    }
    // Struct fields (they may reference other structs through pointers).
    let mut fields_by_struct: BTreeMap<String, Vec<(String, TypeRef)>> = BTreeMap::new();
    for file in files {
        let root = file.tree.root_node();
        let mut cursor = root.walk();
        for item in root.named_children(&mut cursor) {
            if item.kind() != "type_declaration" {
                continue;
            }
            let mut specs = item.walk();
            for spec in item.named_children(&mut specs) {
                let name = text(file, spec.child_by_field_name("name").expect("type name"));
                let body = spec.child_by_field_name("type").expect("type body");
                let mut fields = Vec::new();
                let mut body_cursor = body.walk();
                for list in body.named_children(&mut body_cursor) {
                    let mut list_cursor = list.walk();
                    for field in list.named_children(&mut list_cursor) {
                        if field.kind() != "field_declaration" {
                            continue;
                        }
                        let ty = field
                            .child_by_field_name("type")
                            .ok_or_else(|| ProjectError::Scan("field has no type".to_string()))?;
                        let ty = lower_type(file, ty, &package)?;
                        let mut names = field.walk();
                        let mut any = false;
                        for field_name in field.children_by_field_name("name", &mut names) {
                            any = true;
                            let field_name = text(file, field_name).to_string();
                            if fields.iter().any(|(existing, _)| existing == &field_name) {
                                return refuse(
                                    file,
                                    field,
                                    format!("duplicate field `{field_name}`"),
                                );
                            }
                            fields.push((field_name, ty.clone()));
                        }
                        if !any {
                            return refuse(file, field, "embedded fields are unsupported");
                        }
                    }
                }
                fields_by_struct.insert(name.to_string(), fields);
            }
        }
    }
    for (name, fields) in fields_by_struct {
        if let Some(info) = package.structs.get_mut(&name) {
            info.fields = fields;
        }
    }
    // Constants and function/method signatures.
    for file in files {
        let module = module_id(&file.path);
        let root = file.tree.root_node();
        let mut cursor = root.walk();
        for item in root.named_children(&mut cursor) {
            match item.kind() {
                "const_declaration" => {
                    let mut specs = item.walk();
                    for spec in item.named_children(&mut specs) {
                        if spec.kind() != "const_spec" {
                            continue;
                        }
                        let mut names = spec.walk();
                        let names = spec
                            .children_by_field_name("name", &mut names)
                            .collect::<Vec<_>>();
                        let [name_node] = names.as_slice() else {
                            return refuse(file, spec, "declare one constant per `const`");
                        };
                        let name = text(file, *name_node).to_string();
                        let ty = match spec.child_by_field_name("type") {
                            Some(ty) => lower_type(file, ty, &package)?,
                            None => {
                                return refuse(
                                    file,
                                    spec,
                                    "package constants need an explicit type (untyped constants are not modeled)",
                                )
                            }
                        };
                        let id = declaration_id(&module, "variable", &name);
                        package.constants.insert(name, (id, ty));
                    }
                }
                "function_declaration" => {
                    let name =
                        text(file, item.child_by_field_name("name").expect("name")).to_string();
                    let signature = signature_of(file, item, &package, &module, &name, None)?;
                    if package.functions.insert(name.clone(), signature).is_some() {
                        return refuse(file, item, format!("function `{name}` is declared twice"));
                    }
                }
                "method_declaration" => {
                    let name =
                        text(file, item.child_by_field_name("name").expect("name")).to_string();
                    let (struct_name, _) = receiver_of(file, item, &package)?;
                    let class_id = package.structs[&struct_name].id.clone();
                    let signature =
                        signature_of(file, item, &package, &module, &name, Some(&class_id))?;
                    let info = package.structs.get_mut(&struct_name).expect("known struct");
                    if info.methods.insert(name.clone(), signature).is_some() {
                        return refuse(file, item, format!("method `{name}` is declared twice"));
                    }
                }
                "var_declaration" => {
                    return refuse(
                        file,
                        item,
                        "package-level `var` is unsupported; use typed `const`",
                    )
                }
                _ => {}
            }
        }
    }
    Ok(package)
}

fn receiver_of(
    file: &GoFile,
    method: tree_sitter::Node<'_>,
    package: &Package,
) -> Result<(String, String), ProjectError> {
    let receiver = method
        .child_by_field_name("receiver")
        .ok_or_else(|| ProjectError::Scan("method has no receiver".to_string()))?;
    let entries = parameter_entries(file, receiver)?;
    let [(name, ty)] = entries.as_slice() else {
        return refuse(file, receiver, "methods need exactly one named receiver");
    };
    if ty.kind() != "pointer_type" {
        return refuse(
            file,
            *ty,
            "value receivers copy the struct in Go; use a pointer receiver `(s *T)`",
        );
    }
    let inner = ty.named_child(0).expect("pointer element");
    let struct_name = text(file, inner).to_string();
    if !package.structs.contains_key(&struct_name) {
        return refuse(file, inner, "receiver must be a package struct");
    }
    Ok((struct_name, text(file, *name).to_string()))
}

fn signature_of(
    file: &GoFile,
    node: tree_sitter::Node<'_>,
    package: &Package,
    module: &str,
    name: &str,
    class_id: Option<&str>,
) -> Result<FunctionSig, ProjectError> {
    let list = node
        .child_by_field_name("parameters")
        .ok_or_else(|| ProjectError::Scan("function has no parameters".to_string()))?;
    let mut parameters = Vec::new();
    for (_, ty) in parameter_entries(file, list)? {
        parameters.push(lower_type(file, ty, package)?);
    }
    let result = result_type(file, node, package)?;
    let id = match class_id {
        Some(class_id) => format!("{class_id}::member::{name}"),
        None => declaration_id(module, "function", name),
    };
    Ok(FunctionSig {
        id,
        parameters,
        result,
    })
}

fn lower_function(
    file: &GoFile,
    node: tree_sitter::Node<'_>,
    package: &Package,
    id: &str,
    this: Option<(&str, TypeRef)>,
) -> Result<FunctionDeclaration, ProjectError> {
    let list = node
        .child_by_field_name("parameters")
        .ok_or_else(|| ProjectError::Scan("function has no parameters".to_string()))?;
    let result = result_type(file, node, package)?;
    let mut lowering = Lowering {
        file,
        package,
        function_id: id.to_string(),
        result: result.clone(),
        scopes: vec![BTreeMap::new()],
        next_local: 0,
        ids: std::cell::Cell::new(0),
    };
    let mut parameters = Vec::new();
    for (name_node, ty_node) in parameter_entries(file, list)? {
        let name = text(file, name_node).to_string();
        let ty = lower_type(file, ty_node, package)?;
        let parameter_id = format!("{id}::param::{name}");
        lowering
            .scopes
            .last_mut()
            .expect("function scope")
            .insert(name.clone(), (parameter_id.clone(), ty.clone()));
        parameters.push(Parameter {
            id: parameter_id,
            name,
            span: span_of(file, name_node),
            ty,
        });
    }
    if let Some((receiver_name, receiver_ty)) = this {
        let this_id = format!("{id}::this");
        lowering.scopes.last_mut().expect("function scope").insert(
            receiver_name.to_string(),
            (this_id.clone(), receiver_ty.clone()),
        );
        parameters.push(Parameter {
            id: this_id,
            name: "this".to_string(),
            span: receiver_ty.span.clone(),
            ty: receiver_ty,
        });
    }
    let body = node
        .child_by_field_name("body")
        .ok_or_else(|| ProjectError::Scan("function has no body".to_string()))?;
    let body = lowering.block_in_current_scope(body)?;
    Ok(FunctionDeclaration {
        async_: false,
        type_parameters: Vec::new(),
        parameters,
        return_type: result,
        body: Some(body),
    })
}

fn lower_struct(
    file: &GoFile,
    spec: tree_sitter::Node<'_>,
    package: &Package,
    name: &str,
    methods: Vec<ClassMember>,
) -> Result<Declaration, ProjectError> {
    let info = &package.structs[name];
    let class_id = info.id.clone();
    let mut members = Vec::new();
    for (field, ty) in &info.fields {
        members.push(ClassMember {
            id: format!("{class_id}::field::{field}"),
            name: field.clone(),
            span: span_of(file, spec),
            visibility: Visibility::Public,
            kind: ClassMemberKind::Field {
                ty: ty.clone(),
                optional: false,
            },
        });
    }
    let this_type = TypeRef {
        span: span_of(file, spec),
        kind: TypeRefKind::Named(class_id.clone()),
    };
    let constructor_id = format!("{class_id}::member::constructor");
    let mut parameters = info
        .fields
        .iter()
        .map(|(field, ty)| Parameter {
            id: format!("{constructor_id}::param::{field}"),
            name: field.clone(),
            span: span_of(file, spec),
            ty: ty.clone(),
        })
        .collect::<Vec<_>>();
    parameters.push(Parameter {
        id: format!("{constructor_id}::this"),
        name: "this".to_string(),
        span: span_of(file, spec),
        ty: this_type,
    });
    members.push(ClassMember {
        id: constructor_id.clone(),
        name: "constructor".to_string(),
        span: span_of(file, spec),
        visibility: Visibility::Public,
        kind: ClassMemberKind::Constructor(FunctionDeclaration {
            async_: false,
            type_parameters: Vec::new(),
            parameters,
            return_type: primitive(file, spec, PrimitiveType::Unit),
            body: Some(Statement {
                id: format!("{constructor_id}::body"),
                span: span_of(file, spec),
                kind: StatementKind::Block {
                    statements: Vec::new(),
                },
            }),
        }),
    });
    members.extend(methods);
    Ok(Declaration {
        id: class_id,
        name: name.to_string(),
        span: span_of(file, spec),
        kind: DeclarationKind::Class(Box::new(ClassDeclaration {
            abstract_: false,
            type_parameters: Vec::new(),
            extends: Vec::new(),
            implements: Vec::new(),
            members,
        })),
    })
}

pub fn extract_go_semantic_ir(sources: &[(String, Vec<u8>)]) -> Result<SemanticIr, ProjectError> {
    let files = parse_sources(sources)?;
    if files.is_empty() {
        return Err(ProjectError::Scan(
            "no Go source files were provided".to_string(),
        ));
    }
    let package = collect_package(&files)?;
    // Methods per (file, struct) so each class is emitted in the file declaring it.
    // Methods grouped by owning struct in one pass over every file (linear, not per struct).
    let mut methods_by_struct: BTreeMap<String, Vec<ClassMember>> = BTreeMap::new();
    for other in &files {
        let other_root = other.tree.root_node();
        let mut other_cursor = other_root.walk();
        for method in other_root.named_children(&mut other_cursor) {
            if method.kind() != "method_declaration" {
                continue;
            }
            let (name, receiver_name) = receiver_of(other, method, &package)?;
            let method_name =
                text(other, method.child_by_field_name("name").expect("name")).to_string();
            let class_id = package.structs[&name].id.clone();
            let member_id = format!("{class_id}::member::{method_name}");
            let this_type = TypeRef {
                span: span_of(other, method),
                kind: TypeRefKind::Named(class_id),
            };
            let function = lower_function(
                other,
                method,
                &package,
                &member_id,
                Some((&receiver_name, this_type)),
            )?;
            methods_by_struct
                .entry(name)
                .or_default()
                .push(ClassMember {
                    id: member_id,
                    name: method_name,
                    span: span_of(other, method),
                    visibility: Visibility::Public,
                    kind: ClassMemberKind::Method(function),
                });
        }
    }
    let mut modules = Vec::new();
    for file in &files {
        let module = module_id(&file.path);
        let root = file.tree.root_node();
        let mut declarations = Vec::new();
        let mut cursor = root.walk();
        let items = root.named_children(&mut cursor).collect::<Vec<_>>();
        // Methods may live in any file; collect all and attach to the owning struct below.
        for item in &items {
            match item.kind() {
                "function_declaration" => {
                    let name = text(file, item.child_by_field_name("name").expect("name"));
                    let id = declaration_id(&module, "function", name);
                    let function = lower_function(file, *item, &package, &id, None)?;
                    declarations.push(Declaration {
                        id,
                        name: name.to_string(),
                        span: span_of(file, *item),
                        kind: DeclarationKind::Function(Box::new(function)),
                    });
                }
                "const_declaration" => {
                    let mut specs = item.walk();
                    for spec in item.named_children(&mut specs) {
                        if spec.kind() != "const_spec" {
                            continue;
                        }
                        let name_node = spec.child_by_field_name("name").expect("const name");
                        let name = text(file, name_node).to_string();
                        let (id, ty) = package.constants[&name].clone();
                        let value = spec
                            .child_by_field_name("value")
                            .and_then(|list| list.named_child(0))
                            .ok_or_else(|| ProjectError::Scan("const has no value".to_string()))?;
                        let mut lowering = Lowering {
                            file,
                            package: &package,
                            function_id: id.clone(),
                            result: ty.clone(),
                            scopes: vec![BTreeMap::new()],
                            next_local: 0,
                            ids: std::cell::Cell::new(0),
                        };
                        if !matches!(
                            value.kind(),
                            "int_literal"
                                | "float_literal"
                                | "interpreted_string_literal"
                                | "raw_string_literal"
                                | "true"
                                | "false"
                        ) && !(value.kind() == "unary_expression"
                            && text(file, value).starts_with('-'))
                        {
                            return refuse(file, value, "constants need a literal initializer");
                        }
                        let (initializer, value_ty) = lowering.lower_expr(value, Some(&ty))?;
                        if !same_type(&value_ty, &ty) {
                            return refuse(file, value, "constant value does not match its type");
                        }
                        declarations.push(Declaration {
                            id,
                            name,
                            span: span_of(file, spec),
                            kind: DeclarationKind::Variable(VariableDeclaration {
                                ty,
                                mutable: false,
                                initializer: Some(initializer),
                            }),
                        });
                    }
                }
                "type_declaration" => {
                    let mut specs = item.walk();
                    for spec in item.named_children(&mut specs) {
                        let name =
                            text(file, spec.child_by_field_name("name").expect("name")).to_string();
                        let methods = methods_by_struct.remove(&name).unwrap_or_default();
                        declarations.push(lower_struct(file, spec, &package, &name, methods)?);
                    }
                }
                _ => {}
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
            source_language: "go".to_string(),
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
            "Go frontend produced invalid semantic IR: {messages}"
        )));
    }
    Ok(ir)
}

pub fn read_go_sources(path: &std::path::Path) -> Result<Vec<(String, Vec<u8>)>, ProjectError> {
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
                "Go scan exceeds the {MAX_FILES} directory-entry limit"
            )));
        }
        let entry = entry.map_err(|error| ProjectError::Scan(error.to_string()))?;
        if entry.file_type().is_symlink() || !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if !name.ends_with(".go") || name.ends_with("_test.go") {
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
