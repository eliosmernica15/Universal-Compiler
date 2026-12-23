//! Bounded Java-to-semantic-IR frontend.
//!
//! Java is parsed with the MIT-licensed Tree-sitter Java grammar; no Java runtime is
//! invoked. The accepted subset is the part whose meaning survives the Python, Rust and
//! Go backends unchanged:
//!
//! * a flat compilation unit per file: `class` and payload-free `enum` declarations
//!   (no `package`, no `import`, no interfaces, records, annotations or nested types),
//! * classes with instance fields of primitive/`String`/project-class types, one
//!   constructor, instance methods and `static` methods (lowered to module functions),
//! * `static final` primitive/`String` constants with a literal initializer,
//! * typed locals (including `final`), `if`/`else`, `while`, three-clause `for`,
//!   `return`, `break`, `continue`, expression statements, `=`, `+=`, `-=`, `*=`
//!   and `++`/`--` statements,
//! * arithmetic, comparison, `&&`, `||` and `!` over matching primitive types, method
//!   calls, `new`, field access and `this`.
//!
//! Everything else (generics, inheritance, interfaces, lambdas, `try`/`catch`,
//! `switch`, arrays, casts, `null`, imports, `byte`/`short`/`char`/`float`, implicit
//! numeric widening, integer division and reference equality on strings) is refused
//! with file, line, column and a reason. Java integers wrap on overflow while the
//! backends fail loudly; programs that stay in range behave identically.

use std::collections::{BTreeMap, BTreeSet};
use universal_core::{
    BinaryOperator, ClassDeclaration, ClassMember, ClassMemberKind, Declaration, DeclarationKind,
    EnumVariant, Expression, ExpressionKind, FunctionDeclaration, LiteralValue, LocalBinding,
    Parameter, PrimitiveType, SemanticIr, SemanticIrMetadata, SemanticModule, SourceSpan,
    Statement, StatementKind, TypeDeclaration, TypeDefinition, TypeRef, TypeRefKind, UnaryOperator,
    VariableDeclaration, Visibility, SEMANTIC_IR_SCHEMA_VERSION, SEMANTIC_IR_VERSION,
};

use crate::ProjectError;

const MAX_FILES: usize = 500_000;

struct JavaFile {
    path: String,
    source: Vec<u8>,
    tree: tree_sitter::Tree,
}

fn span_of(file: &JavaFile, node: tree_sitter::Node<'_>) -> SourceSpan {
    SourceSpan {
        source_id: file.path.clone(),
        start_byte: node.start_byte() as u64,
        end_byte: node.end_byte() as u64,
    }
}

fn refuse<T>(
    file: &JavaFile,
    node: tree_sitter::Node<'_>,
    message: impl AsRef<str>,
) -> Result<T, ProjectError> {
    let position = node.start_position();
    Err(ProjectError::Unsupported(format!(
        "unsupported Java construct in {}:{}:{}: {}",
        file.path,
        position.row + 1,
        position.column + 1,
        message.as_ref()
    )))
}

fn text<'a>(file: &'a JavaFile, node: tree_sitter::Node<'_>) -> &'a str {
    node.utf8_text(&file.source).unwrap_or("").trim()
}

/// Untrimmed source text, for string literal contents where whitespace matters.
fn raw_text<'a>(file: &'a JavaFile, node: tree_sitter::Node<'_>) -> &'a str {
    node.utf8_text(&file.source).unwrap_or("")
}

fn module_id(path: &str) -> String {
    format!("module::{path}")
}

fn declaration_id(module: &str, kind: &str, name: &str) -> String {
    format!("{module}::{kind}::{name}")
}

fn primitive(file: &JavaFile, node: tree_sitter::Node<'_>, kind: PrimitiveType) -> TypeRef {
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

fn is_boolean(ty: &TypeRef) -> bool {
    matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Boolean))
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
    matches!(node.kind(), "line_comment" | "block_comment")
}

fn child_of_kind<'t>(node: tree_sitter::Node<'t>, kind: &str) -> Option<tree_sitter::Node<'t>> {
    let mut cursor = node.walk();
    let found = node
        .children(&mut cursor)
        .find(|child| child.kind() == kind);
    found
}

/// Modifiers attached to a declaration, parameter or local.
#[derive(Default, Clone, Copy)]
struct Modifiers {
    public: bool,
    protected: bool,
    private: bool,
    static_: bool,
    final_: bool,
    abstract_: bool,
}

/// Reads a `modifiers` node and refuses annotations and unsupported keywords.
fn modifiers_of(
    file: &JavaFile,
    node: Option<tree_sitter::Node<'_>>,
) -> Result<Modifiers, ProjectError> {
    let mut modifiers = Modifiers::default();
    let Some(node) = node else {
        return Ok(modifiers);
    };
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "public" => modifiers.public = true,
            "protected" => modifiers.protected = true,
            "private" => modifiers.private = true,
            "static" => modifiers.static_ = true,
            "final" => modifiers.final_ = true,
            "abstract" => modifiers.abstract_ = true,
            "marker_annotation" | "annotation" => {
                return refuse(file, child, "annotations are unsupported")
            }
            "synchronized" | "native" | "transient" | "volatile" | "strictfp" | "default"
            | "sealed" | "non-sealed" => {
                return refuse(
                    file,
                    child,
                    format!("modifier `{}` is unsupported", child.kind()),
                )
            }
            _ => {}
        }
    }
    Ok(modifiers)
}

fn visibility_of(modifiers: Modifiers) -> Visibility {
    if modifiers.private {
        Visibility::Private
    } else if modifiers.protected {
        Visibility::Protected
    } else {
        // `public` and package-private both stay visible inside the single
        // generated module tree, so package-private maps to Public.
        Visibility::Public
    }
}

#[derive(Clone)]
struct MethodSig {
    id: String,
    parameters: Vec<TypeRef>,
    result: TypeRef,
}

#[derive(Clone)]
struct ClassInfo {
    id: String,
    fields: Vec<(String, TypeRef)>,
    instance_methods: BTreeMap<String, MethodSig>,
    static_methods: BTreeMap<String, MethodSig>,
    constants: BTreeMap<String, (String, TypeRef)>,
    constructor: Option<MethodSig>,
}

impl ClassInfo {
    fn field_type(&self, name: &str) -> Option<&TypeRef> {
        self.fields
            .iter()
            .find(|(field, _)| field == name)
            .map(|(_, ty)| ty)
    }
}

#[derive(Clone)]
struct EnumInfo {
    id: String,
    variants: BTreeSet<String>,
}

#[derive(Default)]
struct Project {
    classes: BTreeMap<String, ClassInfo>,
    enums: BTreeMap<String, EnumInfo>,
}

impl Project {
    fn class_by_id(&self, id: &str) -> Option<&ClassInfo> {
        // Declaration IDs end with the simple class name, which is unique.
        self.classes.get(id.rsplit("::").next()?)
    }

    fn enum_by_id(&self, id: &str) -> Option<&EnumInfo> {
        self.enums.get(id.rsplit("::").next()?)
    }
}

/// Lowers a Java type. `void` is only meaningful as a method result and is
/// returned as `Unit`; callers that need a value type reject it.
fn lower_type(
    file: &JavaFile,
    node: tree_sitter::Node<'_>,
    project: &Project,
) -> Result<TypeRef, ProjectError> {
    match node.kind() {
        "void_type" => Ok(primitive(file, node, PrimitiveType::Unit)),
        "integral_type" => match text(file, node) {
            "int" | "long" => Ok(primitive(file, node, PrimitiveType::Integer)),
            other => refuse(
                file,
                node,
                format!("`{other}` is unsupported; use `int` or `long`"),
            ),
        },
        "floating_point_type" => match text(file, node) {
            "double" => Ok(primitive(file, node, PrimitiveType::Float)),
            "float" => refuse(
                file,
                node,
                "`float` is 32-bit but the IR's float is 64-bit; use `double`",
            ),
            other => refuse(file, node, format!("unknown float type `{other}`")),
        },
        "boolean_type" => Ok(primitive(file, node, PrimitiveType::Boolean)),
        "type_identifier" => {
            let name = text(file, node);
            match name {
                "String" => Ok(primitive(file, node, PrimitiveType::String)),
                "Integer" | "Long" | "Double" | "Boolean" => refuse(
                    file,
                    node,
                    format!("boxed type `{name}` is unsupported; use the primitive"),
                ),
                _ => {
                    if let Some(info) = project.classes.get(name) {
                        return Ok(TypeRef {
                            span: span_of(file, node),
                            kind: TypeRefKind::Named(info.id.clone()),
                        });
                    }
                    if let Some(info) = project.enums.get(name) {
                        return Ok(TypeRef {
                            span: span_of(file, node),
                            kind: TypeRefKind::Named(info.id.clone()),
                        });
                    }
                    refuse(
                        file,
                        node,
                        format!(
                            "type `{name}` is not declared in this project (imports of external types are unsupported)"
                        ),
                    )
                }
            }
        }
        "generic_type" => refuse(
            file,
            node,
            "generic types are unsupported (e.g. List<T>); use primitives, String or a project class",
        ),
        "array_type" => refuse(file, node, "array types are unsupported"),
        "scoped_type_identifier" => refuse(
            file,
            node,
            "qualified type names are unsupported; declare the class in this project",
        ),
        "annotated_type" => refuse(file, node, "annotated types are unsupported"),
        other => refuse(file, node, format!("type form `{other}` is unsupported")),
    }
}

