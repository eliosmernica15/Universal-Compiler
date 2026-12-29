//! Bounded C#-to-semantic-IR frontend.
//!
//! C# is parsed with the MIT-licensed Tree-sitter C# grammar; no .NET
//! runtime is invoked. The accepted subset is the part whose meaning
//! survives the Python, Rust and Go backends unchanged:
//!
//! * `using` directives (skipped) and classes with static methods and
//!   `const` fields (instance fields, constructors, properties and
//!   instance methods are refused),
//! * types `void`, `int`/`long` (and unsigned spellings), `double`,
//!   `bool` and `string` (including `var` locals inferred from a typed
//!   initializer),
//! * typed locals with initializers, `=`, `+=`, `-=`, `*=`, `/=` and
//!   `%=`, `++`/`--` as statements or loop updates, `if`/`else`,
//!   `while`, three-clause `for`, `return`, `break`, `continue`,
//! * arithmetic, comparison, `&&`, `||` and `!` over matching operand
//!   types, string concatenation with `+`, calls to static methods
//!   (qualified `Class.Method(...)` or unqualified; method names are
//!   unique across the project in this subset), `const` field reads
//!   (plain or `Class.Name`), arrow-bodied methods and `?:`
//!   expressions.
//!
//! Everything else (namespaces, structs, records, interfaces, enums,
//! generics, instance members, properties, events, `ref`/`out`
//! parameters, arrays, `float`/`char`/`object`, casts, `switch`, `goto`,
//! integer division, string comparison, mixed int/float operands and
//! calls to undefined methods) is refused with file, line, column and a
//! reason. C# integers wrap on overflow while the backends fail loudly;
//! programs that stay in range behave identically.

use std::collections::{BTreeMap, BTreeSet};
use universal_core::{
    BinaryOperator, Declaration, DeclarationKind, Expression, ExpressionKind, FunctionDeclaration,
    LiteralValue, LocalBinding, Parameter, PrimitiveType, SemanticIr, SemanticIrMetadata,
    SemanticModule, SourceSpan, Statement, StatementKind, TypeRef, TypeRefKind, UnaryOperator,
    VariableDeclaration, SEMANTIC_IR_SCHEMA_VERSION, SEMANTIC_IR_VERSION,
};

use crate::ProjectError;

const MAX_FILES: usize = 500_000;

struct CsFile {
    path: String,
    source: Vec<u8>,
    tree: tree_sitter::Tree,
}

fn span_of(file: &CsFile, node: tree_sitter::Node<'_>) -> SourceSpan {
    SourceSpan {
        source_id: file.path.clone(),
        start_byte: node.start_byte() as u64,
        end_byte: node.end_byte() as u64,
    }
}

fn refuse<T>(
    file: &CsFile,
    node: tree_sitter::Node<'_>,
    message: impl AsRef<str>,
) -> Result<T, ProjectError> {
    let position = node.start_position();
    Err(ProjectError::Unsupported(format!(
        "unsupported C# construct in {}:{}:{}: {}",
        file.path,
        position.row + 1,
        position.column + 1,
        message.as_ref()
    )))
}

fn text<'a>(file: &'a CsFile, node: tree_sitter::Node<'_>) -> &'a str {
    node.utf8_text(&file.source).unwrap_or("").trim()
}

fn raw_text<'a>(file: &'a CsFile, node: tree_sitter::Node<'_>) -> &'a str {
    node.utf8_text(&file.source).unwrap_or("")
}

fn module_id(path: &str) -> String {
    format!("module::{path}")
}

fn declaration_id(module: &str, kind: &str, name: &str) -> String {
    format!("{module}::{kind}::{name}")
}

