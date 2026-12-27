//! Bounded C++-to-semantic-IR frontend.
//!
//! C++ is parsed with the MIT-licensed Tree-sitter C++ grammar; no C++
//! compiler is invoked. The accepted subset is the part whose meaning
//! survives the Python, Rust and Go backends unchanged:
//!
//! * translation units of free-function definitions and prototypes
//!   (prototypes are skipped), `using` declarations (ignored), plus
//!   file-scope `const` variables with a literal initializer (visible in
//!   their defining file),
//! * types `void`, the `int`/`long` family, `float`/`double`,
//!   `_Bool`/`bool`, read-only `const char *`, and `std::string` (by value
//!   or `const &`) as the IR string,
//! * typed locals with initializers, `=`, `+=`, `-=`, `*=`, `/=` and `%=`
//!   on matching types, `++`/`--` as statements or loop updates,
//!   `if`/`else`, `while`, three-clause `for`, `return`, `break`,
//!   `continue`,
//! * arithmetic, comparison, `&&`, `||` and `!` over matching operand
//!   types, string concatenation with `+`, calls to functions defined in
//!   the project, and `?:` expressions.
//!
//! Everything else (classes, namespaces, templates, pointers other than
//! `const char *`, non-const references, arrays, structs, unions, enums,
//! typedefs, plain `char`, casts, `sizeof`, `switch`, `goto`, `do`,
//! comma expressions, macros and other preprocessor directives, mutable
//! globals, integer division, string comparison, mixed int/float
//! operands and calls to undefined functions) is refused with file, line,
//! column and a reason. C++ integers wrap on overflow while the backends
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

struct CFile {
    path: String,
    source: Vec<u8>,
    tree: tree_sitter::Tree,
}

fn span_of(file: &CFile, node: tree_sitter::Node<'_>) -> SourceSpan {
    SourceSpan {
        source_id: file.path.clone(),
        start_byte: node.start_byte() as u64,
        end_byte: node.end_byte() as u64,
    }
}

fn refuse<T>(
    file: &CFile,
    node: tree_sitter::Node<'_>,
    message: impl AsRef<str>,
) -> Result<T, ProjectError> {
    let position = node.start_position();
    Err(ProjectError::Unsupported(format!(
        "unsupported C++ construct in {}:{}:{}: {}",
        file.path,
        position.row + 1,
        position.column + 1,
        message.as_ref()
    )))
}

fn text<'a>(file: &'a CFile, node: tree_sitter::Node<'_>) -> &'a str {
    node.utf8_text(&file.source).unwrap_or("").trim()
}

fn raw_text<'a>(file: &'a CFile, node: tree_sitter::Node<'_>) -> &'a str {
    node.utf8_text(&file.source).unwrap_or("")
}

fn module_id(path: &str) -> String {
    format!("module::{path}")
}

fn declaration_id(module: &str, kind: &str, name: &str) -> String {
    format!("{module}::{kind}::{name}")
}

