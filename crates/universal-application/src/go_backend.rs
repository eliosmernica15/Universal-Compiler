//! Go backend for the shared semantic IR.
//!
//! Output is one flat `package backend` (all modules share a namespace, so declaration
//! names must be unique across modules). Like the Rust and Python backends it refuses
//! constructs it cannot represent faithfully instead of approximating them:
//!
//! * arithmetic goes through generic helpers that panic on `int64` overflow (Python
//!   integers are unbounded; silently wrapping would change behavior),
//! * conditions must be provably boolean (Go has no truthiness),
//! * `and`/`or` unless both operands are provably boolean (operand-returning in the source languages), exceptions, async, inheritance,
//!   optional/map/set/union/tuple types and `switch` are refused.

use std::collections::{BTreeMap, BTreeSet};

use universal_core::{
    BinaryOperator, ClassDeclaration, ClassMemberKind, Declaration, DeclarationKind, Expression,
    ExpressionKind, FunctionDeclaration, InterfaceDeclaration, LiteralValue, PrimitiveType,
    SemanticIr, Statement, StatementKind, TypeDefinition, TypeParameter, TypeRef, TypeRefKind,
    UnaryOperator,
};
use universal_plugin_api::{GeneratedFile, PluginError};

const RESERVED: &[&str] = &[
    "break",
    "default",
    "func",
    "interface",
    "select",
    "case",
    "defer",
    "go",
    "map",
    "struct",
    "chan",
    "else",
    "goto",
    "package",
    "switch",
    "const",
    "fallthrough",
    "if",
    "range",
    "type",
    "continue",
    "for",
    "import",
    "return",
    "var",
    // predeclared identifiers that generated code relies on
    "len",
    "cap",
    "make",
    "new",
    "append",
    "copy",
    "delete",
    "panic",
    "print",
    "println",
    "recover",
    "string",
    "int",
    "int8",
    "int16",
    "int32",
    "int64",
    "uint",
    "uint8",
    "uint16",
    "uint32",
    "uint64",
    "uintptr",
    "float32",
    "float64",
    "complex",
    "complex64",
    "complex128",
    "bool",
    "byte",
    "rune",
    "any",
    "error",
    "comparable",
    "true",
    "false",
    "nil",
    "iota",
    "min",
    "max",
    "clear",
    "close",
    "imag",
    "real",
    // predeclared special names: `init` runs automatically and cannot be called,
    // and `_` discards values, so a source declaration must not keep either name.
    "init",
    "_",
    // identifiers generated code itself relies on
    "self",
    "math",
    "uniAdd",
    "uniSub",
    "uniMul",
    "uniTry",
    "uniThrown",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Class,
    Struct,
    Enum,
    Interface,
    Alias,
    TypeParam,
}

struct Ctx {
    /// Declaration, parameter, local and member ids to Go identifiers.
    names: BTreeMap<String, String>,
    kinds: BTreeMap<String, Kind>,
    /// Ids (and `field:<name>` keys) known to be boolean.
    bools: BTreeSet<String>,
    /// Parameters of optional primitive type, represented as `*T` (nil is null).
    optionals: BTreeSet<String>,
    /// Go type of registered values (locals, parameters, constants and function
    /// results), used only to type ternary expressions.
    value_types: BTreeMap<String, String>,
}

fn ident(name: &str) -> String {
    if RESERVED.contains(&name) {
        format!("{name}_")
    } else {
        name.to_string()
    }
}

fn unsupported<T>(message: impl Into<String>) -> Result<T, PluginError> {
    Err(PluginError::Unsupported(message.into()))
}

fn is_bool_type(ty: &TypeRef) -> bool {
    matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Boolean))
}

fn register_statement(statement: &Statement, ctx: &mut Ctx) {
    match &statement.kind {
        StatementKind::Block { statements } => {
            for statement in statements {
                register_statement(statement, ctx);
            }
        }
        StatementKind::Let { binding, .. } => {
            ctx.names.insert(binding.id.clone(), ident(&binding.name));
            if binding.ty.as_ref().is_some_and(is_bool_type) {
                ctx.bools.insert(binding.id.clone());
            }
        }
        StatementKind::If {
            then_branch,
            else_branch,
            ..
        } => {
            register_statement(then_branch, ctx);
            if let Some(branch) = else_branch {
                register_statement(branch, ctx);
            }
        }
        StatementKind::While { body, .. } => register_statement(body, ctx),
        StatementKind::Try {
            body,
            catch,
            finally,
        } => {
            register_statement(body, ctx);
            if let Some(catch) = catch {
                if let Some(binding) = &catch.binding {
                    ctx.names.insert(binding.id.clone(), ident(&binding.name));
                }
                register_statement(&catch.body, ctx);
            }
            if let Some(finally) = finally {
                register_statement(finally, ctx);
            }
        }
        StatementKind::Switch { cases, .. } => {
            for case in cases {
                for statement in &case.statements {
                    register_statement(statement, ctx);
                }
            }
        }
        StatementKind::For {
            initializer, body, ..
        } => {
            if let Some(initializer) = initializer {
                register_statement(initializer, ctx);
            }
            register_statement(body, ctx);
        }
        StatementKind::ForEach { binding, body, .. } => {
            ctx.names.insert(binding.id.clone(), ident(&binding.name));
            register_statement(body, ctx);
        }
        _ => {}
    }
}

fn register_function(id: &str, function: &FunctionDeclaration, ctx: &mut Ctx) {
    if function.return_type_is_bool() {
        ctx.bools.insert(id.to_string());
    }
    for type_parameter in &function.type_parameters {
        ctx.names
            .insert(type_parameter.id.clone(), ident(&type_parameter.name));
        ctx.kinds.insert(type_parameter.id.clone(), Kind::TypeParam);
    }
    for parameter in &function.parameters {
        let name = if parameter.name == "this" {
            "self".to_string()
        } else {
            ident(&parameter.name)
        };
        ctx.names.insert(parameter.id.clone(), name);
        if is_bool_type(&parameter.ty) {
            ctx.bools.insert(parameter.id.clone());
        }
        if matches!(&parameter.ty.kind, TypeRefKind::Optional(inner) if matches!(inner.kind, TypeRefKind::Primitive(PrimitiveType::Integer | PrimitiveType::Float | PrimitiveType::String | PrimitiveType::Boolean)))
        {
            ctx.optionals.insert(parameter.id.clone());
        }
    }
    if let Some(body) = &function.body {
        register_statement(body, ctx);
    }
}

/// Second pass: record the Go type of parameters, locals, constants and
/// function results. `go_type` needs the complete name/kind tables, so this
/// runs after every declaration has been registered.
fn register_function_types(id: &str, function: &FunctionDeclaration, ctx: &mut Ctx) {
    for parameter in &function.parameters {
        if let Some(ty) = go_type(&parameter.ty, ctx) {
            ctx.value_types.insert(parameter.id.clone(), ty);
        }
    }
    if let Some(ty) = go_type(&function.return_type, ctx) {
        ctx.value_types.insert(id.to_string(), ty);
    }
    if let Some(body) = &function.body {
        register_statement_types(body, ctx);
    }
}

fn register_statement_types(statement: &Statement, ctx: &mut Ctx) {
    match &statement.kind {
        StatementKind::Block { statements } => {
            for statement in statements {
                register_statement_types(statement, ctx);
            }
        }
        StatementKind::Let { binding, .. } => {
            if let Some(ty) = binding.ty.as_ref().and_then(|ty| go_type(ty, ctx)) {
                ctx.value_types.insert(binding.id.clone(), ty);
            }
        }
        StatementKind::If {
            then_branch,
            else_branch,
            ..
        } => {
            register_statement_types(then_branch, ctx);
            if let Some(branch) = else_branch {
                register_statement_types(branch, ctx);
            }
        }
        StatementKind::While { body, .. } => register_statement_types(body, ctx),
        StatementKind::For {
            initializer, body, ..
        } => {
            if let Some(initializer) = initializer {
                register_statement_types(initializer, ctx);
            }
            register_statement_types(body, ctx);
        }
        StatementKind::ForEach { binding, body, .. } => {
            if let Some(ty) = binding.ty.as_ref().and_then(|ty| go_type(ty, ctx)) {
                ctx.value_types.insert(binding.id.clone(), ty);
            }
            register_statement_types(body, ctx);
        }
        StatementKind::Try {
            body,
            catch,
            finally,
        } => {
            register_statement_types(body, ctx);
            if let Some(catch) = catch {
                register_statement_types(&catch.body, ctx);
            }
            if let Some(finally) = finally {
                register_statement_types(finally, ctx);
            }
        }
        StatementKind::Switch { cases, .. } => {
            for case in cases {
                for statement in &case.statements {
                    register_statement_types(statement, ctx);
                }
            }
        }
        _ => {}
    }
}

