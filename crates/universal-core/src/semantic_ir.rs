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
        DeclarationKind::Function(function) => serde_json::json!({
            "kind": "function",
            "parameters": function.parameters.iter().map(parameter_json).collect::<Vec<_>>(),
            "return_type": type_json(&function.return_type),
            "body": function.body.as_ref().map(statement_json),
        }),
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
    };
    serde_json::json!({
        "id": declaration.id,
        "name": declaration.name,
        "span": span_json(&declaration.span),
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
            "binding": {
                "id": binding.id,
                "name": binding.name,
                "span": span_json(&binding.span),
                "type": binding.ty.as_ref().map(type_json),
            },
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
    };
    serde_json::json!({
        "id": statement.id,
        "span": span_json(&statement.span),
        "kind": kind,
    })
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceSpan {
    pub source_id: String,
    pub start_byte: u64,
    pub end_byte: u64,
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionDeclaration {
    pub parameters: Vec<Parameter>,
    pub return_type: TypeRef,
    pub body: Option<Statement>,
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
    Equal,
    NotEqual,
    LessThan,
    LessThanOrEqual,
    GreaterThan,
    GreaterThanOrEqual,
    And,
    Or,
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalBinding {
    pub id: String,
    pub name: String,
    pub span: SourceSpan,
    pub ty: Option<TypeRef>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticIrDiagnostic {
    pub code: String,
    pub message: String,
    pub node_id: Option<String>,
    pub span: Option<SourceSpan>,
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
}

struct Validator<'a> {
    ir: &'a SemanticIr,
    supported_features: HashSet<String>,
    diagnostics: Vec<SemanticIrDiagnostic>,
    ids: HashMap<&'a str, Option<SourceSpan>>,
    declaration_ids: HashSet<&'a str>,
    type_ids: HashSet<&'a str>,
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
                if matches!(&declaration.kind, DeclarationKind::Type(_)) {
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
            self.push(
                "duplicate_id",
                format!("Node ID '{id}' is used more than once."),
                Some(id.to_owned()),
                span,
            );
        } else {
            self.ids.insert(id, span);
        }
    }

    fn collect_declaration(&mut self, declaration: &'a Declaration) {
        match &declaration.kind {
            DeclarationKind::Function(function) => {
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
                self.references.push((id, "type", Some(ty.span.clone())));
            }
            TypeRefKind::Array(inner) | TypeRefKind::Optional(inner) => {
                self.collect_type(inner);
            }
            TypeRefKind::Tuple(items) => {
                for item in items {
                    self.collect_type(item);
                }
            }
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
        }
    }

    fn push(
        &mut self,
        code: &'static str,
        message: String,
        node_id: Option<String>,
        span: Option<SourceSpan>,
    ) {
        self.diagnostics.push(SemanticIrDiagnostic {
            code: code.to_owned(),
            message,
            node_id,
            span,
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
}
