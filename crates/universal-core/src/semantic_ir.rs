use serde::{Serialize, Serializer};
use std::collections::{BTreeSet, HashMap, HashSet};

pub const SEMANTIC_IR_SCHEMA_VERSION: u32 = 1;
pub const SEMANTIC_IR_VERSION: &str = "1.0";
pub const SEMANTIC_IR_SUPPORTED_FEATURES: &[&str] = &[
    "modules",
    "declarations",
    "types",
    "expressions",
    "statements",
    "source-spans",
    "generic-functions",
];

/// Structured, language-independent semantic data supplied by a producer.
///
/// This model does not parse source text or claim that semantic compilation
/// has occurred. Its validator checks structure and declared feature support.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticIr {
    pub metadata: SemanticIrMetadata,
    pub modules: Vec<SemanticModule>,
}

impl Serialize for SemanticIr {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        semantic_ir_json(self).serialize(serializer)
    }
}

impl<'de> serde::Deserialize<'de> for SemanticIr {
    /// Deserialization is the stored-IR entry point, so it applies the
    /// schema-version policy of [`SemanticIr::from_stored_json_value`]: only the
    /// current schema is read, an older one is invalidated and a newer one rejected.
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        SemanticIr::from_stored_json_value(&value).map_err(serde::de::Error::custom)
    }
}

fn semantic_ir_json(ir: &SemanticIr) -> serde_json::Value {
    serde_json::json!({
        "metadata": {
            "schema_version": ir.metadata.schema_version,
            "ir_version": ir.metadata.ir_version,
            "source_language": ir.metadata.source_language,
            "required_features": ir.metadata.required_features,
        },
        "modules": ir.modules.iter().map(module_json).collect::<Vec<_>>(),
    })
}

fn module_json(module: &SemanticModule) -> serde_json::Value {
    serde_json::json!({
        "id": module.id,
        "name": module.name,
        "span": span_json(&module.span),
        "declarations": module.declarations.iter().map(declaration_json).collect::<Vec<_>>(),
    })
}

fn declaration_json(declaration: &Declaration) -> serde_json::Value {
    let kind = match &declaration.kind {
        DeclarationKind::Function(function) => {
            let mut value = serde_json::json!({
                "kind": "function",
                "async": function.async_,
                "parameters": function.parameters.iter().map(parameter_json).collect::<Vec<_>>(),
                "return_type": type_json(&function.return_type),
                "body": function.body.as_ref().map(statement_json),
            });
            // Emitted only when present so IR without generics is byte-identical to before.
            if !function.type_parameters.is_empty() {
                value["type_parameters"] = serde_json::Value::Array(
                    function
                        .type_parameters
                        .iter()
                        .map(type_parameter_json)
                        .collect(),
                );
            }
            value
        }
        DeclarationKind::Variable(variable) => serde_json::json!({
            "kind": "variable",
            "type": type_json(&variable.ty),
            "mutable": variable.mutable,
            "initializer": variable.initializer.as_ref().map(expression_json),
        }),
        DeclarationKind::Type(ty) => serde_json::json!({
            "kind": "type",
            "definition": type_definition_json(&ty.definition),
        }),
        DeclarationKind::Interface(interface) => {
            let mut value = serde_json::json!({
                "kind": "interface",
                "extends": interface.extends,
                "members": interface.members.iter().map(class_member_json).collect::<Vec<_>>(),
            });
            if !interface.type_parameters.is_empty() {
                value["type_parameters"] = serde_json::Value::Array(
                    interface
                        .type_parameters
                        .iter()
                        .map(type_parameter_json)
                        .collect(),
                );
            }
            value
        }
        DeclarationKind::Class(class) => {
            let mut value = serde_json::json!({
                "kind": "class",
                "abstract": class.abstract_,
                "extends": class.extends,
                "implements": class.implements,
                "members": class.members.iter().map(class_member_json).collect::<Vec<_>>(),
            });
            if !class.type_parameters.is_empty() {
                value["type_parameters"] = serde_json::Value::Array(
                    class
                        .type_parameters
                        .iter()
                        .map(type_parameter_json)
                        .collect(),
                );
            }
            value
        }
    };
    serde_json::json!({
        "id": declaration.id,
        "name": declaration.name,
        "span": span_json(&declaration.span),
        "kind": kind,
    })
}

fn class_member_json(member: &ClassMember) -> serde_json::Value {
    let kind = match &member.kind {
        ClassMemberKind::Field { ty, optional } => serde_json::json!({
            "kind": "field",
            "type": type_json(ty),
            "optional": optional,
        }),
        ClassMemberKind::Method(function) => serde_json::json!({
            "kind": "method",
            "async": function.async_,
            "parameters": function.parameters.iter().map(parameter_json).collect::<Vec<_>>(),
            "return_type": type_json(&function.return_type),
            "body": function.body.as_ref().map(statement_json),
        }),
        ClassMemberKind::Constructor(function) => serde_json::json!({
            "kind": "constructor",
            "async": function.async_,
            "parameters": function.parameters.iter().map(parameter_json).collect::<Vec<_>>(),
            "return_type": type_json(&function.return_type),
            "body": function.body.as_ref().map(statement_json),
        }),
    };
    serde_json::json!({
        "id": member.id,
        "name": member.name,
        "span": span_json(&member.span),
        "visibility": match member.visibility {
            Visibility::Public => "public",
            Visibility::Protected => "protected",
            Visibility::Private => "private",
        },
        "kind": kind,
    })
}

fn type_definition_json(definition: &TypeDefinition) -> serde_json::Value {
    match definition {
        TypeDefinition::Alias { target } => serde_json::json!({
            "kind": "alias",
            "target": type_json(target),
        }),
        TypeDefinition::Struct { fields } => serde_json::json!({
            "kind": "struct",
            "fields": fields.iter().map(field_json).collect::<Vec<_>>(),
        }),
        TypeDefinition::Enum { variants } => serde_json::json!({
            "kind": "enum",
            "variants": variants.iter().map(variant_json).collect::<Vec<_>>(),
        }),
    }
}

fn type_parameter_json(parameter: &TypeParameter) -> serde_json::Value {
    let mut value = serde_json::json!({
        "id": parameter.id,
        "name": parameter.name,
        "span": span_json(&parameter.span),
    });
    // Emitted only when present so unbounded parameters serialize as before.
    if !parameter.bounds.is_empty() {
        value["bounds"] = serde_json::json!(parameter.bounds);
    }
    value
}

fn parameter_json(parameter: &Parameter) -> serde_json::Value {
    serde_json::json!({
        "id": parameter.id,
        "name": parameter.name,
        "span": span_json(&parameter.span),
        "type": type_json(&parameter.ty),
    })
}

fn field_json(field: &Field) -> serde_json::Value {
    serde_json::json!({
        "id": field.id,
        "name": field.name,
        "span": span_json(&field.span),
        "type": type_json(&field.ty),
        "optional": field.optional,
    })
}

fn variant_json(variant: &EnumVariant) -> serde_json::Value {
    serde_json::json!({
        "id": variant.id,
        "name": variant.name,
        "span": span_json(&variant.span),
        "fields": variant.fields.iter().map(field_json).collect::<Vec<_>>(),
    })
}

fn type_json(ty: &TypeRef) -> serde_json::Value {
    let kind = match &ty.kind {
        TypeRefKind::Primitive(primitive) => serde_json::json!({
            "kind": "primitive",
            "value": match primitive {
                PrimitiveType::Unit => "unit",
                PrimitiveType::Boolean => "boolean",
                PrimitiveType::Integer => "integer",
                PrimitiveType::Float => "float",
                PrimitiveType::String => "string",
                PrimitiveType::Bytes => "bytes",
            },
        }),
        TypeRefKind::Named(id) => serde_json::json!({
            "kind": "named",
            "id": id,
        }),
        TypeRefKind::Array(element) => serde_json::json!({
            "kind": "array",
            "element": type_json(element),
        }),
        TypeRefKind::Optional(inner) => serde_json::json!({
            "kind": "optional",
            "inner": type_json(inner),
        }),
        TypeRefKind::Tuple(items) => serde_json::json!({
            "kind": "tuple",
            "items": items.iter().map(type_json).collect::<Vec<_>>(),
        }),
        TypeRefKind::Function { parameters, result } => serde_json::json!({
            "kind": "function",
            "parameters": parameters.iter().map(type_json).collect::<Vec<_>>(),
            "result": type_json(result),
        }),
        TypeRefKind::Union(variants) => serde_json::json!({
            "kind": "union",
            "variants": variants.iter().map(type_json).collect::<Vec<_>>(),
        }),
        TypeRefKind::Intersection(variants) => serde_json::json!({
            "kind": "intersection",
            "variants": variants.iter().map(type_json).collect::<Vec<_>>(),
        }),
        TypeRefKind::Generic { base, arguments } => serde_json::json!({
            "kind": "generic",
            "base": type_json(base),
            "arguments": arguments.iter().map(type_json).collect::<Vec<_>>(),
        }),
        TypeRefKind::Map { key, value } => serde_json::json!({
            "kind": "map",
            "key": type_json(key),
            "value": type_json(value),
        }),
        TypeRefKind::Set(element) => serde_json::json!({
            "kind": "set",
            "element": type_json(element),
        }),
    };
    serde_json::json!({
        "span": span_json(&ty.span),
        "kind": kind,
    })
}

fn expression_json(expression: &Expression) -> serde_json::Value {
    let kind = match &expression.kind {
        ExpressionKind::Literal { value } => {
            let value = match value {
                LiteralValue::Unit => serde_json::json!({"kind": "unit"}),
                LiteralValue::Boolean(value) => {
                    serde_json::json!({"kind": "boolean", "value": value})
                }
                LiteralValue::Integer(value) => {
                    serde_json::json!({"kind": "integer", "value": value})
                }
                LiteralValue::Float(value) => serde_json::json!({"kind": "float", "value": value}),
                LiteralValue::String(value) => {
                    serde_json::json!({"kind": "string", "value": value})
                }
            };
            serde_json::json!({"kind": "literal", "value": value})
        }
        ExpressionKind::Identifier { declaration_id } => serde_json::json!({
            "kind": "identifier",
            "declaration_id": declaration_id,
        }),
        ExpressionKind::Call { callee, arguments } => serde_json::json!({
            "kind": "call",
            "callee": expression_json(callee),
            "arguments": arguments.iter().map(expression_json).collect::<Vec<_>>(),
        }),
        ExpressionKind::Binary {
            operator,
            left,
            right,
        } => serde_json::json!({
            "kind": "binary",
            "operator": match operator {
                BinaryOperator::Add => "add",
                BinaryOperator::Subtract => "subtract",
                BinaryOperator::Multiply => "multiply",
                BinaryOperator::Divide => "divide",
                BinaryOperator::FloorDivide => "floor-divide",
                BinaryOperator::Modulo => "modulo",
                BinaryOperator::Remainder => "remainder",
                BinaryOperator::Equal => "equal",
                BinaryOperator::NotEqual => "not-equal",
                BinaryOperator::LessThan => "less-than",
                BinaryOperator::LessThanOrEqual => "less-than-or-equal",
                BinaryOperator::GreaterThan => "greater-than",
                BinaryOperator::GreaterThanOrEqual => "greater-than-or-equal",
                BinaryOperator::And => "and",
                BinaryOperator::Or => "or",
            },
            "left": expression_json(left),
            "right": expression_json(right),
        }),
        ExpressionKind::Member { target, member } => serde_json::json!({
            "kind": "member",
            "target": expression_json(target),
            "member": member,
        }),
        ExpressionKind::Unary { operator, operand } => serde_json::json!({
            "kind": "unary",
            "operator": match operator {
                UnaryOperator::Negate => "negate",
                UnaryOperator::Not => "not",
            },
            "operand": expression_json(operand),
        }),
        ExpressionKind::Index { target, index } => serde_json::json!({
            "kind": "index",
            "target": expression_json(target),
            "index": expression_json(index),
        }),
        ExpressionKind::Await { value } => serde_json::json!({
            "kind": "await",
            "value": expression_json(value),
        }),
        ExpressionKind::Length { value, float } => serde_json::json!({
            "kind": "length",
            "value": expression_json(value),
            "float": float,
        }),
        ExpressionKind::Array { elements } => serde_json::json!({
            "kind": "array",
            "elements": elements.iter().map(expression_json).collect::<Vec<_>>(),
        }),
        ExpressionKind::Object { entries } => serde_json::json!({
            "kind": "object",
            "entries": entries
                .iter()
                .map(|entry| serde_json::json!({
                    "key": entry.key,
                    "value": expression_json(&entry.value),
                }))
                .collect::<Vec<_>>(),
        }),
        ExpressionKind::Map { entries } => serde_json::json!({
            "kind": "map",
            "entries": entries
                .iter()
                .map(|entry| serde_json::json!({
                    "key": expression_json(&entry.key),
                    "value": expression_json(&entry.value),
                }))
                .collect::<Vec<_>>(),
        }),
        ExpressionKind::Set { elements } => serde_json::json!({
            "kind": "set",
            "elements": elements.iter().map(expression_json).collect::<Vec<_>>(),
        }),
        ExpressionKind::Contains {
            collection,
            value,
            set,
        } => serde_json::json!({
            "kind": "contains",
            "collection": expression_json(collection),
            "value": expression_json(value),
            "set": set,
        }),
        ExpressionKind::MapGet { collection, key } => serde_json::json!({
            "kind": "map_get",
            "collection": expression_json(collection),
            "key": expression_json(key),
        }),
        ExpressionKind::SetInsert { collection, value } => serde_json::json!({
            "kind": "set_insert",
            "collection": expression_json(collection),
            "value": expression_json(value),
        }),
        ExpressionKind::CollectionDelete {
            collection,
            value,
            set,
        } => serde_json::json!({
            "kind": "collection_delete",
            "collection": expression_json(collection),
            "value": expression_json(value),
            "set": set,
        }),
        ExpressionKind::CollectionClear { collection } => serde_json::json!({
            "kind": "collection_clear",
            "collection": expression_json(collection),
        }),
        ExpressionKind::New { callee, arguments } => serde_json::json!({
            "kind": "new",
            "callee": expression_json(callee),
            "arguments": arguments.iter().map(expression_json).collect::<Vec<_>>(),
        }),
        ExpressionKind::Conditional {
            condition,
            then_value,
            else_value,
        } => serde_json::json!({
            "kind": "conditional",
            "condition": expression_json(condition),
            "then": expression_json(then_value),
            "else": expression_json(else_value),
        }),
        ExpressionKind::Lambda { parameters, body } => serde_json::json!({
            "kind": "lambda",
            "parameters": parameters.iter().map(parameter_json).collect::<Vec<_>>(),
            "body": expression_json(body),
        }),
    };
    serde_json::json!({
        "id": expression.id,
        "span": span_json(&expression.span),
        "kind": kind,
    })
}

fn statement_json(statement: &Statement) -> serde_json::Value {
    let kind = match &statement.kind {
        StatementKind::Block { statements } => serde_json::json!({
            "kind": "block",
            "statements": statements.iter().map(statement_json).collect::<Vec<_>>(),
        }),
        StatementKind::Let {
            binding,
            initializer,
        } => serde_json::json!({
            "kind": "let",
            "binding": local_binding_json(binding),
            "initializer": initializer.as_ref().map(expression_json),
        }),
        StatementKind::Expression { expression } => serde_json::json!({
            "kind": "expression",
            "expression": expression_json(expression),
        }),
        StatementKind::Return { value } => serde_json::json!({
            "kind": "return",
            "value": value.as_ref().map(expression_json),
        }),
        StatementKind::If {
            condition,
            then_branch,
            else_branch,
        } => serde_json::json!({
            "kind": "if",
            "condition": expression_json(condition),
            "then_branch": statement_json(then_branch),
            "else_branch": else_branch.as_ref().map(|branch| statement_json(branch)),
        }),
        StatementKind::While { condition, body } => serde_json::json!({
            "kind": "while",
            "condition": expression_json(condition),
            "body": statement_json(body),
        }),
        StatementKind::Assignment { target, value } => serde_json::json!({
            "kind": "assignment",
            "target": expression_json(target),
            "value": expression_json(value),
        }),
        StatementKind::For {
            initializer,
            condition,
            update,
            body,
        } => serde_json::json!({
            "kind": "for",
            "initializer": initializer.as_ref().map(|statement| statement_json(statement)),
            "condition": condition.as_ref().map(expression_json),
            "update": update.as_ref().map(expression_json),
            "body": statement_json(body),
        }),
        StatementKind::ForEach {
            binding,
            iterable,
            body,
        } => serde_json::json!({
            "kind": "for-each",
            "binding": local_binding_json(binding),
            "iterable": expression_json(iterable),
            "body": statement_json(body),
        }),
        StatementKind::Throw { value } => serde_json::json!({
            "kind": "throw",
            "value": expression_json(value),
        }),
        StatementKind::Try {
            body,
            catch,
            finally,
        } => serde_json::json!({
            "kind": "try",
            "body": statement_json(body),
            "catch": catch.as_ref().map(|catch| serde_json::json!({
                "binding": catch.binding.as_ref().map(local_binding_json),
                "body": statement_json(&catch.body),
            })),
            "finally": finally.as_ref().map(|statement| statement_json(statement)),
        }),
        StatementKind::Switch {
            discriminant,
            cases,
        } => serde_json::json!({
            "kind": "switch",
            "discriminant": expression_json(discriminant),
            "cases": cases
                .iter()
                .map(|case| serde_json::json!({
                    "test": case.test.as_ref().map(expression_json),
                    "statements": case.statements.iter().map(statement_json).collect::<Vec<_>>(),
                }))
                .collect::<Vec<_>>(),
        }),
        StatementKind::Break => serde_json::json!({"kind": "break"}),
        StatementKind::Continue => serde_json::json!({"kind": "continue"}),
    };
    serde_json::json!({
        "id": statement.id,
        "span": span_json(&statement.span),
        "kind": kind,
    })
}