trait ReturnsBool {
    fn return_type_is_bool(&self) -> bool;
}

impl ReturnsBool for FunctionDeclaration {
    fn return_type_is_bool(&self) -> bool {
        is_bool_type(&self.return_type)
    }
}

fn build_context(ir: &SemanticIr) -> Result<Ctx, PluginError> {
    let mut ctx = Ctx {
        names: BTreeMap::new(),
        kinds: BTreeMap::new(),
        bools: BTreeSet::new(),
        optionals: BTreeSet::new(),
        value_types: BTreeMap::new(),
    };
    let mut seen = BTreeMap::<String, String>::new();
    for module in &ir.modules {
        for declaration in &module.declarations {
            let name = ident(&declaration.name);
            if let Some(previous) = seen.insert(name.clone(), module.name.clone()) {
                return unsupported(format!(
                    "declaration name `{}` is defined in both `{previous}` and `{}`; the Go backend emits one shared package",
                    declaration.name, module.name
                ));
            }
            ctx.names.insert(declaration.id.clone(), name);
            match &declaration.kind {
                DeclarationKind::Function(function) => {
                    register_function(&declaration.id, function, &mut ctx)
                }
                DeclarationKind::Variable(variable) => {
                    if is_bool_type(&variable.ty) {
                        ctx.bools.insert(declaration.id.clone());
                    }
                }
                DeclarationKind::Type(ty) => match &ty.definition {
                    TypeDefinition::Struct { fields } => {
                        ctx.kinds.insert(declaration.id.clone(), Kind::Struct);
                        for field in fields {
                            ctx.names.insert(field.id.clone(), ident(&field.name));
                            if is_bool_type(&field.ty) {
                                ctx.bools.insert(format!("field:{}", field.name));
                            }
                        }
                    }
                    TypeDefinition::Enum { .. } => {
                        ctx.kinds.insert(declaration.id.clone(), Kind::Enum);
                    }
                    TypeDefinition::Alias { .. } => {
                        ctx.kinds.insert(declaration.id.clone(), Kind::Alias);
                    }
                },
                DeclarationKind::Interface(interface) => {
                    ctx.kinds.insert(declaration.id.clone(), Kind::Interface);
                    for member in &interface.members {
                        ctx.names.insert(member.id.clone(), ident(&member.name));
                        if let ClassMemberKind::Method(function) = &member.kind {
                            register_function(&member.id, function, &mut ctx);
                        }
                    }
                }
                DeclarationKind::Class(class) => {
                    ctx.kinds.insert(declaration.id.clone(), Kind::Class);
                    for type_parameter in &class.type_parameters {
                        ctx.names
                            .insert(type_parameter.id.clone(), ident(&type_parameter.name));
                        ctx.kinds.insert(type_parameter.id.clone(), Kind::TypeParam);
                    }
                    for member in &class.members {
                        ctx.names.insert(member.id.clone(), ident(&member.name));
                        match &member.kind {
                            ClassMemberKind::Field { ty, .. } => {
                                if is_bool_type(ty) {
                                    ctx.bools.insert(format!("field:{}", member.name));
                                }
                            }
                            ClassMemberKind::Method(function)
                            | ClassMemberKind::Constructor(function) => {
                                // Method ids double as callee names; parameters are scoped
                                // to the method, so only the shared registrations matter.
                                register_function(&member.id, function, &mut ctx);
                            }
                        }
                    }
                }
            }
        }
    }
    // Second pass, now that every declaration name and kind is known, so
    // `go_type` can resolve named references in any declaration order.
    for module in &ir.modules {
        for declaration in &module.declarations {
            match &declaration.kind {
                DeclarationKind::Function(function) => {
                    register_function_types(&declaration.id, function, &mut ctx)
                }
                DeclarationKind::Variable(variable) => {
                    if let Some(ty) = go_type(&variable.ty, &ctx) {
                        ctx.value_types.insert(declaration.id.clone(), ty);
                    }
                }
                DeclarationKind::Interface(interface) => {
                    for member in &interface.members {
                        if let ClassMemberKind::Method(function) = &member.kind {
                            register_function_types(&member.id, function, &mut ctx);
                        }
                    }
                }
                DeclarationKind::Class(class) => {
                    for member in &class.members {
                        match &member.kind {
                            ClassMemberKind::Method(function)
                            | ClassMemberKind::Constructor(function) => {
                                register_function_types(&member.id, function, &mut ctx)
                            }
                            ClassMemberKind::Field { .. } => {}
                        }
                    }
                }
                DeclarationKind::Type(_) => {}
            }
        }
    }
    Ok(ctx)
}

fn go_type(ty: &TypeRef, ctx: &Ctx) -> Option<String> {
    Some(match &ty.kind {
        TypeRefKind::Primitive(PrimitiveType::Integer) => "int64".to_string(),
        TypeRefKind::Primitive(PrimitiveType::Float) => "float64".to_string(),
        TypeRefKind::Primitive(PrimitiveType::String) => "string".to_string(),
        TypeRefKind::Primitive(PrimitiveType::Boolean) => "bool".to_string(),
        TypeRefKind::Primitive(PrimitiveType::Bytes) => "[]byte".to_string(),
        TypeRefKind::Primitive(PrimitiveType::Unit) => return None,
        TypeRefKind::Named(id) => {
            let name = ctx.names.get(id)?;
            match ctx.kinds.get(id)? {
                Kind::Class => format!("*{name}"),
                _ => name.clone(),
            }
        }
        TypeRefKind::Array(inner) => format!("[]{}", go_type(inner, ctx)?),
        // Only optional primitives (as parameters) are represented, as `*T`.
        TypeRefKind::Optional(inner)
            if matches!(
                inner.kind,
                TypeRefKind::Primitive(
                    PrimitiveType::Integer
                        | PrimitiveType::Float
                        | PrimitiveType::String
                        | PrimitiveType::Boolean
                )
            ) =>
        {
            format!("*{}", go_type(inner, ctx)?)
        }
        TypeRefKind::Generic { base, arguments } => {
            let TypeRefKind::Named(id) = &base.kind else {
                return None;
            };
            let name = ctx.names.get(id)?;
            let arguments = arguments
                .iter()
                .map(|argument| go_type(argument, ctx))
                .collect::<Option<Vec<_>>>()?
                .join(", ");
            match ctx.kinds.get(id)? {
                Kind::Class => format!("*{name}[{arguments}]"),
                _ => return None,
            }
        }
        _ => return None,
    })
}

fn type_or_err(ty: &TypeRef, ctx: &Ctx, what: &str) -> Result<String, PluginError> {
    go_type(ty, ctx)
        .ok_or_else(|| PluginError::Unsupported(format!("no Go type mapping for {what}")))
}

fn is_bool_expression(expression: &Expression, ctx: &Ctx) -> bool {
    match &expression.kind {
        ExpressionKind::Literal {
            value: LiteralValue::Boolean(_),
        } => true,
        ExpressionKind::Identifier { declaration_id } => ctx.bools.contains(declaration_id),
        ExpressionKind::Unary {
            operator: UnaryOperator::Not,
            operand,
        } => is_bool_expression(operand, ctx),
        ExpressionKind::Binary {
            operator: BinaryOperator::And | BinaryOperator::Or,
            left,
            right,
        } => is_bool_expression(left, ctx) && is_bool_expression(right, ctx),
        ExpressionKind::Binary { operator, .. } => matches!(
            operator,
            BinaryOperator::Equal
                | BinaryOperator::NotEqual
                | BinaryOperator::LessThan
                | BinaryOperator::LessThanOrEqual
                | BinaryOperator::GreaterThan
                | BinaryOperator::GreaterThanOrEqual
        ),
        ExpressionKind::Call { callee, .. } => match &callee.kind {
            ExpressionKind::Identifier { declaration_id } => ctx.bools.contains(declaration_id),
            _ => false,
        },
        ExpressionKind::Member { member, .. } => ctx.bools.contains(&format!("field:{member}")),
        _ => false,
    }
}