fn primitive(file: &CFile, node: tree_sitter::Node<'_>, kind: PrimitiveType) -> TypeRef {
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

fn has_const_qualifier(node: tree_sitter::Node<'_>, file: &CFile) -> bool {
    named_children(node)
        .iter()
        .any(|child| child.kind() == "type_qualifier" && text(file, *child) == "const")
}

/// Unwraps `pointer_declarator` layers, returning the depth and inner node.
fn unwrap_pointers(mut node: tree_sitter::Node<'_>) -> (usize, tree_sitter::Node<'_>) {
    let mut depth = 0usize;
    while node.kind() == "pointer_declarator" {
        match node.child_by_field_name("declarator") {
            Some(inner) => {
                depth += 1;
                node = inner;
            }
            None => break,
        }
    }
    (depth, node)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BaseKind {
    Unit,
    Integer,
    Float,
    Boolean,
    Char,
    StringType,
}

fn base_kind(file: &CFile, node: tree_sitter::Node<'_>) -> Result<BaseKind, ProjectError> {
    let normalized = text(file, node)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    match node.kind() {
        "primitive_type" | "sized_type_specifier" => {
            let tokens: Vec<&str> = normalized.split(' ').collect();
            if tokens.contains(&"short") {
                return refuse(file, node, "short integers are unsupported");
            }
            if tokens
                .iter()
                .all(|token| matches!(*token, "int" | "long" | "unsigned" | "signed"))
                && !tokens.is_empty()
            {
                return Ok(BaseKind::Integer);
            }
            match normalized.as_str() {
                "void" => Ok(BaseKind::Unit),
                "float" | "double" => Ok(BaseKind::Float),
                "_Bool" | "bool" => Ok(BaseKind::Boolean),
                "char" | "signed char" | "unsigned char" => Ok(BaseKind::Char),
                _ => refuse(file, node, format!("unsupported type `{normalized}`")),
            }
        }
        "type_identifier" => {
            if normalized == "bool" {
                Ok(BaseKind::Boolean)
            } else if normalized == "string" {
                // Bare `string` after a using-declaration (which we skip).
                Ok(BaseKind::StringType)
            } else {
                refuse(file, node, format!("unsupported named type `{normalized}`"))
            }
        }
        "qualified_identifier" if normalized == "std::string" => Ok(BaseKind::StringType),
        _ => refuse(file, node, format!("unsupported type `{}`", node.kind())),
    }
}

fn spec_type(
    file: &CFile,
    type_node: tree_sitter::Node<'_>,
    pointers: usize,
    is_const: bool,
) -> Result<TypeRef, ProjectError> {
    let base = base_kind(file, type_node)?;
    match (base, pointers) {
        (BaseKind::Char, 1) if is_const => Ok(primitive(file, type_node, PrimitiveType::String)),
        (BaseKind::Char, 0) => refuse(file, type_node, "plain char values are unsupported"),
        (BaseKind::Char, _) => refuse(
            file,
            type_node,
            "only const char * is supported as a string type",
        ),
        (BaseKind::StringType, 0) => Ok(primitive(file, type_node, PrimitiveType::String)),
        (_, 0) => Ok(primitive(
            file,
            type_node,
            match base {
                BaseKind::Unit => PrimitiveType::Unit,
                BaseKind::Integer => PrimitiveType::Integer,
                BaseKind::Float => PrimitiveType::Float,
                BaseKind::Boolean => PrimitiveType::Boolean,
                BaseKind::Char | BaseKind::StringType => unreachable!(),
            },
        )),
        _ => refuse(
            file,
            type_node,
            "pointers are unsupported (except const char * as a string)",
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
    constants: BTreeMap<String, BTreeMap<String, ConstDef>>,
    /// Function name -> (name node span) is recovered during lowering from
    /// the definition node itself; signatures carry spans already.
    param_names: BTreeMap<String, Vec<(String, SourceSpan, bool)>>,
}

fn declarator_children<'t>(node: tree_sitter::Node<'t>) -> Vec<tree_sitter::Node<'t>> {
    named_children(node)
        .into_iter()
        .filter(|child| {
            matches!(
                child.kind(),
                "identifier"
                    | "init_declarator"
                    | "pointer_declarator"
                    | "array_declarator"
                    | "function_declarator"
                    | "parenthesized_declarator"
            )
        })
        .collect()
}

fn parse_number(
    file: &CFile,
    node: tree_sitter::Node<'_>,
) -> Result<(LiteralValue, TypeRef), ProjectError> {
    let raw = text(file, node).to_string();
    let negative = raw.starts_with('-');
    let body = raw.trim_start_matches('-');
    let stripped = body.trim_end_matches(['u', 'U', 'l', 'L']);
    if stripped.is_empty() {
        return refuse(file, node, format!("invalid numeric literal `{raw}`"));
    }
    // Hexadecimal integers.
    if let Some(hex) = stripped
        .strip_prefix("0x")
        .or_else(|| stripped.strip_prefix("0X"))
    {
        return match i128::from_str_radix(hex, 16) {
            Ok(value) => {
                let value = if negative { -value } else { value };
                Ok((
                    LiteralValue::Integer(value.to_string()),
                    primitive(file, node, PrimitiveType::Integer),
                ))
            }
            Err(_) => refuse(file, node, format!("invalid numeric literal `{raw}`")),
        };
    }
    let is_float = stripped.contains('.') || stripped.contains('e') || stripped.contains('E');
    if is_float {
        if stripped.parse::<f64>().is_err() {
            return refuse(file, node, format!("invalid numeric literal `{raw}`"));
        }
        let value = if negative {
            format!("-{stripped}")
        } else {
            stripped.to_string()
        };
        return Ok((
            LiteralValue::Float(value),
            primitive(file, node, PrimitiveType::Float),
        ));
    }
    // Octal integers keep their C meaning; everything else is decimal.
    let radix = if stripped.len() > 1
        && stripped.starts_with('0')
        && stripped.chars().all(|c| ('0'..='7').contains(&c))
    {
        8
    } else {
        10
    };
    match i128::from_str_radix(stripped, radix) {
        Ok(value) => {
            let value = if negative { -value } else { value };
            Ok((
                LiteralValue::Integer(value.to_string()),
                primitive(file, node, PrimitiveType::Integer),
            ))
        }
        Err(_) => refuse(file, node, format!("invalid numeric literal `{raw}`")),
    }
}

fn parse_string_literal(
    file: &CFile,
    node: tree_sitter::Node<'_>,
) -> Result<LiteralValue, ProjectError> {
    let mut value = String::new();
    for child in named_children(node) {
        match child.kind() {
            "string_content" => value.push_str(raw_text(file, child)),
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
    Ok(LiteralValue::String(value))
}

fn signature_of(
    file: &CFile,
    node: tree_sitter::Node<'_>,
    project: &mut Project,
) -> Result<Option<String>, ProjectError> {
    let module = module_id(&file.path);
    let type_node = node
        .child_by_field_name("type")
        .ok_or_else(|| ProjectError::Scan("function definition has no return type".into()))?;
    let declarator = node
        .child_by_field_name("declarator")
        .ok_or_else(|| ProjectError::Scan("function definition has no declarator".into()))?;
    let (pointers, inner) = unwrap_pointers(declarator);
    if inner.kind() != "function_declarator" {
        return refuse(file, inner, "expected a function declarator");
    }
    let name_node = inner
        .child_by_field_name("declarator")
        .ok_or_else(|| ProjectError::Scan("function declarator has no name".into()))?;
    if name_node.kind() != "identifier" {
        return refuse(file, name_node, "unsupported function name declarator");
    }
    let name = text(file, name_node).to_string();
    let result = spec_type(file, type_node, pointers, has_const_qualifier(node, file))?;
    let params_node = inner
        .child_by_field_name("parameters")
        .ok_or_else(|| ProjectError::Scan("function declarator has no parameters".into()))?;
    let mut parameters = Vec::new();
    let mut param_names = Vec::new();
    let param_children = named_children(params_node);
    for param in &param_children {
        match param.kind() {
            "comment" => continue,
            "variadic_parameter" => {
                return refuse(file, *param, "variadic parameters are unsupported")
            }
            "parameter_declaration" => {}
            _ => return refuse(file, *param, "unsupported parameter construct"),
        }
        let ptype_node = param
            .child_by_field_name("type")
            .ok_or_else(|| ProjectError::Scan("parameter declaration has no type".into()))?;
        let (ptype_is_void, _) = (text(file, ptype_node) == "void", ());
        match param.child_by_field_name("declarator") {
            None => {
                // `(void)` is the only unnamed parameter list we accept.
                if ptype_is_void && param_children.len() == 1 {
                    continue;
                }
                return refuse(file, *param, "unnamed parameters are unsupported");
            }
            Some(decl) => {
                let (p_references, decl) = if decl.kind() == "reference_declarator" {
                    match decl
                        .child_by_field_name("declarator")
                        .or_else(|| named_children(decl).into_iter().last())
                    {
                        Some(inner_ref) => (1usize, inner_ref),
                        None => return refuse(file, *param, "reference parameter has no name"),
                    }
                } else {
                    (0usize, decl)
                };
                let (p_pointers, p_inner) = unwrap_pointers(decl);
                if p_inner.kind() != "identifier" {
                    return refuse(
                        file,
                        p_inner,
                        "unsupported parameter declarator (arrays, functions and \
                         parenthesized names are refused)",
                    );
                }
                let is_const = has_const_qualifier(*param, file);
                let ty = spec_type(file, ptype_node, p_pointers, is_const)?;
                if p_references > 0 && (p_pointers > 0 || !is_const) {
                    return refuse(
                        file,
                        *param,
                        "only const& parameters are supported (by value or const&)",
                    );
                }
                parameters.push(ty);
                param_names.push((
                    text(file, p_inner).to_string(),
                    span_of(file, p_inner),
                    p_references == 0,
                ));
            }
        }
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
    Ok(Some(name))
}

fn literal_of(
    file: &CFile,
    node: tree_sitter::Node<'_>,
) -> Result<(LiteralValue, TypeRef), ProjectError> {
    match node.kind() {
        "number_literal" => parse_number(file, node),
        "string_literal" => Ok((
            parse_string_literal(file, node)?,
            primitive(file, node, PrimitiveType::String),
        )),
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

fn collect_constants(
    file: &CFile,
    node: tree_sitter::Node<'_>,
    project: &mut Project,
) -> Result<(), ProjectError> {
    let module = module_id(&file.path);
    let declarators = declarator_children(node);
    // Prototypes (and declarations wrapping one) carry no definition.
    let wraps_function = declarators.iter().any(|decl| {
        let (_, inner) = unwrap_pointers(*decl);
        inner.kind() == "function_declarator"
    });
    if wraps_function {
        return Ok(());
    }
    let is_const = has_const_qualifier(node, file);
    let is_typedef = named_children(node)
        .iter()
        .any(|child| child.kind() == "storage_class_specifier" && text(file, *child) == "typedef");
    if !is_const || is_typedef || declarators.len() != 1 {
        return refuse(
            file,
            node,
            "unsupported top-level declaration (only function definitions, prototypes \
             and const variables with literal initializers are supported)",
        );
    }
    let decl = declarators[0];
    if decl.kind() != "init_declarator" {
        return refuse(file, decl, "const variables need a literal initializer");
    }
    let value_node = decl
        .child_by_field_name("value")
        .ok_or_else(|| ProjectError::Scan("init declarator has no value".into()))?;
    let (value, value_ty) = literal_of(file, value_node)?;
    let (pointers, inner) = match decl.child_by_field_name("declarator") {
        Some(inner_decl) => unwrap_pointers(inner_decl),
        None => return refuse(file, decl, "init declarator has no name"),
    };
    if inner.kind() != "identifier" {
        return refuse(file, inner, "unsupported const declarator");
    }
    let type_node = node
        .child_by_field_name("type")
        .ok_or_else(|| ProjectError::Scan("declaration has no type".into()))?;
    let ty = spec_type(file, type_node, pointers, true)?;
    if !same_kind(&ty, &value_ty) {
        return refuse(
            file,
            value_node,
            "const initializer type does not match its type",
        );
    }
    let name = text(file, inner).to_string();
    let entry = project.constants.entry(file.path.clone()).or_default();
    if entry
        .insert(
            name.clone(),
            ConstDef {
                id: declaration_id(&module, "variable", &name),
                ty,
                value,
                span: span_of(file, value_node),
            },
        )
        .is_some()
    {
        return refuse(file, inner, format!("duplicate const definition `{name}`"));
    }
    Ok(())
}

fn collect_project(files: &[CFile]) -> Result<Project, ProjectError> {
    let mut project = Project::default();
    for file in files {
        for item in named_children(file.tree.root_node()) {
            match item.kind() {
                "comment" | "preproc_include" | "using_declaration" => {}
                "function_definition" => {
                    signature_of(file, item, &mut project)?;
                }
                "declaration" => collect_constants(file, item, &mut project)?,
                kind if kind.starts_with("preproc_") => {
                    return refuse(
                        file,
                        item,
                        "preprocessor directives other than #include are unsupported",
                    )
                }
                _ => {
                    return refuse(
                        file,
                        item,
                        format!("unsupported top-level construct `{}`", item.kind()),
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
    file: &'a CFile,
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
        self.project
            .constants
            .get(&self.file.path)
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
                    refuse(self.file, node, "operator / needs two float operands")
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
        let argument = node
            .child_by_field_name("argument")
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

    fn expression(
        &self,
        node: tree_sitter::Node<'_>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        match node.kind() {
            "identifier" => self.typed_identifier(node),
            "number_literal" => {
                let (value, ty) = parse_number(self.file, node)?;
                Ok((self.expr(node, ExpressionKind::Literal { value }), ty))
            }
            "string_literal" => {
                let value = parse_string_literal(self.file, node)?;
                Ok((
                    self.expr(node, ExpressionKind::Literal { value }),
                    primitive(self.file, node, PrimitiveType::String),
                ))
            }
            "true" | "false" => Ok((
                self.expr(
                    node,
                    ExpressionKind::Literal {
                        value: LiteralValue::Boolean(node.kind() == "true"),
                    },
                ),
                primitive(self.file, node, PrimitiveType::Boolean),
            )),
            "condition_clause" => {
                // C++ if/while/for conditions wrap the test in a clause node.
                let inner = named_children(node)
                    .into_iter()
                    .next()
                    .ok_or_else(|| ProjectError::Scan("condition clause is empty".into()))?;
                self.expression(inner)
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
            "unary_expression" => {
                let operand_node = node
                    .child_by_field_name("argument")
                    .ok_or_else(|| ProjectError::Scan("unary expression has no operand".into()))?;
                let operator_node = node
                    .child_by_field_name("operator")
                    .ok_or_else(|| ProjectError::Scan("unary expression has no operator".into()))?;
                let operator = text(self.file, operator_node);
                let (operand, ty) = self.expression(operand_node)?;
                match operator {
                    "!" => {
                        if !is_boolean(&ty) {
                            return refuse(self.file, node, "operator ! needs a boolean operand");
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
                        "only direct calls to named functions are supported",
                    );
                }
                let name = text(self.file, function_node).to_string();
                let Some(sig) = self.project.functions.get(&name) else {
                    return refuse(
                        self.file,
                        function_node,
                        format!("call to undefined function `{name}`"),
                    );
                };
                let arguments_node = node
                    .child_by_field_name("arguments")
                    .ok_or_else(|| ProjectError::Scan("call expression has no arguments".into()))?;
                let arg_nodes = named_children(arguments_node);
                if arg_nodes.len() != sig.parameters.len() {
                    return refuse(
                        self.file,
                        node,
                        format!(
                            "function `{name}` takes {} argument(s) but {} were given",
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
                                "argument type mismatch calling `{name}` (expected {}, got {})",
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
            "update_expression" => refuse(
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

    fn statement(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        let id = self.fresh(node.kind());
        match node.kind() {
            "compound_statement" => self.block(node),
            "declaration" => self.declaration_statement(node),
            "expression_statement" => {
                let inner = named_children(node).into_iter().next();
                let kind = match inner {
                    None => StatementKind::Block {
                        statements: Vec::new(),
                    },
                    Some(child) if child.kind() == "assignment_expression" => {
                        return self.assignment_statement(child)
                    }
                    Some(child) if child.kind() == "update_expression" => {
                        let (binding, op, argument) = self.update_parts(child)?;
                        let value = self.update_binary(child, &binding, op, argument);
                        StatementKind::Assignment {
                            target: self.identifier_expr(argument, &binding),
                            value,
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
                let (condition, condition_ty) = self.expression(condition_node)?;
                if !is_boolean(&condition_ty) {
                    return refuse(
                        self.file,
                        condition_node,
                        "if condition must be boolean (compare explicitly)",
                    );
                }
                let consequence = node
                    .child_by_field_name("consequence")
                    .ok_or_else(|| ProjectError::Scan("if statement has no consequence".into()))?;
                let then_branch = self.statement(consequence)?;
                let else_branch = match node.child_by_field_name("alternative") {
                    Some(else_clause) => {
                        let inner = named_children(else_clause)
                            .into_iter()
                            .next()
                            .ok_or_else(|| ProjectError::Scan("else clause is empty".into()))?;
                        Some(Box::new(self.statement(inner)?))
                    }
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
                let (condition, condition_ty) = self.expression(condition_node)?;
                if !is_boolean(&condition_ty) {
                    return refuse(
                        self.file,
                        condition_node,
                        "while condition must be boolean (compare explicitly)",
                    );
                }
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

    fn declaration_statement(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<Statement, ProjectError> {
        let declarators = declarator_children(node);
        if declarators.len() != 1 {
            return refuse(
                self.file,
                node,
                "only single-variable declarations are supported in this subset",
            );
        }
        let decl = declarators[0];
        if decl.kind() != "init_declarator" {
            return refuse(self.file, decl, "locals need an initializer in this subset");
        }
        let value_node = decl
            .child_by_field_name("value")
            .ok_or_else(|| ProjectError::Scan("init declarator has no value".into()))?;
        let (pointers, inner) = match decl.child_by_field_name("declarator") {
            Some(inner_decl) => unwrap_pointers(inner_decl),
            None => return refuse(self.file, decl, "init declarator has no name"),
        };
        if inner.kind() != "identifier" {
            return refuse(self.file, inner, "unsupported local declarator");
        }
        let type_node = node
            .child_by_field_name("type")
            .ok_or_else(|| ProjectError::Scan("declaration has no type".into()))?;
        let is_const = has_const_qualifier(node, self.file);
        let ty = spec_type(self.file, type_node, pointers, is_const)?;
        let (initializer, initializer_ty) = self.expression(value_node)?;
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
        let name = text(self.file, inner).to_string();
        let (binding_id, emitted) = self.declare(&name, &ty, !is_const);
        Ok(Statement {
            id: self.fresh(node.kind()),
            span: span_of(self.file, node),
            kind: StatementKind::Let {
                binding: LocalBinding {
                    id: binding_id,
                    name: emitted,
                    span: span_of(self.file, inner),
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
        // `for` lowers to initializer + `while` with the update appended to
        // the body (the Java frontend's encoding): a bare update expression
        // in IR loop position is discarded by the backends, so `i++` there
        // would never advance the loop. A `continue` in the body would skip
        // the appended update, so that combination is refused instead of
        // silently changing semantics.
        self.scopes.push(BTreeMap::new());
        let result = (|| {
            let initializer = match node.child_by_field_name("initializer") {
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
            let (condition, condition_ty) = self.expression(condition_node)?;
            if !is_boolean(&condition_ty) {
                return refuse(
                    self.file,
                    condition_node,
                    "for condition must be boolean (compare explicitly)",
                );
            }
            let body_node = node
                .child_by_field_name("body")
                .ok_or_else(|| ProjectError::Scan("for statement has no body".into()))?;
            let mut body = self.statement(body_node)?;
            if let Some(update_node) = node.child_by_field_name("update") {
                if universal_core::statement_contains_loop_continue(&body) {
                    return refuse(
                        self.file,
                        update_node,
                        "`continue` in a `for` with an update would skip the update in the targets",
                    );
                }
                let update_statement = match update_node.kind() {
                    "update_expression" => {
                        let (binding, op, argument) = self.update_parts(update_node)?;
                        let value = self.update_binary(update_node, &binding, op, argument);
                        Statement {
                            id: self.fresh(update_node.kind()),
                            span: span_of(self.file, update_node),
                            kind: StatementKind::Assignment {
                                target: self.identifier_expr(argument, &binding),
                                value,
                            },
                        }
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
    file: &CFile,
    node: tree_sitter::Node<'_>,
    project: &Project,
    reserved: &BTreeSet<String>,
) -> Result<FunctionDeclaration, ProjectError> {
    let declarator = node
        .child_by_field_name("declarator")
        .ok_or_else(|| ProjectError::Scan("function definition has no declarator".into()))?;
    let (_, inner) = unwrap_pointers(declarator);
    let name_node = inner
        .child_by_field_name("declarator")
        .ok_or_else(|| ProjectError::Scan("function declarator has no name".into()))?;
    let name = text(file, name_node).to_string();
    let sig = project
        .functions
        .get(&name)
        .ok_or_else(|| ProjectError::Scan(format!("missing signature for `{name}`")))?;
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
    for ((param_name, param_span, param_mutable), ty) in param_names.iter().zip(&sig.parameters) {
        let parameter_id = format!("{function_id}::param::{param_name}");
        lowering.used_names.insert(param_name.clone());
        lowering.scopes[0].insert(
            param_name.clone(),
            Binding {
                id: parameter_id.clone(),
                ty: ty.clone(),
                mutable: *param_mutable,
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
    Ok(FunctionDeclaration {
        async_: false,
        type_parameters: Vec::new(),
        parameters,
        return_type: sig.result.clone(),
        body: Some(body),
    })
}

fn lower_file(
    file: &CFile,
    project: &Project,
    reserved: &BTreeSet<String>,
) -> Result<SemanticModule, ProjectError> {
    let module = module_id(&file.path);
    let mut declarations = Vec::new();
    let constants = project.constants.get(&file.path);
    for item in named_children(file.tree.root_node()) {
        match item.kind() {
            "function_definition" => {
                let declarator = item.child_by_field_name("declarator").ok_or_else(|| {
                    ProjectError::Scan("function definition has no declarator".into())
                })?;
                let (_, inner) = unwrap_pointers(declarator);
                let name_node = inner
                    .child_by_field_name("declarator")
                    .ok_or_else(|| ProjectError::Scan("function declarator has no name".into()))?;
                let name = text(file, name_node).to_string();
                let function = lower_function(file, item, project, reserved)?;
                declarations.push(Declaration {
                    id: declaration_id(&module, "function", &name),
                    name,
                    span: span_of(file, name_node),
                    kind: DeclarationKind::Function(Box::new(function)),
                });
            }
            "declaration" => {
                // Const variables collected in the first pass become
                // module-level variable declarations here.
                if let Some(constants) = constants {
                    for declarator in declarator_children(item) {
                        let (_, inner) = match declarator.child_by_field_name("declarator") {
                            Some(inner_decl) => unwrap_pointers(inner_decl),
                            None => continue,
                        };
                        if inner.kind() != "identifier" {
                            continue;
                        }
                        let const_name = text(file, inner).to_string();
                        if let Some(def) = constants.get(&const_name) {
                            declarations.push(Declaration {
                                id: def.id.clone(),
                                name: const_name,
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
                }
            }
            _ => {}
        }
    }
    Ok(SemanticModule {
        id: module.clone(),
        name: file.path.clone(),
        span: span_of(file, file.tree.root_node()),
        declarations,
    })
}

fn parse_sources(sources: &[(String, Vec<u8>)]) -> Result<Vec<CFile>, ProjectError> {
    if sources.len() > MAX_FILES {
        return Err(ProjectError::Scan(format!(
            "C++ input exceeds the {MAX_FILES} file limit"
        )));
    }
    let mut files = Vec::new();
    for (path, source) in sources {
        if !(path.ends_with(".cpp") || path.ends_with(".cc") || path.ends_with(".cxx")) {
            continue;
        }
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_cpp::LANGUAGE.into())
            .map_err(|error| ProjectError::Scan(error.to_string()))?;
        let tree = crate::parse_with_cached_tree(&mut parser, "cpp", path, source)
            .ok_or_else(|| ProjectError::Scan("Tree-sitter produced no syntax tree".to_string()))?;
        if crate::syntax_depth_exceeded(tree.root_node()) {
            return Err(ProjectError::Unsupported(format!(
                "C++ nesting deeper than {} levels is unsupported: {path}",
                crate::MAX_SYNTAX_DEPTH
            )));
        }
        if tree.root_node().has_error() {
            return Err(ProjectError::Scan(format!(
                "C++ syntax errors block semantic extraction: {path}"
            )));
        }
        files.push(CFile {
            path: path.clone(),
            source: source.clone(),
            tree,
        });
    }
    Ok(files)
}

pub fn extract_cpp_semantic_ir(sources: &[(String, Vec<u8>)]) -> Result<SemanticIr, ProjectError> {
    let files = parse_sources(sources)?;
    if files.is_empty() {
        return Err(ProjectError::Scan(
            "no C++ source files were provided".to_string(),
        ));
    }
    let project = collect_project(&files)?;
    let mut reserved = BTreeSet::new();
    reserved.extend(project.functions.keys().cloned());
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
            source_language: "cpp".to_string(),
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
            "C++ frontend produced invalid semantic IR: {messages}"
        )));
    }
    Ok(ir)
}

pub fn read_cpp_sources(path: &std::path::Path) -> Result<Vec<(String, Vec<u8>)>, ProjectError> {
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
                "C++ scan exceeds the {MAX_FILES} directory-entry limit"
            )));
        }
        let entry = entry.map_err(|error| ProjectError::Scan(error.to_string()))?;
        if entry.file_type().is_symlink() || !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if !(name.ends_with(".cpp") || name.ends_with(".cc") || name.ends_with(".cxx")) {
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