/// `(name_node, type)` for every parameter of a `formal_parameters` list.
fn parameter_entries<'t>(
    file: &JavaFile,
    list: tree_sitter::Node<'t>,
    project: &Project,
) -> Result<Vec<(tree_sitter::Node<'t>, TypeRef)>, ProjectError> {
    let mut entries = Vec::new();
    let mut cursor = list.walk();
    for declaration in list.named_children(&mut cursor) {
        match declaration.kind() {
            "formal_parameter" => {
                let modifiers = modifiers_of(file, child_of_kind(declaration, "modifiers"))?;
                if modifiers.static_ || modifiers.abstract_ {
                    return refuse(file, declaration, "parameter modifiers are unsupported");
                }
                if declaration.child_by_field_name("dimensions").is_some() {
                    return refuse(file, declaration, "array parameters are unsupported");
                }
                let ty_node = declaration
                    .child_by_field_name("type")
                    .ok_or_else(|| ProjectError::Scan("parameter has no type".to_string()))?;
                let ty = lower_type(file, ty_node, project)?;
                if matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Unit)) {
                    return refuse(file, ty_node, "a parameter cannot be `void`");
                }
                let name = declaration
                    .child_by_field_name("name")
                    .ok_or_else(|| ProjectError::Scan("parameter has no name".to_string()))?;
                entries.push((name, ty));
            }
            "spread_parameter" => {
                return refuse(file, declaration, "varargs parameters are unsupported")
            }
            "receiver_parameter" => {
                return refuse(file, declaration, "receiver parameters are unsupported")
            }
            other => return refuse(file, declaration, format!("parameter form `{other}`")),
        }
    }
    Ok(entries)
}

/// A method, constructor or static-method signature.
fn signature_of(
    file: &JavaFile,
    node: tree_sitter::Node<'_>,
    project: &Project,
    id: String,
) -> Result<MethodSig, ProjectError> {
    if node.child_by_field_name("type_parameters").is_some() {
        return refuse(file, node, "generic methods are unsupported");
    }
    if let Some(throws) = child_of_kind(node, "throws") {
        return refuse(file, throws, "`throws` clauses are unsupported");
    }
    let parameters = node
        .child_by_field_name("parameters")
        .ok_or_else(|| ProjectError::Scan("declaration has no parameter list".to_string()))?;
    let mut parameter_types = Vec::new();
    for (_, ty) in parameter_entries(file, parameters, project)? {
        parameter_types.push(ty);
    }
    let result = match node.child_by_field_name("type") {
        Some(ty) => lower_type(file, ty, project)?,
        None => primitive(file, node, PrimitiveType::Unit),
    };
    Ok(MethodSig {
        id,
        parameters: parameter_types,
        result,
    })
}

/// Registers every class and enum first, so field and method types can refer to
/// classes declared later in the project.
fn collect_project(files: &[JavaFile]) -> Result<Project, ProjectError> {
    let mut project = Project::default();
    for file in files {
        let module = module_id(&file.path);
        let root = file.tree.root_node();
        let mut cursor = root.walk();
        for item in root.named_children(&mut cursor) {
            match item.kind() {
                "package_declaration" => refuse(
                    file,
                    item,
                    "`package` declarations are unsupported (one flat project)",
                )?,
                "import_declaration" => refuse(
                    file,
                    item,
                    "imports are unsupported (self-contained project only)",
                )?,
                "module_declaration" => refuse(file, item, "Java modules are unsupported")?,
                "class_declaration" => {
                    let name = text(file, item.child_by_field_name("name").expect("class name"));
                    let info = ClassInfo {
                        id: declaration_id(&module, "class", name),
                        fields: Vec::new(),
                        instance_methods: BTreeMap::new(),
                        static_methods: BTreeMap::new(),
                        constants: BTreeMap::new(),
                        constructor: None,
                    };
                    if project.classes.insert(name.to_string(), info).is_some() {
                        return refuse(
                            file,
                            item,
                            format!("class `{name}` is declared more than once in this project"),
                        );
                    }
                }
                "enum_declaration" => {
                    let name = text(file, item.child_by_field_name("name").expect("enum name"));
                    let info = EnumInfo {
                        id: declaration_id(&module, "enum", name),
                        variants: BTreeSet::new(),
                    };
                    if project.enums.insert(name.to_string(), info).is_some() {
                        return refuse(
                            file,
                            item,
                            format!("enum `{name}` is declared more than once in this project"),
                        );
                    }
                }
                "interface_declaration" => refuse(file, item, "interfaces are unsupported")?,
                "record_declaration" => refuse(file, item, "records are unsupported")?,
                "annotation_type_declaration" => {
                    return refuse(file, item, "annotation types are unsupported")
                }
                "method_declaration" => {
                    return refuse(file, item, "methods must be declared inside a class")
                }
                other if is_comment(item) => {
                    let _ = other;
                }
                other => refuse(file, item, format!("top-level `{other}` is unsupported"))?,
            }
        }
    }
    // Fields, signatures, constants and enum variants.
    for file in files {
        let module = module_id(&file.path);
        let root = file.tree.root_node();
        let mut cursor = root.walk();
        for item in root.named_children(&mut cursor) {
            if item.kind() == "class_declaration" {
                collect_class(file, item, &module, &mut project)?;
            } else if item.kind() == "enum_declaration" {
                collect_enum(file, item, &mut project)?;
            }
        }
    }
    Ok(project)
}

fn collect_class(
    file: &JavaFile,
    node: tree_sitter::Node<'_>,
    module: &str,
    project: &mut Project,
) -> Result<(), ProjectError> {
    let name = text(file, node.child_by_field_name("name").expect("class name")).to_string();
    for (field, message) in [
        ("type_parameters", "generic classes are unsupported"),
        ("superclass", "class inheritance is unsupported"),
        ("interfaces", "implementing interfaces is unsupported"),
        ("permits", "sealed classes are unsupported"),
    ] {
        if let Some(child) = node.child_by_field_name(field) {
            return refuse(file, child, message);
        }
    }
    let modifiers = modifiers_of(file, child_of_kind(node, "modifiers"))?;
    if modifiers.abstract_ {
        return refuse(file, node, "abstract classes are unsupported");
    }
    let body = node
        .child_by_field_name("body")
        .ok_or_else(|| ProjectError::Scan("class has no body".to_string()))?;
    let class_id = project.classes[&name].id.clone();
    let mut fields: Vec<(String, TypeRef)> = Vec::new();
    let mut constructor: Option<MethodSig> = None;
    let mut cursor = body.walk();
    for member in body.named_children(&mut cursor) {
        match member.kind() {
            "field_declaration" => {
                let member_modifiers = modifiers_of(file, child_of_kind(member, "modifiers"))?;
                if member_modifiers.abstract_ {
                    return refuse(file, member, "abstract fields are unsupported");
                }
                let ty_node = member
                    .child_by_field_name("type")
                    .ok_or_else(|| ProjectError::Scan("field has no type".to_string()))?;
                let ty = lower_type(file, ty_node, project)?;
                if matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Unit)) {
                    return refuse(file, ty_node, "a field cannot be `void`");
                }
                let mut declarators = member.walk();
                let declarators = member
                    .children_by_field_name("declarator", &mut declarators)
                    .collect::<Vec<_>>();
                if declarators.is_empty() {
                    return refuse(file, member, "field has no declarator");
                }
                for declarator in declarators {
                    if declarator.child_by_field_name("dimensions").is_some() {
                        return refuse(file, declarator, "array fields are unsupported");
                    }
                    let declarator_name = declarator
                        .child_by_field_name("name")
                        .ok_or_else(|| ProjectError::Scan("field has no name".to_string()))?;
                    let field_name = text(file, declarator_name).to_string();
                    let value = declarator.child_by_field_name("value");
                    if member_modifiers.static_ {
                        if !member_modifiers.final_ {
                            return refuse(
                                file,
                                declarator,
                                "static fields are unsupported; only `static final` constants",
                            );
                        }
                        let Some(value) = value else {
                            return refuse(
                                file,
                                declarator,
                                "static final constants need a literal initializer",
                            );
                        };
                        if !is_literal_initializer(value) {
                            return refuse(
                                file,
                                value,
                                "static final constants need a literal initializer",
                            );
                        }
                        let id = declaration_id(module, "variable", &field_name);
                        project
                            .classes
                            .get_mut(&name)
                            .expect("registered class")
                            .constants
                            .insert(field_name, (id, ty.clone()));
                    } else {
                        if value.is_some() {
                            return refuse(
                                file,
                                declarator,
                                "field initializers are unsupported; assign the field in the constructor",
                            );
                        }
                        if fields.iter().any(|(existing, _)| existing == &field_name) {
                            return refuse(
                                file,
                                declarator,
                                format!("field `{field_name}` is declared twice"),
                            );
                        }
                        fields.push((field_name, ty.clone()));
                    }
                }
            }
            "constructor_declaration" => {
                if constructor.is_some() {
                    return refuse(file, member, "overloaded constructors are unsupported");
                }
                let member_modifiers = modifiers_of(file, child_of_kind(member, "modifiers"))?;
                if member_modifiers.static_ || member_modifiers.abstract_ || member_modifiers.final_
                {
                    return refuse(file, member, "constructor modifiers are unsupported");
                }
                constructor = Some(signature_of(
                    file,
                    member,
                    project,
                    format!("{class_id}::member::constructor"),
                )?);
            }
            "method_declaration" => {
                let member_modifiers = modifiers_of(file, child_of_kind(member, "modifiers"))?;
                if member_modifiers.abstract_ {
                    return refuse(file, member, "abstract methods are unsupported");
                }
                let method_name = text(
                    file,
                    member.child_by_field_name("name").expect("method name"),
                );
                let id = if member_modifiers.static_ {
                    declaration_id(module, "function", method_name)
                } else {
                    format!("{class_id}::member::{method_name}")
                };
                let signature = signature_of(file, member, project, id)?;
                let info = project.classes.get_mut(&name).expect("registered class");
                let table = if member_modifiers.static_ {
                    &mut info.static_methods
                } else {
                    &mut info.instance_methods
                };
                if table.insert(method_name.to_string(), signature).is_some() {
                    return refuse(
                        file,
                        member,
                        format!(
                            "method `{method_name}` is declared twice (overloads are unsupported)"
                        ),
                    );
                }
            }
            "block" | "static_initializer" => {
                return refuse(file, member, "initializer blocks are unsupported")
            }
            "class_declaration"
            | "enum_declaration"
            | "interface_declaration"
            | "record_declaration"
            | "annotation_type_declaration" => {
                return refuse(file, member, "nested types are unsupported")
            }
            other if is_comment(member) => {
                let _ = other;
            }
            other => {
                return refuse(
                    file,
                    member,
                    format!("class member `{other}` is unsupported"),
                )
            }
        }
    }
    let info = project.classes.get_mut(&name).expect("registered class");
    info.fields = fields;
    info.constructor = constructor;
    Ok(())
}