fn expression_type(expression: &Expression, ctx: &Ctx) -> Option<String> {
    match &expression.kind {
        ExpressionKind::Literal { value } => match value {
            LiteralValue::Unit => None,
            LiteralValue::Boolean(_) => Some("bool".to_string()),
            LiteralValue::Integer(_) => Some("int64".to_string()),
            LiteralValue::Float(_) => Some("float64".to_string()),
            LiteralValue::String(_) => Some("string".to_string()),
        },
        ExpressionKind::Identifier { declaration_id } => {
            ctx.value_types.get(declaration_id).cloned()
        }
        ExpressionKind::Call { callee, .. } => match &callee.kind {
            ExpressionKind::Identifier { declaration_id } => {
                ctx.value_types.get(declaration_id).cloned()
            }
            _ => None,
        },
        ExpressionKind::New { callee, .. } => match &callee.kind {
            ExpressionKind::Identifier { declaration_id } => {
                let name = ctx.names.get(declaration_id)?;
                (ctx.kinds.get(declaration_id) == Some(&Kind::Class)).then(|| format!("*{name}"))
            }
            _ => None,
        },
        ExpressionKind::Unary { operator, operand } => match operator {
            UnaryOperator::Negate => expression_type(operand, ctx),
            UnaryOperator::Not => Some("bool".to_string()),
        },
        ExpressionKind::Binary {
            operator,
            left,
            right,
        } => match operator {
            BinaryOperator::Add | BinaryOperator::Subtract | BinaryOperator::Multiply => {
                common_type(expression_type(left, ctx), expression_type(right, ctx))
            }
            BinaryOperator::Modulo | BinaryOperator::Remainder => {
                common_type(expression_type(left, ctx), expression_type(right, ctx))
            }
            BinaryOperator::Divide => Some("float64".to_string()),
            _ => Some("bool".to_string()),
        },
        ExpressionKind::Length { float, .. } => {
            Some(if *float { "float64" } else { "int64" }.to_string())
        }
        ExpressionKind::Index { target, .. } => {
            expression_type(target, ctx).and_then(|ty| ty.strip_prefix("[]").map(str::to_string))
        }
        ExpressionKind::Conditional {
            then_value,
            else_value,
            ..
        } => common_type(
            expression_type(then_value, ctx),
            expression_type(else_value, ctx),
        ),
        _ => None,
    }
}

/// The Go type shared by two branch types, promoting mixed int/float arithmetic
/// to `float64` (both source languages do the same).
fn common_type(left: Option<String>, right: Option<String>) -> Option<String> {
    match (left?, right?) {
        (left, right) if left == right => Some(left),
        (left, right)
            if matches!(
                (left.as_str(), right.as_str()),
                ("int64", "float64") | ("float64", "int64")
            ) =>
        {
            Some("float64".to_string())
        }
        _ => None,
    }
}

fn coerce_expression(node: &Expression, target: &str, ctx: &Ctx) -> Result<String, PluginError> {
    let actual = expression_type(node, ctx);
    let rendered = expression(node, ctx)?;
    match actual.as_deref() {
        Some(actual) if actual == target => Ok(rendered),
        Some("int64") if target == "float64" => Ok(format!("float64({rendered})")),
        _ => unsupported(format!(
            "cannot convert a ternary branch to the common Go type `{target}`"
        )),
    }
}

fn expression(expression: &Expression, ctx: &Ctx) -> Result<String, PluginError> {
    Ok(match &expression.kind {
        ExpressionKind::Literal { value } => match value {
            LiteralValue::Unit => return unsupported("unit literal used as a value"),
            LiteralValue::Boolean(value) => value.to_string(),
            LiteralValue::Integer(value) => {
                if value.parse::<i64>().is_err() {
                    return unsupported(format!("integer literal `{value}` does not fit in int64"));
                }
                format!("int64({value})")
            }
            LiteralValue::Float(value) => {
                let mut rendered = value.clone();
                if !rendered.contains(['.', 'e', 'E']) {
                    rendered.push_str(".0");
                }
                format!("float64({rendered})")
            }
            LiteralValue::String(value) => serde_json::to_string(value)
                .map_err(|error| PluginError::Failed(error.to_string()))?,
        },
        // Reading an optional outside a null comparison assumes the source narrowed it;
        // a nil dereference panics rather than computing with null.
        ExpressionKind::Identifier { declaration_id } if ctx.optionals.contains(declaration_id) => {
            format!(
                "(*{})",
                ctx.names.get(declaration_id).cloned().unwrap_or_default()
            )
        }
        ExpressionKind::Identifier { declaration_id } => ctx
            .names
            .get(declaration_id)
            .cloned()
            .ok_or_else(|| PluginError::Unsupported("unresolved identifier".to_string()))?,
        ExpressionKind::Call { callee, arguments } => {
            let arguments = arguments
                .iter()
                .map(|argument| self::expression(argument, ctx))
                .collect::<Result<Vec<_>, _>>()?
                .join(", ");
            format!("{}({arguments})", self::expression(callee, ctx)?)
        }
        ExpressionKind::New { callee, arguments } => {
            let ExpressionKind::Identifier { declaration_id } = &callee.kind else {
                return unsupported("`new` of a non-class expression");
            };
            let name = ctx
                .names
                .get(declaration_id)
                .ok_or_else(|| PluginError::Unsupported("unresolved class".to_string()))?;
            let arguments = arguments
                .iter()
                .map(|argument| self::expression(argument, ctx))
                .collect::<Result<Vec<_>, _>>()?
                .join(", ");
            format!("New{name}({arguments})")
        }
        ExpressionKind::Member { target, member } => {
            if let ExpressionKind::Identifier { declaration_id } = &target.kind {
                if ctx.kinds.get(declaration_id) == Some(&Kind::Enum) {
                    let enum_name = ctx.names.get(declaration_id).expect("registered");
                    return Ok(format!("{enum_name}_{member}"));
                }
            }
            format!("{}.{}", self::expression(target, ctx)?, ident(member))
        }
        ExpressionKind::Unary { operator, operand } => match operator {
            UnaryOperator::Negate => format!("(-{})", self::expression(operand, ctx)?),
            UnaryOperator::Not => {
                if !is_bool_expression(operand, ctx) {
                    return unsupported("`not` applied to a value not provably boolean");
                }
                format!("(!{})", self::expression(operand, ctx)?)
            }
        },
        ExpressionKind::Binary {
            operator,
            left,
            right,
        } => {
            if matches!(operator, BinaryOperator::Equal | BinaryOperator::NotEqual) {
                let is_null = |e: &Expression| {
                    matches!(
                        e.kind,
                        ExpressionKind::Literal {
                            value: LiteralValue::Unit
                        }
                    )
                };
                if is_null(left) != is_null(right) {
                    let operand = if is_null(right) { left } else { right };
                    return match &operand.kind {
                        ExpressionKind::Identifier { declaration_id }
                            if ctx.optionals.contains(declaration_id) =>
                        {
                            let name = ctx.names.get(declaration_id).cloned().unwrap_or_default();
                            let op = if matches!(operator, BinaryOperator::Equal) {
                                "=="
                            } else {
                                "!="
                            };
                            Ok(format!("({name} {op} nil)"))
                        }
                        _ => unsupported("null comparison of a non-optional-parameter value"),
                    };
                }
            }
            let boolean_logic = matches!(operator, BinaryOperator::And | BinaryOperator::Or);
            // `and`/`or` return an operand in Python/TypeScript; with two provably boolean
            // operands that is exactly Go's `&&`/`||`.
            if boolean_logic && !(is_bool_expression(left, ctx) && is_bool_expression(right, ctx)) {
                return unsupported(
                    "`and`/`or` return an operand in the source languages; Go's `&&`/`||` are boolean-only (operands must be provably boolean)",
                );
            }
            if matches!(operator, BinaryOperator::Divide | BinaryOperator::Modulo)
                && matches!(
                    &right.kind,
                    ExpressionKind::Literal {
                        value: LiteralValue::Integer(v) | LiteralValue::Float(v)
                    } if v.parse::<f64>().is_ok_and(|n| n == 0.0)
                )
            {
                // Python raises for a zero divisor; Go yields NaN for floats.
                return unsupported("division or modulo by a literal zero");
            }
            let left = self::expression(left, ctx)?;
            let right = self::expression(right, ctx)?;
            match operator {
                BinaryOperator::Add => format!("uniAdd({left}, {right})"),
                BinaryOperator::Subtract => format!("uniSub({left}, {right})"),
                BinaryOperator::Multiply => format!("uniMul({left}, {right})"),
                BinaryOperator::Divide => format!("(float64({left}) / float64({right}))"),
                BinaryOperator::FloorDivide => format!("uniDivFloor({left}, {right})"),
                BinaryOperator::Modulo => format!("uniRemFloor({left}, {right})"),
                BinaryOperator::Remainder => format!("uniRemTrunc({left}, {right})"),
                BinaryOperator::Equal => format!("({left} == {right})"),
                BinaryOperator::NotEqual => format!("({left} != {right})"),
                BinaryOperator::LessThan => format!("({left} < {right})"),
                BinaryOperator::LessThanOrEqual => format!("({left} <= {right})"),
                BinaryOperator::GreaterThan => format!("({left} > {right})"),
                BinaryOperator::GreaterThanOrEqual => format!("({left} >= {right})"),
                BinaryOperator::And => format!("({left} && {right})"),
                BinaryOperator::Or => format!("({left} || {right})"),
            }
        }
        ExpressionKind::Array { elements } => {
            let Some(first) = elements.first() else {
                return unsupported("empty array literal has no inferable Go element type");
            };
            let element_type = match &first.kind {
                ExpressionKind::Literal {
                    value: LiteralValue::Integer(_),
                } => "int64",
                ExpressionKind::Literal {
                    value: LiteralValue::Float(_),
                } => "float64",
                ExpressionKind::Literal {
                    value: LiteralValue::String(_),
                } => "string",
                ExpressionKind::Literal {
                    value: LiteralValue::Boolean(_),
                } => "bool",
                _ => return unsupported("array literal element type cannot be inferred"),
            };
            let elements = elements
                .iter()
                .map(|element| self::expression(element, ctx))
                .collect::<Result<Vec<_>, _>>()?
                .join(", ");
            format!("[]{element_type}{{{elements}}}")
        }
        ExpressionKind::Length { value, float } => format!(
            "{}(len({}))",
            if *float { "float64" } else { "int64" },
            self::expression(value, ctx)?
        ),
        ExpressionKind::Index { target, index } => {
            if crate::module_conversion::is_negative_index(index) {
                return unsupported("negative index (Python wraps around, Go panics)");
            }
            if expression_type(target, ctx).as_deref() == Some("string") {
                return unsupported(
                    "string indexing: Go yields a byte while the source languages index characters",
                );
            }
            format!(
                "{}[int64({})]",
                self::expression(target, ctx)?,
                self::expression(index, ctx)?
            )
        }
        ExpressionKind::Conditional {
            condition: test,
            then_value,
            else_value,
        } => {
            // Go has no ternary operator. A typed immediately-invoked function
            // literal keeps evaluation lazy (exactly one branch runs), unlike a
            // map or a helper taking both values.
            let test = condition(test, ctx)?;
            let ty = common_type(
                expression_type(then_value, ctx),
                expression_type(else_value, ctx),
            )
            .ok_or_else(|| {
                PluginError::Unsupported(
                    "ternary branches have no common provable Go type".to_string(),
                )
            })?;
            let then_code = coerce_expression(then_value, &ty, ctx)?;
            let else_code = coerce_expression(else_value, &ty, ctx)?;
            format!("func() {ty} {{ if {test} {{ return {then_code} }}; return {else_code} }}()")
        }
        ExpressionKind::Contains { .. } => {
            return unsupported(
                "map/set membership: Go map and set types are not represented by this backend",
            )
        }
        ExpressionKind::MapGet { .. } => {
            return unsupported("map get: Go map and set types are not represented by this backend")
        }
        ExpressionKind::SetInsert { .. } => {
            return unsupported(
                "set insert: Go map and set types are not represented by this backend",
            )
        }
        ExpressionKind::CollectionDelete { .. } => {
            return unsupported(
                "collection delete: Go map and set types are not represented by this backend",
            )
        }
        ExpressionKind::CollectionClear { .. } => {
            return unsupported(
                "collection clear: Go map and set types are not represented by this backend",
            )
        }
        ExpressionKind::Await { .. }
        | ExpressionKind::Object { .. }
        | ExpressionKind::Map { .. }
        | ExpressionKind::Set { .. }
        | ExpressionKind::Lambda { .. } => {
            return unsupported("this expression form has no verified Go mapping")
        }
    })
}