fn local_binding_json(binding: &LocalBinding) -> serde_json::Value {
    let mut value = serde_json::json!({
        "id": binding.id,
        "name": binding.name,
        "span": span_json(&binding.span),
        "type": binding.ty.as_ref().map(type_json),
    });
    // Emitted only when true so IR without the metadata is byte-identical to before.
    if binding.mutable {
        value["mutable"] = serde_json::json!(true);
    }
    value
}

fn span_json(span: &SourceSpan) -> serde_json::Value {
    serde_json::json!({
        "source_id": span.source_id,
        "start_byte": span.start_byte,
        "end_byte": span.end_byte,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticIrMetadata {
    pub schema_version: u32,
    pub ir_version: String,
    pub source_language: String,
    pub required_features: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SourceSpan {
    pub source_id: String,
    pub start_byte: u64,
    pub end_byte: u64,
}

/// A 1-based line and column position inside a source text.
///
/// Columns are counted in UTF-8 bytes within the line, matching the
/// Tree-sitter positions the frontends use; a multi-byte character therefore
/// advances the column by its byte length.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LineColumn {
    pub line: usize,
    pub column: usize,
}

fn line_column(source: &str, offset: u64) -> LineColumn {
    let bytes = source.as_bytes();
    let offset = usize::try_from(offset)
        .unwrap_or(usize::MAX)
        .min(bytes.len());
    let mut line = 1;
    let mut line_start = 0;
    for (index, byte) in bytes[..offset].iter().enumerate() {
        if *byte == b'\n' {
            line += 1;
            line_start = index + 1;
        }
    }
    LineColumn {
        line,
        column: offset - line_start + 1,
    }
}

impl SourceSpan {
    /// 1-based line/column of `start_byte` in `source`.
    ///
    /// Offsets past the end of the text are clamped; the IR stores byte offsets
    /// only, so line and column are derived from the source when a diagnostic
    /// needs to be rendered.
    pub fn start_position(&self, source: &str) -> LineColumn {
        line_column(source, self.start_byte)
    }

    /// 1-based line/column of `end_byte` in `source` (see [`Self::start_position`]).
    pub fn end_position(&self, source: &str) -> LineColumn {
        line_column(source, self.end_byte)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticModule {
    pub id: String,
    pub name: String,
    pub span: SourceSpan,
    pub declarations: Vec<Declaration>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration {
    pub id: String,
    pub name: String,
    pub span: SourceSpan,
    pub kind: DeclarationKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeclarationKind {
    Function(Box<FunctionDeclaration>),
    Variable(VariableDeclaration),
    Type(TypeDeclaration),
    Class(Box<ClassDeclaration>),
    Interface(Box<InterfaceDeclaration>),
}

/// A named set of method signatures (a TypeScript `interface` with methods, a Rust
/// `trait`, a Python `Protocol`). Members must be bodiless methods; data-only
/// interfaces remain `Type` structs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterfaceDeclaration {
    /// Unconstrained type parameters, visible only inside this interface.
    pub type_parameters: Vec<TypeParameter>,
    /// Extended interface declaration IDs.
    pub extends: Vec<String>,
    pub members: Vec<ClassMember>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassDeclaration {
    pub abstract_: bool,
    /// Unconstrained type parameters, visible only inside this class.
    pub type_parameters: Vec<TypeParameter>,
    /// Base class or interface declaration IDs.
    pub extends: Vec<String>,
    /// Implemented interface declaration IDs.
    pub implements: Vec<String>,
    pub members: Vec<ClassMember>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    Public,
    Protected,
    Private,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassMember {
    pub id: String,
    pub name: String,
    pub span: SourceSpan,
    pub visibility: Visibility,
    pub kind: ClassMemberKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClassMemberKind {
    Field { ty: TypeRef, optional: bool },
    Method(FunctionDeclaration),
    Constructor(FunctionDeclaration),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionDeclaration {
    pub async_: bool,
    /// Unconstrained generic parameters (functions only). Constraints are not modeled yet.
    pub type_parameters: Vec<TypeParameter>,
    pub parameters: Vec<Parameter>,
    pub return_type: TypeRef,
    pub body: Option<Statement>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeParameter {
    pub id: String,
    pub name: String,
    /// Interface declaration IDs the argument must implement (`T extends Shape`).
    pub bounds: Vec<String>,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parameter {
    pub id: String,
    pub name: String,
    pub span: SourceSpan,
    pub ty: TypeRef,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariableDeclaration {
    pub ty: TypeRef,
    pub mutable: bool,
    pub initializer: Option<Expression>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeDeclaration {
    pub definition: TypeDefinition,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeDefinition {
    Alias { target: TypeRef },
    Struct { fields: Vec<Field> },
    Enum { variants: Vec<EnumVariant> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub id: String,
    pub name: String,
    pub span: SourceSpan,
    pub ty: TypeRef,
    pub optional: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumVariant {
    pub id: String,
    pub name: String,
    pub span: SourceSpan,
    pub fields: Vec<Field>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeRef {
    pub span: SourceSpan,
    pub kind: TypeRefKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeRefKind {
    Primitive(PrimitiveType),
    Named(String),
    Array(Box<TypeRef>),
    Optional(Box<TypeRef>),
    Tuple(Vec<TypeRef>),
    Function {
        parameters: Vec<TypeRef>,
        result: Box<TypeRef>,
    },
    Union(Vec<TypeRef>),
    Intersection(Vec<TypeRef>),
    Generic {
        base: Box<TypeRef>,
        arguments: Vec<TypeRef>,
    },
    Map {
        key: Box<TypeRef>,
        value: Box<TypeRef>,
    },
    Set(Box<TypeRef>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrimitiveType {
    Unit,
    Boolean,
    Integer,
    Float,
    String,
    Bytes,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expression {
    pub id: String,
    pub span: SourceSpan,
    pub kind: ExpressionKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpressionKind {
    Literal {
        value: LiteralValue,
    },
    Identifier {
        declaration_id: String,
    },
    Call {
        callee: Box<Expression>,
        arguments: Vec<Expression>,
    },
    Binary {
        operator: BinaryOperator,
        left: Box<Expression>,
        right: Box<Expression>,
    },
    Member {
        target: Box<Expression>,
        member: String,
    },
    Unary {
        operator: UnaryOperator,
        operand: Box<Expression>,
    },
    Index {
        target: Box<Expression>,
        index: Box<Expression>,
    },
    Await {
        value: Box<Expression>,
    },
    /// Number of elements of an array value. `float` selects the numeric type of the
    /// result (TypeScript's `number` is a float, Python/Go lengths are integers).
    Length {
        value: Box<Expression>,
        float: bool,
    },
    Array {
        elements: Vec<Expression>,
    },
    Object {
        entries: Vec<ObjectEntry>,
    },
    /// Insertion-ordered mapping literal. `Object` stays the string-keyed
    /// record form; `Map` allows arbitrary expression keys.
    Map {
        entries: Vec<MapEntry>,
    },
    /// Insertion-ordered set literal.
    Set {
        elements: Vec<Expression>,
    },
    /// Membership: `value in collection` / `collection.has(value)`.
    /// `set` selects a set (`contains`) instead of a map (`contains_key` on the
    /// key) for targets whose collection APIs differ.
    Contains {
        collection: Box<Expression>,
        value: Box<Expression>,
        set: bool,
    },
    /// Map lookup with absent-key semantics: `map.get(key)` (TypeScript) /
    /// `dict.get(key)` (Python). A missing key yields the unit/`None` value
    /// (an optional at use sites), unlike `Index`, which fails on a missing
    /// key. Sets have no `get` and are refused by frontends.
    MapGet {
        collection: Box<Expression>,
        key: Box<Expression>,
    },
    /// Set insertion as an expression statement: `set.add(value)`
    /// (TypeScript) / `s.add(value)` (Python). Adding a duplicate is a
    /// no-op in both source languages. The value of the expression is not
    /// modeled (TypeScript returns the set); frontends only produce it in
    /// statement position. Backends that take collections by value (Rust)
    /// only render it for locally created sets.
    SetInsert {
        collection: Box<Expression>,
        value: Box<Expression>,
    },
    /// Removal with a boolean result: `collection.delete(value)` /
    /// `collection.delete(key)` (TypeScript). `set` selects a set
    /// (`HashSet::remove`) instead of a map (`HashMap::remove`); removing
    /// an absent member yields `false`, never an error. Backends that take
    /// collections by value (Rust) only render it for locally created
    /// collections.
    CollectionDelete {
        collection: Box<Expression>,
        value: Box<Expression>,
        set: bool,
    },
    /// Wholesale removal: `collection.clear()` (TypeScript / Python).
    /// Frontends only produce it in statement position (both source
    /// languages return no value). Backends that take collections by value
    /// (Rust) only render it for locally created collections.
    CollectionClear {
        collection: Box<Expression>,
    },
    New {
        callee: Box<Expression>,
        arguments: Vec<Expression>,
    },
    Conditional {
        condition: Box<Expression>,
        then_value: Box<Expression>,
        else_value: Box<Expression>,
    },
    Lambda {
        parameters: Vec<Parameter>,
        body: Box<Expression>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectEntry {
    pub key: String,
    pub value: Expression,
}

/// One key/value pair of an insertion-ordered [`ExpressionKind::Map`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapEntry {
    pub key: Expression,
    pub value: Expression,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiteralValue {
    Unit,
    Boolean(bool),
    Integer(String),
    Float(String),
    String(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOperator {
    Add,
    Subtract,
    Multiply,
    Divide,
    /// Floor division: the quotient rounded toward negative infinity
    /// (Python's `//`), which differs from truncating integer division.
    FloorDivide,
    /// Floor modulo: the result has the sign of the divisor (Python's `%`).
    Modulo,
    /// Truncating remainder: the result has the sign of the dividend
    /// (JavaScript, Go and Rust's `%`).
    Remainder,
    Equal,
    NotEqual,
    LessThan,
    LessThanOrEqual,
    GreaterThan,
    GreaterThanOrEqual,
    And,
    Or,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOperator {
    Negate,
    Not,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Statement {
    pub id: String,
    pub span: SourceSpan,
    pub kind: StatementKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatementKind {
    Block {
        statements: Vec<Statement>,
    },
    Let {
        binding: LocalBinding,
        initializer: Option<Expression>,
    },
    Expression {
        expression: Expression,
    },
    Return {
        value: Option<Expression>,
    },
    If {
        condition: Expression,
        then_branch: Box<Statement>,
        else_branch: Option<Box<Statement>>,
    },
    While {
        condition: Expression,
        body: Box<Statement>,
    },
    Assignment {
        target: Expression,
        value: Expression,
    },
    For {
        initializer: Option<Box<Statement>>,
        condition: Option<Expression>,
        update: Option<Expression>,
        body: Box<Statement>,
    },
    ForEach {
        binding: LocalBinding,
        iterable: Expression,
        body: Box<Statement>,
    },
    Throw {
        value: Expression,
    },
    Try {
        body: Box<Statement>,
        catch: Option<CatchClause>,
        finally: Option<Box<Statement>>,
    },
    Switch {
        discriminant: Expression,
        cases: Vec<SwitchCase>,
    },
    Break,
    Continue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatchClause {
    pub binding: Option<LocalBinding>,
    pub body: Box<Statement>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchCase {
    /// `None` is the `default` case.
    pub test: Option<Expression>,
    pub statements: Vec<Statement>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalBinding {
    pub id: String,
    pub name: String,
    pub span: SourceSpan,
    pub ty: Option<TypeRef>,
    /// Whether the source allows the binding to be reassigned (`let`/`var`/`:=`
    /// or a Python local that is reassigned). `const` and Python never-rebound
    /// locals are immutable. Backends that need it (Rust `let mut`) consume it.
    pub mutable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticIrDiagnostic {
    pub code: String,
    pub message: String,
    pub node_id: Option<String>,
    pub span: Option<SourceSpan>,
    /// Other source locations that explain this diagnostic, such as the first
    /// definition of a duplicated node ID.
    pub related_spans: Vec<SourceSpan>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticIrValidation {
    pub diagnostics: Vec<SemanticIrDiagnostic>,
}

impl SemanticIrValidation {
    pub fn is_valid(&self) -> bool {
        self.diagnostics.is_empty()
    }
}

/// Why a stored IR document was not accepted. See
/// [`SemanticIr::from_stored_json_value`] for the schema policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoredIrError {
    /// The document declares an older schema. It is invalidated explicitly and
    /// must be re-generated; it is never migrated in place.
    OutdatedSchema { found: u32, supported: u32 },
    /// The document declares a newer schema than this compiler understands.
    NewerSchema { found: u32, supported: u32 },
    /// The document claims the current schema but does not match its strict wire format.
    Malformed(String),
}

impl std::fmt::Display for StoredIrError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoredIrError::OutdatedSchema { found, supported } => write!(
                formatter,
                "stored IR schema version {found} is outdated (this compiler reads {supported}); no migration is defined, re-generate the IR"
            ),
            StoredIrError::NewerSchema { found, supported } => write!(
                formatter,
                "stored IR schema version {found} was written by a newer compiler (this compiler reads {supported})"
            ),
            StoredIrError::Malformed(message) => {
                write!(formatter, "stored IR is malformed: {message}")
            }
        }
    }
}

impl std::error::Error for StoredIrError {}

impl SemanticIr {
    /// Performs structural validation only; it does not analyze source semantics.
    pub fn validate(&self) -> SemanticIrValidation {
        self.validate_with_supported_features(SEMANTIC_IR_SUPPORTED_FEATURES)
    }

    pub fn validate_with_supported_features(
        &self,
        supported_features: &[&str],
    ) -> SemanticIrValidation {
        Validator::new(self, supported_features).validate()
    }

    /// Reads a persistent IR document (cache entry, stored artifact, plugin payload)
    /// under the schema-version policy.
    ///
    /// The policy is deliberately conservative: only
    /// [`SEMANTIC_IR_SCHEMA_VERSION`] is understood. An older document is
    /// **invalidated explicitly** instead of being migrated or reinterpreted,
    /// because a field that changed meaning between versions would deserialize
    /// into a plausible but subtly wrong IR. A newer document is rejected because
    /// this compiler cannot know its fields. Callers that accept old data must
    /// re-generate it with the current compiler.
    ///
    /// Unlike [`Self::from_json_value`], which is the raw strict wire reader used
    /// by `Deserialize`, this checks the declared version *before* interpreting
    /// any node.
    pub fn from_stored_json_value(value: &serde_json::Value) -> Result<Self, StoredIrError> {
        let schema_version = value
            .get("metadata")
            .and_then(|metadata| metadata.get("schema_version"))
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| {
                StoredIrError::Malformed(
                    "$.metadata.schema_version must be a non-negative integer".to_owned(),
                )
            })?;
        let schema_version = u32::try_from(schema_version).map_err(|_| {
            StoredIrError::Malformed("$.metadata.schema_version is out of range".to_owned())
        })?;
        match schema_version.cmp(&SEMANTIC_IR_SCHEMA_VERSION) {
            std::cmp::Ordering::Less => Err(StoredIrError::OutdatedSchema {
                found: schema_version,
                supported: SEMANTIC_IR_SCHEMA_VERSION,
            }),
            std::cmp::Ordering::Greater => Err(StoredIrError::NewerSchema {
                found: schema_version,
                supported: SEMANTIC_IR_SCHEMA_VERSION,
            }),
            std::cmp::Ordering::Equal => {
                Self::from_json_value(value).map_err(StoredIrError::Malformed)
            }
        }
    }

    /// Reads stored IR text under the same policy as [`Self::from_stored_json_value`].
    pub fn from_stored_json_str(text: &str) -> Result<Self, StoredIrError> {
        let value: serde_json::Value = serde_json::from_str(text)
            .map_err(|error| StoredIrError::Malformed(format!("invalid IR JSON: {error}")))?;
        Self::from_stored_json_value(&value)
    }
}

struct Validator<'a> {
    ir: &'a SemanticIr,
    supported_features: HashSet<String>,
    diagnostics: Vec<SemanticIrDiagnostic>,
    ids: HashMap<&'a str, Option<SourceSpan>>,
    declaration_ids: HashSet<&'a str>,
    type_ids: HashSet<&'a str>,
    /// Type parameters of the function currently being collected; visible only there.
    scoped_type_parameters: Vec<&'a str>,
    references: Vec<(&'a str, &'static str, Option<SourceSpan>)>,
}

impl<'a> Validator<'a> {
    fn new(ir: &'a SemanticIr, supported_features: &[&str]) -> Self {
        Self {
            ir,
            supported_features: supported_features
                .iter()
                .map(|feature| (*feature).to_owned())
                .collect(),
            diagnostics: Vec::new(),
            ids: HashMap::new(),
            declaration_ids: HashSet::new(),
            type_ids: HashSet::new(),
            scoped_type_parameters: Vec::new(),
            references: Vec::new(),
        }
    }

    fn validate(mut self) -> SemanticIrValidation {
        if self.ir.metadata.schema_version != SEMANTIC_IR_SCHEMA_VERSION {
            self.push(
                "unsupported_schema_version",
                format!(
                    "Schema version {} is not supported (expected {}).",
                    self.ir.metadata.schema_version, SEMANTIC_IR_SCHEMA_VERSION
                ),
                None,
                None,
            );
        }
        if self.ir.metadata.ir_version != SEMANTIC_IR_VERSION {
            self.push(
                "unsupported_ir_version",
                format!(
                    "IR version {} is not supported (expected {}).",
                    self.ir.metadata.ir_version, SEMANTIC_IR_VERSION
                ),
                None,
                None,
            );
        }
        if self.ir.metadata.source_language.trim().is_empty() {
            self.push(
                "missing_source_language",
                "Source language metadata must not be empty.".to_owned(),
                None,
                None,
            );
        }

        let mut declared_features = BTreeSet::new();
        for feature in &self.ir.metadata.required_features {
            if !declared_features.insert(feature) {
                self.push(
                    "duplicate_feature",
                    format!("Required feature '{feature}' is listed more than once."),
                    None,
                    None,
                );
            }
            if !self.supported_features.contains(feature.as_str()) {
                self.push(
                    "unsupported_feature",
                    format!("Required feature '{feature}' is not supported."),
                    None,
                    None,
                );
            }
        }

        for module in &self.ir.modules {
            self.register_id(&module.id, Some(&module.span));
            for declaration in &module.declarations {
                self.register_id(&declaration.id, Some(&declaration.span));
                self.declaration_ids.insert(&declaration.id);
                if matches!(
                    &declaration.kind,
                    DeclarationKind::Type(_)
                        | DeclarationKind::Class(_)
                        | DeclarationKind::Interface(_)
                ) {
                    self.type_ids.insert(&declaration.id);
                }
            }
        }

        for module in &self.ir.modules {
            for declaration in &module.declarations {
                self.collect_declaration(declaration);
            }
        }

        for (reference, kind, span) in std::mem::take(&mut self.references) {
            let valid = match kind {
                "declaration" => self.declaration_ids.contains(reference),
                "type" => self.type_ids.contains(reference),
                _ => false,
            };
            if !valid {
                self.push(
                    if kind == "type" {
                        "invalid_type_reference"
                    } else {
                        "invalid_reference"
                    },
                    format!("Referenced {kind} ID '{reference}' does not exist."),
                    None,
                    span,
                );
            }
        }

        SemanticIrValidation {
            diagnostics: self.diagnostics,
        }
    }

    fn register_id(&mut self, id: &'a str, span: Option<&SourceSpan>) {
        let span = span.cloned();
        if let Some(span) = &span {
            self.validate_span(span);
        }
        if id.is_empty() {
            self.push(
                "empty_id",
                "Node IDs must not be empty.".to_owned(),
                Some(id.to_owned()),
                span.clone(),
            );
        }
        if self.ids.contains_key(id) {
            // Point at the first definition as well, so the diagnostic is actionable.
            let original = self.ids.get(id).cloned().flatten();
            self.push_related(
                "duplicate_id",
                format!("Node ID '{id}' is used more than once."),
                Some(id.to_owned()),
                span,
                original.into_iter().collect(),
            );
        } else {
            self.ids.insert(id, span);
        }
    }

    fn collect_declaration(&mut self, declaration: &'a Declaration) {
        match &declaration.kind {
            DeclarationKind::Function(function) => {
                let scope_start = self.scoped_type_parameters.len();
                for type_parameter in &function.type_parameters {
                    self.collect_type_parameter(type_parameter);
                }
                for parameter in &function.parameters {
                    self.register_id(&parameter.id, Some(&parameter.span));
                    self.declaration_ids.insert(&parameter.id);
                    self.collect_type(&parameter.ty);
                }
                self.collect_type(&function.return_type);
                if let Some(body) = &function.body {
                    self.collect_statement(body);
                }
                self.scoped_type_parameters.truncate(scope_start);
            }
            DeclarationKind::Variable(variable) => {
                self.collect_type(&variable.ty);
                if let Some(initializer) = &variable.initializer {
                    self.collect_expression(initializer);
                }
            }
            DeclarationKind::Type(ty) => match &ty.definition {
                TypeDefinition::Alias { target } => self.collect_type(target),
                TypeDefinition::Struct { fields } => {
                    for field in fields {
                        self.collect_field(field);
                    }
                }
                TypeDefinition::Enum { variants } => {
                    for variant in variants {
                        self.register_id(&variant.id, Some(&variant.span));
                        for field in &variant.fields {
                            self.collect_field(field);
                        }
                    }
                }
            },
            DeclarationKind::Interface(interface) => {
                let interface_scope_start = self.scoped_type_parameters.len();
                for type_parameter in &interface.type_parameters {
                    self.collect_type_parameter(type_parameter);
                }
                for reference in &interface.extends {
                    self.references.push((reference, "type", None));
                }
                for member in &interface.members {
                    self.register_id(&member.id, Some(&member.span));
                    match &member.kind {
                        ClassMemberKind::Method(function) if function.body.is_none() => {
                            for parameter in &function.parameters {
                                self.register_id(&parameter.id, Some(&parameter.span));
                                self.declaration_ids.insert(&parameter.id);
                                self.collect_type(&parameter.ty);
                            }
                            self.collect_type(&function.return_type);
                        }
                        _ => self.push(
                            "invalid_interface_member",
                            "Interface members must be bodiless methods.".to_owned(),
                            Some(member.id.clone()),
                            Some(member.span.clone()),
                        ),
                    }
                }
                self.scoped_type_parameters.truncate(interface_scope_start);
            }
            DeclarationKind::Class(class) => {
                let class_scope_start = self.scoped_type_parameters.len();
                for type_parameter in &class.type_parameters {
                    self.collect_type_parameter(type_parameter);
                }
                for reference in class.extends.iter().chain(class.implements.iter()) {
                    self.references.push((reference, "type", None));
                }
                for member in &class.members {
                    self.register_id(&member.id, Some(&member.span));
                    match &member.kind {
                        ClassMemberKind::Field { ty, .. } => self.collect_type(ty),
                        ClassMemberKind::Method(function)
                        | ClassMemberKind::Constructor(function) => {
                            for parameter in &function.parameters {
                                self.register_id(&parameter.id, Some(&parameter.span));
                                self.declaration_ids.insert(&parameter.id);
                                self.collect_type(&parameter.ty);
                            }
                            self.collect_type(&function.return_type);
                            if let Some(body) = &function.body {
                                self.collect_statement(body);
                            }
                        }
                    }
                }
                self.scoped_type_parameters.truncate(class_scope_start);
            }
        }
    }

    fn collect_type_parameter(&mut self, type_parameter: &'a TypeParameter) {
        self.register_id(&type_parameter.id, Some(&type_parameter.span));
        self.scoped_type_parameters.push(&type_parameter.id);
        for bound in &type_parameter.bounds {
            self.references
                .push((bound, "type", Some(type_parameter.span.clone())));
        }
    }

    fn collect_field(&mut self, field: &'a Field) {
        self.register_id(&field.id, Some(&field.span));
        self.collect_type(&field.ty);
    }

    fn collect_type(&mut self, ty: &'a TypeRef) {
        self.validate_span(&ty.span);
        match &ty.kind {
            TypeRefKind::Named(id) => {
                if !self.scoped_type_parameters.contains(&id.as_str()) {
                    self.references.push((id, "type", Some(ty.span.clone())));
                }
            }
            TypeRefKind::Array(inner) | TypeRefKind::Optional(inner) => {
                self.collect_type(inner);
            }
            TypeRefKind::Tuple(items) => {
                for item in items {
                    self.collect_type(item);
                }
            }
            TypeRefKind::Union(variants) | TypeRefKind::Intersection(variants) => {
                for variant in variants {
                    self.collect_type(variant);
                }
            }
            TypeRefKind::Generic { base, arguments } => {
                self.collect_type(base);
                for argument in arguments {
                    self.collect_type(argument);
                }
            }
            TypeRefKind::Map { key, value } => {
                self.collect_type(key);
                self.collect_type(value);
            }
            TypeRefKind::Set(element) => self.collect_type(element),
            TypeRefKind::Function { parameters, result } => {
                for parameter in parameters {
                    self.collect_type(parameter);
                }
                self.collect_type(result);
            }
            TypeRefKind::Primitive(_) => {}
        }
    }

    fn collect_expression(&mut self, expression: &'a Expression) {
        self.register_id(&expression.id, Some(&expression.span));
        match &expression.kind {
            ExpressionKind::Literal { .. } => {}
            ExpressionKind::Identifier { declaration_id } => {
                self.references
                    .push((declaration_id, "declaration", Some(expression.span.clone())))
            }
            ExpressionKind::Call { callee, arguments } => {
                self.collect_expression(callee);
                for argument in arguments {
                    self.collect_expression(argument);
                }
            }
            ExpressionKind::Binary { left, right, .. } => {
                self.collect_expression(left);
                self.collect_expression(right);
            }
            ExpressionKind::Member { target, .. } => self.collect_expression(target),
            ExpressionKind::Unary { operand, .. } => self.collect_expression(operand),
            ExpressionKind::Index { target, index } => {
                self.collect_expression(target);
                self.collect_expression(index);
            }
            ExpressionKind::Await { value } | ExpressionKind::Length { value, .. } => {
                self.collect_expression(value)
            }
            ExpressionKind::Array { elements } => {
                for element in elements {
                    self.collect_expression(element);
                }
            }
            ExpressionKind::Object { entries } => {
                for entry in entries {
                    self.collect_expression(&entry.value);
                }
            }
            ExpressionKind::Map { entries } => {
                for entry in entries {
                    self.collect_expression(&entry.key);
                    self.collect_expression(&entry.value);
                }
            }
            ExpressionKind::Set { elements } => {
                for element in elements {
                    self.collect_expression(element);
                }
            }
            ExpressionKind::Contains {
                collection, value, ..
            } => {
                self.collect_expression(collection);
                self.collect_expression(value);
            }
            ExpressionKind::MapGet { collection, key } => {
                self.collect_expression(collection);
                self.collect_expression(key);
            }
            ExpressionKind::SetInsert { collection, value } => {
                self.collect_expression(collection);
                self.collect_expression(value);
            }
            ExpressionKind::CollectionDelete {
                collection, value, ..
            } => {
                self.collect_expression(collection);
                self.collect_expression(value);
            }
            ExpressionKind::CollectionClear { collection } => {
                self.collect_expression(collection);
            }
            ExpressionKind::New { callee, arguments } => {
                self.collect_expression(callee);
                for argument in arguments {
                    self.collect_expression(argument);
                }
            }
            ExpressionKind::Conditional {
                condition,
                then_value,
                else_value,
            } => {
                self.collect_expression(condition);
                self.collect_expression(then_value);
                self.collect_expression(else_value);
            }
            ExpressionKind::Lambda { parameters, body } => {
                for parameter in parameters {
                    self.register_id(&parameter.id, Some(&parameter.span));
                    self.declaration_ids.insert(&parameter.id);
                    self.collect_type(&parameter.ty);
                }
                self.collect_expression(body);
            }
        }
    }

    fn collect_statement(&mut self, statement: &'a Statement) {
        self.register_id(&statement.id, Some(&statement.span));
        match &statement.kind {
            StatementKind::Block { statements } => {
                for statement in statements {
                    self.collect_statement(statement);
                }
            }
            StatementKind::Let {
                binding,
                initializer,
            } => {
                self.register_id(&binding.id, Some(&binding.span));
                self.declaration_ids.insert(&binding.id);
                if let Some(ty) = &binding.ty {
                    self.collect_type(ty);
                }
                if let Some(initializer) = initializer {
                    self.collect_expression(initializer);
                }
            }
            StatementKind::Expression { expression } => self.collect_expression(expression),
            StatementKind::Return { value } => {
                if let Some(value) = value {
                    self.collect_expression(value);
                }
            }
            StatementKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.collect_expression(condition);
                self.collect_statement(then_branch);
                if let Some(branch) = else_branch {
                    self.collect_statement(branch);
                }
            }
            StatementKind::While { condition, body } => {
                self.collect_expression(condition);
                self.collect_statement(body);
            }
            StatementKind::Assignment { target, value } => {
                self.collect_expression(target);
                self.collect_expression(value);
            }
            StatementKind::For {
                initializer,
                condition,
                update,
                body,
            } => {
                if let Some(initializer) = initializer {
                    self.collect_statement(initializer);
                }
                if let Some(condition) = condition {
                    self.collect_expression(condition);
                }
                if let Some(update) = update {
                    self.collect_expression(update);
                }
                self.collect_statement(body);
            }
            StatementKind::ForEach {
                binding,
                iterable,
                body,
            } => {
                self.register_id(&binding.id, Some(&binding.span));
                self.declaration_ids.insert(&binding.id);
                if let Some(ty) = &binding.ty {
                    self.collect_type(ty);
                }
                self.collect_expression(iterable);
                self.collect_statement(body);
            }
            StatementKind::Break | StatementKind::Continue => {}
            StatementKind::Throw { value } => self.collect_expression(value),
            StatementKind::Try {
                body,
                catch,
                finally,
            } => {
                self.collect_statement(body);
                if let Some(catch) = catch {
                    if let Some(binding) = &catch.binding {
                        self.register_id(&binding.id, Some(&binding.span));
                        self.declaration_ids.insert(&binding.id);
                        if let Some(ty) = &binding.ty {
                            self.collect_type(ty);
                        }
                    }
                    self.collect_statement(&catch.body);
                }
                if let Some(finally) = finally {
                    self.collect_statement(finally);
                }
            }
            StatementKind::Switch {
                discriminant,
                cases,
            } => {
                self.collect_expression(discriminant);
                for case in cases {
                    if let Some(test) = &case.test {
                        self.collect_expression(test);
                    }
                    for statement in &case.statements {
                        self.collect_statement(statement);
                    }
                }
            }
        }
    }

    fn push(
        &mut self,
        code: &'static str,
        message: String,
        node_id: Option<String>,
        span: Option<SourceSpan>,
    ) {
        self.push_related(code, message, node_id, span, Vec::new());
    }

    fn push_related(
        &mut self,
        code: &'static str,
        message: String,
        node_id: Option<String>,
        span: Option<SourceSpan>,
        related_spans: Vec<SourceSpan>,
    ) {
        self.diagnostics.push(SemanticIrDiagnostic {
            code: code.to_owned(),
            message,
            node_id,
            span,
            related_spans,
        });
    }

    fn validate_span(&mut self, span: &SourceSpan) {
        if span.source_id.trim().is_empty() {
            self.push(
                "missing_source_id",
                "Source spans must identify a source file.".to_owned(),
                None,
                Some(span.clone()),
            );
        }
        if span.start_byte > span.end_byte {
            self.push(
                "invalid_source_span",
                "Source span start must not be after its end.".to_owned(),
                None,
                Some(span.clone()),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Strict deserialization
// ---------------------------------------------------------------------------
//
// The IR is serialized with a stable hand-written wire format, so it is
// deserialized from that same JSON shape rather than from a derived struct
// representation. Unknown fields, missing fields, and wrong value kinds are
// rejected with a path-qualified message instead of being silently defaulted.

fn ir_object<'a>(
    value: &'a serde_json::Value,
    path: &str,
) -> Result<&'a serde_json::Map<String, serde_json::Value>, String> {
    value
        .as_object()
        .ok_or_else(|| format!("{path} must be an object"))
}

fn ir_reject_unknown(
    map: &serde_json::Map<String, serde_json::Value>,
    allowed: &[&str],
    path: &str,
) -> Result<(), String> {
    if let Some(key) = map.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(format!("unknown field `{path}.{key}`"));
    }
    Ok(())
}

fn ir_required<'a>(
    map: &'a serde_json::Map<String, serde_json::Value>,
    key: &str,
    path: &str,
) -> Result<&'a serde_json::Value, String> {
    map.get(key)
        .ok_or_else(|| format!("missing required field `{path}.{key}`"))
}

fn ir_string(
    map: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    path: &str,
) -> Result<String, String> {
    ir_required(map, key, path)?
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| format!("{path}.{key} must be a string"))
}

fn ir_u64(
    map: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    path: &str,
) -> Result<u64, String> {
    ir_required(map, key, path)?
        .as_u64()
        .ok_or_else(|| format!("{path}.{key} must be a non-negative integer"))
}

fn ir_bool(
    map: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    path: &str,
) -> Result<bool, String> {
    ir_required(map, key, path)?
        .as_bool()
        .ok_or_else(|| format!("{path}.{key} must be a boolean"))
}

/// An optional boolean field: absent (or null) is `false`, anything else must be a
/// real boolean. Used for additive metadata that older IR documents never had.
fn ir_optional_bool(
    map: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    path: &str,
) -> Result<bool, String> {
    match map.get(key) {
        None | Some(serde_json::Value::Null) => Ok(false),
        Some(value) => value
            .as_bool()
            .ok_or_else(|| format!("{path}.{key} must be a boolean")),
    }
}

fn ir_array<'a>(
    map: &'a serde_json::Map<String, serde_json::Value>,
    key: &str,
    path: &str,
) -> Result<&'a Vec<serde_json::Value>, String> {
    ir_required(map, key, path)?
        .as_array()
        .ok_or_else(|| format!("{path}.{key} must be an array"))
}

fn ir_string_array(
    map: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    path: &str,
) -> Result<Vec<String>, String> {
    ir_array(map, key, path)?
        .iter()
        .enumerate()
        .map(|(index, item)| {
            item.as_str()
                .map(str::to_string)
                .ok_or_else(|| format!("{path}.{key}[{index}] must be a string"))
        })
        .collect()
}

fn ir_kind<'a>(
    map: &'a serde_json::Map<String, serde_json::Value>,
    path: &str,
) -> Result<&'a str, String> {
    ir_required(map, "kind", path)?
        .as_str()
        .ok_or_else(|| format!("{path}.kind must be a string"))
}

fn ir_span(
    map: &serde_json::Map<String, serde_json::Value>,
    path: &str,
) -> Result<SourceSpan, String> {
    let span_path = format!("{path}.span");
    let object = ir_object(ir_required(map, "span", path)?, &span_path)?;
    ir_reject_unknown(object, &["source_id", "start_byte", "end_byte"], &span_path)?;
    Ok(SourceSpan {
        source_id: ir_string(object, "source_id", &span_path)?,
        start_byte: ir_u64(object, "start_byte", &span_path)?,
        end_byte: ir_u64(object, "end_byte", &span_path)?,
    })
}

impl SemanticIr {
    pub fn from_json_value(value: &serde_json::Value) -> Result<Self, String> {
        let path = "$";
        let object = ir_object(value, path)?;
        ir_reject_unknown(object, &["metadata", "modules"], path)?;

        let metadata_path = "$.metadata";
        let metadata = ir_object(ir_required(object, "metadata", path)?, metadata_path)?;
        ir_reject_unknown(
            metadata,
            &[
                "schema_version",
                "ir_version",
                "source_language",
                "required_features",
            ],
            metadata_path,
        )?;
        let metadata = SemanticIrMetadata {
            schema_version: u32::try_from(ir_u64(metadata, "schema_version", metadata_path)?)
                .map_err(|_| format!("{metadata_path}.schema_version is out of range"))?,
            ir_version: ir_string(metadata, "ir_version", metadata_path)?,
            source_language: ir_string(metadata, "source_language", metadata_path)?,
            required_features: ir_string_array(metadata, "required_features", metadata_path)?,
        };

        let modules = ir_array(object, "modules", path)?
            .iter()
            .enumerate()
            .map(|(index, module)| {
                let path = format!("$.modules[{index}]");
                let module = ir_object(module, &path)?;
                ir_reject_unknown(module, &["id", "name", "span", "declarations"], &path)?;
                let declarations = ir_array(module, "declarations", &path)?
                    .iter()
                    .enumerate()
                    .map(|(index, declaration)| {
                        ir_declaration(declaration, &format!("{path}.declarations[{index}]"))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(SemanticModule {
                    id: ir_string(module, "id", &path)?,
                    name: ir_string(module, "name", &path)?,
                    span: ir_span(module, &path)?,
                    declarations,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;

        Ok(SemanticIr { metadata, modules })
    }
}

fn ir_declaration(value: &serde_json::Value, path: &str) -> Result<Declaration, String> {
    let declaration = ir_object(value, path)?;
    ir_reject_unknown(declaration, &["id", "name", "span", "kind"], path)?;
    let kind_path = format!("{path}.kind");
    let kind_object = ir_object(ir_required(declaration, "kind", path)?, &kind_path)?;
    let kind_name = ir_kind(kind_object, &kind_path)?;
    let kind = match kind_name {
        "function" => {
            ir_reject_unknown(
                kind_object,
                &[
                    "kind",
                    "async",
                    "type_parameters",
                    "parameters",
                    "return_type",
                    "body",
                ],
                &kind_path,
            )?;
            DeclarationKind::Function(Box::new(ir_function_fields(kind_object, &kind_path)?))
        }
        "variable" => {
            ir_reject_unknown(
                kind_object,
                &["kind", "type", "mutable", "initializer"],
                &kind_path,
            )?;
            let initializer = match kind_object.get("initializer") {
                None | Some(serde_json::Value::Null) => None,
                Some(initializer) => Some(ir_expression(
                    initializer,
                    &format!("{kind_path}.initializer"),
                )?),
            };
            DeclarationKind::Variable(VariableDeclaration {
                ty: ir_type_ref(
                    ir_required(kind_object, "type", &kind_path)?,
                    &format!("{kind_path}.type"),
                )?,
                mutable: ir_bool(kind_object, "mutable", &kind_path)?,
                initializer,
            })
        }
        "type" => {
            ir_reject_unknown(kind_object, &["kind", "definition"], &kind_path)?;
            DeclarationKind::Type(TypeDeclaration {
                definition: ir_type_definition(
                    ir_required(kind_object, "definition", &kind_path)?,
                    &format!("{kind_path}.definition"),
                )?,
            })
        }
        "class" => {
            ir_reject_unknown(
                kind_object,
                &[
                    "kind",
                    "abstract",
                    "type_parameters",
                    "extends",
                    "implements",
                    "members",
                ],
                &kind_path,
            )?;
            DeclarationKind::Class(Box::new(ClassDeclaration {
                abstract_: ir_bool(kind_object, "abstract", &kind_path)?,
                type_parameters: ir_type_parameters(kind_object, &kind_path)?,
                extends: ir_string_array(kind_object, "extends", &kind_path)?,
                implements: ir_string_array(kind_object, "implements", &kind_path)?,
                members: ir_array(kind_object, "members", &kind_path)?
                    .iter()
                    .enumerate()
                    .map(|(index, member)| {
                        ir_class_member(member, &format!("{kind_path}.members[{index}]"))
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            }))
        }
        "interface" => {
            ir_reject_unknown(
                kind_object,
                &["kind", "type_parameters", "extends", "members"],
                &kind_path,
            )?;
            DeclarationKind::Interface(Box::new(InterfaceDeclaration {
                type_parameters: ir_type_parameters(kind_object, &kind_path)?,
                extends: ir_string_array(kind_object, "extends", &kind_path)?,
                members: ir_array(kind_object, "members", &kind_path)?
                    .iter()
                    .enumerate()
                    .map(|(index, member)| {
                        ir_class_member(member, &format!("{kind_path}.members[{index}]"))
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            }))
        }
        other => return Err(format!("{kind_path}.kind has unsupported value `{other}`")),
    };
    Ok(Declaration {
        id: ir_string(declaration, "id", path)?,
        name: ir_string(declaration, "name", path)?,
        span: ir_span(declaration, path)?,
        kind,
    })
}

fn ir_type_parameters(
    map: &serde_json::Map<String, serde_json::Value>,
    path: &str,
) -> Result<Vec<TypeParameter>, String> {
    match map.get("type_parameters") {
        None => Ok(Vec::new()),
        Some(_) => ir_array(map, "type_parameters", path)?
            .iter()
            .enumerate()
            .map(|(index, value)| {
                let at = format!("{path}.type_parameters[{index}]");
                let object = ir_object(value, &at)?;
                ir_reject_unknown(object, &["id", "name", "bounds", "span"], &at)?;
                Ok(TypeParameter {
                    id: ir_string(object, "id", &at)?,
                    name: ir_string(object, "name", &at)?,
                    bounds: if object.contains_key("bounds") {
                        ir_string_array(object, "bounds", &at)?
                    } else {
                        Vec::new()
                    },
                    span: ir_span(object, &at)?,
                })
            })
            .collect(),
    }
}

fn ir_class_member(value: &serde_json::Value, path: &str) -> Result<ClassMember, String> {
    let member = ir_object(value, path)?;
    ir_reject_unknown(member, &["id", "name", "span", "visibility", "kind"], path)?;
    let visibility = match ir_string(member, "visibility", path)?.as_str() {
        "public" => Visibility::Public,
        "protected" => Visibility::Protected,
        "private" => Visibility::Private,
        other => return Err(format!("{path}.visibility has unsupported value `{other}`")),
    };
    let kind_path = format!("{path}.kind");
    let kind_object = ir_object(ir_required(member, "kind", path)?, &kind_path)?;
    let kind = match ir_kind(kind_object, &kind_path)? {
        "field" => {
            ir_reject_unknown(kind_object, &["kind", "type", "optional"], &kind_path)?;
            ClassMemberKind::Field {
                ty: ir_type_ref(
                    ir_required(kind_object, "type", &kind_path)?,
                    &format!("{kind_path}.type"),
                )?,
                optional: ir_bool(kind_object, "optional", &kind_path)?,
            }
        }
        "method" => {
            ir_reject_unknown(
                kind_object,
                &["kind", "async", "parameters", "return_type", "body"],
                &kind_path,
            )?;
            ClassMemberKind::Method(ir_function_fields(kind_object, &kind_path)?)
        }
        "constructor" => {
            ir_reject_unknown(
                kind_object,
                &["kind", "async", "parameters", "return_type", "body"],
                &kind_path,
            )?;
            ClassMemberKind::Constructor(ir_function_fields(kind_object, &kind_path)?)
        }
        other => return Err(format!("{kind_path}.kind has unsupported value `{other}`")),
    };
    Ok(ClassMember {
        id: ir_string(member, "id", path)?,
        name: ir_string(member, "name", path)?,
        span: ir_span(member, path)?,
        visibility,
        kind,
    })
}

fn ir_parameter(value: &serde_json::Value, path: &str) -> Result<Parameter, String> {
    let parameter = ir_object(value, path)?;
    ir_reject_unknown(parameter, &["id", "name", "span", "type"], path)?;
    Ok(Parameter {
        id: ir_string(parameter, "id", path)?,
        name: ir_string(parameter, "name", path)?,
        span: ir_span(parameter, path)?,
        ty: ir_type_ref(
            ir_required(parameter, "type", path)?,
            &format!("{path}.type"),
        )?,
    })
}

fn ir_function_fields(
    map: &serde_json::Map<String, serde_json::Value>,
    path: &str,
) -> Result<FunctionDeclaration, String> {
    let parameters = ir_array(map, "parameters", path)?
        .iter()
        .enumerate()
        .map(|(index, parameter)| ir_parameter(parameter, &format!("{path}.parameters[{index}]")))
        .collect::<Result<Vec<_>, String>>()?;
    let return_type = ir_type_ref(
        ir_required(map, "return_type", path)?,
        &format!("{path}.return_type"),
    )?;
    let body = match map.get("body") {
        None | Some(serde_json::Value::Null) => None,
        Some(body) => Some(ir_statement(body, &format!("{path}.body"))?),
    };
    let type_parameters = ir_type_parameters(map, path)?;
    Ok(FunctionDeclaration {
        async_: ir_bool(map, "async", path)?,
        type_parameters,
        parameters,
        return_type,
        body,
    })
}

fn ir_type_definition(value: &serde_json::Value, path: &str) -> Result<TypeDefinition, String> {
    let definition = ir_object(value, path)?;
    let kind = ir_kind(definition, path)?;
    match kind {
        "alias" => {
            ir_reject_unknown(definition, &["kind", "target"], path)?;
            Ok(TypeDefinition::Alias {
                target: ir_type_ref(
                    ir_required(definition, "target", path)?,
                    &format!("{path}.target"),
                )?,
            })
        }
        "struct" => {
            ir_reject_unknown(definition, &["kind", "fields"], path)?;
            Ok(TypeDefinition::Struct {
                fields: ir_array(definition, "fields", path)?
                    .iter()
                    .enumerate()
                    .map(|(index, field)| ir_field(field, &format!("{path}.fields[{index}]")))
                    .collect::<Result<Vec<_>, _>>()?,
            })
        }
        "enum" => {
            ir_reject_unknown(definition, &["kind", "variants"], path)?;
            Ok(TypeDefinition::Enum {
                variants: ir_array(definition, "variants", path)?
                    .iter()
                    .enumerate()
                    .map(|(index, variant)| {
                        let path = format!("{path}.variants[{index}]");
                        let variant = ir_object(variant, &path)?;
                        ir_reject_unknown(variant, &["id", "name", "span", "fields"], &path)?;
                        Ok::<EnumVariant, String>(EnumVariant {
                            id: ir_string(variant, "id", &path)?,
                            name: ir_string(variant, "name", &path)?,
                            span: ir_span(variant, &path)?,
                            fields: ir_array(variant, "fields", &path)?
                                .iter()
                                .enumerate()
                                .map(|(index, field)| {
                                    ir_field(field, &format!("{path}.fields[{index}]"))
                                })
                                .collect::<Result<Vec<_>, _>>()?,
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            })
        }
        other => Err(format!("{path}.kind has unsupported value `{other}`")),
    }
}

fn ir_field(value: &serde_json::Value, path: &str) -> Result<Field, String> {
    let field = ir_object(value, path)?;
    ir_reject_unknown(field, &["id", "name", "span", "type", "optional"], path)?;
    Ok(Field {
        id: ir_string(field, "id", path)?,
        name: ir_string(field, "name", path)?,
        span: ir_span(field, path)?,
        ty: ir_type_ref(ir_required(field, "type", path)?, &format!("{path}.type"))?,
        optional: ir_bool(field, "optional", path)?,
    })
}

fn ir_type_ref(value: &serde_json::Value, path: &str) -> Result<TypeRef, String> {
    let ty = ir_object(value, path)?;
    ir_reject_unknown(ty, &["span", "kind"], path)?;
    let kind_path = format!("{path}.kind");
    let kind_object = ir_object(ir_required(ty, "kind", path)?, &kind_path)?;
    let kind_name = ir_kind(kind_object, &kind_path)?;
    let kind = match kind_name {
        "primitive" => {
            ir_reject_unknown(kind_object, &["kind", "value"], &kind_path)?;
            let value = ir_string(kind_object, "value", &kind_path)?;
            let primitive = match value.as_str() {
                "unit" => PrimitiveType::Unit,
                "boolean" => PrimitiveType::Boolean,
                "integer" => PrimitiveType::Integer,
                "float" => PrimitiveType::Float,
                "string" => PrimitiveType::String,
                "bytes" => PrimitiveType::Bytes,
                other => return Err(format!("{kind_path}.value has unsupported value `{other}`")),
            };
            TypeRefKind::Primitive(primitive)
        }
        "named" => {
            ir_reject_unknown(kind_object, &["kind", "id"], &kind_path)?;
            TypeRefKind::Named(ir_string(kind_object, "id", &kind_path)?)
        }
        "array" => {
            ir_reject_unknown(kind_object, &["kind", "element"], &kind_path)?;
            TypeRefKind::Array(Box::new(ir_type_ref(
                ir_required(kind_object, "element", &kind_path)?,
                &format!("{kind_path}.element"),
            )?))
        }
        "optional" => {
            ir_reject_unknown(kind_object, &["kind", "inner"], &kind_path)?;
            TypeRefKind::Optional(Box::new(ir_type_ref(
                ir_required(kind_object, "inner", &kind_path)?,
                &format!("{kind_path}.inner"),
            )?))
        }
        "tuple" => {
            ir_reject_unknown(kind_object, &["kind", "items"], &kind_path)?;
            TypeRefKind::Tuple(
                ir_array(kind_object, "items", &kind_path)?
                    .iter()
                    .enumerate()
                    .map(|(index, item)| ir_type_ref(item, &format!("{kind_path}.items[{index}]")))
                    .collect::<Result<Vec<_>, _>>()?,
            )
        }
        "function" => {
            ir_reject_unknown(kind_object, &["kind", "parameters", "result"], &kind_path)?;
            TypeRefKind::Function {
                parameters: ir_array(kind_object, "parameters", &kind_path)?
                    .iter()
                    .enumerate()
                    .map(|(index, parameter)| {
                        ir_type_ref(parameter, &format!("{kind_path}.parameters[{index}]"))
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                result: Box::new(ir_type_ref(
                    ir_required(kind_object, "result", &kind_path)?,
                    &format!("{kind_path}.result"),
                )?),
            }
        }
        "union" | "intersection" => {
            ir_reject_unknown(kind_object, &["kind", "variants"], &kind_path)?;
            let variants = ir_array(kind_object, "variants", &kind_path)?
                .iter()
                .enumerate()
                .map(|(index, variant)| {
                    ir_type_ref(variant, &format!("{kind_path}.variants[{index}]"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            if kind_name == "union" {
                TypeRefKind::Union(variants)
            } else {
                TypeRefKind::Intersection(variants)
            }
        }
        "generic" => {
            ir_reject_unknown(kind_object, &["kind", "base", "arguments"], &kind_path)?;
            TypeRefKind::Generic {
                base: Box::new(ir_type_ref(
                    ir_required(kind_object, "base", &kind_path)?,
                    &format!("{kind_path}.base"),
                )?),
                arguments: ir_array(kind_object, "arguments", &kind_path)?
                    .iter()
                    .enumerate()
                    .map(|(index, argument)| {
                        ir_type_ref(argument, &format!("{kind_path}.arguments[{index}]"))
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            }
        }
        "map" => {
            ir_reject_unknown(kind_object, &["kind", "key", "value"], &kind_path)?;
            TypeRefKind::Map {
                key: Box::new(ir_type_ref(
                    ir_required(kind_object, "key", &kind_path)?,
                    &format!("{kind_path}.key"),
                )?),
                value: Box::new(ir_type_ref(
                    ir_required(kind_object, "value", &kind_path)?,
                    &format!("{kind_path}.value"),
                )?),
            }
        }
        "set" => {
            ir_reject_unknown(kind_object, &["kind", "element"], &kind_path)?;
            TypeRefKind::Set(Box::new(ir_type_ref(
                ir_required(kind_object, "element", &kind_path)?,
                &format!("{kind_path}.element"),
            )?))
        }
        other => return Err(format!("{kind_path}.kind has unsupported value `{other}`")),
    };
    Ok(TypeRef {
        span: ir_span(ty, path)?,
        kind,
    })
}

fn ir_expression(value: &serde_json::Value, path: &str) -> Result<Expression, String> {
    let expression = ir_object(value, path)?;
    ir_reject_unknown(expression, &["id", "span", "kind"], path)?;
    let kind_path = format!("{path}.kind");
    let kind_object = ir_object(ir_required(expression, "kind", path)?, &kind_path)?;
    let kind_name = ir_kind(kind_object, &kind_path)?;
    let kind = match kind_name {
        "literal" => {
            ir_reject_unknown(kind_object, &["kind", "value"], &kind_path)?;
            let value_path = format!("{kind_path}.value");
            let literal = ir_object(ir_required(kind_object, "value", &kind_path)?, &value_path)?;
            let literal_kind = ir_kind(literal, &value_path)?;
            let value = match literal_kind {
                "unit" => {
                    ir_reject_unknown(literal, &["kind"], &value_path)?;
                    LiteralValue::Unit
                }
                "boolean" => {
                    ir_reject_unknown(literal, &["kind", "value"], &value_path)?;
                    LiteralValue::Boolean(ir_bool(literal, "value", &value_path)?)
                }
                "integer" => {
                    ir_reject_unknown(literal, &["kind", "value"], &value_path)?;
                    LiteralValue::Integer(ir_string(literal, "value", &value_path)?)
                }
                "float" => {
                    ir_reject_unknown(literal, &["kind", "value"], &value_path)?;
                    LiteralValue::Float(ir_string(literal, "value", &value_path)?)
                }
                "string" => {
                    ir_reject_unknown(literal, &["kind", "value"], &value_path)?;
                    LiteralValue::String(ir_string(literal, "value", &value_path)?)
                }
                other => return Err(format!("{value_path}.kind has unsupported value `{other}`")),
            };
            ExpressionKind::Literal { value }
        }
        "identifier" => {
            ir_reject_unknown(kind_object, &["kind", "declaration_id"], &kind_path)?;
            ExpressionKind::Identifier {
                declaration_id: ir_string(kind_object, "declaration_id", &kind_path)?,
            }
        }
        "call" => {
            ir_reject_unknown(kind_object, &["kind", "callee", "arguments"], &kind_path)?;
            ExpressionKind::Call {
                callee: Box::new(ir_expression(
                    ir_required(kind_object, "callee", &kind_path)?,
                    &format!("{kind_path}.callee"),
                )?),
                arguments: ir_array(kind_object, "arguments", &kind_path)?
                    .iter()
                    .enumerate()
                    .map(|(index, argument)| {
                        ir_expression(argument, &format!("{kind_path}.arguments[{index}]"))
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            }
        }
        "binary" => {
            ir_reject_unknown(
                kind_object,
                &["kind", "operator", "left", "right"],
                &kind_path,
            )?;
            let operator = ir_string(kind_object, "operator", &kind_path)?;
            let operator = match operator.as_str() {
                "add" => BinaryOperator::Add,
                "subtract" => BinaryOperator::Subtract,
                "multiply" => BinaryOperator::Multiply,
                "divide" => BinaryOperator::Divide,
                "floor-divide" => BinaryOperator::FloorDivide,
                "modulo" => BinaryOperator::Modulo,
                "remainder" => BinaryOperator::Remainder,
                "equal" => BinaryOperator::Equal,
                "not-equal" => BinaryOperator::NotEqual,
                "less-than" => BinaryOperator::LessThan,
                "less-than-or-equal" => BinaryOperator::LessThanOrEqual,
                "greater-than" => BinaryOperator::GreaterThan,
                "greater-than-or-equal" => BinaryOperator::GreaterThanOrEqual,
                "and" => BinaryOperator::And,
                "or" => BinaryOperator::Or,
                other => {
                    return Err(format!(
                        "{kind_path}.operator has unsupported value `{other}`"
                    ))
                }
            };
            ExpressionKind::Binary {
                operator,
                left: Box::new(ir_expression(
                    ir_required(kind_object, "left", &kind_path)?,
                    &format!("{kind_path}.left"),
                )?),
                right: Box::new(ir_expression(
                    ir_required(kind_object, "right", &kind_path)?,
                    &format!("{kind_path}.right"),
                )?),
            }
        }
        "member" => {
            ir_reject_unknown(kind_object, &["kind", "target", "member"], &kind_path)?;
            ExpressionKind::Member {
                target: Box::new(ir_expression(
                    ir_required(kind_object, "target", &kind_path)?,
                    &format!("{kind_path}.target"),
                )?),
                member: ir_string(kind_object, "member", &kind_path)?,
            }
        }
        "unary" => {
            ir_reject_unknown(kind_object, &["kind", "operator", "operand"], &kind_path)?;
            let operator = ir_string(kind_object, "operator", &kind_path)?;
            let operator = match operator.as_str() {
                "negate" => UnaryOperator::Negate,
                "not" => UnaryOperator::Not,
                other => {
                    return Err(format!(
                        "{kind_path}.operator has unsupported value `{other}`"
                    ))
                }
            };
            ExpressionKind::Unary {
                operator,
                operand: Box::new(ir_expression(
                    ir_required(kind_object, "operand", &kind_path)?,
                    &format!("{kind_path}.operand"),
                )?),
            }
        }
        "index" => {
            ir_reject_unknown(kind_object, &["kind", "target", "index"], &kind_path)?;
            ExpressionKind::Index {
                target: Box::new(ir_expression(
                    ir_required(kind_object, "target", &kind_path)?,
                    &format!("{kind_path}.target"),
                )?),
                index: Box::new(ir_expression(
                    ir_required(kind_object, "index", &kind_path)?,
                    &format!("{kind_path}.index"),
                )?),
            }
        }
        "await" => {
            ir_reject_unknown(kind_object, &["kind", "value"], &kind_path)?;
            ExpressionKind::Await {
                value: Box::new(ir_expression(
                    ir_required(kind_object, "value", &kind_path)?,
                    &format!("{kind_path}.value"),
                )?),
            }
        }
        "length" => {
            ir_reject_unknown(kind_object, &["kind", "value", "float"], &kind_path)?;
            ExpressionKind::Length {
                value: Box::new(ir_expression(
                    ir_required(kind_object, "value", &kind_path)?,
                    &format!("{kind_path}.value"),
                )?),
                float: ir_required(kind_object, "float", &kind_path)?
                    .as_bool()
                    .ok_or_else(|| format!("{kind_path}.float must be a boolean"))?,
            }
        }
        "array" => {
            ir_reject_unknown(kind_object, &["kind", "elements"], &kind_path)?;
            ExpressionKind::Array {
                elements: ir_array(kind_object, "elements", &kind_path)?
                    .iter()
                    .enumerate()
                    .map(|(index, element)| {
                        ir_expression(element, &format!("{kind_path}.elements[{index}]"))
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            }
        }
        "object" => {
            ir_reject_unknown(kind_object, &["kind", "entries"], &kind_path)?;
            ExpressionKind::Object {
                entries: ir_array(kind_object, "entries", &kind_path)?
                    .iter()
                    .enumerate()
                    .map(|(index, entry)| {
                        let path = format!("{kind_path}.entries[{index}]");
                        let entry = ir_object(entry, &path)?;
                        ir_reject_unknown(entry, &["key", "value"], &path)?;
                        Ok(ObjectEntry {
                            key: ir_string(entry, "key", &path)?,
                            value: ir_expression(
                                ir_required(entry, "value", &path)?,
                                &format!("{path}.value"),
                            )?,
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()?,
            }
        }
        "map" => {
            ir_reject_unknown(kind_object, &["kind", "entries"], &kind_path)?;
            ExpressionKind::Map {
                entries: ir_array(kind_object, "entries", &kind_path)?
                    .iter()
                    .enumerate()
                    .map(|(index, entry)| {
                        let path = format!("{kind_path}.entries[{index}]");
                        let entry = ir_object(entry, &path)?;
                        ir_reject_unknown(entry, &["key", "value"], &path)?;
                        Ok(MapEntry {
                            key: ir_expression(
                                ir_required(entry, "key", &path)?,
                                &format!("{path}.key"),
                            )?,
                            value: ir_expression(
                                ir_required(entry, "value", &path)?,
                                &format!("{path}.value"),
                            )?,
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()?,
            }
        }
        "set" => {
            ir_reject_unknown(kind_object, &["kind", "elements"], &kind_path)?;
            ExpressionKind::Set {
                elements: ir_array(kind_object, "elements", &kind_path)?
                    .iter()
                    .enumerate()
                    .map(|(index, element)| {
                        ir_expression(element, &format!("{kind_path}.elements[{index}]"))
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            }
        }
        "contains" => {
            ir_reject_unknown(
                kind_object,
                &["kind", "collection", "value", "set"],
                &kind_path,
            )?;
            ExpressionKind::Contains {
                collection: Box::new(ir_expression(
                    ir_required(kind_object, "collection", &kind_path)?,
                    &format!("{kind_path}.collection"),
                )?),
                value: Box::new(ir_expression(
                    ir_required(kind_object, "value", &kind_path)?,
                    &format!("{kind_path}.value"),
                )?),
                set: ir_required(kind_object, "set", &kind_path)?
                    .as_bool()
                    .ok_or_else(|| format!("{kind_path}.set must be a boolean"))?,
            }
        }
        "map_get" => {
            ir_reject_unknown(kind_object, &["kind", "collection", "key"], &kind_path)?;
            ExpressionKind::MapGet {
                collection: Box::new(ir_expression(
                    ir_required(kind_object, "collection", &kind_path)?,
                    &format!("{kind_path}.collection"),
                )?),
                key: Box::new(ir_expression(
                    ir_required(kind_object, "key", &kind_path)?,
                    &format!("{kind_path}.key"),
                )?),
            }
        }
        "set_insert" => {
            ir_reject_unknown(kind_object, &["kind", "collection", "value"], &kind_path)?;
            ExpressionKind::SetInsert {
                collection: Box::new(ir_expression(
                    ir_required(kind_object, "collection", &kind_path)?,
                    &format!("{kind_path}.collection"),
                )?),
                value: Box::new(ir_expression(
                    ir_required(kind_object, "value", &kind_path)?,
                    &format!("{kind_path}.value"),
                )?),
            }
        }
        "collection_delete" => {
            ir_reject_unknown(
                kind_object,
                &["kind", "collection", "value", "set"],
                &kind_path,
            )?;
            ExpressionKind::CollectionDelete {
                collection: Box::new(ir_expression(
                    ir_required(kind_object, "collection", &kind_path)?,
                    &format!("{kind_path}.collection"),
                )?),
                value: Box::new(ir_expression(
                    ir_required(kind_object, "value", &kind_path)?,
                    &format!("{kind_path}.value"),
                )?),
                set: ir_required(kind_object, "set", &kind_path)?
                    .as_bool()
                    .ok_or_else(|| format!("{kind_path}.set must be a boolean"))?,
            }
        }
        "collection_clear" => {
            ir_reject_unknown(kind_object, &["kind", "collection"], &kind_path)?;
            ExpressionKind::CollectionClear {
                collection: Box::new(ir_expression(
                    ir_required(kind_object, "collection", &kind_path)?,
                    &format!("{kind_path}.collection"),
                )?),
            }
        }
        "new" => {
            ir_reject_unknown(kind_object, &["kind", "callee", "arguments"], &kind_path)?;
            ExpressionKind::New {
                callee: Box::new(ir_expression(
                    ir_required(kind_object, "callee", &kind_path)?,
                    &format!("{kind_path}.callee"),
                )?),
                arguments: ir_array(kind_object, "arguments", &kind_path)?
                    .iter()
                    .enumerate()
                    .map(|(index, argument)| {
                        ir_expression(argument, &format!("{kind_path}.arguments[{index}]"))
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            }
        }
        "conditional" => {
            ir_reject_unknown(
                kind_object,
                &["kind", "condition", "then", "else"],
                &kind_path,
            )?;
            ExpressionKind::Conditional {
                condition: Box::new(ir_expression(
                    ir_required(kind_object, "condition", &kind_path)?,
                    &format!("{kind_path}.condition"),
                )?),
                then_value: Box::new(ir_expression(
                    ir_required(kind_object, "then", &kind_path)?,
                    &format!("{kind_path}.then"),
                )?),
                else_value: Box::new(ir_expression(
                    ir_required(kind_object, "else", &kind_path)?,
                    &format!("{kind_path}.else"),
                )?),
            }
        }
        "lambda" => {
            ir_reject_unknown(kind_object, &["kind", "parameters", "body"], &kind_path)?;
            let parameters = ir_array(kind_object, "parameters", &kind_path)?
                .iter()
                .enumerate()
                .map(|(index, parameter)| {
                    ir_parameter(parameter, &format!("{kind_path}.parameters[{index}]"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            ExpressionKind::Lambda {
                parameters,
                body: Box::new(ir_expression(
                    ir_required(kind_object, "body", &kind_path)?,
                    &format!("{kind_path}.body"),
                )?),
            }
        }
        other => return Err(format!("{kind_path}.kind has unsupported value `{other}`")),
    };
    Ok(Expression {
        id: ir_string(expression, "id", path)?,
        span: ir_span(expression, path)?,
        kind,
    })
}

fn ir_local_binding(value: &serde_json::Value, path: &str) -> Result<LocalBinding, String> {
    let binding = ir_object(value, path)?;
    ir_reject_unknown(binding, &["id", "name", "span", "type", "mutable"], path)?;
    Ok(LocalBinding {
        id: ir_string(binding, "id", path)?,
        name: ir_string(binding, "name", path)?,
        span: ir_span(binding, path)?,
        ty: match binding.get("type") {
            None | Some(serde_json::Value::Null) => None,
            Some(ty) => Some(ir_type_ref(ty, &format!("{path}.type"))?),
        },
        mutable: ir_optional_bool(binding, "mutable", path)?,
    })
}

fn ir_statement(value: &serde_json::Value, path: &str) -> Result<Statement, String> {
    let statement = ir_object(value, path)?;
    ir_reject_unknown(statement, &["id", "span", "kind"], path)?;
    let kind_path = format!("{path}.kind");
    let kind_object = ir_object(ir_required(statement, "kind", path)?, &kind_path)?;
    let kind_name = ir_kind(kind_object, &kind_path)?;
    let kind = match kind_name {
        "block" => {
            ir_reject_unknown(kind_object, &["kind", "statements"], &kind_path)?;
            StatementKind::Block {
                statements: ir_array(kind_object, "statements", &kind_path)?
                    .iter()
                    .enumerate()
                    .map(|(index, statement)| {
                        ir_statement(statement, &format!("{kind_path}.statements[{index}]"))
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            }
        }
        "let" => {
            ir_reject_unknown(kind_object, &["kind", "binding", "initializer"], &kind_path)?;
            let binding = ir_local_binding(
                ir_required(kind_object, "binding", &kind_path)?,
                &format!("{kind_path}.binding"),
            )?;
            let initializer = match kind_object.get("initializer") {
                None | Some(serde_json::Value::Null) => None,
                Some(initializer) => Some(ir_expression(
                    initializer,
                    &format!("{kind_path}.initializer"),
                )?),
            };
            StatementKind::Let {
                binding,
                initializer,
            }
        }
        "expression" => {
            ir_reject_unknown(kind_object, &["kind", "expression"], &kind_path)?;
            StatementKind::Expression {
                expression: ir_expression(
                    ir_required(kind_object, "expression", &kind_path)?,
                    &format!("{kind_path}.expression"),
                )?,
            }
        }
        "return" => {
            ir_reject_unknown(kind_object, &["kind", "value"], &kind_path)?;
            StatementKind::Return {
                value: match kind_object.get("value") {
                    None | Some(serde_json::Value::Null) => None,
                    Some(value) => Some(ir_expression(value, &format!("{kind_path}.value"))?),
                },
            }
        }
        "if" => {
            ir_reject_unknown(
                kind_object,
                &["kind", "condition", "then_branch", "else_branch"],
                &kind_path,
            )?;
            StatementKind::If {
                condition: ir_expression(
                    ir_required(kind_object, "condition", &kind_path)?,
                    &format!("{kind_path}.condition"),
                )?,
                then_branch: Box::new(ir_statement(
                    ir_required(kind_object, "then_branch", &kind_path)?,
                    &format!("{kind_path}.then_branch"),
                )?),
                else_branch: match kind_object.get("else_branch") {
                    None | Some(serde_json::Value::Null) => None,
                    Some(branch) => Some(Box::new(ir_statement(
                        branch,
                        &format!("{kind_path}.else_branch"),
                    )?)),
                },
            }
        }
        "while" => {
            ir_reject_unknown(kind_object, &["kind", "condition", "body"], &kind_path)?;
            StatementKind::While {
                condition: ir_expression(
                    ir_required(kind_object, "condition", &kind_path)?,
                    &format!("{kind_path}.condition"),
                )?,
                body: Box::new(ir_statement(
                    ir_required(kind_object, "body", &kind_path)?,
                    &format!("{kind_path}.body"),
                )?),
            }
        }
        "assignment" => {
            ir_reject_unknown(kind_object, &["kind", "target", "value"], &kind_path)?;
            StatementKind::Assignment {
                target: ir_expression(
                    ir_required(kind_object, "target", &kind_path)?,
                    &format!("{kind_path}.target"),
                )?,
                value: ir_expression(
                    ir_required(kind_object, "value", &kind_path)?,
                    &format!("{kind_path}.value"),
                )?,
            }
        }
        "for" => {
            ir_reject_unknown(
                kind_object,
                &["kind", "initializer", "condition", "update", "body"],
                &kind_path,
            )?;
            StatementKind::For {
                initializer: match kind_object.get("initializer") {
                    None | Some(serde_json::Value::Null) => None,
                    Some(initializer) => Some(Box::new(ir_statement(
                        initializer,
                        &format!("{kind_path}.initializer"),
                    )?)),
                },
                condition: match kind_object.get("condition") {
                    None | Some(serde_json::Value::Null) => None,
                    Some(condition) => {
                        Some(ir_expression(condition, &format!("{kind_path}.condition"))?)
                    }
                },
                update: match kind_object.get("update") {
                    None | Some(serde_json::Value::Null) => None,
                    Some(update) => Some(ir_expression(update, &format!("{kind_path}.update"))?),
                },
                body: Box::new(ir_statement(
                    ir_required(kind_object, "body", &kind_path)?,
                    &format!("{kind_path}.body"),
                )?),
            }
        }
        "for-each" => {
            ir_reject_unknown(
                kind_object,
                &["kind", "binding", "iterable", "body"],
                &kind_path,
            )?;
            let binding_path = format!("{kind_path}.binding");
            let binding = ir_local_binding(
                ir_required(kind_object, "binding", &kind_path)?,
                &binding_path,
            )?;
            StatementKind::ForEach {
                binding,
                iterable: ir_expression(
                    ir_required(kind_object, "iterable", &kind_path)?,
                    &format!("{kind_path}.iterable"),
                )?,
                body: Box::new(ir_statement(
                    ir_required(kind_object, "body", &kind_path)?,
                    &format!("{kind_path}.body"),
                )?),
            }
        }
        "throw" => {
            ir_reject_unknown(kind_object, &["kind", "value"], &kind_path)?;
            StatementKind::Throw {
                value: ir_expression(
                    ir_required(kind_object, "value", &kind_path)?,
                    &format!("{kind_path}.value"),
                )?,
            }
        }
        "try" => {
            ir_reject_unknown(
                kind_object,
                &["kind", "body", "catch", "finally"],
                &kind_path,
            )?;
            let catch = match kind_object.get("catch") {
                None | Some(serde_json::Value::Null) => None,
                Some(catch) => {
                    let path = format!("{kind_path}.catch");
                    let catch = ir_object(catch, &path)?;
                    ir_reject_unknown(catch, &["binding", "body"], &path)?;
                    Some(CatchClause {
                        binding: match catch.get("binding") {
                            None | Some(serde_json::Value::Null) => None,
                            Some(binding) => {
                                Some(ir_local_binding(binding, &format!("{path}.binding"))?)
                            }
                        },
                        body: Box::new(ir_statement(
                            ir_required(catch, "body", &path)?,
                            &format!("{path}.body"),
                        )?),
                    })
                }
            };
            StatementKind::Try {
                body: Box::new(ir_statement(
                    ir_required(kind_object, "body", &kind_path)?,
                    &format!("{kind_path}.body"),
                )?),
                catch,
                finally: match kind_object.get("finally") {
                    None | Some(serde_json::Value::Null) => None,
                    Some(finally) => Some(Box::new(ir_statement(
                        finally,
                        &format!("{kind_path}.finally"),
                    )?)),
                },
            }
        }
        "switch" => {
            ir_reject_unknown(kind_object, &["kind", "discriminant", "cases"], &kind_path)?;
            StatementKind::Switch {
                discriminant: ir_expression(
                    ir_required(kind_object, "discriminant", &kind_path)?,
                    &format!("{kind_path}.discriminant"),
                )?,
                cases: ir_array(kind_object, "cases", &kind_path)?
                    .iter()
                    .enumerate()
                    .map(|(index, case)| {
                        let path = format!("{kind_path}.cases[{index}]");
                        let case = ir_object(case, &path)?;
                        ir_reject_unknown(case, &["test", "statements"], &path)?;
                        Ok(SwitchCase {
                            test: match case.get("test") {
                                None | Some(serde_json::Value::Null) => None,
                                Some(test) => Some(ir_expression(test, &format!("{path}.test"))?),
                            },
                            statements: ir_array(case, "statements", &path)?
                                .iter()
                                .enumerate()
                                .map(|(index, statement)| {
                                    ir_statement(statement, &format!("{path}.statements[{index}]"))
                                })
                                .collect::<Result<Vec<_>, _>>()?,
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()?,
            }
        }
        "break" => {
            ir_reject_unknown(kind_object, &["kind"], &kind_path)?;
            StatementKind::Break
        }
        "continue" => {
            ir_reject_unknown(kind_object, &["kind"], &kind_path)?;
            StatementKind::Continue
        }
        other => return Err(format!("{kind_path}.kind has unsupported value `{other}`")),
    };
    Ok(Statement {
        id: ir_string(statement, "id", path)?,
        span: ir_span(statement, path)?,
        kind,
    })
}

// ---------------------------------------------------------------------------
// Source map
// ---------------------------------------------------------------------------

/// One identified IR node and the source span it was lowered from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceMapEntry {
    pub node_id: String,
    pub span: SourceSpan,
}

impl SemanticIr {
    /// Calls `visit` for every source span in the IR in deterministic document
    /// order, with the owning node's ID when the node has one.
    ///
    /// Type references carry a span but no ID, so they are visited with `None`.
    /// The traversal covers modules, declarations, class/interface members,
    /// type parameters, parameters, fields, enum variants, local bindings,
    /// statements, expressions and every nested type reference.
    pub fn walk_spans(&self, visit: &mut dyn FnMut(Option<&str>, &SourceSpan)) {
        for module in &self.modules {
            visit(Some(&module.id), &module.span);
            for declaration in &module.declarations {
                walk_declaration(declaration, visit);
            }
        }
    }

    /// Every identified node with its source span, in deterministic IR order.
    ///
    /// This is the mapping a backend or diagnostic renderer uses to point a
    /// generated construct back at the source node it came from. Anonymous
    /// type-reference spans are available through [`Self::walk_spans`].
    pub fn source_map(&self) -> Vec<SourceMapEntry> {
        let mut entries = Vec::new();
        self.walk_spans(&mut |node_id, span| {
            if let Some(node_id) = node_id {
                entries.push(SourceMapEntry {
                    node_id: node_id.to_owned(),
                    span: span.clone(),
                });
            }
        });
        entries
    }
}

fn walk_type(ty: &TypeRef, visit: &mut dyn FnMut(Option<&str>, &SourceSpan)) {
    visit(None, &ty.span);
    match &ty.kind {
        TypeRefKind::Primitive(_) | TypeRefKind::Named(_) => {}
        TypeRefKind::Array(inner) | TypeRefKind::Optional(inner) | TypeRefKind::Set(inner) => {
            walk_type(inner, visit);
        }
        TypeRefKind::Tuple(items) => {
            for item in items {
                walk_type(item, visit);
            }
        }
        TypeRefKind::Union(variants) | TypeRefKind::Intersection(variants) => {
            for variant in variants {
                walk_type(variant, visit);
            }
        }
        TypeRefKind::Generic { base, arguments } => {
            walk_type(base, visit);
            for argument in arguments {
                walk_type(argument, visit);
            }
        }
        TypeRefKind::Map { key, value } => {
            walk_type(key, visit);
            walk_type(value, visit);
        }
        TypeRefKind::Function { parameters, result } => {
            for parameter in parameters {
                walk_type(parameter, visit);
            }
            walk_type(result, visit);
        }
    }
}

fn walk_type_parameters(
    type_parameters: &[TypeParameter],
    visit: &mut dyn FnMut(Option<&str>, &SourceSpan),
) {
    for type_parameter in type_parameters {
        visit(Some(&type_parameter.id), &type_parameter.span);
    }
}

fn walk_parameter(parameter: &Parameter, visit: &mut dyn FnMut(Option<&str>, &SourceSpan)) {
    visit(Some(&parameter.id), &parameter.span);
    walk_type(&parameter.ty, visit);
}

fn walk_function(function: &FunctionDeclaration, visit: &mut dyn FnMut(Option<&str>, &SourceSpan)) {
    walk_type_parameters(&function.type_parameters, visit);
    for parameter in &function.parameters {
        walk_parameter(parameter, visit);
    }
    walk_type(&function.return_type, visit);
    if let Some(body) = &function.body {
        walk_statement(body, visit);
    }
}

fn walk_member(member: &ClassMember, visit: &mut dyn FnMut(Option<&str>, &SourceSpan)) {
    visit(Some(&member.id), &member.span);
    match &member.kind {
        ClassMemberKind::Field { ty, .. } => walk_type(ty, visit),
        ClassMemberKind::Method(function) | ClassMemberKind::Constructor(function) => {
            walk_function(function, visit)
        }
    }
}

fn walk_field(field: &Field, visit: &mut dyn FnMut(Option<&str>, &SourceSpan)) {
    visit(Some(&field.id), &field.span);
    walk_type(&field.ty, visit);
}

fn walk_binding(binding: &LocalBinding, visit: &mut dyn FnMut(Option<&str>, &SourceSpan)) {
    visit(Some(&binding.id), &binding.span);
    if let Some(ty) = &binding.ty {
        walk_type(ty, visit);
    }
}

fn walk_declaration(declaration: &Declaration, visit: &mut dyn FnMut(Option<&str>, &SourceSpan)) {
    visit(Some(&declaration.id), &declaration.span);
    match &declaration.kind {
        DeclarationKind::Function(function) => walk_function(function, visit),
        DeclarationKind::Variable(variable) => {
            walk_type(&variable.ty, visit);
            if let Some(initializer) = &variable.initializer {
                walk_expression(initializer, visit);
            }
        }
        DeclarationKind::Type(ty) => match &ty.definition {
            TypeDefinition::Alias { target } => walk_type(target, visit),
            TypeDefinition::Struct { fields } => {
                for field in fields {
                    walk_field(field, visit);
                }
            }
            TypeDefinition::Enum { variants } => {
                for variant in variants {
                    visit(Some(&variant.id), &variant.span);
                    for field in &variant.fields {
                        walk_field(field, visit);
                    }
                }
            }
        },
        DeclarationKind::Class(class) => {
            walk_type_parameters(&class.type_parameters, visit);
            for member in &class.members {
                walk_member(member, visit);
            }
        }
        DeclarationKind::Interface(interface) => {
            walk_type_parameters(&interface.type_parameters, visit);
            for member in &interface.members {
                walk_member(member, visit);
            }
        }
    }
}

fn walk_expression(expression: &Expression, visit: &mut dyn FnMut(Option<&str>, &SourceSpan)) {
    visit(Some(&expression.id), &expression.span);
    match &expression.kind {
        ExpressionKind::Literal { .. } | ExpressionKind::Identifier { .. } => {}
        ExpressionKind::Call { callee, arguments } => {
            walk_expression(callee, visit);
            for argument in arguments {
                walk_expression(argument, visit);
            }
        }
        ExpressionKind::Binary { left, right, .. } => {
            walk_expression(left, visit);
            walk_expression(right, visit);
        }
        ExpressionKind::Member { target, .. } => walk_expression(target, visit),
        ExpressionKind::Unary { operand, .. } => walk_expression(operand, visit),
        ExpressionKind::Index { target, index } => {
            walk_expression(target, visit);
            walk_expression(index, visit);
        }
        ExpressionKind::Await { value } | ExpressionKind::Length { value, .. } => {
            walk_expression(value, visit)
        }
        ExpressionKind::Array { elements } => {
            for element in elements {
                walk_expression(element, visit);
            }
        }
        ExpressionKind::Object { entries } => {
            for entry in entries {
                walk_expression(&entry.value, visit);
            }
        }
        ExpressionKind::Map { entries } => {
            for entry in entries {
                walk_expression(&entry.key, visit);
                walk_expression(&entry.value, visit);
            }
        }
        ExpressionKind::Set { elements } => {
            for element in elements {
                walk_expression(element, visit);
            }
        }
        ExpressionKind::Contains {
            collection, value, ..
        } => {
            walk_expression(collection, visit);
            walk_expression(value, visit);
        }
        ExpressionKind::MapGet { collection, key } => {
            walk_expression(collection, visit);
            walk_expression(key, visit);
        }
        ExpressionKind::SetInsert { collection, value } => {
            walk_expression(collection, visit);
            walk_expression(value, visit);
        }
        ExpressionKind::CollectionDelete {
            collection, value, ..
        } => {
            walk_expression(collection, visit);
            walk_expression(value, visit);
        }
        ExpressionKind::CollectionClear { collection } => {
            walk_expression(collection, visit);
        }
        ExpressionKind::New { callee, arguments } => {
            walk_expression(callee, visit);
            for argument in arguments {
                walk_expression(argument, visit);
            }
        }
        ExpressionKind::Conditional {
            condition,
            then_value,
            else_value,
        } => {
            walk_expression(condition, visit);
            walk_expression(then_value, visit);
            walk_expression(else_value, visit);
        }
        ExpressionKind::Lambda { parameters, body } => {
            for parameter in parameters {
                walk_parameter(parameter, visit);
            }
            walk_expression(body, visit);
        }
    }
}

fn walk_statement(statement: &Statement, visit: &mut dyn FnMut(Option<&str>, &SourceSpan)) {
    visit(Some(&statement.id), &statement.span);
    match &statement.kind {
        StatementKind::Block { statements } => {
            for statement in statements {
                walk_statement(statement, visit);
            }
        }
        StatementKind::Let {
            binding,
            initializer,
        } => {
            walk_binding(binding, visit);
            if let Some(initializer) = initializer {
                walk_expression(initializer, visit);
            }
        }
        StatementKind::Expression { expression } => walk_expression(expression, visit),
        StatementKind::Return { value } => {
            if let Some(value) = value {
                walk_expression(value, visit);
            }
        }
        StatementKind::If {
            condition,
            then_branch,
            else_branch,
        } => {
            walk_expression(condition, visit);
            walk_statement(then_branch, visit);
            if let Some(else_branch) = else_branch {
                walk_statement(else_branch, visit);
            }
        }
        StatementKind::While { condition, body } => {
            walk_expression(condition, visit);
            walk_statement(body, visit);
        }
        StatementKind::Assignment { target, value } => {
            walk_expression(target, visit);
            walk_expression(value, visit);
        }
        StatementKind::For {
            initializer,
            condition,
            update,
            body,
        } => {
            if let Some(initializer) = initializer {
                walk_statement(initializer, visit);
            }
            if let Some(condition) = condition {
                walk_expression(condition, visit);
            }
            if let Some(update) = update {
                walk_expression(update, visit);
            }
            walk_statement(body, visit);
        }
        StatementKind::ForEach {
            binding,
            iterable,
            body,
        } => {
            walk_binding(binding, visit);
            walk_expression(iterable, visit);
            walk_statement(body, visit);
        }
        StatementKind::Throw { value } => walk_expression(value, visit),
        StatementKind::Try {
            body,
            catch,
            finally,
        } => {
            walk_statement(body, visit);
            if let Some(catch) = catch {
                if let Some(binding) = &catch.binding {
                    walk_binding(binding, visit);
                }
                walk_statement(&catch.body, visit);
            }
            if let Some(finally) = finally {
                walk_statement(finally, visit);
            }
        }
        StatementKind::Switch {
            discriminant,
            cases,
        } => {
            walk_expression(discriminant, visit);
            for case in cases {
                if let Some(test) = &case.test {
                    walk_expression(test, visit);
                }
                for statement in &case.statements {
                    walk_statement(statement, visit);
                }
            }
        }
        StatementKind::Break | StatementKind::Continue => {}
    }
}

/// Renames every user-chosen identifier (declarations, parameters, locals, fields, enum
/// variants, class members and `.member` accesses) through `rename`, consistently, so a
/// backend can avoid its target language's reserved words. Ids and spans are untouched.
pub fn rename_identifiers(ir: &mut SemanticIr, rename: &dyn Fn(&str) -> String) {
    fn function(function: &mut FunctionDeclaration, rename: &dyn Fn(&str) -> String) {
        for type_parameter in &mut function.type_parameters {
            type_parameter.name = rename(&type_parameter.name);
        }
        for parameter in &mut function.parameters {
            parameter.name = rename(&parameter.name);
        }
        if let Some(body) = &mut function.body {
            stmt(body, rename);
        }
    }
    fn fields(fields: &mut [Field], rename: &dyn Fn(&str) -> String) {
        for field in fields {
            field.name = rename(&field.name);
        }
    }
    fn members(members: &mut [ClassMember], rename: &dyn Fn(&str) -> String) {
        for member in members {
            member.name = rename(&member.name);
            match &mut member.kind {
                ClassMemberKind::Field { .. } => {}
                ClassMemberKind::Method(f) | ClassMemberKind::Constructor(f) => function(f, rename),
            }
        }
    }
    fn binding(binding: &mut LocalBinding, rename: &dyn Fn(&str) -> String) {
        binding.name = rename(&binding.name);
    }
    fn expr(expression: &mut Expression, rename: &dyn Fn(&str) -> String) {
        match &mut expression.kind {
            ExpressionKind::Literal { .. } | ExpressionKind::Identifier { .. } => {}
            ExpressionKind::Call { callee, arguments }
            | ExpressionKind::New { callee, arguments } => {
                expr(callee, rename);
                for argument in arguments {
                    expr(argument, rename);
                }
            }
            ExpressionKind::Binary { left, right, .. } => {
                expr(left, rename);
                expr(right, rename);
            }
            ExpressionKind::Member { target, member } => {
                expr(target, rename);
                *member = rename(member);
            }
            ExpressionKind::Unary { operand, .. } => expr(operand, rename),
            ExpressionKind::Index { target, index } => {
                expr(target, rename);
                expr(index, rename);
            }
            ExpressionKind::Await { value } | ExpressionKind::Length { value, .. } => {
                expr(value, rename)
            }
            ExpressionKind::Array { elements } => {
                for element in elements {
                    expr(element, rename);
                }
            }
            ExpressionKind::Object { entries } => {
                for entry in entries {
                    entry.key = rename(&entry.key);
                    expr(&mut entry.value, rename);
                }
            }
            ExpressionKind::Map { entries } => {
                for entry in entries {
                    expr(&mut entry.key, rename);
                    expr(&mut entry.value, rename);
                }
            }
            ExpressionKind::Set { elements } => {
                for element in elements {
                    expr(element, rename);
                }
            }
            ExpressionKind::Contains {
                collection, value, ..
            } => {
                expr(collection, rename);
                expr(value, rename);
            }
            ExpressionKind::MapGet { collection, key } => {
                expr(collection, rename);
                expr(key, rename);
            }
            ExpressionKind::SetInsert { collection, value } => {
                expr(collection, rename);
                expr(value, rename);
            }
            ExpressionKind::CollectionDelete {
                collection, value, ..
            } => {
                expr(collection, rename);
                expr(value, rename);
            }
            ExpressionKind::CollectionClear { collection } => {
                expr(collection, rename);
            }
            ExpressionKind::Conditional {
                condition,
                then_value,
                else_value,
            } => {
                expr(condition, rename);
                expr(then_value, rename);
                expr(else_value, rename);
            }
            ExpressionKind::Lambda { parameters, body } => {
                for parameter in parameters {
                    parameter.name = rename(&parameter.name);
                }
                expr(body, rename);
            }
        }
    }
    fn stmt(statement: &mut Statement, rename: &dyn Fn(&str) -> String) {
        match &mut statement.kind {
            StatementKind::Block { statements } => {
                for statement in statements {
                    stmt(statement, rename);
                }
            }
            StatementKind::Let {
                binding: b,
                initializer,
            } => {
                binding(b, rename);
                if let Some(initializer) = initializer {
                    expr(initializer, rename);
                }
            }
            StatementKind::Expression { expression: e } => expr(e, rename),
            StatementKind::Return { value } => {
                if let Some(value) = value {
                    expr(value, rename);
                }
            }
            StatementKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                expr(condition, rename);
                stmt(then_branch, rename);
                if let Some(branch) = else_branch {
                    stmt(branch, rename);
                }
            }
            StatementKind::While { condition, body } => {
                expr(condition, rename);
                stmt(body, rename);
            }
            StatementKind::Assignment { target, value } => {
                expr(target, rename);
                expr(value, rename);
            }
            StatementKind::For {
                initializer,
                condition,
                update,
                body,
            } => {
                if let Some(initializer) = initializer {
                    stmt(initializer, rename);
                }
                if let Some(condition) = condition {
                    expr(condition, rename);
                }
                if let Some(update) = update {
                    expr(update, rename);
                }
                stmt(body, rename);
            }
            StatementKind::ForEach {
                binding: b,
                iterable,
                body,
            } => {
                binding(b, rename);
                expr(iterable, rename);
                stmt(body, rename);
            }
            StatementKind::Break | StatementKind::Continue => {}
            StatementKind::Throw { value } => expr(value, rename),
            StatementKind::Try {
                body,
                catch,
                finally,
            } => {
                stmt(body, rename);
                if let Some(catch) = catch {
                    if let Some(b) = &mut catch.binding {
                        binding(b, rename);
                    }
                    stmt(&mut catch.body, rename);
                }
                if let Some(finally) = finally {
                    stmt(finally, rename);
                }
            }
            StatementKind::Switch {
                discriminant,
                cases,
            } => {
                expr(discriminant, rename);
                for case in cases {
                    if let Some(test) = &mut case.test {
                        expr(test, rename);
                    }
                    for statement in &mut case.statements {
                        stmt(statement, rename);
                    }
                }
            }
        }
    }
    for module in &mut ir.modules {
        for declaration in &mut module.declarations {
            declaration.name = rename(&declaration.name);
            match &mut declaration.kind {
                DeclarationKind::Function(f) => function(f, rename),
                DeclarationKind::Variable(v) => {
                    if let Some(initializer) = &mut v.initializer {
                        expr(initializer, rename);
                    }
                }
                DeclarationKind::Type(t) => match &mut t.definition {
                    TypeDefinition::Alias { .. } => {}
                    TypeDefinition::Struct { fields: f } => fields(f, rename),
                    TypeDefinition::Enum { variants } => {
                        for variant in variants {
                            variant.name = rename(&variant.name);
                            fields(&mut variant.fields, rename);
                        }
                    }
                },
                DeclarationKind::Class(c) => {
                    for type_parameter in &mut c.type_parameters {
                        type_parameter.name = rename(&type_parameter.name);
                    }
                    members(&mut c.members, rename);
                }
                DeclarationKind::Interface(i) => members(&mut i.members, rename),
            }
        }
    }
}

/// True if a `continue` targets this loop (not one nested inside a deeper loop).
pub fn statement_contains_loop_continue(statement: &Statement) -> bool {
    match &statement.kind {
        StatementKind::Continue => true,
        StatementKind::Block { statements } => {
            statements.iter().any(statement_contains_loop_continue)
        }
        StatementKind::If {
            then_branch,
            else_branch,
            ..
        } => {
            statement_contains_loop_continue(then_branch)
                || else_branch
                    .as_ref()
                    .is_some_and(|branch| statement_contains_loop_continue(branch))
        }
        StatementKind::Switch { cases, .. } => cases
            .iter()
            .flat_map(|case| &case.statements)
            .any(statement_contains_loop_continue),
        StatementKind::Try {
            body,
            catch,
            finally,
        } => {
            statement_contains_loop_continue(body)
                || catch
                    .as_ref()
                    .is_some_and(|catch| statement_contains_loop_continue(&catch.body))
                || finally
                    .as_ref()
                    .is_some_and(|finally| statement_contains_loop_continue(finally))
        }
        _ => false,
    }
}

/// True if the statement tree contains a `return <value>`. Frontends use it to refuse a
/// function that has no return annotation yet returns a value (it would be typed as unit).
pub fn statement_returns_value(statement: &Statement) -> bool {
    match &statement.kind {
        StatementKind::Return { value } => value.as_ref().is_some_and(|value| {
            !matches!(
                value.kind,
                ExpressionKind::Literal {
                    value: LiteralValue::Unit
                }
            )
        }),
        StatementKind::Block { statements } => statements.iter().any(statement_returns_value),
        StatementKind::If {
            then_branch,
            else_branch,
            ..
        } => {
            statement_returns_value(then_branch)
                || else_branch
                    .as_ref()
                    .is_some_and(|branch| statement_returns_value(branch))
        }
        StatementKind::While { body, .. }
        | StatementKind::For { body, .. }
        | StatementKind::ForEach { body, .. } => statement_returns_value(body),
        StatementKind::Switch { cases, .. } => cases
            .iter()
            .flat_map(|case| &case.statements)
            .any(statement_returns_value),
        StatementKind::Try {
            body,
            catch,
            finally,
        } => {
            statement_returns_value(body)
                || catch
                    .as_ref()
                    .is_some_and(|catch| statement_returns_value(&catch.body))
                || finally
                    .as_ref()
                    .is_some_and(|finally| statement_returns_value(finally))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(start_byte: u64, end_byte: u64) -> SourceSpan {
        SourceSpan {
            source_id: "source".to_owned(),
            start_byte,
            end_byte,
        }
    }

    fn primitive(kind: PrimitiveType) -> TypeRef {
        TypeRef {
            span: span(0, 1),
            kind: TypeRefKind::Primitive(kind),
        }
    }

    fn valid_ir() -> SemanticIr {
        SemanticIr {
            metadata: SemanticIrMetadata {
                schema_version: SEMANTIC_IR_SCHEMA_VERSION,
                ir_version: SEMANTIC_IR_VERSION.to_owned(),
                source_language: "typescript".to_owned(),
                required_features: vec!["modules".to_owned(), "types".to_owned()],
            },
            modules: vec![SemanticModule {
                id: "module".to_owned(),
                name: "example".to_owned(),
                span: span(0, 10),
                declarations: vec![
                    Declaration {
                        id: "record".to_owned(),
                        name: "Record".to_owned(),
                        span: span(0, 4),
                        kind: DeclarationKind::Type(TypeDeclaration {
                            definition: TypeDefinition::Struct {
                                fields: vec![Field {
                                    id: "field".to_owned(),
                                    name: "value".to_owned(),
                                    span: span(1, 2),
                                    ty: primitive(PrimitiveType::Integer),
                                    optional: false,
                                }],
                            },
                        }),
                    },
                    Declaration {
                        id: "function".to_owned(),
                        name: "get".to_owned(),
                        span: span(5, 10),
                        kind: DeclarationKind::Function(Box::new(FunctionDeclaration {
                            async_: false,
                            type_parameters: Vec::new(),
                            parameters: vec![Parameter {
                                id: "parameter".to_owned(),
                                name: "item".to_owned(),
                                span: span(6, 7),
                                ty: TypeRef {
                                    span: span(6, 7),
                                    kind: TypeRefKind::Named("record".to_owned()),
                                },
                            }],
                            return_type: primitive(PrimitiveType::Integer),
                            body: Some(Statement {
                                id: "return".to_owned(),
                                span: span(8, 10),
                                kind: StatementKind::Return {
                                    value: Some(Expression {
                                        id: "identifier".to_owned(),
                                        span: span(9, 10),
                                        kind: ExpressionKind::Identifier {
                                            declaration_id: "parameter".to_owned(),
                                        },
                                    }),
                                },
                            }),
                        })),
                    },
                ],
            }],
        }
    }

    #[test]
    fn validates_structured_ir_without_source_compilation() {
        let validation = valid_ir().validate();
        assert!(validation.is_valid(), "{:?}", validation.diagnostics);
    }

    #[test]
    fn serializes_typed_nodes_with_stable_discriminators_and_source_spans() {
        let value = serde_json::to_value(valid_ir()).unwrap();

        assert_eq!(value["metadata"]["ir_version"], SEMANTIC_IR_VERSION);
        assert_eq!(value["modules"][0]["span"]["start_byte"], 0);
        assert_eq!(
            value["modules"][0]["declarations"][0]["kind"]["kind"],
            "type"
        );
        assert_eq!(
            value["modules"][0]["declarations"][0]["kind"]["definition"]["kind"],
            "struct"
        );
        assert_eq!(
            value["modules"][0]["declarations"][0]["kind"]["definition"]["fields"][0]["type"]
                ["kind"]["value"],
            "integer"
        );
        assert_eq!(
            value["modules"][0]["declarations"][0]["kind"]["definition"]["fields"][0]["optional"],
            false
        );
        assert_eq!(
            value["modules"][0]["declarations"][1]["kind"]["body"]["kind"]["kind"],
            "return"
        );
    }

    #[test]
    fn reports_duplicate_ids_and_invalid_declaration_and_type_references() {
        let mut ir = valid_ir();
        let function = &mut ir.modules[0].declarations[1];
        if let DeclarationKind::Function(function) = &mut function.kind {
            function.parameters[0].id = "record".to_owned();
            function.parameters[0].ty.kind = TypeRefKind::Named("missing-type".to_owned());
            if let Some(Statement {
                kind:
                    StatementKind::Return {
                        value: Some(expression),
                    },
                ..
            }) = &mut function.body
            {
                if let ExpressionKind::Identifier { declaration_id } = &mut expression.kind {
                    *declaration_id = "missing-declaration".to_owned();
                }
            }
        }

        let diagnostics = ir.validate().diagnostics;
        let codes: HashSet<_> = diagnostics
            .iter()
            .map(|diagnostic| diagnostic.code.as_str())
            .collect();
        assert!(codes.contains("duplicate_id"));
        assert!(codes.contains("invalid_type_reference"));
        assert!(codes.contains("invalid_reference"));
        // The duplicate points at the first definition as a related span.
        let duplicate = diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "duplicate_id")
            .expect("duplicate id diagnostic");
        assert_eq!(duplicate.related_spans.len(), 1);
        assert_eq!(duplicate.related_spans[0].start_byte, 0);
    }

    #[test]
    fn reports_unsupported_version_and_features() {
        let mut ir = valid_ir();
        ir.metadata.ir_version = "2.0".to_owned();
        ir.metadata.required_features.push("macros".to_owned());
        let diagnostics = ir.validate().diagnostics;
        assert!(diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "unsupported_ir_version"));
        assert!(diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "unsupported_feature"));

        let restricted = valid_ir().validate_with_supported_features(&["modules"]);
        assert!(restricted
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "unsupported_feature"));
    }

    #[test]
    fn validates_source_language_and_span_metadata() {
        let mut ir = valid_ir();
        ir.metadata.source_language.clear();
        ir.modules[0].span.source_id.clear();
        ir.modules[0].span.start_byte = 12;
        ir.modules[0].span.end_byte = 10;

        let diagnostics = ir.validate().diagnostics;
        let codes: HashSet<_> = diagnostics
            .iter()
            .map(|diagnostic| diagnostic.code.as_str())
            .collect();
        assert!(codes.contains("missing_source_language"));
        assert!(codes.contains("missing_source_id"));
        assert!(codes.contains("invalid_source_span"));
    }

    #[test]
    fn round_trips_extended_type_expression_and_statement_nodes() {
        fn ty(kind: TypeRefKind) -> TypeRef {
            TypeRef {
                span: span(0, 1),
                kind,
            }
        }
        fn expr(id: &str, kind: ExpressionKind) -> Expression {
            Expression {
                id: format!("expr::{id}"),
                span: span(0, 1),
                kind,
            }
        }
        fn primitive(kind: PrimitiveType) -> TypeRefKind {
            TypeRefKind::Primitive(kind)
        }

        let pair = "module::main.ts::type::Pair".to_string();
        let parameter = "module::main.ts::function::f::param::0::values".to_string();
        let ir = SemanticIr {
            metadata: SemanticIrMetadata {
                schema_version: SEMANTIC_IR_SCHEMA_VERSION,
                ir_version: SEMANTIC_IR_VERSION.to_owned(),
                source_language: "typescript".to_owned(),
                required_features: vec!["modules".to_owned(), "types".to_owned()],
            },
            modules: vec![SemanticModule {
                id: "module::main.ts".to_owned(),
                name: "main.ts".to_owned(),
                span: span(0, 100),
                declarations: vec![
                    Declaration {
                        id: pair.clone(),
                        name: "Pair".to_owned(),
                        span: span(0, 10),
                        kind: DeclarationKind::Type(TypeDeclaration {
                            definition: TypeDefinition::Alias {
                                target: ty(primitive(PrimitiveType::String)),
                            },
                        }),
                    },
                    Declaration {
                        id: "module::main.ts::function::f".to_owned(),
                        name: "f".to_owned(),
                        span: span(10, 99),
                        kind: DeclarationKind::Function(Box::new(FunctionDeclaration { async_: false, type_parameters: Vec::new(),
                            parameters: vec![Parameter {
                                id: parameter.clone(),
                                name: "values".to_owned(),
                                span: span(11, 12),
                                ty: ty(TypeRefKind::Generic {
                                    base: Box::new(ty(TypeRefKind::Named(pair))),
                                    arguments: vec![ty(TypeRefKind::Union(vec![
                                        ty(TypeRefKind::Intersection(vec![
                                            ty(primitive(PrimitiveType::String)),
                                            ty(primitive(PrimitiveType::Float)),
                                        ])),
                                        ty(primitive(PrimitiveType::Boolean)),
                                    ]))],
                                }),
                            }],
                            return_type: ty(primitive(PrimitiveType::Boolean)),
                            body: Some(Statement {
                                id: "stmt::body".to_owned(),
                                span: span(20, 98),
                                kind: StatementKind::Block {
                                    statements: vec![
                                        Statement {
                                            id: "stmt::for".to_owned(),
                                            span: span(21, 50),
                                            kind: StatementKind::For {
                                                initializer: None,
                                                condition: Some(expr(
                                                    "condition",
                                                    ExpressionKind::Unary {
                                                        operator: UnaryOperator::Not,
                                                        operand: Box::new(expr(
                                                            "flag",
                                                            ExpressionKind::Identifier {
                                                                declaration_id: parameter.clone(),
                                                            },
                                                        )),
                                                    },
                                                )),
                                                update: None,
                                                body: Box::new(Statement {
                                                    id: "stmt::for::body".to_owned(),
                                                    span: span(22, 50),
                                                    kind: StatementKind::Block {
                                                        statements: vec![Statement {
                                                            id: "stmt::assign".to_owned(),
                                                            span: span(23, 40),
                                                            kind: StatementKind::Assignment {
                                                                target: expr(
                                                                    "index",
                                                                    ExpressionKind::Index {
                                                                        target: Box::new(expr(
                                                                            "values",
                                                                            ExpressionKind::Identifier {
                                                                                declaration_id: parameter.clone(),
                                                                            },
                                                                        )),
                                                                        index: Box::new(expr(
                                                                            "zero",
                                                                            ExpressionKind::Literal {
                                                                                value: LiteralValue::Float("0".to_owned()),
                                                                            },
                                                                        )),
                                                                    },
                                                                ),
                                                                value: expr(
                                                                    "one",
                                                                    ExpressionKind::Literal {
                                                                        value: LiteralValue::Float("1".to_owned()),
                                                                    },
                                                                ),
                                                            },
                                                        }],
                                                    },
                                                }),
                                            },
                                        },
                                        Statement {
                                            id: "stmt::foreach".to_owned(),
                                            span: span(51, 80),
                                            kind: StatementKind::ForEach {
                                                binding: LocalBinding {
                                                    id: "stmt::foreach::binding::item".to_owned(),
                                                    name: "item".to_owned(),
                                                    span: span(52, 56),
                                                    ty: None,
                                                    mutable: false,
                                                },
                                                iterable: expr(
                                                    "iterable",
                                                    ExpressionKind::Identifier {
                                                        declaration_id: parameter.clone(),
                                                    },
                                                ),
                                                body: Box::new(Statement {
                                                    id: "stmt::foreach::body".to_owned(),
                                                    span: span(57, 80),
                                                    kind: StatementKind::Block {
                                                        statements: vec![
                                                            Statement {
                                                                id: "stmt::break".to_owned(),
                                                                span: span(58, 63),
                                                                kind: StatementKind::Break,
                                                            },
                                                            Statement {
                                                                id: "stmt::continue".to_owned(),
                                                                span: span(64, 70),
                                                                kind: StatementKind::Continue,
                                                            },
                                                        ],
                                                    },
                                                }),
                                            },
                                        },
                                    ],
                                },
                            }),
                        })),
                    },
                ],
            }],
        };

        assert!(ir.validate().is_valid(), "{:?}", ir.validate().diagnostics);
        let serialized = serde_json::to_value(&ir).unwrap();
        let restored = SemanticIr::from_json_value(&serialized).unwrap();
        assert_eq!(restored, ir);
        assert_eq!(serde_json::to_value(&restored).unwrap(), serialized);
    }

    #[test]
    fn round_trips_ordered_map_and_set_expressions_strictly() {
        let mut ir = valid_ir();
        let literal = |id: &str, value: LiteralValue| Expression {
            id: format!("expr::{id}"),
            span: span(1, 2),
            kind: ExpressionKind::Literal { value },
        };
        let map = Expression {
            id: "expr::map".to_owned(),
            span: span(8, 9),
            kind: ExpressionKind::Map {
                entries: vec![
                    MapEntry {
                        key: literal("map-key-0", LiteralValue::Integer("1".to_owned())),
                        value: literal("map-value-0", LiteralValue::String("a".to_owned())),
                    },
                    MapEntry {
                        key: literal("map-key-1", LiteralValue::String("b".to_owned())),
                        value: literal("map-value-1", LiteralValue::Boolean(true)),
                    },
                ],
            },
        };
        let set = Expression {
            id: "expr::set".to_owned(),
            span: span(9, 10),
            kind: ExpressionKind::Set {
                elements: vec![
                    literal("set-0", LiteralValue::Integer("3".to_owned())),
                    literal("set-1", LiteralValue::Integer("1".to_owned())),
                ],
            },
        };
        let contains = Expression {
            id: "expr::contains".to_owned(),
            span: span(10, 11),
            kind: ExpressionKind::Contains {
                collection: Box::new(Expression {
                    id: "expr::contains-collection".to_owned(),
                    span: span(10, 11),
                    kind: ExpressionKind::Identifier {
                        declaration_id: "binding-set".to_owned(),
                    },
                }),
                value: Box::new(literal(
                    "contains-value",
                    LiteralValue::Integer("3".to_owned()),
                )),
                set: true,
            },
        };
        let map_get = Expression {
            id: "expr::map-get".to_owned(),
            span: span(11, 12),
            kind: ExpressionKind::MapGet {
                collection: Box::new(Expression {
                    id: "expr::map-get-collection".to_owned(),
                    span: span(11, 12),
                    kind: ExpressionKind::Identifier {
                        declaration_id: "binding-map".to_owned(),
                    },
                }),
                key: Box::new(literal("map-get-key", LiteralValue::String("a".to_owned()))),
            },
        };
        let set_insert = Expression {
            id: "expr::set-insert".to_owned(),
            span: span(12, 13),
            kind: ExpressionKind::SetInsert {
                collection: Box::new(Expression {
                    id: "expr::set-insert-collection".to_owned(),
                    span: span(12, 13),
                    kind: ExpressionKind::Identifier {
                        declaration_id: "binding-set".to_owned(),
                    },
                }),
                value: Box::new(literal(
                    "set-insert-value",
                    LiteralValue::Integer("2".to_owned()),
                )),
            },
        };
        let collection_delete = Expression {
            id: "expr::collection-delete".to_owned(),
            span: span(13, 14),
            kind: ExpressionKind::CollectionDelete {
                collection: Box::new(Expression {
                    id: "expr::collection-delete-collection".to_owned(),
                    span: span(13, 14),
                    kind: ExpressionKind::Identifier {
                        declaration_id: "binding-map".to_owned(),
                    },
                }),
                value: Box::new(literal(
                    "collection-delete-value",
                    LiteralValue::String("a".to_owned()),
                )),
                set: false,
            },
        };
        let collection_clear = Expression {
            id: "expr::collection-clear".to_owned(),
            span: span(14, 15),
            kind: ExpressionKind::CollectionClear {
                collection: Box::new(Expression {
                    id: "expr::collection-clear-collection".to_owned(),
                    span: span(14, 15),
                    kind: ExpressionKind::Identifier {
                        declaration_id: "binding-set".to_owned(),
                    },
                }),
            },
        };
        let DeclarationKind::Function(function) = &mut ir.modules[0].declarations[1].kind else {
            unreachable!("valid_ir has a function second");
        };
        let body = function.body.take().expect("valid_ir function has a body");
        function.body = Some(Statement {
            id: "block".to_owned(),
            span: span(8, 10),
            kind: StatementKind::Block {
                statements: vec![
                    Statement {
                        id: "let-map".to_owned(),
                        span: span(8, 9),
                        kind: StatementKind::Let {
                            binding: LocalBinding {
                                id: "binding-map".to_owned(),
                                name: "m".to_owned(),
                                span: span(8, 9),
                                ty: None,
                                mutable: false,
                            },
                            initializer: Some(map),
                        },
                    },
                    Statement {
                        id: "let-set".to_owned(),
                        span: span(9, 10),
                        kind: StatementKind::Let {
                            binding: LocalBinding {
                                id: "binding-set".to_owned(),
                                name: "s".to_owned(),
                                span: span(9, 10),
                                ty: None,
                                mutable: false,
                            },
                            initializer: Some(set),
                        },
                    },
                    Statement {
                        id: "check-set".to_owned(),
                        span: span(10, 11),
                        kind: StatementKind::Expression {
                            expression: contains,
                        },
                    },
                    Statement {
                        id: "lookup-map".to_owned(),
                        span: span(11, 12),
                        kind: StatementKind::Expression {
                            expression: map_get,
                        },
                    },
                    Statement {
                        id: "insert-set".to_owned(),
                        span: span(12, 13),
                        kind: StatementKind::Expression {
                            expression: set_insert,
                        },
                    },
                    Statement {
                        id: "delete-map".to_owned(),
                        span: span(13, 14),
                        kind: StatementKind::Expression {
                            expression: collection_delete,
                        },
                    },
                    Statement {
                        id: "clear-set".to_owned(),
                        span: span(14, 15),
                        kind: StatementKind::Expression {
                            expression: collection_clear,
                        },
                    },
                    body,
                ],
            },
        });

        let validation = ir.validate();
        assert!(validation.is_valid(), "{:?}", validation.diagnostics);
        let value = serde_json::to_value(&ir).unwrap();
        let statements =
            &value["modules"][0]["declarations"][1]["kind"]["body"]["kind"]["statements"];
        assert_eq!(statements[0]["kind"]["initializer"]["kind"]["kind"], "map");
        // Insertion order is the wire order, not a sorted one.
        assert_eq!(
            statements[0]["kind"]["initializer"]["kind"]["entries"][0]["key"]["kind"]["value"]
                ["value"],
            "1"
        );
        assert_eq!(
            statements[0]["kind"]["initializer"]["kind"]["entries"][1]["key"]["kind"]["value"]
                ["value"],
            "b"
        );
        assert_eq!(statements[1]["kind"]["initializer"]["kind"]["kind"], "set");
        assert_eq!(
            statements[1]["kind"]["initializer"]["kind"]["elements"][0]["kind"]["value"]["value"],
            "3"
        );
        assert_eq!(
            statements[2]["kind"]["expression"]["kind"]["kind"],
            "contains"
        );
        assert_eq!(
            statements[2]["kind"]["expression"]["kind"]["set"],
            serde_json::json!(true)
        );
        assert_eq!(
            statements[3]["kind"]["expression"]["kind"]["kind"],
            "map_get"
        );
        assert_eq!(
            statements[3]["kind"]["expression"]["kind"]["key"]["kind"]["value"]["value"],
            "a"
        );
        assert_eq!(
            statements[4]["kind"]["expression"]["kind"]["kind"],
            "set_insert"
        );
        assert_eq!(
            statements[4]["kind"]["expression"]["kind"]["value"]["kind"]["value"]["value"],
            "2"
        );
        assert_eq!(
            statements[5]["kind"]["expression"]["kind"]["kind"],
            "collection_delete"
        );
        assert_eq!(
            statements[5]["kind"]["expression"]["kind"]["set"],
            serde_json::json!(false)
        );
        assert_eq!(
            statements[6]["kind"]["expression"]["kind"]["kind"],
            "collection_clear"
        );

        let restored = SemanticIr::from_json_value(&value).unwrap();
        assert_eq!(restored, ir);

        // Strictness: an unknown map-entry field is rejected, not ignored.
        let mut tampered = value.clone();
        tampered["modules"][0]["declarations"][1]["kind"]["body"]["kind"]["statements"][0]
            ["kind"]["initializer"]["kind"]["entries"][0]["extra"] = serde_json::json!(true);
        let error = SemanticIr::from_json_value(&tampered).unwrap_err();
        assert!(error.contains("unknown field"), "{error}");

        // Strictness: a non-boolean `set` discriminator is rejected.
        let mut tampered = value.clone();
        tampered["modules"][0]["declarations"][1]["kind"]["body"]["kind"]["statements"][2]
            ["kind"]["expression"]["kind"]["set"] = serde_json::json!("yes");
        let error = SemanticIr::from_json_value(&tampered).unwrap_err();
        assert!(error.contains("must be a boolean"), "{error}");
    }

    #[test]
    fn round_trips_structured_ir_through_json() {
        let ir = valid_ir();
        let serialized = serde_json::to_string(&ir).unwrap();
        let restored: SemanticIr = serde_json::from_str(&serialized).unwrap();
        assert_eq!(ir, restored);
        assert!(restored.validate().is_valid());

        let via_value = serde_json::to_value(&ir).unwrap();
        assert_eq!(SemanticIr::from_json_value(&via_value).unwrap(), ir);
    }

    #[test]
    fn rejects_malformed_or_unknown_ir_fields() {
        let value = serde_json::to_value(valid_ir()).unwrap();

        let mut unknown = value.clone();
        unknown["modules"][0]["declarations"][0]["kind"]["unexpected"] = serde_json::json!(true);
        let error = SemanticIr::from_json_value(&unknown).unwrap_err();
        assert!(error.contains("unknown field"), "{error}");

        let mut missing = value.clone();
        missing["modules"][0]["declarations"][0]
            .as_object_mut()
            .unwrap()
            .remove("span");
        let error = SemanticIr::from_json_value(&missing).unwrap_err();
        assert!(error.contains("missing required field"), "{error}");

        let mut unsupported_kind = value.clone();
        unsupported_kind["modules"][0]["declarations"][0]["kind"]["kind"] =
            serde_json::json!("macro");
        let error = SemanticIr::from_json_value(&unsupported_kind).unwrap_err();
        assert!(error.contains("unsupported value"), "{error}");

        let mut wrong_type = value;
        wrong_type["metadata"]["schema_version"] = serde_json::json!("one");
        let error = SemanticIr::from_json_value(&wrong_type).unwrap_err();
        assert!(error.contains("must be a non-negative integer"), "{error}");
    }

    #[test]
    fn stored_ir_policy_accepts_only_the_current_schema() {
        let value = serde_json::to_value(valid_ir()).unwrap();
        assert_eq!(
            SemanticIr::from_stored_json_value(&value).unwrap(),
            valid_ir()
        );
        assert_eq!(
            SemanticIr::from_stored_json_str(&value.to_string()).unwrap(),
            valid_ir()
        );

        // An older document is invalidated explicitly - never reinterpreted -
        // even when every node happens to match the current shape.
        let mut outdated = value.clone();
        outdated["metadata"]["schema_version"] = serde_json::json!(SEMANTIC_IR_SCHEMA_VERSION - 1);
        assert_eq!(
            SemanticIr::from_stored_json_value(&outdated),
            Err(StoredIrError::OutdatedSchema {
                found: SEMANTIC_IR_SCHEMA_VERSION - 1,
                supported: SEMANTIC_IR_SCHEMA_VERSION,
            })
        );
        // The serde path is the stored-IR path too: old documents are rejected there.
        assert!(serde_json::from_value::<SemanticIr>(outdated).is_err());

        let mut newer = value.clone();
        newer["metadata"]["schema_version"] = serde_json::json!(SEMANTIC_IR_SCHEMA_VERSION + 1);
        assert!(matches!(
            SemanticIr::from_stored_json_value(&newer),
            Err(StoredIrError::NewerSchema { .. })
        ));

        // A missing or non-numeric version is malformed, not "current".
        let mut missing = value.clone();
        missing["metadata"]
            .as_object_mut()
            .unwrap()
            .remove("schema_version");
        assert!(matches!(
            SemanticIr::from_stored_json_value(&missing),
            Err(StoredIrError::Malformed(_))
        ));

        // A current version does not relax the strict wire format.
        let mut unknown = value;
        unknown["modules"][0]["declarations"][0]["kind"]["surprise"] = serde_json::json!(1);
        assert!(matches!(
            SemanticIr::from_stored_json_value(&unknown),
            Err(StoredIrError::Malformed(_))
        ));
        assert!(matches!(
            SemanticIr::from_stored_json_str("not json"),
            Err(StoredIrError::Malformed(_))
        ));
    }

    #[test]
    fn source_map_lists_every_identified_node_with_its_span() {
        let ir = valid_ir();
        let map = ir.source_map();
        let ids = map
            .iter()
            .map(|entry| entry.node_id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            ids,
            [
                "module",
                "record",
                "field",
                "function",
                "parameter",
                "return",
                "identifier"
            ]
        );
        assert!(map
            .iter()
            .all(|entry| entry.span.start_byte <= entry.span.end_byte));
        // Deterministic: the same IR always produces the same ordered mapping.
        assert_eq!(map, ir.source_map());

        // Anonymous type spans are visited too, so walk_spans sees more than the ID map.
        let mut spans = 0;
        ir.walk_spans(&mut |_, _| spans += 1);
        assert!(spans > map.len());
    }

    #[test]
    fn identifier_renaming_preserves_source_mapping() {
        let ir = valid_ir();
        let mut renamed = ir.clone();
        rename_identifiers(&mut renamed, &|name| format!("renamed_{name}"));
        assert_ne!(renamed, ir);
        assert_eq!(renamed.source_map(), ir.source_map());
    }

    #[test]
    fn line_and_column_positions_are_one_based_and_byte_counted() {
        let source = "abc\ndef\n";
        assert_eq!(
            span(0, 3).start_position(source),
            LineColumn { line: 1, column: 1 }
        );
        assert_eq!(
            span(4, 6).start_position(source),
            LineColumn { line: 2, column: 1 }
        );
        assert_eq!(
            span(4, 6).end_position(source),
            LineColumn { line: 2, column: 3 }
        );
        // CRLF: the `\r` belongs to the previous line.
        assert_eq!(span(3, 3).start_position("a\r\nb").line, 2);
        // Out-of-range offsets clamp instead of panicking.
        assert_eq!(
            span(999, 999).start_position(source),
            LineColumn { line: 3, column: 1 }
        );
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(64))]

        #[test]
        fn arbitrary_json_never_deserializes_lossily(
            bytes in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..2048)
        ) {
            let text = String::from_utf8_lossy(&bytes);
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Ok(ir) = SemanticIr::from_json_value(&value) {
                    let reserialized = serde_json::to_value(&ir).unwrap();
                    proptest::prop_assert_eq!(reserialized, value);
                }
            }
        }
    }
}
