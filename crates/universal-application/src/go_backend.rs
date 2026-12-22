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
    "int64",
    "float64",
    "bool",
    "byte",
    "rune",
    "any",
    "error",
    "true",
    "false",
    "nil",
    "iota",
    "min",
    "max",
    "clear",
    "close",
    "self",
    "math",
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
            if matches!(operator, BinaryOperator::Divide)
                && matches!(
                    &right.kind,
                    ExpressionKind::Literal {
                        value: LiteralValue::Integer(v) | LiteralValue::Float(v)
                    } if v.parse::<f64>().is_ok_and(|n| n == 0.0)
                )
            {
                return unsupported("division by a literal zero");
            }
            let left = self::expression(left, ctx)?;
            let right = self::expression(right, ctx)?;
            match operator {
                BinaryOperator::Add => format!("uniAdd({left}, {right})"),
                BinaryOperator::Subtract => format!("uniSub({left}, {right})"),
                BinaryOperator::Multiply => format!("uniMul({left}, {right})"),
                BinaryOperator::Divide => format!("(float64({left}) / float64({right}))"),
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
            format!(
                "{}[int64({})]",
                self::expression(target, ctx)?,
                self::expression(index, ctx)?
            )
        }
        ExpressionKind::Await { .. }
        | ExpressionKind::Object { .. }
        | ExpressionKind::Conditional { .. }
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
        StatementKind::For { .. } => {
            return unsupported(
                "`for` with an update clause, `throw` and `try` have no verified Go mapping yet",
            )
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
        let stem = std::path::Path::new(&module.name)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or_default()
            .to_string();
        if module.name.contains('/')
            || stem.is_empty()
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