fn condition(expression_node: &Expression, ctx: &Ctx) -> Result<String, PluginError> {
    if !is_bool_expression(expression_node, ctx) {
        return unsupported(
            "condition is not provably boolean; Go has no truthiness (the source language does)",
        );
    }
    expression(expression_node, ctx)
}

fn block(
    statement: &Statement,
    indent: usize,
    out: &mut Vec<String>,
    ctx: &Ctx,
) -> Result<(), PluginError> {
    let pad = "\t".repeat(indent);
    match &statement.kind {
        StatementKind::Block { statements } => {
            for statement in statements {
                block(statement, indent, out, ctx)?;
            }
        }
        StatementKind::Let {
            binding,
            initializer,
        } => {
            let name = ctx.names.get(&binding.id).expect("registered").clone();
            match (&binding.ty, initializer) {
                (Some(ty), Some(initializer)) => out.push(format!(
                    "{pad}var {name} {} = {}",
                    type_or_err(ty, ctx, &format!("local `{name}`"))?,
                    expression(initializer, ctx)?
                )),
                (Some(ty), None) => out.push(format!(
                    "{pad}var {name} {}",
                    type_or_err(ty, ctx, &format!("local `{name}`"))?
                )),
                (None, Some(initializer)) => {
                    out.push(format!("{pad}{name} := {}", expression(initializer, ctx)?))
                }
                (None, None) => return unsupported("untyped local without initializer"),
            }
            out.push(format!("{pad}_ = {name}"));
        }
        StatementKind::Expression { expression: value } => {
            if !matches!(
                value.kind,
                ExpressionKind::Call { .. } | ExpressionKind::New { .. }
            ) {
                return unsupported("only call expressions can be statements in Go");
            }
            out.push(format!("{pad}{}", expression(value, ctx)?));
        }
        StatementKind::Return { value } => match value {
            Some(value)
                if !matches!(
                    value.kind,
                    ExpressionKind::Literal {
                        value: LiteralValue::Unit
                    }
                ) =>
            {
                out.push(format!("{pad}return {}", expression(value, ctx)?))
            }
            _ => out.push(format!("{pad}return")),
        },
        StatementKind::If {
            condition: test,
            then_branch,
            else_branch,
        } => {
            out.push(format!("{pad}if {} {{", condition(test, ctx)?));
            block(then_branch, indent + 1, out, ctx)?;
            match else_branch {
                Some(branch) => {
                    out.push(format!("{pad}}} else {{"));
                    block(branch, indent + 1, out, ctx)?;
                    out.push(format!("{pad}}}"));
                }
                None => out.push(format!("{pad}}}")),
            }
        }
        StatementKind::While {
            condition: test,
            body,
        } => {
            out.push(format!("{pad}for {} {{", condition(test, ctx)?));
            block(body, indent + 1, out, ctx)?;
            out.push(format!("{pad}}}"));
        }
        StatementKind::Assignment { target, value } => {
            if !matches!(
                target.kind,
                ExpressionKind::Identifier { .. }
                    | ExpressionKind::Member { .. }
                    | ExpressionKind::Index { .. }
            ) {
                return unsupported("assignment target form");
            }
            out.push(format!(
                "{pad}{} = {}",
                expression(target, ctx)?,
                expression(value, ctx)?
            ));
        }
        StatementKind::ForEach {
            binding,
            iterable,
            body,
        } => {
            let name = ctx.names.get(&binding.id).expect("registered");
            out.push(format!(
                "{pad}for _, {name} := range {} {{",
                expression(iterable, ctx)?
            ));
            out.push(format!("{pad}\t_ = {name}"));
            block(body, indent + 1, out, ctx)?;
            out.push(format!("{pad}}}"));
        }
        StatementKind::Break => out.push(format!("{pad}break")),
        StatementKind::Continue => out.push(format!("{pad}continue")),
        StatementKind::Switch {
            discriminant,
            cases,
        } => {
            out.push(format!("{pad}switch {} {{", expression(discriminant, ctx)?));
            let mut group: Vec<String> = Vec::new();
            for (index, case) in cases.iter().enumerate() {
                match &case.test {
                    Some(test) => group.push(expression(test, ctx)?),
                    None => {
                        if index + 1 != cases.len() || !group.is_empty() {
                            return unsupported(
                                "`default` must be the last, ungrouped switch case",
                            );
                        }
                    }
                }
                if case.statements.is_empty() && case.test.is_some() {
                    // Empty case: falls into the next one in the source, i.e. a shared body.
                    if index + 1 == cases.len() {
                        return unsupported("trailing empty switch case");
                    }
                    continue;
                }
                let last = case.statements.last().map(|statement| &statement.kind);
                if !matches!(
                    last,
                    Some(
                        StatementKind::Break
                            | StatementKind::Return { .. }
                            | StatementKind::Continue
                    )
                ) {
                    return unsupported(
                        "switch case falls through; Go does not, so the behavior would change",
                    );
                }
                if case.test.is_some() {
                    out.push(format!("{pad}case {}:", group.join(", ")));
                } else {
                    out.push(format!("{pad}default:"));
                }
                group.clear();
                for statement in &case.statements {
                    block(statement, indent + 1, out, ctx)?;
                }
            }
            out.push(format!("{pad}}}"));
        }
        StatementKind::Throw { value } => {
            out.push(format!(
                "{pad}panic(uniThrown{{value: any({})}})",
                expression(value, ctx)?
            ));
        }
        StatementKind::Try {
            body,
            catch,
            finally,
        } => {
            if catch.is_none() && finally.is_none() {
                return unsupported("`try` without `catch` or `finally`");
            }
            if has_escaping_control_flow(body) {
                return unsupported(
                    "`return`/`break`/`continue` inside a `try` body would change meaning when the body runs in a closure",
                );
            }
            out.push(format!("{pad}{{"));
            let inner = format!("{pad}\t");
            out.push(format!("{inner}uniValue, uniCaught := uniTry(func() {{"));
            block(body, indent + 2, out, ctx)?;
            out.push(format!("{inner}}})"));
            out.push(format!("{inner}_ = uniValue"));
            match (catch, finally) {
                (Some(catch), None) => {
                    out.push(format!("{inner}if uniCaught {{"));
                    bind_catch(catch, indent + 2, out, ctx)?;
                    block(&catch.body, indent + 2, out, ctx)?;
                    out.push(format!("{inner}}}"));
                }
                (catch, Some(finally)) => {
                    if has_escaping_control_flow(finally)
                        || catch
                            .as_ref()
                            .is_some_and(|c| has_escaping_control_flow(&c.body))
                    {
                        return unsupported(
                            "`return`/`break`/`continue` inside `catch`/`finally` of a `try ... finally`",
                        );
                    }
                    out.push(format!("{inner}uniValue2, uniCaught2 := uniTry(func() {{"));
                    out.push(format!("{inner}\tif uniCaught {{"));
                    match catch {
                        Some(catch) => {
                            bind_catch(catch, indent + 3, out, ctx)?;
                            block(&catch.body, indent + 3, out, ctx)?;
                        }
                        None => out.push(format!("{inner}\t\tpanic(uniThrown{{value: uniValue}})")),
                    }
                    out.push(format!("{inner}\t}}"));
                    out.push(format!("{inner}}})"));
                    block(finally, indent + 1, out, ctx)?;
                    out.push(format!("{inner}if uniCaught2 {{"));
                    out.push(format!("{inner}\tpanic(uniThrown{{value: uniValue2}})"));
                    out.push(format!("{inner}}}"));
                }
                (None, None) => unreachable!("rejected above"),
            }
            out.push(format!("{pad}}}"));
        }
        StatementKind::For {
            initializer,
            condition: test,
            update,
            body,
        } => {
            if let Some(initializer) = initializer {
                block(initializer, indent, out, ctx)?;
            }
            let test = match test {
                Some(test) => condition(test, ctx)?,
                None => String::new(),
            };
            let post = match &update {
                Some(update) => go_post_statement(update, ctx)?,
                None => None,
            };
            match post {
                Some(post) => {
                    // Go runs the post statement after `continue` too, exactly
                    // like the source three-clause loop.
                    out.push(format!("{pad}for ; {test}; {post} {{"));
                    block(body, indent + 1, out, ctx)?;
                    out.push(format!("{pad}}}"));
                }
                None => {
                    if update.is_some() {
                        if statement_continues_outer_loop(body) {
                            return unsupported(
                                "`continue` in a three-clause loop whose update is not a Go post statement would skip the update",
                            );
                        }
                        return unsupported(
                            "the loop update is not a Go post statement (only calls are)",
                        );
                    }
                    if test.is_empty() {
                        out.push(format!("{pad}for {{"));
                    } else {
                        out.push(format!("{pad}for {test} {{"));
                    }
                    block(body, indent + 1, out, ctx)?;
                    out.push(format!("{pad}}}"));
                }
            }
        }
    }
    Ok(())
}