fn collect_enum(
    file: &JavaFile,
    node: tree_sitter::Node<'_>,
    project: &mut Project,
) -> Result<(), ProjectError> {
    let name = text(file, node.child_by_field_name("name").expect("enum name")).to_string();
    if let Some(interfaces) = node.child_by_field_name("interfaces") {
        return refuse(
            file,
            interfaces,
            "enums implementing interfaces are unsupported",
        );
    }
    let body = node
        .child_by_field_name("body")
        .ok_or_else(|| ProjectError::Scan("enum has no body".to_string()))?;
    let mut variants = BTreeSet::new();
    let mut cursor = body.walk();
    for member in body.named_children(&mut cursor) {
        match member.kind() {
            "enum_constant" => {
                if member.child_by_field_name("arguments").is_some() {
                    return refuse(
                        file,
                        member,
                        "enum constants with arguments are unsupported",
                    );
                }
                if member.child_by_field_name("body").is_some() {
                    return refuse(file, member, "enum constant bodies are unsupported");
                }
                let constant = text(file, member.child_by_field_name("name").expect("constant"));
                if !variants.insert(constant.to_string()) {
                    return refuse(
                        file,
                        member,
                        format!("enum constant `{constant}` is repeated"),
                    );
                }
            }
            "enum_body_declarations" => {
                return refuse(
                    file,
                    member,
                    "enum members after the constants (fields, methods) are unsupported",
                )
            }
            other if is_comment(member) => {
                let _ = other;
            }
            other => return refuse(file, member, format!("enum body `{other}` is unsupported")),
        }
    }
    if variants.is_empty() {
        return refuse(file, node, "empty enums are unsupported");
    }
    project
        .enums
        .get_mut(&name)
        .expect("registered enum")
        .variants = variants;
    Ok(())
}

fn is_literal_initializer(node: tree_sitter::Node<'_>) -> bool {
    matches!(
        node.kind(),
        "decimal_integer_literal"
            | "hex_integer_literal"
            | "octal_integer_literal"
            | "binary_integer_literal"
            | "decimal_floating_point_literal"
            | "string_literal"
            | "true"
            | "false"
    ) || (node.kind() == "unary_expression"
        && node
            .child_by_field_name("operator")
            .is_some_and(|operator| matches!(operator.kind(), "-" | "+")))
}

/// One name in scope: a local, an implicit `this.field` or a static constant.
#[derive(Clone)]
struct Binding {
    id: String,
    ty: TypeRef,
    kind: BindingKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BindingKind {
    Local,
    Field,
    Constant,
}

/// Names that generated targets reserve at module level. A Java local may
/// legally share a method or class name, but Python would shadow the callee,
/// so locals are renamed away from these.
fn reserved_names(project: &Project) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for (name, class) in &project.classes {
        names.insert(name.clone());
        names.extend(class.static_methods.keys().cloned());
        names.extend(class.constants.keys().cloned());
    }
    names.extend(project.enums.keys().cloned());
    names
}