fn primitive(file: &CsFile, node: tree_sitter::Node<'_>, kind: PrimitiveType) -> TypeRef {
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

fn modifiers_of(node: tree_sitter::Node<'_>, file: &CsFile) -> Vec<String> {
    named_children(node)
        .iter()
        .filter(|child| child.kind() == "modifier")
        .map(|child| text(file, *child).to_string())
        .collect()
}

fn lower_type(file: &CsFile, node: tree_sitter::Node<'_>) -> Result<TypeRef, ProjectError> {
    match node.kind() {
        "predefined_type" => {
            let kind = match text(file, node) {
                "void" => PrimitiveType::Unit,
                "int" | "long" | "uint" | "ulong" | "nint" | "nuint" => PrimitiveType::Integer,
                "double" => PrimitiveType::Float,
                "bool" => PrimitiveType::Boolean,
                "string" => PrimitiveType::String,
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

#[derive(Clone)]
struct FnSig {
    id: String,
    class_name: String,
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
    constants: BTreeMap<String, BTreeMap<String, ConstDef>>,
    param_names: BTreeMap<String, Vec<(String, SourceSpan)>>,
    class_names: BTreeSet<String>,
}

fn literal_of(
    file: &CsFile,
    node: tree_sitter::Node<'_>,
) -> Result<(LiteralValue, TypeRef), ProjectError> {
    match node.kind() {
        "integer_literal" => {
            let raw = text(file, node).trim_end_matches(['u', 'U', 'l', 'L']);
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
                Err(_) => refuse(file, node, format!("invalid integer literal `{raw}`")),
            }
        }
        "real_literal" => {
            let raw = text(file, node);
            if raw.ends_with(['f', 'F', 'm', 'M']) {
                return refuse(
                    file,
                    node,
                    "float/decimal literals are unsupported (use double)",
                );
            }
            let cleaned = raw.trim_end_matches(['d', 'D']);
            if cleaned.parse::<f64>().is_err() {
                return refuse(file, node, format!("invalid real literal `{raw}`"));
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
                    "string_literal_content" => value.push_str(raw_text(file, child)),
                    "escape_sequence" => {
                        let escaped = raw_text(file, child);
                        match escaped {
                            "\\n" => value.push('\n'),
                            "\\r" => value.push('\r'),
                            "\\t" => value.push('\t'),
                            "\\0" => value.push('\0'),
                            "\\\\" => value.push('\\'),
                            "\\\"" => value.push('"'),
                            "\\'" => value.push('\''),
                            "\\u" => {
                                return refuse(
                                    file,
                                    child,
                                    "unicode escapes in strings are unsupported",
                                )
                            }
                            _ => {
                                return refuse(
                                    file,
                                    child,
                                    format!("unsupported string escape `{escaped}`"),
                                )
                            }
                        }
                    }
                    _ => return refuse(file, child, "unsupported string literal part"),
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
    file: &CsFile,
    class_name: &str,
    node: tree_sitter::Node<'_>,
    project: &mut Project,
) -> Result<(), ProjectError> {
    let module = module_id(&file.path);
    let modifiers = modifiers_of(node, file);
    if !modifiers.iter().any(|m| m == "static") {
        return refuse(
            file,
            node,
            "only static methods are supported in this subset",
        );
    }
    let name_node = node
        .child_by_field_name("name")
        .ok_or_else(|| ProjectError::Scan("method declaration has no name".into()))?;
    if name_node.kind() != "identifier" {
        return refuse(file, name_node, "unsupported method name");
    }
    let name = text(file, name_node).to_string();
    let returns_node = node
        .child_by_field_name("returns")
        .ok_or_else(|| ProjectError::Scan("method declaration has no return type".into()))?;
    let result = lower_type(file, returns_node)?;
    let params_node = node
        .child_by_field_name("parameters")
        .ok_or_else(|| ProjectError::Scan("method declaration has no parameters".into()))?;
    let mut parameters = Vec::new();
    let mut param_names = Vec::new();
    for param in named_children(params_node) {
        if is_comment(param) {
            continue;
        }
        if param.kind() != "parameter" {
            return refuse(file, param, "unsupported parameter construct");
        }
        if let Some(modifier) = modifiers_of(param, file).into_iter().next() {
            return refuse(
                file,
                param,
                format!("parameter modifier `{modifier}` is unsupported"),
            );
        }
        let ptype_node = param
            .child_by_field_name("type")
            .ok_or_else(|| ProjectError::Scan("parameter has no type".into()))?;
        let pname_node = param
            .child_by_field_name("name")
            .ok_or_else(|| ProjectError::Scan("parameter has no name".into()))?;
        if pname_node.kind() != "identifier" {
            return refuse(file, pname_node, "unsupported parameter name");
        }
        parameters.push(lower_type(file, ptype_node)?);
        param_names.push((
            text(file, pname_node).to_string(),
            span_of(file, pname_node),
        ));
    }
    let id = declaration_id(&module, "function", &name);
    if project
        .functions
        .insert(
            name.clone(),
            FnSig {
                id,
                class_name: class_name.to_string(),
                parameters,
                result,
            },
        )
        .is_some()
    {
        return refuse(
            file,
            name_node,
            format!("duplicate method definition `{name}`"),
        );
    }
    project.param_names.insert(name.clone(), param_names);
    Ok(())
}

fn collect_class(
    file: &CsFile,
    node: tree_sitter::Node<'_>,
    project: &mut Project,
) -> Result<(), ProjectError> {
    let module = module_id(&file.path);
    let name_node = node
        .child_by_field_name("name")
        .ok_or_else(|| ProjectError::Scan("class declaration has no name".into()))?;
    let class_name = text(file, name_node).to_string();
    if !project.class_names.insert(class_name.clone()) {
        return refuse(file, name_node, format!("duplicate class `{class_name}`"));
    }
    let body = node
        .child_by_field_name("body")
        .ok_or_else(|| ProjectError::Scan("class declaration has no body".into()))?;
    for member in named_children(body) {
        match member.kind() {
            "comment" => {}
            "field_declaration" => {
                let modifiers = modifiers_of(member, file);
                if !modifiers.iter().any(|m| m == "const") {
                    return refuse(
                        file,
                        member,
                        "only const fields are supported in this subset",
                    );
                }
                let var_decl = named_children(member)
                    .into_iter()
                    .find(|child| child.kind() == "variable_declaration")
                    .ok_or_else(|| ProjectError::Scan("field has no declaration".into()))?;
                let type_node = var_decl
                    .child_by_field_name("type")
                    .ok_or_else(|| ProjectError::Scan("field has no type".into()))?;
                let ty = lower_type(file, type_node)?;
                let declarators: Vec<_> = named_children(var_decl)
                    .into_iter()
                    .filter(|child| child.kind() == "variable_declarator")
                    .collect();
                if declarators.len() != 1 {
                    return refuse(
                        file,
                        member,
                        "only single-variable const fields are supported",
                    );
                }
                let declarator = declarators[0];
                let const_name_node = declarator
                    .child_by_field_name("name")
                    .ok_or_else(|| ProjectError::Scan("const declarator has no name".into()))?;
                let value_node = named_children(declarator)
                    .into_iter()
                    .last()
                    .ok_or_else(|| ProjectError::Scan("const declarator has no value".into()))?;
                let (value, value_ty) = literal_of(file, value_node)?;
                if !same_kind(&ty, &value_ty) {
                    return refuse(
                        file,
                        value_node,
                        "const initializer type does not match its type",
                    );
                }
                let const_name = text(file, const_name_node).to_string();
                let entry = project.constants.entry(class_name.clone()).or_default();
                if entry
                    .insert(
                        const_name.clone(),
                        ConstDef {
                            id: declaration_id(
                                &module,
                                "variable",
                                &format!("{class_name}::{const_name}"),
                            ),
                            ty,
                            value,
                            span: span_of(file, value_node),
                        },
                    )
                    .is_some()
                {
                    return refuse(
                        file,
                        const_name_node,
                        format!("duplicate const definition `{const_name}`"),
                    );
                }
            }
            "method_declaration" => signature_of(file, &class_name, member, project)?,
            kind => return refuse(file, member, format!("unsupported class member `{kind}`")),
        }
    }
    Ok(())
}

fn collect_project(files: &[CsFile]) -> Result<Project, ProjectError> {
    let mut project = Project::default();
    for file in files {
        for item in named_children(file.tree.root_node()) {
            match item.kind() {
                "comment" | "using_directive" => {}
                "class_declaration" => collect_class(file, item, &mut project)?,
                kind => {
                    return refuse(
                        file,
                        item,
                        format!("unsupported top-level construct `{kind}`"),
                    )
                }
            }
        }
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
    file: &'a CsFile,
    project: &'a Project,
    class_name: String,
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
        self.project
            .constants
            .get(&self.class_name)
            .and_then(|constants| constants.get(name))
            .map(|constant| Binding {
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
                format!("method `{name}` used as a value is unsupported"),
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
                    refuse(self.file, node, "operator % needs two integer operands")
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
                        format!("operator {operator} needs boolean operands"),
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

    fn update_parts<'t>(
        &self,
        node: tree_sitter::Node<'t>,
    ) -> Result<(Binding, BinaryOperator, tree_sitter::Node<'t>), ProjectError> {
        let argument = named_children(node)
            .into_iter()
            .next()
            .ok_or_else(|| ProjectError::Scan("update expression has no argument".into()))?;
        if argument.kind() != "identifier" {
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
        let operator = (0..node.child_count())
            .filter_map(|index| node.child(index))
            .find(|child| matches!(text(self.file, *child), "++" | "--"))
            .ok_or_else(|| ProjectError::Scan("update expression has no operator".into()))?;
        let op = match text(self.file, operator) {
            "++" => BinaryOperator::Add,
            "--" => BinaryOperator::Subtract,
            other => {
                return refuse(
                    self.file,
                    operator,
                    format!("unsupported update operator `{other}`"),
                )
            }
        };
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
            "identifier" => self.typed_identifier(node),
            "integer_literal" | "real_literal" | "string_literal" | "true" | "false" => {
                let (value, ty) = literal_of(self.file, node)?;
                Ok((self.expr(node, ExpressionKind::Literal { value }), ty))
            }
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
            "prefix_unary_expression" => {
                let operand_node = named_children(node)
                    .into_iter()
                    .next()
                    .ok_or_else(|| ProjectError::Scan("unary expression has no operand".into()))?;
                let mut cursor = node.walk();
                let operator_node = node
                    .children(&mut cursor)
                    .find(|child| child.child_count() == 0 && !operand_node.eq(child))
                    .ok_or_else(|| ProjectError::Scan("unary expression has no operator".into()))?;
                let operator = text(self.file, operator_node).to_string();
                match operator.as_str() {
                    "++" | "--" => refuse(
                        self.file,
                        node,
                        "++/-- are supported as statements and loop updates, not nested expressions",
                    ),
                    _ => {
                        let (operand, ty) = self.expression(operand_node)?;
                        match operator.as_str() {
                            "!" => {
                                if !is_boolean(&ty) {
                                    return refuse(
                                        self.file,
                                        node,
                                        "operator ! needs a boolean operand",
                                    );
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
                                    return refuse(
                                        self.file,
                                        node,
                                        "unary - needs a numeric operand",
                                    );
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
                                    return refuse(
                                        self.file,
                                        node,
                                        "unary + needs a numeric operand",
                                    );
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
                }
            }
            "invocation_expression" => {
                let function_node = node.child_by_field_name("function").ok_or_else(|| {
                    ProjectError::Scan("invocation expression has no callee".into())
                })?;
                let method_name = match function_node.kind() {
                    "identifier" => text(self.file, function_node).to_string(),
                    "member_access_expression" => {
                        let class_node = function_node
                            .child_by_field_name("expression")
                            .ok_or_else(|| {
                                ProjectError::Scan("member access has no target".into())
                            })?;
                        if class_node.kind() != "identifier"
                            || !self
                                .project
                                .class_names
                                .contains(text(self.file, class_node))
                        {
                            return refuse(
                                self.file,
                                function_node,
                                "only direct static method calls (Name(...) or Class.Name(...)) are supported",
                            );
                        }
                        let member_node =
                            function_node.child_by_field_name("name").ok_or_else(|| {
                                ProjectError::Scan("member access has no member".into())
                            })?;
                        let member = text(self.file, member_node).to_string();
                        match self.project.functions.get(&member) {
                            Some(sig) if sig.class_name == text(self.file, class_node) => member,
                            _ => {
                                return refuse(
                                    self.file,
                                    function_node,
                                    format!(
                                        "call to undefined static method `{}` on `{}`",
                                        member,
                                        text(self.file, class_node)
                                    ),
                                )
                            }
                        }
                    }
                    _ => {
                        return refuse(
                            self.file,
                            function_node,
                            "only direct static method calls are supported",
                        )
                    }
                };
                let sig = self.project.functions.get(&method_name).ok_or_else(|| {
                    ProjectError::Unsupported(format!(
                        "unsupported C# construct in {}:{}:{}: call to undefined method `{method_name}`",
                        self.file.path,
                        function_node.start_position().row + 1,
                        function_node.start_position().column + 1
                    ))
                })?;
                let arguments_node = node.child_by_field_name("arguments").ok_or_else(|| {
                    ProjectError::Scan("invocation expression has no arguments".into())
                })?;
                let arg_nodes: Vec<_> = named_children(arguments_node)
                    .into_iter()
                    .filter(|child| child.kind() == "argument")
                    .collect();
                if arg_nodes.len() != sig.parameters.len() {
                    return refuse(
                        self.file,
                        node,
                        format!(
                            "method `{method_name}` takes {} argument(s) but {} were given",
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
            "member_access_expression" => {
                let class_node = node
                    .child_by_field_name("expression")
                    .ok_or_else(|| ProjectError::Scan("member access has no target".into()))?;
                let member_node = node
                    .child_by_field_name("name")
                    .ok_or_else(|| ProjectError::Scan("member access has no member".into()))?;
                if class_node.kind() == "identifier" {
                    if let Some(constants) = self.project.constants.get(text(self.file, class_node))
                    {
                        if let Some(def) = constants.get(text(self.file, member_node)) {
                            return Ok((
                                self.expr(
                                    node,
                                    ExpressionKind::Identifier {
                                        declaration_id: def.id.clone(),
                                    },
                                ),
                                def.ty.clone(),
                            ));
                        }
                    }
                }
                refuse(
                    self.file,
                    node,
                    "only static const field reads (Class.Name) are supported as member access",
                )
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
                        "conditional expression needs a boolean condition",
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
            "postfix_unary_expression" => refuse(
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
                format!("{what} condition must be boolean (compare explicitly)"),
            );
        }
        Ok(expr)
    }

    fn statement(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        let id = self.fresh(node.kind());
        match node.kind() {
            "block" => self.block(node),
            "local_declaration_statement" => {
                let is_const = modifiers_of(node, self.file)
                    .iter()
                    .any(|modifier| modifier == "const");
                let var_decl = named_children(node)
                    .into_iter()
                    .find(|child| child.kind() == "variable_declaration")
                    .ok_or_else(|| {
                        ProjectError::Scan("local declaration has no variable declaration".into())
                    })?;
                self.local_declaration(var_decl, is_const)
            }
            "expression_statement" => {
                let inner = named_children(node).into_iter().next();
                let kind = match inner {
                    None => StatementKind::Block {
                        statements: Vec::new(),
                    },
                    Some(child) if child.kind() == "assignment_expression" => {
                        return self.assignment_statement(child)
                    }
                    Some(child)
                        if child.kind() == "postfix_unary_expression"
                            || child.kind() == "prefix_unary_expression" =>
                    {
                        let has_update_operator = (0..child.child_count()).any(|index| {
                            child
                                .child(index)
                                .is_some_and(|grand| matches!(text(self.file, grand), "++" | "--"))
                        });
                        if !has_update_operator {
                            let (expression, _) = self.expression(child)?;
                            StatementKind::Expression { expression }
                        } else {
                            return self.update_statement(child);
                        }
                    }
                    Some(child) => {
                        let (expression, _) = self.expression(child)?;
                        StatementKind::Expression { expression }
                    }
                };
                Ok(Statement {
                    id,
                    span: span_of(self.file, node),
                    kind,
                })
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
                        return refuse(self.file, child, "void method must not return a value")
                    }
                    (false, None) => {
                        return refuse(self.file, node, "non-void method must return a value")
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

    fn local_declaration(
        &mut self,
        var_decl: tree_sitter::Node<'_>,
        is_const: bool,
    ) -> Result<Statement, ProjectError> {
        let declarators: Vec<_> = named_children(var_decl)
            .into_iter()
            .filter(|child| child.kind() == "variable_declarator")
            .collect();
        if declarators.len() != 1 {
            return refuse(
                self.file,
                var_decl,
                "only single-variable declarations are supported in this subset",
            );
        }
        let declarator = declarators[0];
        let name_node = declarator
            .child_by_field_name("name")
            .ok_or_else(|| ProjectError::Scan("local declarator has no name".into()))?;
        if name_node.kind() != "identifier" {
            return refuse(self.file, name_node, "unsupported local declarator");
        }
        let value_node = named_children(declarator)
            .into_iter()
            .last()
            .ok_or_else(|| {
                ProjectError::Scan("locals need an initializer in this subset".into())
            })?;
        if value_node.eq(&name_node) {
            return refuse(
                self.file,
                declarator,
                "locals need an initializer in this subset",
            );
        }
        let (initializer, initializer_ty) = self.expression(value_node)?;
        let type_node = var_decl
            .child_by_field_name("type")
            .ok_or_else(|| ProjectError::Scan("local declaration has no type".into()))?;
        let ty = if text(self.file, type_node) == "var" {
            initializer_ty.clone()
        } else {
            lower_type(self.file, type_node)?
        };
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
        let name = text(self.file, name_node).to_string();
        let (binding_id, emitted) = self.declare(&name, &ty, !is_const);
        Ok(Statement {
            id: self.fresh(var_decl.kind()),
            span: span_of(self.file, var_decl),
            kind: StatementKind::Let {
                binding: LocalBinding {
                    id: binding_id,
                    name: emitted,
                    span: span_of(self.file, name_node),
                    ty: Some(ty),
                    mutable: !is_const,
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
        // Same encoding as the C/Java frontends: initializer + `while` with
        // the update appended to the body; `continue` there is refused.
        self.scopes.push(BTreeMap::new());
        let result = (|| {
            let initializer = match node.child_by_field_name("initializer") {
                Some(init) if init.kind() == "variable_declaration" => {
                    Some(self.local_declaration(init, false)?)
                }
                Some(init) => Some(self.statement(init)?),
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
            let mut cursor = node.walk();
            let updates: Vec<_> = node.children_by_field_name("update", &mut cursor).collect();
            match updates.as_slice() {
                [] => {}
                [update_node] => {
                    if universal_core::statement_contains_loop_continue(&body) {
                        return refuse(
                            self.file,
                            *update_node,
                            "`continue` in a `for` with an update would skip the update in the targets",
                        );
                    }
                    let update_statement = match update_node.kind() {
                        "postfix_unary_expression" | "prefix_unary_expression" => {
                            self.update_statement(*update_node)?
                        }
                        "assignment_expression" => self.assignment_statement(*update_node)?,
                        other => {
                            return refuse(
                                self.file,
                                *update_node,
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
                _ => return refuse(self.file, node, "multiple `for` updates are unsupported"),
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

fn lower_method(
    file: &CsFile,
    node: tree_sitter::Node<'_>,
    project: &Project,
    class_name: &str,
    reserved: &BTreeSet<String>,
) -> Result<(String, FunctionDeclaration), ProjectError> {
    let name_node = node
        .child_by_field_name("name")
        .ok_or_else(|| ProjectError::Scan("method declaration has no name".into()))?;
    let name = text(file, name_node).to_string();
    let sig = project
        .functions
        .get(&name)
        .ok_or_else(|| ProjectError::Scan(format!("missing signature for `{name}`")))?;
    let function_id = sig.id.clone();
    let mut lowering = Lowering {
        file,
        project,
        class_name: class_name.to_string(),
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
    let body = if body_node.kind() == "arrow_expression_clause" {
        let expr_node = named_children(body_node)
            .into_iter()
            .next()
            .ok_or_else(|| ProjectError::Scan("arrow-bodied method has no expression".into()))?;
        let (expr, ty) = lowering.expression(expr_node)?;
        let statement = if is_unit(&sig.result) {
            Statement {
                id: lowering.fresh("arrow_body"),
                span: span_of(file, body_node),
                kind: StatementKind::Expression { expression: expr },
            }
        } else {
            if !same_kind(&ty, &sig.result) {
                return refuse(file, expr_node, "arrow-bodied method return type mismatch");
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
    } else {
        lowering.block(body_node)?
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
    file: &CsFile,
    project: &Project,
    reserved: &BTreeSet<String>,
) -> Result<SemanticModule, ProjectError> {
    let module = module_id(&file.path);
    let mut declarations = Vec::new();
    for item in named_children(file.tree.root_node()) {
        if item.kind() != "class_declaration" {
            continue;
        }
        let class_name = text(
            file,
            item.child_by_field_name("name")
                .ok_or_else(|| ProjectError::Scan("class declaration has no name".into()))?,
        )
        .to_string();
        // Class consts become module variables (ids carry the class prefix).
        if let Some(constants) = project.constants.get(&class_name) {
            for (const_name, def) in constants {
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
        }
        let body = item
            .child_by_field_name("body")
            .ok_or_else(|| ProjectError::Scan("class declaration has no body".into()))?;
        for member in named_children(body) {
            if member.kind() != "method_declaration" {
                continue;
            }
            let name_node = member
                .child_by_field_name("name")
                .ok_or_else(|| ProjectError::Scan("method declaration has no name".into()))?;
            let (name, function) = lower_method(file, member, project, &class_name, reserved)?;
            declarations.push(Declaration {
                id: declaration_id(&module, "function", &name),
                name,
                span: span_of(file, name_node),
                kind: DeclarationKind::Function(Box::new(function)),
            });
        }
    }
    Ok(SemanticModule {
        id: module.clone(),
        name: file.path.clone(),
        span: span_of(file, file.tree.root_node()),
        declarations,
    })
}

fn parse_sources(sources: &[(String, Vec<u8>)]) -> Result<Vec<CsFile>, ProjectError> {
    if sources.len() > MAX_FILES {
        return Err(ProjectError::Scan(format!(
            "C# input exceeds the {MAX_FILES} file limit"
        )));
    }
    let mut files = Vec::new();
    for (path, source) in sources {
        if !path.ends_with(".cs") {
            continue;
        }
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_c_sharp::LANGUAGE.into())
            .map_err(|error| ProjectError::Scan(error.to_string()))?;
        let tree = crate::parse_with_cached_tree(&mut parser, "csharp", path, source)
            .ok_or_else(|| ProjectError::Scan("Tree-sitter produced no syntax tree".to_string()))?;
        if crate::syntax_depth_exceeded(tree.root_node()) {
            return Err(ProjectError::Unsupported(format!(
                "C# nesting deeper than {} levels is unsupported: {path}",
                crate::MAX_SYNTAX_DEPTH
            )));
        }
        if tree.root_node().has_error() {
            return Err(ProjectError::Scan(format!(
                "C# syntax errors block semantic extraction: {path}"
            )));
        }
        files.push(CsFile {
            path: path.clone(),
            source: source.clone(),
            tree,
        });
    }
    Ok(files)
}

pub fn extract_csharp_semantic_ir(
    sources: &[(String, Vec<u8>)],
) -> Result<SemanticIr, ProjectError> {
    let files = parse_sources(sources)?;
    if files.is_empty() {
        return Err(ProjectError::Scan(
            "no C# source files were provided".to_string(),
        ));
    }
    let project = collect_project(&files)?;
    let mut reserved = BTreeSet::new();
    reserved.extend(project.functions.keys().cloned());
    reserved.extend(project.class_names.iter().cloned());
    for constants in project.constants.values() {
        reserved.extend(constants.keys().cloned());
    }
    let mut modules = Vec::new();
    for file in &files {
        modules.push(lower_file(file, &project, &reserved)?);
    }
    let ir = SemanticIr {
        metadata: SemanticIrMetadata {
            schema_version: SEMANTIC_IR_SCHEMA_VERSION,
            ir_version: SEMANTIC_IR_VERSION.to_string(),
            source_language: "csharp".to_string(),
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
            "C# frontend produced invalid semantic IR: {messages}"
        )));
    }
    Ok(ir)
}

pub fn read_csharp_sources(path: &std::path::Path) -> Result<Vec<(String, Vec<u8>)>, ProjectError> {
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
                "C# scan exceeds the {MAX_FILES} directory-entry limit"
            )));
        }
        let entry = entry.map_err(|error| ProjectError::Scan(error.to_string()))?;
        if entry.file_type().is_symlink() || !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if !name.ends_with(".cs") {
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