fn bind_catch(
    catch: &universal_core::CatchClause,
    indent: usize,
    out: &mut Vec<String>,
    ctx: &Ctx,
) -> Result<(), PluginError> {
    if let Some(binding) = &catch.binding {
        let name = ctx.names.get(&binding.id).expect("registered");
        let pad = "\t".repeat(indent);
        out.push(format!("{pad}var {name} any = uniValue"));
        out.push(format!("{pad}_ = {name}"));
    }
    Ok(())
}

/// Render an expression as a Go post statement when Go allows one (a call).
fn go_post_statement(update: &Expression, ctx: &Ctx) -> Result<Option<String>, PluginError> {
    match update.kind {
        ExpressionKind::Call { .. } => Ok(Some(expression(update, ctx)?)),
        _ => Ok(None),
    }
}

/// True if a `continue` in this statement targets the enclosing loop (a nested
/// loop captures its own `continue`; a `switch` does not).
fn statement_continues_outer_loop(statement: &Statement) -> bool {
    match &statement.kind {
        StatementKind::Continue => true,
        StatementKind::Block { statements } => {
            statements.iter().any(statement_continues_outer_loop)
        }
        StatementKind::If {
            then_branch,
            else_branch,
            ..
        } => {
            statement_continues_outer_loop(then_branch)
                || else_branch
                    .as_ref()
                    .is_some_and(|branch| statement_continues_outer_loop(branch))
        }
        StatementKind::Switch { cases, .. } => cases
            .iter()
            .flat_map(|case| &case.statements)
            .any(statement_continues_outer_loop),
        StatementKind::Try {
            body,
            catch,
            finally,
        } => {
            statement_continues_outer_loop(body)
                || catch
                    .as_ref()
                    .is_some_and(|catch| statement_continues_outer_loop(&catch.body))
                || finally
                    .as_ref()
                    .is_some_and(|finally| statement_continues_outer_loop(finally))
        }
        _ => false,
    }
}

/// True if a statement contains `return`/`break`/`continue` that would leave a closure.
/// `break`/`continue` inside a nested loop or switch stay inside it and are fine.
pub(crate) fn has_escaping_control_flow(statement: &Statement) -> bool {
    fn walk(statement: &Statement, in_loop: bool, in_switch: bool) -> bool {
        match &statement.kind {
            StatementKind::Return { .. } => true,
            StatementKind::Break => !(in_loop || in_switch),
            StatementKind::Continue => !in_loop,
            StatementKind::Block { statements } => {
                statements.iter().any(|s| walk(s, in_loop, in_switch))
            }
            StatementKind::If {
                then_branch,
                else_branch,
                ..
            } => {
                walk(then_branch, in_loop, in_switch)
                    || else_branch
                        .as_ref()
                        .is_some_and(|branch| walk(branch, in_loop, in_switch))
            }
            StatementKind::While { body, .. }
            | StatementKind::ForEach { body, .. }
            | StatementKind::For { body, .. } => walk(body, true, in_switch),
            StatementKind::Switch { cases, .. } => cases
                .iter()
                .flat_map(|case| &case.statements)
                .any(|s| walk(s, in_loop, true)),
            StatementKind::Try {
                body,
                catch,
                finally,
            } => {
                walk(body, in_loop, in_switch)
                    || catch
                        .as_ref()
                        .is_some_and(|c| walk(&c.body, in_loop, in_switch))
                    || finally
                        .as_ref()
                        .is_some_and(|f| walk(f, in_loop, in_switch))
            }
            _ => false,
        }
    }
    walk(statement, false, false)
}