struct Lowering<'a> {
    file: &'a JavaFile,
    project: &'a Project,
    class: Option<&'a ClassInfo>,
    this_id: Option<String>,
    function_id: String,
    result: TypeRef,
    scopes: Vec<BTreeMap<String, Binding>>,
    next_local: usize,
    ids: std::cell::Cell<usize>,
    /// Module-level names the targets reserve; computed once per extraction.
    reserved: &'a BTreeSet<String>,
    /// Every emitted local/parameter name in this function, to keep output
    /// names unique where the source relied on block scoping.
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
        let class = self.class?;
        if self.this_id.is_some() {
            if let Some(ty) = class.field_type(name) {
                return Some(Binding {
                    id: format!("{}::field::{name}", class.id),
                    ty: ty.clone(),
                    kind: BindingKind::Field,
                });
            }
        }
        class.constants.get(name).map(|(id, ty)| Binding {
            id: id.clone(),
            ty: ty.clone(),
            kind: BindingKind::Constant,
        })
    }

    /// Declares a local and returns its stable ID plus the unique name that the
    /// target backends will emit. Names are uniquified per function: Java scopes
    /// a `for` initializer to the loop, but the IR flattens it into the enclosing
    /// block, and Go/Python would reject or shadow a repeated name.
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
                kind: BindingKind::Local,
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

    fn literal(&self, node: tree_sitter::Node<'_>, value: LiteralValue) -> Expression {
        self.expr(node, ExpressionKind::Literal { value })
    }

    /// Turns a resolved name into the expression that reads it: a plain
    /// identifier for locals and constants, `this.field` for implicit fields.
    fn binding_expression(&self, node: tree_sitter::Node<'_>, binding: &Binding) -> Expression {
        match binding.kind {
            BindingKind::Local | BindingKind::Constant => self.expr(
                node,
                ExpressionKind::Identifier {
                    declaration_id: binding.id.clone(),
                },
            ),
            BindingKind::Field => {
                let this = self.expr(
                    node,
                    ExpressionKind::Identifier {
                        declaration_id: self.this_id.clone().expect("field access needs this"),
                    },
                );
                self.expr(
                    node,
                    ExpressionKind::Member {
                        target: Box::new(this),
                        member: binding
                            .id
                            .rsplit("::")
                            .next()
                            .unwrap_or(&binding.id)
                            .to_string(),
                    },
                )
            }
        }
    }

    fn is_untyped_integer(&self, node: tree_sitter::Node<'_>) -> bool {
        match node.kind() {
            "decimal_integer_literal" => true,
            "parenthesized_expression" => node
                .named_child(0)
                .is_some_and(|inner| self.is_untyped_integer(inner)),
            "unary_expression" => {
                text(self.file, node).starts_with('-')
                    && node
                        .child_by_field_name("operand")
                        .is_some_and(|inner| self.is_untyped_integer(inner))
            }
            _ => false,
        }
    }

    fn lower_integer_literal(
        &mut self,
        node: tree_sitter::Node<'_>,
        expected: Option<&TypeRef>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        let file = self.file;
        let raw = text(file, node)
            .trim_end_matches(['l', 'L'])
            .replace('_', "");
        if raw.is_empty() || !raw.chars().all(|c| c.is_ascii_digit()) {
            return refuse(file, node, "only decimal integer literals are supported");
        }
        if raw.parse::<i64>().is_err() {
            return refuse(file, node, "integer literal does not fit in 64 bits");
        }
        if expected
            .is_some_and(|ty| matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Float)))
        {
            let ty = primitive(file, node, PrimitiveType::Float);
            return Ok((
                self.literal(node, LiteralValue::Float(format!("{raw}.0"))),
                ty,
            ));
        }
        let ty = primitive(file, node, PrimitiveType::Integer);
        Ok((self.literal(node, LiteralValue::Integer(raw)), ty))
    }

    fn lower_float_literal(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        let file = self.file;
        let raw = text(file, node)
            .trim_end_matches(['f', 'F', 'd', 'D'])
            .replace('_', "");
        if raw.parse::<f64>().is_err() {
            return refuse(file, node, "unsupported float literal");
        }
        let raw = if raw.contains('.') || raw.contains('e') || raw.contains('E') {
            raw
        } else {
            format!("{raw}.0")
        };
        let ty = primitive(file, node, PrimitiveType::Float);
        Ok((self.literal(node, LiteralValue::Float(raw)), ty))
    }

    fn lower_string_literal(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        let file = self.file;
        let mut value = String::new();
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                "string_fragment" => value.push_str(raw_text(file, child)),
                "escape_sequence" => {
                    let escape = raw_text(file, child);
                    let decoded = match escape {
                        "\\\\" => '\\',
                        "\\\"" => '"',
                        "\\'" => '\'',
                        "\\n" => '\n',
                        "\\t" => '\t',
                        "\\r" => '\r',
                        "\\b" => '\u{8}',
                        "\\f" => '\u{c}',
                        "\\0" => '\0',
                        other => {
                            return refuse(
                                file,
                                child,
                                format!("escape sequence `{other}` is unsupported"),
                            )
                        }
                    };
                    value.push(decoded);
                }
                "string_interpolation" | "multiline_string_fragment" => {
                    return refuse(
                        file,
                        child,
                        "string templates and text blocks are unsupported",
                    )
                }
                other => return refuse(file, child, format!("string part `{other}`")),
            }
        }
        let ty = primitive(file, node, PrimitiveType::String);
        Ok((self.literal(node, LiteralValue::String(value)), ty))
    }

    /// Lowers an expression and returns its static type. `expected` types
    /// integer literals (`double d = 1;`) like the Go frontend.
    fn lower_expr(
        &mut self,
        node: tree_sitter::Node<'_>,
        expected: Option<&TypeRef>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        let file = self.file;
        match node.kind() {
            "decimal_integer_literal" => self.lower_integer_literal(node, expected),
            "hex_integer_literal" | "octal_integer_literal" | "binary_integer_literal" => {
                let raw = text(file, node)
                    .trim_end_matches(['l', 'L'])
                    .replace('_', "");
                let (digits, radix) = if let Some(rest) =
                    raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X"))
                {
                    (rest, 16)
                } else if let Some(rest) = raw.strip_prefix("0b").or_else(|| raw.strip_prefix("0B"))
                {
                    (rest, 2)
                } else if let Some(rest) = raw.strip_prefix("0o").or_else(|| raw.strip_prefix("0O"))
                {
                    (rest, 8)
                } else {
                    (raw.trim_start_matches('0'), 8)
                };
                let Ok(value) = u64::from_str_radix(digits, radix) else {
                    return refuse(file, node, "unsupported integer literal");
                };
                let Ok(value) = i64::try_from(value) else {
                    return refuse(
                        file,
                        node,
                        "integer literal does not fit in a positive 64-bit value",
                    );
                };
                let ty = primitive(file, node, PrimitiveType::Integer);
                Ok((
                    self.literal(node, LiteralValue::Integer(value.to_string())),
                    ty,
                ))
            }
            "decimal_floating_point_literal" => self.lower_float_literal(node),
            "true" | "false" => {
                let ty = primitive(file, node, PrimitiveType::Boolean);
                Ok((
                    self.literal(node, LiteralValue::Boolean(node.kind() == "true")),
                    ty,
                ))
            }
            "string_literal" => self.lower_string_literal(node),
            "null_literal" => refuse(
                file,
                node,
                "`null` is unsupported (no optional types in this subset)",
            ),
            "character_literal" => refuse(file, node, "`char` literals are unsupported"),
            "identifier" => {
                let name = text(file, node);
                if let Some(binding) = self.resolve(name) {
                    let expression = self.binding_expression(node, &binding);
                    return Ok((expression, binding.ty));
                }
                if self.project.classes.contains_key(name) || self.project.enums.contains_key(name)
                {
                    return refuse(file, node, format!("type name `{name}` is not a value"));
                }
                refuse(file, node, format!("unresolved identifier `{name}`"))
            }
            "this" => {
                let Some(this_id) = &self.this_id else {
                    return refuse(file, node, "`this` is not available in a static context");
                };
                let Some(class) = self.class else {
                    return refuse(file, node, "`this` outside a class");
                };
                let ty = TypeRef {
                    span: span_of(file, node),
                    kind: TypeRefKind::Named(class.id.clone()),
                };
                Ok((
                    self.expr(
                        node,
                        ExpressionKind::Identifier {
                            declaration_id: this_id.clone(),
                        },
                    ),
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
            "method_invocation" => self.lower_call(node),
            "field_access" => self.lower_field_access(node),
            "object_creation_expression" => self.lower_new(node),
            "assignment_expression" => {
                refuse(file, node, "assignments are only supported as statements")
            }
            "update_expression" => refuse(
                file,
                node,
                "`++`/`--` are only supported as statements or in a `for` update",
            ),
            "cast_expression" => refuse(file, node, "casts are unsupported"),
            "ternary_expression" => {
                refuse(file, node, "`?:` conditional expressions are unsupported")
            }
            "instanceof_expression" => refuse(file, node, "`instanceof` is unsupported"),
            "lambda_expression" => refuse(file, node, "lambdas are unsupported"),
            "switch_expression" => refuse(file, node, "`switch` is unsupported"),
            "array_access" => refuse(file, node, "arrays are unsupported"),
            "array_creation_expression" => refuse(file, node, "arrays are unsupported"),
            "class_literal" => refuse(file, node, "class literals are unsupported"),
            "method_reference" => refuse(file, node, "method references are unsupported"),
            "template_expression" => refuse(file, node, "string templates are unsupported"),
            "super" => refuse(file, node, "`super` is unsupported"),
            other => refuse(file, node, format!("expression `{other}` is unsupported")),
        }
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
            "+" => self.lower_expr(operand, expected),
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
                if !is_boolean(&ty) {
                    return refuse(file, node, "`!` needs a boolean");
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
        let (left, left_ty) = self.lower_expr(left_node, None)?;
        let (right, right_ty) = self.lower_expr(right_node, None)?;
        let (left, left_ty, right, _right_ty) = if !same_type(&left_ty, &right_ty) {
            // Java promotes an untyped integer constant to the other operand's
            // type; only int-literal-to-double is representable without a cast.
            if self.is_untyped_integer(left_node)
                && matches!(right_ty.kind, TypeRefKind::Primitive(PrimitiveType::Float))
            {
                let (left, left_ty) = self.lower_expr(left_node, Some(&right_ty))?;
                (left, left_ty, right, right_ty)
            } else if self.is_untyped_integer(right_node)
                && matches!(left_ty.kind, TypeRefKind::Primitive(PrimitiveType::Float))
            {
                let (right, right_ty) = self.lower_expr(right_node, Some(&left_ty))?;
                (left, left_ty, right, right_ty)
            } else {
                return refuse(
                    file,
                    node,
                    format!(
                        "operands have different types ({} and {}); implicit conversions are unsupported, so make both the same type",
                        type_name(&left_ty),
                        type_name(&right_ty)
                    ),
                );
            }
        } else {
            (left, left_ty, right, right_ty)
        };
        let result_ty = if boolean {
            if !is_boolean(&left_ty) {
                return refuse(file, node, "`&&`/`||` need boolean operands");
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
                    "Java integer division truncates toward zero while the targets differ; use double operands",
                );
            }
            if operator == BinaryOperator::Remainder
                && !matches!(left_ty.kind, TypeRefKind::Primitive(PrimitiveType::Integer))
            {
                return refuse(file, node, "`%` requires integer operands");
            }
            left_ty.clone()
        } else {
            // Java `==` on objects compares references, not values; only
            // primitives and payload-free enums have a faithful comparison.
            let enum_equality =
                matches!(operator, BinaryOperator::Equal | BinaryOperator::NotEqual)
                    && matches!(
                        &left_ty.kind,
                        TypeRefKind::Named(id) if self.project.enum_by_id(id).is_some()
                    );
            if matches!(left_ty.kind, TypeRefKind::Primitive(PrimitiveType::String)) {
                return refuse(
                    file,
                    node,
                    "`==`/`!=` on String compares references in Java; string content equality is unsupported",
                );
            }
            if !enum_equality {
                if matches!(left_ty.kind, TypeRefKind::Primitive(PrimitiveType::Boolean))
                    && !matches!(operator, BinaryOperator::Equal | BinaryOperator::NotEqual)
                {
                    return refuse(file, node, "booleans only support `==`/`!=`");
                }
                if !matches!(
                    left_ty.kind,
                    TypeRefKind::Primitive(
                        PrimitiveType::Integer | PrimitiveType::Float | PrimitiveType::Boolean
                    )
                ) {
                    return refuse(
                        file,
                        node,
                        "only primitive values and enums can be compared",
                    );
                }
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
        signature: &MethodSig,
        callee: &str,
    ) -> Result<Vec<Expression>, ProjectError> {
        let file = self.file;
        let list = node
            .child_by_field_name("arguments")
            .ok_or_else(|| ProjectError::Scan("call has no argument list".to_string()))?;
        let mut cursor = list.walk();
        let arguments = list
            .named_children(&mut cursor)
            .filter(|child| !is_comment(*child))
            .collect::<Vec<_>>();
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
                        "argument to `{callee}` has type {}, expected {} (implicit widening conversions are unsupported)",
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
        if node.child_by_field_name("type_arguments").is_some() {
            return refuse(file, node, "explicit type arguments are unsupported");
        }
        let name_node = node
            .child_by_field_name("name")
            .ok_or_else(|| ProjectError::Scan("call has no name".to_string()))?;
        let name = text(file, name_node);
        match node.child_by_field_name("object") {
            None => {
                let Some(class) = self.class else {
                    return refuse(file, node, "call outside a class");
                };
                if self.this_id.is_some() {
                    if let Some(signature) = class.instance_methods.get(name).cloned() {
                        let this_id = self.this_id.clone().expect("checked");
                        let target = self.expr(
                            node,
                            ExpressionKind::Identifier {
                                declaration_id: this_id,
                            },
                        );
                        let callee = self.expr(
                            node,
                            ExpressionKind::Member {
                                target: Box::new(target),
                                member: name.to_string(),
                            },
                        );
                        let arguments = self.lower_arguments(node, &signature, name)?;
                        return Ok((
                            self.expr(
                                node,
                                ExpressionKind::Call {
                                    callee: Box::new(callee),
                                    arguments,
                                },
                            ),
                            signature.result,
                        ));
                    }
                } else if class.instance_methods.contains_key(name) {
                    return refuse(
                        file,
                        node,
                        format!("instance method `{name}` cannot be called from a static context"),
                    );
                }
                let Some(signature) = class.static_methods.get(name).cloned() else {
                    return refuse(file, node, format!("call to unknown method `{name}`"));
                };
                let callee = self.expr(
                    node,
                    ExpressionKind::Identifier {
                        declaration_id: signature.id.clone(),
                    },
                );
                let arguments = self.lower_arguments(node, &signature, name)?;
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
            Some(object) => {
                // `C.m(...)`: a static call qualified by its class name.
                if object.kind() == "identifier" {
                    let class_name = text(file, object);
                    if self.resolve(class_name).is_none() {
                        if let Some(class) = self.project.classes.get(class_name) {
                            let Some(signature) = class.static_methods.get(name).cloned() else {
                                return refuse(
                                    file,
                                    node,
                                    format!("`{class_name}` has no static method `{name}`"),
                                );
                            };
                            let callee = self.expr(
                                node,
                                ExpressionKind::Identifier {
                                    declaration_id: signature.id.clone(),
                                },
                            );
                            let arguments = self.lower_arguments(node, &signature, name)?;
                            return Ok((
                                self.expr(
                                    node,
                                    ExpressionKind::Call {
                                        callee: Box::new(callee),
                                        arguments,
                                    },
                                ),
                                signature.result,
                            ));
                        }
                    }
                }
                let (target, owner) = self.lower_expr(object, None)?;
                let TypeRefKind::Named(class_id) = &owner.kind else {
                    return refuse(file, node, "method calls need a class-typed receiver");
                };
                let Some(class) = self.project.class_by_id(class_id) else {
                    return refuse(file, node, "method call on an unknown type");
                };
                let Some(signature) = class.instance_methods.get(name).cloned() else {
                    return refuse(file, node, format!("unknown method `{name}`"));
                };
                let callee = self.expr(
                    node,
                    ExpressionKind::Member {
                        target: Box::new(target),
                        member: name.to_string(),
                    },
                );
                let arguments = self.lower_arguments(node, &signature, name)?;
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
        }
    }

    fn lower_field_access(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        let file = self.file;
        let object = node
            .child_by_field_name("object")
            .ok_or_else(|| ProjectError::Scan("field access has no object".to_string()))?;
        let field = node
            .child_by_field_name("field")
            .ok_or_else(|| ProjectError::Scan("field access has no field".to_string()))?;
        if field.kind() == "this" || object.kind() == "super" {
            return refuse(file, node, "qualified `this`/`super` access is unsupported");
        }
        let field_name = text(file, field);
        // A class or enum name used as the object: a static member, not a value.
        if object.kind() == "identifier" {
            let object_name = text(file, object);
            if self.resolve(object_name).is_none() {
                if let Some(info) = self.project.enums.get(object_name) {
                    if !info.variants.contains(field_name) {
                        return refuse(
                            file,
                            node,
                            format!("enum `{object_name}` has no constant `{field_name}`"),
                        );
                    }
                    let target = self.expr(
                        object,
                        ExpressionKind::Identifier {
                            declaration_id: info.id.clone(),
                        },
                    );
                    let ty = TypeRef {
                        span: span_of(file, object),
                        kind: TypeRefKind::Named(info.id.clone()),
                    };
                    return Ok((
                        self.expr(
                            node,
                            ExpressionKind::Member {
                                target: Box::new(target),
                                member: field_name.to_string(),
                            },
                        ),
                        ty,
                    ));
                }
                if let Some(class) = self.project.classes.get(object_name) {
                    if let Some((id, ty)) = class.constants.get(field_name) {
                        return Ok((
                            self.expr(
                                node,
                                ExpressionKind::Identifier {
                                    declaration_id: id.clone(),
                                },
                            ),
                            ty.clone(),
                        ));
                    }
                    return refuse(
                        file,
                        node,
                        format!("`{object_name}.{field_name}` is not a supported static member"),
                    );
                }
            }
        }
        let (target, owner) = self.lower_expr(object, None)?;
        let TypeRefKind::Named(class_id) = &owner.kind else {
            return refuse(file, node, "field access needs a class-typed value");
        };
        let Some(class) = self.project.class_by_id(class_id) else {
            return refuse(file, node, "field access on an unknown type");
        };
        let Some(ty) = class.field_type(field_name) else {
            return refuse(file, node, format!("unknown field `{field_name}`"));
        };
        let ty = ty.clone();
        Ok((
            self.expr(
                node,
                ExpressionKind::Member {
                    target: Box::new(target),
                    member: field_name.to_string(),
                },
            ),
            ty,
        ))
    }

    fn lower_new(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<(Expression, TypeRef), ProjectError> {
        let file = self.file;
        if node.child_by_field_name("type_arguments").is_some() {
            return refuse(file, node, "generic constructors are unsupported");
        }
        let ty_node = node
            .child_by_field_name("type")
            .ok_or_else(|| ProjectError::Scan("`new` has no type".to_string()))?;
        let ty = lower_type(file, ty_node, self.project)?;
        let TypeRefKind::Named(class_id) = &ty.kind else {
            return refuse(file, node, "`new` needs a project class");
        };
        let Some(class) = self.project.class_by_id(class_id) else {
            return refuse(file, node, "`new` of an unknown type");
        };
        let class = class.clone();
        let arguments_node = node
            .child_by_field_name("arguments")
            .ok_or_else(|| ProjectError::Scan("`new` has no arguments".to_string()))?;
        let mut cursor = arguments_node.walk();
        let argument_count = arguments_node
            .named_children(&mut cursor)
            .filter(|child| !is_comment(*child))
            .count();
        let signature = match &class.constructor {
            Some(signature) => signature.clone(),
            None => {
                if argument_count > 0 || !class.fields.is_empty() {
                    return refuse(
                        file,
                        node,
                        format!(
                            "`{}` has no declared constructor; Java's implicit zero-initialization has no faithful target equivalent, so declare one",
                            text(file, ty_node)
                        ),
                    );
                }
                MethodSig {
                    id: format!("{}::member::constructor", class.id),
                    parameters: Vec::new(),
                    result: primitive(file, node, PrimitiveType::Unit),
                }
            }
        };
        let arguments = self.lower_arguments(node, &signature, "constructor")?;
        let callee = self.expr(
            ty_node,
            ExpressionKind::Identifier {
                declaration_id: class.id.clone(),
            },
        );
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

    fn lower_condition(&mut self, node: tree_sitter::Node<'_>) -> Result<Expression, ProjectError> {
        let inner = if node.kind() == "parenthesized_expression" {
            node.named_child(0)
                .ok_or_else(|| ProjectError::Scan("empty condition".to_string()))?
        } else {
            node
        };
        let (expression, ty) = self.lower_expr(inner, None)?;
        if !is_boolean(&ty) {
            return refuse(self.file, inner, "condition must be a boolean");
        }
        Ok(expression)
    }

    fn stmt(&self, node: tree_sitter::Node<'_>, kind: StatementKind) -> Statement {
        Statement {
            id: self.fresh(&format!("{}::stmt", node.kind())),
            span: span_of(self.file, node),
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
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if is_comment(child) {
                continue;
            }
            statements.extend(self.lower_statement(child)?);
        }
        Ok(self.stmt(node, StatementKind::Block { statements }))
    }

    /// Lowers a branch body (a block or a single statement) to one statement.
    fn branch(&mut self, node: tree_sitter::Node<'_>) -> Result<Statement, ProjectError> {
        let mut statements = self.lower_statement(node)?;
        if statements.len() == 1 {
            return Ok(statements.remove(0));
        }
        Ok(self.stmt(node, StatementKind::Block { statements }))
    }

    fn make_let(
        &mut self,
        node: tree_sitter::Node<'_>,
        name_node: tree_sitter::Node<'_>,
        ty: TypeRef,
        initializer: Expression,
        mutable: bool,
    ) -> Statement {
        let name = text(self.file, name_node).to_string();
        let (id, emitted_name) = self.declare(&name, &ty);
        self.stmt(
            node,
            StatementKind::Let {
                binding: LocalBinding {
                    id,
                    name: emitted_name,
                    span: span_of(self.file, name_node),
                    ty: Some(ty),
                    mutable,
                },
                initializer: Some(initializer),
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
            "local_variable_declaration" => {
                let modifiers = modifiers_of(file, child_of_kind(node, "modifiers"))?;
                if modifiers.static_ || modifiers.abstract_ {
                    return refuse(file, node, "local variable modifiers are unsupported");
                }
                let ty_node = node
                    .child_by_field_name("type")
                    .ok_or_else(|| ProjectError::Scan("local has no type".to_string()))?;
                if text(file, ty_node) == "var" {
                    return refuse(
                        file,
                        ty_node,
                        "`var` is unsupported; write the type explicitly",
                    );
                }
                let ty = lower_type(file, ty_node, self.project)?;
                if matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Unit)) {
                    return refuse(file, ty_node, "a local cannot be `void`");
                }
                let mut cursor = node.walk();
                let declarators = node
                    .children_by_field_name("declarator", &mut cursor)
                    .collect::<Vec<_>>();
                if declarators.is_empty() {
                    return refuse(file, node, "local declaration has no declarator");
                }
                let mut out = Vec::new();
                for declarator in declarators {
                    if declarator.child_by_field_name("dimensions").is_some() {
                        return refuse(file, declarator, "array locals are unsupported");
                    }
                    let name = declarator
                        .child_by_field_name("name")
                        .ok_or_else(|| ProjectError::Scan("local has no name".to_string()))?;
                    let Some(value) = declarator.child_by_field_name("value") else {
                        return refuse(
                            file,
                            declarator,
                            "a local declaration without an initializer is unsupported",
                        );
                    };
                    let (initializer, value_ty) = self.lower_expr(value, Some(&ty))?;
                    if !same_type(&value_ty, &ty) {
                        return refuse(
                            file,
                            value,
                            format!(
                                "initializer has type {}, expected {} (implicit conversions are unsupported)",
                                type_name(&value_ty),
                                type_name(&ty)
                            ),
                        );
                    }
                    out.push(self.make_let(
                        declarator,
                        name,
                        ty.clone(),
                        initializer,
                        !modifiers.final_,
                    ));
                }
                Ok(out)
            }
            "expression_statement" => {
                let expression = node
                    .named_child(0)
                    .ok_or_else(|| ProjectError::Scan("empty expression statement".to_string()))?;
                match expression.kind() {
                    "method_invocation" => {
                        let (expression, _) = self.lower_expr(expression, None)?;
                        single(self.stmt(node, StatementKind::Expression { expression }))
                    }
                    "assignment_expression" => self.lower_assignment(expression),
                    "update_expression" => self.lower_update(expression),
                    other => refuse(
                        file,
                        expression,
                        format!("`{other}` cannot be used as a statement here"),
                    ),
                }
            }
            "if_statement" => {
                let condition = node
                    .child_by_field_name("condition")
                    .ok_or_else(|| ProjectError::Scan("`if` has no condition".to_string()))?;
                let condition = self.lower_condition(condition)?;
                let consequence = node
                    .child_by_field_name("consequence")
                    .ok_or_else(|| ProjectError::Scan("`if` has no body".to_string()))?;
                let then_branch = Box::new(self.branch(consequence)?);
                let else_branch = match node.child_by_field_name("alternative") {
                    None => None,
                    Some(alternative) => Some(Box::new(self.branch(alternative)?)),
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
            "while_statement" => {
                let condition = node
                    .child_by_field_name("condition")
                    .ok_or_else(|| ProjectError::Scan("`while` has no condition".to_string()))?;
                let condition = self.lower_condition(condition)?;
                let body = node
                    .child_by_field_name("body")
                    .ok_or_else(|| ProjectError::Scan("`while` has no body".to_string()))?;
                let body = Box::new(self.branch(body)?);
                single(self.stmt(node, StatementKind::While { condition, body }))
            }
            "for_statement" => self.lower_for(node),
            "return_statement" => {
                let value = node.named_child(0);
                match (value, self.result.kind.clone()) {
                    (None, TypeRefKind::Primitive(PrimitiveType::Unit)) => {
                        single(self.stmt(node, StatementKind::Return { value: None }))
                    }
                    (None, _) => refuse(file, node, "return statement is missing a value"),
                    (Some(value), TypeRefKind::Primitive(PrimitiveType::Unit)) => {
                        refuse(file, value, "a void method cannot return a value")
                    }
                    (Some(value), _) => {
                        let expected = self.result.clone();
                        let (expression, ty) = self.lower_expr(value, Some(&expected))?;
                        if !same_type(&ty, &expected) {
                            return refuse(
                                file,
                                value,
                                format!(
                                    "returns {} but the method returns {}",
                                    type_name(&ty),
                                    type_name(&expected)
                                ),
                            );
                        }
                        single(self.stmt(
                            node,
                            StatementKind::Return {
                                value: Some(expression),
                            },
                        ))
                    }
                }
            }
            "break_statement" => {
                if node.named_child_count() > 0 {
                    return refuse(file, node, "labeled `break` is unsupported");
                }
                single(self.stmt(node, StatementKind::Break))
            }
            "continue_statement" => {
                if node.named_child_count() > 0 {
                    return refuse(file, node, "labeled `continue` is unsupported");
                }
                single(self.stmt(node, StatementKind::Continue))
            }
            "block" => single(self.block(node)?),
            "switch_expression" => refuse(file, node, "`switch` is unsupported"),
            "try_statement" => refuse(file, node, "`try`/`catch` is unsupported"),
            "throw_statement" => refuse(file, node, "`throw` is unsupported"),
            "do_statement" => refuse(file, node, "`do`/`while` is unsupported"),
            "enhanced_for_statement" => refuse(
                file,
                node,
                "the enhanced `for` needs arrays or collections, which are unsupported",
            ),
            "labeled_statement" => refuse(file, node, "labeled statements are unsupported"),
            "assert_statement" => refuse(file, node, "`assert` is unsupported"),
            "synchronized_statement" => refuse(file, node, "`synchronized` is unsupported"),
            "yield_statement" => refuse(file, node, "`yield` is unsupported"),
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
            .ok_or_else(|| ProjectError::Scan("assignment has no target".to_string()))?;
        let right = node
            .child_by_field_name("right")
            .ok_or_else(|| ProjectError::Scan("assignment has no value".to_string()))?;
        let operator = node
            .child_by_field_name("operator")
            .map(|operator| text(file, operator))
            .unwrap_or("=");
        let (target, target_ty) = self.lower_expr(left, None)?;
        let (value, value_ty) = match operator {
            "=" => self.lower_expr(right, Some(&target_ty))?,
            "+=" | "-=" | "*=" => {
                let binary = match operator {
                    "+=" => BinaryOperator::Add,
                    "-=" => BinaryOperator::Subtract,
                    _ => BinaryOperator::Multiply,
                };
                let (right_expression, right_ty) = self.lower_expr(right, Some(&target_ty))?;
                if !same_type(&target_ty, &right_ty) {
                    return refuse(
                        file,
                        right,
                        format!(
                            "`{operator}` operand has type {}, expected {}",
                            type_name(&right_ty),
                            type_name(&target_ty)
                        ),
                    );
                }
                if !(is_numeric(&target_ty)
                    || (binary == BinaryOperator::Add
                        && matches!(
                            target_ty.kind,
                            TypeRefKind::Primitive(PrimitiveType::String)
                        )))
                {
                    return refuse(file, node, format!("`{operator}` needs a numeric target"));
                }
                let value = Expression {
                    id: self.fresh("compound"),
                    span: span_of(file, node),
                    kind: ExpressionKind::Binary {
                        operator: binary,
                        left: Box::new(self.lower_expr(left, None)?.0),
                        right: Box::new(right_expression),
                    },
                };
                (value, target_ty.clone())
            }
            "/=" | "%=" => {
                return refuse(
                    file,
                    node,
                    format!("`{operator}` is unsupported; write the operation explicitly"),
                )
            }
            other => return refuse(file, node, format!("assignment operator `{other}`")),
        };
        if !same_type(&target_ty, &value_ty) {
            return refuse(
                file,
                right,
                format!(
                    "assigned value has type {}, expected {}",
                    type_name(&value_ty),
                    type_name(&target_ty)
                ),
            );
        }
        Ok(vec![
            self.stmt(node, StatementKind::Assignment { target, value })
        ])
    }

    fn lower_update(
        &mut self,
        node: tree_sitter::Node<'_>,
    ) -> Result<Vec<Statement>, ProjectError> {
        let file = self.file;
        let target_node = node
            .named_child(0)
            .ok_or_else(|| ProjectError::Scan("update has no target".to_string()))?;
        let raw = text(file, node);
        let add = raw.ends_with("++");
        if !add && !raw.ends_with("--") {
            return refuse(file, node, "unsupported update expression");
        }
        let (target, ty) = self.lower_expr(target_node, None)?;
        if !is_numeric(&ty) {
            return refuse(file, node, "`++`/`--` need a number");
        }
        let one = if matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Float)) {
            LiteralValue::Float("1.0".into())
        } else {
            LiteralValue::Integer("1".into())
        };
        let value = Expression {
            id: self.fresh("update"),
            span: span_of(file, node),
            kind: ExpressionKind::Binary {
                operator: if add {
                    BinaryOperator::Add
                } else {
                    BinaryOperator::Subtract
                },
                left: Box::new(self.lower_expr(target_node, None)?.0),
                right: Box::new(Expression {
                    id: self.fresh("one"),
                    span: span_of(file, node),
                    kind: ExpressionKind::Literal { value: one },
                }),
            },
        };
        Ok(vec![
            self.stmt(node, StatementKind::Assignment { target, value })
        ])
    }

    fn lower_for(&mut self, node: tree_sitter::Node<'_>) -> Result<Vec<Statement>, ProjectError> {
        let file = self.file;
        let body = node
            .child_by_field_name("body")
            .ok_or_else(|| ProjectError::Scan("`for` has no body".to_string()))?;
        let Some(condition_node) = node.child_by_field_name("condition") else {
            return refuse(
                file,
                node,
                "a `for` loop without a condition is unsupported; use `while (true)` with a break",
            );
        };
        self.scopes.push(BTreeMap::new());
        let result = (|| {
            let mut cursor = node.walk();
            let initializers = node
                .children_by_field_name("init", &mut cursor)
                .collect::<Vec<_>>();
            let initializer = match initializers.as_slice() {
                [] => None,
                [single] if single.kind() == "local_variable_declaration" => {
                    let mut statements = self.lower_statement(*single)?;
                    if statements.len() != 1 {
                        return refuse(
                            file,
                            *single,
                            "declare one variable in a `for` initializer",
                        );
                    }
                    Some(statements.remove(0))
                }
                [single] => {
                    let mut statements = match single.kind() {
                        "assignment_expression" => self.lower_assignment(*single)?,
                        "update_expression" => self.lower_update(*single)?,
                        other => {
                            return refuse(
                                file,
                                *single,
                                format!("`{other}` is unsupported in a `for` initializer"),
                            )
                        }
                    };
                    if statements.len() != 1 {
                        return refuse(file, *single, "one `for` initializer only");
                    }
                    Some(statements.remove(0))
                }
                _ => return refuse(file, node, "multiple `for` initializers are unsupported"),
            };
            let condition = self.lower_condition(condition_node)?;
            let mut loop_body = self.block(body)?;
            let mut cursor = node.walk();
            let updates = node
                .children_by_field_name("update", &mut cursor)
                .collect::<Vec<_>>();
            match updates.as_slice() {
                [] => {}
                [update] => {
                    if universal_core::statement_contains_loop_continue(&loop_body) {
                        return refuse(
                            file,
                            node,
                            "`continue` in a `for` with an update would skip the update in the targets",
                        );
                    }
                    let mut statements = match update.kind() {
                        "update_expression" => self.lower_update(*update)?,
                        "assignment_expression" => self.lower_assignment(*update)?,
                        other => {
                            return refuse(
                                file,
                                *update,
                                format!("`{other}` is unsupported in a `for` update"),
                            )
                        }
                    };
                    if statements.len() != 1 {
                        return refuse(file, *update, "one `for` update only");
                    }
                    if let StatementKind::Block { statements: body } = &mut loop_body.kind {
                        body.push(statements.remove(0));
                    }
                }
                _ => return refuse(file, node, "multiple `for` updates are unsupported"),
            }
            let mut statements = initializer.into_iter().collect::<Vec<_>>();
            statements.push(self.stmt(
                node,
                StatementKind::While {
                    condition,
                    body: Box::new(loop_body),
                },
            ));
            Ok(statements)
        })();
        self.scopes.pop();
        result
    }
}

/// Lowers one class (and its static members) of a file.
fn lower_class(
    file: &JavaFile,
    node: tree_sitter::Node<'_>,
    project: &Project,
    reserved: &BTreeSet<String>,
) -> Result<Vec<Declaration>, ProjectError> {
    let module = module_id(&file.path);
    let name = text(file, node.child_by_field_name("name").expect("class name")).to_string();
    let info = project
        .classes
        .get(&name)
        .ok_or_else(|| ProjectError::Scan(format!("class `{name}` was not collected")))?
        .clone();
    let body = node
        .child_by_field_name("body")
        .ok_or_else(|| ProjectError::Scan("class has no body".to_string()))?;
    let mut members = Vec::new();
    let mut extra = Vec::new();
    let mut constructor = None;
    let mut methods = Vec::new();
    let mut cursor = body.walk();
    for member in body.named_children(&mut cursor) {
        match member.kind() {
            "field_declaration" => {
                let modifiers = modifiers_of(file, child_of_kind(member, "modifiers"))?;
                let visibility = visibility_of(modifiers);
                let ty_node = member
                    .child_by_field_name("type")
                    .ok_or_else(|| ProjectError::Scan("field has no type".to_string()))?;
                let ty = lower_type(file, ty_node, project)?;
                let mut declarators = member.walk();
                for declarator in member.children_by_field_name("declarator", &mut declarators) {
                    let declarator_name = declarator
                        .child_by_field_name("name")
                        .ok_or_else(|| ProjectError::Scan("field has no name".to_string()))?;
                    let field_name = text(file, declarator_name).to_string();
                    let span = span_of(file, declarator);
                    if modifiers.static_ {
                        let value = declarator.child_by_field_name("value").ok_or_else(|| {
                            ProjectError::Scan("constant has no initializer".to_string())
                        })?;
                        let (id, constant_ty) = info
                            .constants
                            .get(&field_name)
                            .ok_or_else(|| {
                                ProjectError::Scan(format!(
                                    "constant `{field_name}` was not collected"
                                ))
                            })?
                            .clone();
                        let mut lowering = Lowering {
                            file,
                            project,
                            class: Some(&info),
                            this_id: None,
                            function_id: id.clone(),
                            result: constant_ty.clone(),
                            scopes: vec![BTreeMap::new()],
                            next_local: 0,
                            ids: std::cell::Cell::new(0),
                            reserved,
                            used_names: BTreeSet::new(),
                        };
                        let (initializer, value_ty) =
                            lowering.lower_expr(value, Some(&constant_ty))?;
                        if !same_type(&value_ty, &constant_ty) {
                            return refuse(
                                file,
                                value,
                                format!(
                                    "constant has type {}, expected {}",
                                    type_name(&value_ty),
                                    type_name(&constant_ty)
                                ),
                            );
                        }
                        extra.push(Declaration {
                            id,
                            name: field_name,
                            span,
                            kind: DeclarationKind::Variable(VariableDeclaration {
                                ty: constant_ty,
                                mutable: false,
                                initializer: Some(initializer),
                            }),
                        });
                    } else {
                        members.push(ClassMember {
                            id: format!("{}::field::{field_name}", info.id),
                            name: field_name,
                            span,
                            visibility,
                            kind: ClassMemberKind::Field {
                                ty: ty.clone(),
                                optional: false,
                            },
                        });
                    }
                }
            }
            "constructor_declaration" => {
                constructor = Some(lower_constructor(file, member, project, &info, reserved)?);
            }
            "method_declaration" => {
                let modifiers = modifiers_of(file, child_of_kind(member, "modifiers"))?;
                if modifiers.static_ {
                    let method_name = text(
                        file,
                        member.child_by_field_name("name").expect("method name"),
                    );
                    let id = declaration_id(&module, "function", method_name);
                    let function = lower_method(file, member, project, &info, id, false, reserved)?;
                    extra.push(Declaration {
                        id: format!("{}::function::{method_name}", module),
                        name: method_name.to_string(),
                        span: span_of(file, member),
                        kind: DeclarationKind::Function(Box::new(function)),
                    });
                } else {
                    let method_name = text(
                        file,
                        member.child_by_field_name("name").expect("method name"),
                    );
                    let id = format!("{}::member::{method_name}", info.id);
                    let function = lower_method(file, member, project, &info, id, true, reserved)?;
                    methods.push(ClassMember {
                        id: format!("{}::member::{method_name}", info.id),
                        name: method_name.to_string(),
                        span: span_of(file, member),
                        visibility: visibility_of(modifiers),
                        kind: ClassMemberKind::Method(function),
                    });
                }
            }
            other if is_comment(member) => {
                let _ = other;
            }
            other => {
                return refuse(
                    file,
                    member,
                    format!("class member `{other}` is unsupported"),
                )
            }
        }
    }
    members.extend(constructor);
    members.extend(methods);
    let mut declarations = vec![Declaration {
        id: info.id.clone(),
        name,
        span: span_of(file, node),
        kind: DeclarationKind::Class(Box::new(ClassDeclaration {
            abstract_: false,
            type_parameters: Vec::new(),
            extends: Vec::new(),
            implements: Vec::new(),
            members,
        })),
    }];
    declarations.extend(extra);
    Ok(declarations)
}

fn lower_constructor(
    file: &JavaFile,
    node: tree_sitter::Node<'_>,
    project: &Project,
    info: &ClassInfo,
    reserved: &BTreeSet<String>,
) -> Result<ClassMember, ProjectError> {
    let function_id = format!("{}::member::constructor", info.id);
    let this_id = format!("{function_id}::this");
    let mut lowering = Lowering {
        file,
        project,
        class: Some(info),
        this_id: Some(this_id.clone()),
        function_id: function_id.clone(),
        result: primitive(file, node, PrimitiveType::Unit),
        scopes: vec![BTreeMap::new()],
        next_local: 0,
        ids: std::cell::Cell::new(0),
        reserved,
        used_names: BTreeSet::new(),
    };
    let this_ty = TypeRef {
        span: span_of(file, node),
        kind: TypeRefKind::Named(info.id.clone()),
    };
    let mut parameters = vec![Parameter {
        id: this_id.clone(),
        name: "this".to_string(),
        span: span_of(file, node),
        ty: this_ty.clone(),
    }];
    lowering.used_names.insert("this".to_string());
    lowering.scopes[0].insert(
        "this".to_string(),
        Binding {
            id: this_id.clone(),
            ty: this_ty,
            kind: BindingKind::Local,
        },
    );
    let parameters_node = node
        .child_by_field_name("parameters")
        .ok_or_else(|| ProjectError::Scan("constructor has no parameters".to_string()))?;
    let mut parameter_types: BTreeMap<String, TypeRef> = BTreeMap::new();
    for (name_node, ty) in parameter_entries(file, parameters_node, project)? {
        let name = text(file, name_node).to_string();
        let parameter_id = format!("{function_id}::param::{name}");
        lowering.used_names.insert(name.clone());
        parameter_types.insert(name.clone(), ty.clone());
        lowering.scopes[0].insert(
            name.clone(),
            Binding {
                id: parameter_id.clone(),
                ty: ty.clone(),
                kind: BindingKind::Local,
            },
        );
        parameters.push(Parameter {
            id: parameter_id,
            name,
            span: span_of(file, name_node),
            ty,
        });
    }
    // Every field must be a same-named, same-typed constructor parameter: that
    // is what all three backends initialize fields from, and Java's implicit
    // zero-initialization has no faithful target equivalent.
    for (field, field_ty) in &info.fields {
        match parameter_types.get(field) {
            Some(param_ty) if same_type(param_ty, field_ty) => {}
            Some(_) => {
                return refuse(
                    file,
                    node,
                    format!(
                        "constructor parameter `{field}` must have the field's type ({})",
                        type_name(field_ty)
                    ),
                )
            }
            None => {
                return refuse(
                    file,
                    node,
                    format!(
                        "constructor parameters must include every field; `{field}` is missing"
                    ),
                )
            }
        }
    }
    let body = node
        .child_by_field_name("body")
        .ok_or_else(|| ProjectError::Scan("constructor has no body".to_string()))?;
    let mut body = lowering.block(body)?;
    // Pure `this.f = f;` initialization is what the backends generate from
    // constructor parameters, so fold it into an empty body. Any other
    // constructor logic stays and is refused by targets that cannot express it.
    if let StatementKind::Block { statements } = &body.kind {
        if !statements.is_empty()
            && statements.iter().all(|statement| {
                let StatementKind::Assignment { target, value } = &statement.kind else {
                    return false;
                };
                let ExpressionKind::Member {
                    target: inner,
                    member,
                } = &target.kind
                else {
                    return false;
                };
                let ExpressionKind::Identifier { declaration_id } = &inner.kind else {
                    return false;
                };
                if declaration_id != &this_id {
                    return false;
                }
                let ExpressionKind::Identifier { declaration_id } = &value.kind else {
                    return false;
                };
                declaration_id == &format!("{function_id}::param::{member}")
                    && info.field_type(member).is_some()
            })
        {
            body = Statement {
                id: body.id.clone(),
                span: body.span.clone(),
                kind: StatementKind::Block {
                    statements: Vec::new(),
                },
            };
        }
    }
    Ok(ClassMember {
        id: function_id,
        name: "constructor".to_string(),
        span: span_of(file, node),
        visibility: Visibility::Public,
        kind: ClassMemberKind::Constructor(FunctionDeclaration {
            async_: false,
            type_parameters: Vec::new(),
            parameters,
            return_type: primitive(file, node, PrimitiveType::Unit),
            body: Some(body),
        }),
    })
}

fn lower_method(
    file: &JavaFile,
    node: tree_sitter::Node<'_>,
    project: &Project,
    info: &ClassInfo,
    function_id: String,
    instance: bool,
    reserved: &BTreeSet<String>,
) -> Result<FunctionDeclaration, ProjectError> {
    let result = match node.child_by_field_name("type") {
        Some(ty) => lower_type(file, ty, project)?,
        None => primitive(file, node, PrimitiveType::Unit),
    };
    let this_id = instance.then(|| format!("{function_id}::this"));
    let mut lowering = Lowering {
        file,
        project,
        class: Some(info),
        this_id: this_id.clone(),
        function_id: function_id.clone(),
        result: result.clone(),
        scopes: vec![BTreeMap::new()],
        next_local: 0,
        ids: std::cell::Cell::new(0),
        reserved,
        used_names: BTreeSet::new(),
    };
    let mut parameters = Vec::new();
    if let Some(this_id) = &this_id {
        lowering.used_names.insert("this".to_string());
        let this_ty = TypeRef {
            span: span_of(file, node),
            kind: TypeRefKind::Named(info.id.clone()),
        };
        lowering.scopes[0].insert(
            "this".to_string(),
            Binding {
                id: this_id.clone(),
                ty: this_ty.clone(),
                kind: BindingKind::Local,
            },
        );
        parameters.push(Parameter {
            id: this_id.clone(),
            name: "this".to_string(),
            span: span_of(file, node),
            ty: this_ty,
        });
    }
    let parameters_node = node
        .child_by_field_name("parameters")
        .ok_or_else(|| ProjectError::Scan("method has no parameters".to_string()))?;
    for (name_node, ty) in parameter_entries(file, parameters_node, project)? {
        let name = text(file, name_node).to_string();
        let parameter_id = format!("{function_id}::param::{name}");
        lowering.used_names.insert(name.clone());
        lowering.scopes[0].insert(
            name.clone(),
            Binding {
                id: parameter_id.clone(),
                ty: ty.clone(),
                kind: BindingKind::Local,
            },
        );
        parameters.push(Parameter {
            id: parameter_id,
            name,
            span: span_of(file, name_node),
            ty,
        });
    }
    let body = node
        .child_by_field_name("body")
        .ok_or_else(|| ProjectError::Scan("method has no body".to_string()))?;
    let body = lowering.block(body)?;
    Ok(FunctionDeclaration {
        async_: false,
        type_parameters: Vec::new(),
        parameters,
        return_type: result,
        body: Some(body),
    })
}

fn lower_enum(
    file: &JavaFile,
    node: tree_sitter::Node<'_>,
    project: &Project,
) -> Result<Declaration, ProjectError> {
    let name = text(file, node.child_by_field_name("name").expect("enum name")).to_string();
    let info = project
        .enums
        .get(&name)
        .ok_or_else(|| ProjectError::Scan(format!("enum `{name}` was not collected")))?;
    let body = node
        .child_by_field_name("body")
        .ok_or_else(|| ProjectError::Scan("enum has no body".to_string()))?;
    let mut variants = Vec::new();
    let mut cursor = body.walk();
    let mut index = 0usize;
    for member in body.named_children(&mut cursor) {
        if member.kind() != "enum_constant" {
            continue;
        }
        let variant_name = text(file, member.child_by_field_name("name").expect("constant"));
        variants.push(EnumVariant {
            id: format!("{}::variant::{index}::{variant_name}", info.id),
            name: variant_name.to_string(),
            span: span_of(file, member),
            fields: Vec::new(),
        });
        index += 1;
    }
    Ok(Declaration {
        id: info.id.clone(),
        name,
        span: span_of(file, node),
        kind: DeclarationKind::Type(TypeDeclaration {
            definition: TypeDefinition::Enum { variants },
        }),
    })
}

fn lower_file(
    file: &JavaFile,
    project: &Project,
    reserved: &BTreeSet<String>,
) -> Result<Option<SemanticModule>, ProjectError> {
    let module = module_id(&file.path);
    let root = file.tree.root_node();
    let mut declarations = Vec::new();
    let mut cursor = root.walk();
    for item in root.named_children(&mut cursor) {
        match item.kind() {
            "class_declaration" => declarations.extend(lower_class(file, item, project, reserved)?),
            "enum_declaration" => declarations.push(lower_enum(file, item, project)?),
            other if is_comment(item) => {
                let _ = other;
            }
            _ => {}
        }
    }
    if declarations.is_empty() {
        return Ok(None);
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
    Ok(Some(SemanticModule {
        id: module,
        name: file.path.clone(),
        span,
        declarations,
    }))
}

fn parse_sources(sources: &[(String, Vec<u8>)]) -> Result<Vec<JavaFile>, ProjectError> {
    if sources.len() > MAX_FILES {
        return Err(ProjectError::Scan(format!(
            "Java input exceeds the {MAX_FILES} file limit"
        )));
    }
    let mut files = Vec::new();
    for (path, source) in sources {
        if !path.ends_with(".java") {
            continue;
        }
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_java::LANGUAGE.into())
            .map_err(|error| ProjectError::Scan(error.to_string()))?;
        // Re-parse incrementally from this file's previous tree when cached.
        let tree = crate::parse_with_cached_tree(&mut parser, "java", path, source)
            .ok_or_else(|| ProjectError::Scan("Tree-sitter produced no syntax tree".to_string()))?;
        if crate::syntax_depth_exceeded(tree.root_node()) {
            return Err(ProjectError::Unsupported(format!(
                "Java nesting deeper than {} levels is unsupported: {path}",
                crate::MAX_SYNTAX_DEPTH
            )));
        }
        if tree.root_node().has_error() {
            return Err(ProjectError::Scan(format!(
                "Java syntax errors block semantic extraction: {path}"
            )));
        }
        files.push(JavaFile {
            path: path.clone(),
            source: source.clone(),
            tree,
        });
    }
    Ok(files)
}

pub fn extract_java_semantic_ir(sources: &[(String, Vec<u8>)]) -> Result<SemanticIr, ProjectError> {
    let files = parse_sources(sources)?;
    if files.is_empty() {
        return Err(ProjectError::Scan(
            "no Java source files were provided".to_string(),
        ));
    }
    let project = collect_project(&files)?;
    let reserved = reserved_names(&project);
    let mut modules = Vec::new();
    for file in &files {
        if let Some(module) = lower_file(file, &project, &reserved)? {
            modules.push(module);
        }
    }
    let ir = SemanticIr {
        metadata: SemanticIrMetadata {
            schema_version: SEMANTIC_IR_SCHEMA_VERSION,
            ir_version: SEMANTIC_IR_VERSION.to_string(),
            source_language: "java".to_string(),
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
            "Java frontend produced invalid semantic IR: {messages}"
        )));
    }
    Ok(ir)
}

pub fn read_java_sources(path: &std::path::Path) -> Result<Vec<(String, Vec<u8>)>, ProjectError> {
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
                "Java scan exceeds the {MAX_FILES} directory-entry limit"
            )));
        }
        let entry = entry.map_err(|error| ProjectError::Scan(error.to_string()))?;
        if entry.file_type().is_symlink() || !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if !name.ends_with(".java") {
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
#[cfg(test)]
mod tests {
    use super::*;

    const SEED: &str = r#"
enum Color { RED, GREEN }

class Counter {
    private int total;
    private int step;

    Counter(int total, int step) {
        this.total = total;
        this.step = step;
    }

    int bump() {
        this.total = this.total + this.step;
        return this.total;
    }
}

class Calc {
    static final double Scale = 2.5;

    static int fib(int n) {
        int a = 0;
        int b = 1;
        for (int i = 0; i < n; i++) {
            int next = a + b;
            a = b;
            b = next;
        }
        return a;
    }

    static double area(double w, double h) {
        return w * h * Scale;
    }

    static int classify(int n) {
        if (n == 1) {
            return 10;
        } else if (n == 2) {
            return 20;
        } else {
            return -1;
        }
    }

    static Color pick(int n) {
        if (n > 0) {
            return Color.RED;
        }
        return Color.GREEN;
    }

    static int sumTo(int n) {
        int total = 0;
        while (n > 0) {
            total += n;
            n--;
        }
        return total;
    }
}
"#;

    #[test]
    fn seed_lowers_to_valid_ir() {
        let ir = extract_java_semantic_ir(&[("Calc.java".to_string(), SEED.as_bytes().to_vec())])
            .expect("seed must be supported");
        let validation = ir.validate();
        assert!(validation.is_valid(), "{:?}", validation.diagnostics);
        let json = serde_json::to_value(&ir).unwrap();
        let declarations = json["modules"][0]["declarations"].as_array().unwrap();
        let names = declarations
            .iter()
            .map(|declaration| declaration["name"].as_str().unwrap())
            .collect::<Vec<_>>();
        // Classes, the enum, the static constant and the static methods.
        for expected in ["Calc", "Color", "Counter", "Scale", "fib", "sumTo"] {
            assert!(names.contains(&expected), "missing declaration {expected}");
        }
        // Static methods are module functions; instance methods stay class members.
        assert!(declarations
            .iter()
            .any(|declaration| declaration["name"] == "fib"
                && declaration["kind"]["kind"] == "function"));
        let counter = declarations
            .iter()
            .find(|declaration| declaration["name"] == "Counter")
            .unwrap();
        assert!(counter["kind"]["members"]
            .as_array()
            .unwrap()
            .iter()
            .any(|member| member["name"] == "bump"));
        // The pure `this.f = f;` constructor initialization is folded away.
        let constructor = counter["kind"]["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|member| member["name"] == "constructor")
            .unwrap();
        assert_eq!(
            constructor["kind"]["body"]["kind"]["statements"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
    }
}