fn constraint(parameter: &TypeParameter, ctx: &Ctx) -> Result<String, PluginError> {
    let mut bounds = Vec::new();
    for id in &parameter.bounds {
        if ctx.kinds.get(id) != Some(&Kind::Interface) {
            return unsupported(format!(
                "type parameter `{}` is constrained by a declaration that is not an interface",
                parameter.name
            ));
        }
        bounds.push(ctx.names.get(id).expect("registered").clone());
    }
    Ok(match bounds.len() {
        0 => "any".to_string(),
        1 => bounds.remove(0),
        _ => format!("interface{{ {} }}", bounds.join("; ")),
    })
}

fn type_parameter_list(parameters: &[TypeParameter], ctx: &Ctx) -> Result<String, PluginError> {
    if parameters.is_empty() {
        return Ok(String::new());
    }
    let parts = parameters
        .iter()
        .map(|parameter| {
            Ok(format!(
                "{} {}",
                ident(&parameter.name),
                constraint(parameter, ctx)?
            ))
        })
        .collect::<Result<Vec<_>, PluginError>>()?;
    Ok(format!("[{}]", parts.join(", ")))
}

fn type_argument_list(parameters: &[TypeParameter]) -> String {
    if parameters.is_empty() {
        String::new()
    } else {
        format!(
            "[{}]",
            parameters
                .iter()
                .map(|parameter| ident(&parameter.name))
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

fn parameters_and_return(
    function: &FunctionDeclaration,
    ctx: &Ctx,
    what: &str,
) -> Result<(String, String), PluginError> {
    let mut parameters = Vec::new();
    for parameter in &function.parameters {
        if parameter.name == "this" {
            continue;
        }
        parameters.push(format!(
            "{} {}",
            ctx.names.get(&parameter.id).expect("registered"),
            type_or_err(
                &parameter.ty,
                ctx,
                &format!("parameter `{}` of {what}", parameter.name)
            )?
        ));
    }
    let result = match &function.return_type.kind {
        TypeRefKind::Primitive(PrimitiveType::Unit) => String::new(),
        _ => format!(" {}", type_or_err(&function.return_type, ctx, what)?),
    };
    Ok((parameters.join(", "), result))
}

fn function_body(
    function: &FunctionDeclaration,
    ctx: &Ctx,
    what: &str,
) -> Result<Vec<String>, PluginError> {
    if function.async_ {
        return unsupported(format!(
            "{what} is async; the Go backend has no verified async mapping"
        ));
    }
    let body = function
        .body
        .as_ref()
        .ok_or_else(|| PluginError::Unsupported(format!("{what} has no body")))?;
    let mut out = Vec::new();
    block(body, 1, &mut out, ctx)?;
    let returns_value = !matches!(
        function.return_type.kind,
        TypeRefKind::Primitive(PrimitiveType::Unit)
    );
    let ends_with_return = matches!(
        &body.kind,
        StatementKind::Block { statements }
            if statements.last().is_some_and(|last| matches!(last.kind, StatementKind::Return { .. }))
    );
    if returns_value && !ends_with_return {
        // Go requires a terminating statement; every real path above already returned.
        out.push("\tpanic(\"unreachable\")".to_string());
    }
    Ok(out)
}

fn emit_function(
    declaration: &Declaration,
    function: &FunctionDeclaration,
    ctx: &Ctx,
    lines: &mut Vec<String>,
) -> Result<(), PluginError> {
    let what = format!("function `{}`", declaration.name);
    let (parameters, result) = parameters_and_return(function, ctx, &what)?;
    lines.push(format!(
        "func {}{}({parameters}){result} {{",
        ctx.names.get(&declaration.id).expect("registered"),
        type_parameter_list(&function.type_parameters, ctx)?
    ));
    lines.extend(function_body(function, ctx, &what)?);
    lines.push("}".to_string());
    Ok(())
}

fn emit_interface(
    declaration: &Declaration,
    interface: &InterfaceDeclaration,
    ctx: &Ctx,
    lines: &mut Vec<String>,
) -> Result<(), PluginError> {
    if !interface.type_parameters.is_empty() {
        return unsupported(format!(
            "generic interface `{}`: Go does not allow type parameters on interface declarations",
            declaration.name
        ));
    }
    lines.push(format!(
        "type {} interface {{",
        ctx.names.get(&declaration.id).expect("registered")
    ));
    for id in &interface.extends {
        if ctx.kinds.get(id) != Some(&Kind::Interface) {
            return unsupported(format!(
                "interface `{}` extends a declaration that is not an interface",
                declaration.name
            ));
        }
        lines.push(format!("\t{}", ctx.names.get(id).expect("registered")));
    }
    for member in &interface.members {
        let ClassMemberKind::Method(function) = &member.kind else {
            continue;
        };
        let what = format!("interface method `{}`", member.name);
        let (parameters, result) = parameters_and_return(function, ctx, &what)?;
        lines.push(format!("\t{}({parameters}){result}", ident(&member.name)));
    }
    lines.push("}".to_string());
    Ok(())
}

fn emit_class(
    declaration: &Declaration,
    class: &ClassDeclaration,
    ctx: &Ctx,
    lines: &mut Vec<String>,
) -> Result<(), PluginError> {
    if class.abstract_ || !class.extends.is_empty() {
        return unsupported(format!(
            "class `{}` uses inheritance or is abstract, which the Go backend does not map",
            declaration.name
        ));
    }
    let name = ctx.names.get(&declaration.id).expect("registered").clone();
    let declared = type_parameter_list(&class.type_parameters, ctx)?;
    let applied = type_argument_list(&class.type_parameters);
    let fields = class
        .members
        .iter()
        .filter_map(|member| match &member.kind {
            ClassMemberKind::Field { ty, optional } => Some((member, ty, *optional)),
            _ => None,
        })
        .collect::<Vec<_>>();
    lines.push(format!("type {name}{declared} struct {{"));
    for (member, ty, optional) in &fields {
        if *optional {
            return unsupported(format!("optional field `{}`", member.name));
        }
        lines.push(format!(
            "\t{} {}",
            ident(&member.name),
            type_or_err(
                ty,
                ctx,
                &format!("field `{}.{}`", declaration.name, member.name)
            )?
        ));
    }
    lines.push("}".to_string());
    lines.push(String::new());

    // Constructor: parameters must line up with the fields (as in the Rust backend).
    let constructor = class.members.iter().find_map(|member| match &member.kind {
        ClassMemberKind::Constructor(function) => Some(function),
        _ => None,
    });
    let constructor_parameters: Vec<(String, String)> = match constructor {
        Some(function) => {
            if function.body.as_ref().is_some_and(|body| {
                !matches!(&body.kind, StatementKind::Block { statements } if statements.is_empty())
            }) && !constructor_is_field_assignments(function, &fields)
            {
                return unsupported(format!(
                    "constructor of `{}` has logic beyond assigning fields",
                    declaration.name
                ));
            }
            function
                .parameters
                .iter()
                .filter(|parameter| parameter.name != "this")
                .map(|parameter| {
                    Ok((
                        ident(&parameter.name),
                        type_or_err(&parameter.ty, ctx, "constructor parameter")?,
                    ))
                })
                .collect::<Result<_, PluginError>>()?
        }
        None => fields
            .iter()
            .map(|(member, ty, _)| {
                Ok((
                    ident(&member.name),
                    type_or_err(ty, ctx, "constructor parameter")?,
                ))
            })
            .collect::<Result<_, PluginError>>()?,
    };
    let parameter_names = constructor_parameters
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<BTreeSet<_>>();
    if fields
        .iter()
        .any(|(member, _, _)| !parameter_names.contains(ident(&member.name).as_str()))
    {
        return unsupported(format!(
            "Go backend requires constructor parameters to match the fields of `{}`",
            declaration.name
        ));
    }
    lines.push(format!(
        "func New{name}{declared}({}) *{name}{applied} {{",
        constructor_parameters
            .iter()
            .map(|(name, ty)| format!("{name} {ty}"))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    lines.push(format!("\treturn &{name}{applied}{{"));
    for (member, _, _) in &fields {
        let field = ident(&member.name);
        lines.push(format!("\t\t{field}: {field},"));
    }
    lines.push("\t}".to_string());
    lines.push("}".to_string());

    for member in &class.members {
        let ClassMemberKind::Method(function) = &member.kind else {
            continue;
        };
        let what = format!("method `{}.{}`", declaration.name, member.name);
        if !function.type_parameters.is_empty() {
            return unsupported(format!("{what} is generic"));
        }
        let (parameters, result) = parameters_and_return(function, ctx, &what)?;
        lines.push(String::new());
        lines.push(format!(
            "func (self *{name}{applied}) {}({parameters}){result} {{",
            ident(&member.name)
        ));
        lines.extend(function_body(function, ctx, &what)?);
        lines.push("}".to_string());
    }
    Ok(())
}

/// A constructor whose parameters are exactly the field-initializing parameter
/// properties has an empty body already; anything else is refused by the caller.
fn constructor_is_field_assignments(
    _function: &FunctionDeclaration,
    _fields: &[(&universal_core::ClassMember, &TypeRef, bool)],
) -> bool {
    false
}

fn emit_declaration(
    declaration: &Declaration,
    ctx: &Ctx,
    lines: &mut Vec<String>,
) -> Result<(), PluginError> {
    // Synthetic `__some` constructor marker from the Rust frontend: never emit
    // it as a Go function; the Go backend renders payloads before emission.
    if declaration.name == "__some" {
        return Ok(());
    }
    let name = ctx.names.get(&declaration.id).expect("registered").clone();
    match &declaration.kind {
        DeclarationKind::Function(function) => emit_function(declaration, function, ctx, lines)?,
        DeclarationKind::Interface(interface) => {
            emit_interface(declaration, interface, ctx, lines)?
        }
        DeclarationKind::Class(class) => emit_class(declaration, class, ctx, lines)?,
        DeclarationKind::Type(ty) => match &ty.definition {
            TypeDefinition::Alias { target } => lines.push(format!(
                "type {name} = {}",
                type_or_err(target, ctx, &format!("alias `{}`", declaration.name))?
            )),
            TypeDefinition::Struct { fields } => {
                lines.push(format!("type {name} struct {{"));
                for field in fields {
                    if field.optional {
                        return unsupported(format!("optional field `{}`", field.name));
                    }
                    lines.push(format!(
                        "\t{} {}",
                        ident(&field.name),
                        type_or_err(&field.ty, ctx, &format!("field `{}`", field.name))?
                    ));
                }
                lines.push("}".to_string());
            }
            TypeDefinition::Enum { variants } => {
                if variants.iter().any(|variant| !variant.fields.is_empty()) {
                    return unsupported(format!(
                        "enum `{}` has variants with data",
                        declaration.name
                    ));
                }
                lines.push(format!("type {name} int64"));
                lines.push(String::new());
                lines.push("const (".to_string());
                for (index, variant) in variants.iter().enumerate() {
                    if index == 0 {
                        lines.push(format!("\t{name}_{} {name} = iota", variant.name));
                    } else {
                        lines.push(format!("\t{name}_{}", variant.name));
                    }
                }
                lines.push(")".to_string());
            }
        },
        DeclarationKind::Variable(variable) => {
            let ty = type_or_err(
                &variable.ty,
                ctx,
                &format!("constant `{}`", declaration.name),
            )?;
            match &variable.initializer {
                Some(initializer) if matches!(initializer.kind, ExpressionKind::Literal { .. }) => {
                    lines.push(format!(
                        "var {name} {ty} = {}",
                        expression(initializer, ctx)?
                    ))
                }
                _ => {
                    return unsupported(format!(
                        "module constant `{}` needs a literal initializer",
                        declaration.name
                    ))
                }
            }
        }
    }
    Ok(())
}

const RUNTIME: &str = r#"// Code generated by UNIVERSAL. DO NOT EDIT.
package backend

import "math"

// uniAdd adds numbers or concatenates strings. int64 overflow panics because the
// source languages (Python) have unbounded integers; wrapping would change behavior.
func uniAdd[T int64 | float64 | string](a, b T) T {
	switch x := any(a).(type) {
	case int64:
		y := any(b).(int64)
		r := x + y
		if (y > 0 && r < x) || (y < 0 && r > x) {
			panic("integer overflow in addition")
		}
		return any(r).(T)
	case float64:
		return any(x + any(b).(float64)).(T)
	default:
		return any(x.(string) + any(b).(string)).(T)
	}
}

// uniThrown carries a thrown value through panic so only source-level throws are catchable;
// runtime failures such as integer overflow keep propagating.
type uniThrown struct{ value any }

func uniTry(f func()) (value any, caught bool) {
	defer func() {
		if r := recover(); r != nil {
			if t, ok := r.(uniThrown); ok {
				value, caught = t.value, true
				return
			}
			panic(r)
		}
	}()
	f()
	return nil, false
}

func uniSub[T int64 | float64](a, b T) T {
	switch x := any(a).(type) {
	case int64:
		y := any(b).(int64)
		r := x - y
		if (y < 0 && r < x) || (y > 0 && r > x) {
			panic("integer overflow in subtraction")
		}
		return any(r).(T)
	default:
		return any(x.(float64) - any(b).(float64)).(T)
	}
}

func uniMul[T int64 | float64](a, b T) T {
	switch x := any(a).(type) {
	case int64:
		y := any(b).(int64)
		if x != 0 && y != 0 {
			r := x * y
			if r/y != x || (x == -1 && y == math.MinInt64) || (y == -1 && x == math.MinInt64) {
				panic("integer overflow in multiplication")
			}
			return any(r).(T)
		}
		return any(int64(0)).(T)
	default:
		return any(x.(float64) * any(b).(float64)).(T)
	}
}

// uniDivFloor is Python's `//`: the quotient rounds toward negative infinity,
// and a zero divisor panics as Python raises.
func uniDivFloor[T int64 | float64](a, b T) T {
	switch x := any(a).(type) {
	case int64:
		y := any(b).(int64)
		if y == 0 {
			panic("integer division by zero")
		}
		q := x / y
		r := x % y
		if r != 0 && (r < 0) != (y < 0) {
			q--
		}
		return any(q).(T)
	default:
		y := any(b).(float64)
		if y == 0 {
			panic("float division by zero")
		}
		return any(math.Floor(x.(float64) / y)).(T)
	}
}

// uniRemFloor is Python's `%`: the result has the divisor's sign.
func uniRemFloor[T int64 | float64](a, b T) T {
	switch x := any(a).(type) {
	case int64:
		y := any(b).(int64)
		if y == 0 {
			panic("integer modulo by zero")
		}
		r := x % y
		if r != 0 && (r < 0) != (y < 0) {
			r += y
		}
		return any(r).(T)
	default:
		y := any(b).(float64)
		r := math.Mod(x.(float64), y)
		if r != 0 && (r < 0) != (y < 0) {
			r += y
		}
		return any(r).(T)
	}
}

// uniRemTrunc is JavaScript/Go `%`: the result has the dividend's sign.
func uniRemTrunc[T int64 | float64](a, b T) T {
	switch x := any(a).(type) {
	case int64:
		y := any(b).(int64)
		if y == 0 {
			panic("integer modulo by zero")
		}
		return any(x % y).(T)
	default:
		return any(math.Mod(x.(float64), any(b).(float64))).(T)
	}
}
"#;

pub(crate) fn generate_go_project(ir: &SemanticIr) -> Result<Vec<GeneratedFile>, PluginError> {
    let ctx = build_context(ir)?;
    let mut files = vec![
        GeneratedFile {
            relative_path: "backend/go.mod".to_string(),
            contents: "module backend\n\ngo 1.21\n".to_string(),
        },
        GeneratedFile {
            relative_path: "backend/uni_runtime.go".to_string(),
            contents: RUNTIME.to_string(),
        },
    ];
    let mut used = BTreeSet::new();
    for module in &ir.modules {
        // Mixed-source groups contribute nested paths such as
        // `go/pricing.go`; the Go backend emits one flat package, so the
        // file stem of the basename identifies the generated file. The
        // duplicate-stem check below still refuses basename collisions.
        let normalized = module.name.replace('\\', "/");
        let stem = std::path::Path::new(&normalized)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or_default()
            .to_string();
        if stem.is_empty()
            || stem.starts_with(['_', '.'])
            || stem.ends_with("_test")
            || stem == "uni_runtime"
            || !stem
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return unsupported(format!(
                "source `{}` cannot be mapped to a Go file in one flat package",
                module.name
            ));
        }
        if !used.insert(stem.clone()) {
            return unsupported(format!("two sources map to the Go file `{stem}.go`"));
        }
        let mut lines = vec![
            "// Code generated by UNIVERSAL. DO NOT EDIT.".to_string(),
            "package backend".to_string(),
        ];
        for declaration in &module.declarations {
            lines.push(String::new());
            emit_declaration(declaration, &ctx, &mut lines)?;
        }
        lines.push(String::new());
        files.push(GeneratedFile {
            relative_path: format!("backend/{stem}.go"),
            contents: lines.join("\n"),
        });
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use universal_core::{
        LocalBinding, Parameter, SemanticIrMetadata, SemanticModule, SourceSpan,
        SEMANTIC_IR_SCHEMA_VERSION, SEMANTIC_IR_VERSION,
    };

    fn span() -> SourceSpan {
        SourceSpan {
            source_id: "m.ts".to_string(),
            start_byte: 0,
            end_byte: 1,
        }
    }

    fn int_type() -> TypeRef {
        TypeRef {
            span: span(),
            kind: TypeRefKind::Primitive(PrimitiveType::Integer),
        }
    }

    fn unique(prefix: &str) -> String {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        format!(
            "{prefix}-{}",
            COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        )
    }

    fn identifier(id: &str) -> Expression {
        Expression {
            id: unique("expr"),
            span: span(),
            kind: ExpressionKind::Identifier {
                declaration_id: id.to_string(),
            },
        }
    }

    fn int(value: &str) -> Expression {
        Expression {
            id: unique("lit"),
            span: span(),
            kind: ExpressionKind::Literal {
                value: LiteralValue::Integer(value.to_string()),
            },
        }
    }

    fn statement(id: &str, kind: StatementKind) -> Statement {
        Statement {
            id: id.to_string(),
            span: span(),
            kind,
        }
    }

    fn function(
        id: &str,
        parameters: Vec<Parameter>,
        return_type: TypeRef,
        body: Statement,
    ) -> Declaration {
        Declaration {
            id: id.to_string(),
            name: id.to_string(),
            span: span(),
            kind: DeclarationKind::Function(Box::new(FunctionDeclaration {
                async_: false,
                type_parameters: Vec::new(),
                parameters,
                return_type,
                body: Some(body),
            })),
        }
    }

    fn ir(declarations: Vec<Declaration>) -> SemanticIr {
        SemanticIr {
            metadata: SemanticIrMetadata {
                schema_version: SEMANTIC_IR_SCHEMA_VERSION,
                ir_version: SEMANTIC_IR_VERSION.to_string(),
                source_language: "typescript".to_string(),
                required_features: vec!["modules".to_string()],
            },
            modules: vec![SemanticModule {
                id: "module".to_string(),
                name: "m.ts".to_string(),
                span: span(),
                declarations,
            }],
        }
    }

    #[test]
    fn nested_source_path_maps_to_flat_go_package_file() {
        // Mixed-source conversion hands the Go group sources below its own
        // directory (for example `go/pricing.go`); the generated package is
        // flat, so the basename stem names the emitted file.
        let mut ir = ir(Vec::new());
        ir.modules[0].name = "go/pricing.go".to_string();
        let files = generate_go_project(&ir).unwrap();
        assert!(
            files
                .iter()
                .any(|file| file.relative_path == "backend/pricing.go"),
            "expected backend/pricing.go in {:?}",
            files
                .iter()
                .map(|file| file.relative_path.as_str())
                .collect::<Vec<_>>()
        );

        // Two nested sources with the same basename still collide and are
        // refused rather than silently overwriting each other.
        let mut colliding = ir;
        colliding.modules[0].name = "go/pricing.go".to_string();
        let mut second = colliding.modules[0].clone();
        second.id = "second".to_string();
        second.name = "src/pricing.go".to_string();
        colliding.modules.push(second);
        let error = generate_go_project(&colliding).unwrap_err();
        assert!(
            format!("{error:?}").contains("two sources map to the Go file `pricing.go`"),
            "{error:?}"
        );
    }

    #[test]
    fn three_clause_loop_with_continue_uses_a_go_post_statement() {
        // function tick(n: int): int { return n }
        let tick = function(
            "tick",
            vec![Parameter {
                id: "tick-param".to_string(),
                name: "n".to_string(),
                span: span(),
                ty: int_type(),
            }],
            int_type(),
            statement(
                "tick-body",
                StatementKind::Return {
                    value: Some(identifier("tick-param")),
                },
            ),
        );
        // for (let i: int = 0; i < 3; tick(i)) { if (i == 1) { continue } }
        let initializer = statement(
            "init",
            StatementKind::Let {
                binding: LocalBinding {
                    id: "i".to_string(),
                    name: "i".to_string(),
                    span: span(),
                    ty: Some(int_type()),
                    mutable: true,
                },
                initializer: Some(int("0")),
            },
        );
        let condition = Expression {
            id: "cond".to_string(),
            span: span(),
            kind: ExpressionKind::Binary {
                operator: BinaryOperator::LessThan,
                left: Box::new(identifier("i")),
                right: Box::new(int("3")),
            },
        };
        let update = Expression {
            id: "update".to_string(),
            span: span(),
            kind: ExpressionKind::Call {
                callee: Box::new(identifier("tick")),
                arguments: vec![identifier("i")],
            },
        };
        let comparison = Expression {
            id: "cmp".to_string(),
            span: span(),
            kind: ExpressionKind::Binary {
                operator: BinaryOperator::Equal,
                left: Box::new(identifier("i")),
                right: Box::new(int("1")),
            },
        };
        let if_statement = statement(
            "if",
            StatementKind::If {
                condition: comparison,
                then_branch: Box::new(statement(
                    "if-block",
                    StatementKind::Block {
                        statements: vec![statement("continue", StatementKind::Continue)],
                    },
                )),
                else_branch: None,
            },
        );
        let loop_statement = statement(
            "loop",
            StatementKind::For {
                initializer: Some(Box::new(initializer)),
                condition: Some(condition),
                update: Some(update),
                body: Box::new(statement(
                    "body",
                    StatementKind::Block {
                        statements: vec![if_statement],
                    },
                )),
            },
        );
        let run = function(
            "run",
            Vec::new(),
            TypeRef {
                span: span(),
                kind: TypeRefKind::Primitive(PrimitiveType::Unit),
            },
            statement(
                "run-body",
                StatementKind::Block {
                    statements: vec![loop_statement],
                },
            ),
        );
        let ir = ir(vec![tick, run]);
        assert!(ir.validate().is_valid());

        let files = generate_go_project(&ir).unwrap();
        let source = files
            .iter()
            .find(|file| file.relative_path == "backend/m.go")
            .unwrap();
        assert!(
            source.contents.contains("for ; (i < int64(3)); tick(i) {"),
            "{}",
            source.contents
        );
        assert!(source.contents.contains("continue"));

        // The generated package must be valid Go.
        if std::process::Command::new("go")
            .arg("version")
            .output()
            .is_ok()
        {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = std::env::temp_dir()
                .join(format!("universal-go-unit-{}-{nonce}", std::process::id()));
            std::fs::create_dir_all(&root).unwrap();
            for file in &files {
                let path = root.join(&file.relative_path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, &file.contents).unwrap();
            }
            let build = std::process::Command::new("go")
                .args(["build", "./..."])
                .current_dir(root.join("backend"))
                .env("GOCACHE", root.join("gocache"))
                .output()
                .unwrap();
            assert!(
                build.status.success(),
                "{}",
                String::from_utf8_lossy(&build.stderr)
            );
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn ternary_needs_a_common_provable_branch_type() {
        let n = Parameter {
            id: "n".to_string(),
            name: "n".to_string(),
            span: span(),
            ty: int_type(),
        };
        let conditional = Expression {
            id: "conditional".to_string(),
            span: span(),
            kind: ExpressionKind::Conditional {
                condition: Box::new(Expression {
                    id: "condition".to_string(),
                    span: span(),
                    kind: ExpressionKind::Binary {
                        operator: BinaryOperator::GreaterThan,
                        left: Box::new(identifier("n")),
                        right: Box::new(int("0")),
                    },
                }),
                then_value: Box::new(identifier("n")),
                else_value: Box::new(int("0")),
            },
        };
        let f = function(
            "f",
            vec![n],
            int_type(),
            statement(
                "return",
                StatementKind::Return {
                    value: Some(conditional),
                },
            ),
        );
        let files = generate_go_project(&ir(vec![f])).unwrap();
        let source = files
            .iter()
            .find(|file| file.relative_path == "backend/m.go")
            .unwrap();
        assert!(
            source.contents.contains(
                "return func() int64 { if (n > int64(0)) { return n }; return int64(0) }()"
            ),
            "{}",
            source.contents
        );
    }
}
