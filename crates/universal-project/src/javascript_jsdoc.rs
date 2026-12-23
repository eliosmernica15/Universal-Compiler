//! JavaScript support through JSDoc types.
//!
//! Plain JavaScript carries no types, and the semantic frontend refuses to guess them.
//! A `.js`/`.mjs` file is therefore accepted only when its types are written as JSDoc
//! (`@param {T} name`, `@returns {T}`, `@type {T}`). The JSDoc is rewritten into the
//! equivalent TypeScript annotations and the result goes through the normal TypeScript
//! lowering, so every refusal rule (and every backend check) stays shared.
//!
//! Byte spans in the resulting IR refer to this normalized TypeScript text, not to the
//! original JavaScript.

use crate::ProjectError;

struct Edit {
    start: usize,
    end: usize,
    text: String,
}

#[derive(Default)]
struct Doc {
    params: Vec<(String, String)>,
    returns: Option<String>,
    ty: Option<String>,
}

fn node_text<'a>(source: &'a str, node: tree_sitter::Node<'_>) -> &'a str {
    &source[node.start_byte()..node.end_byte()]
}

/// Reads `{...}` with balanced braces; returns the content and the remainder.
fn braced(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_start();
    let rest = text.strip_prefix('{')?;
    let mut depth = 1usize;
    for (index, character) in rest.char_indices() {
        match character {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some((&rest[..index], &rest[index + 1..]));
                }
            }
            _ => {}
        }
    }
    None
}

fn clean_type(raw: &str) -> String {
    let cleaned = raw.trim().trim_start_matches('!').trim();
    // Closure-style `?T` means `T | null`.
    match cleaned.strip_prefix('?') {
        Some(inner) => format!("{} | null", inner.trim()),
        None => cleaned.to_string(),
    }
}

fn parse_doc(comment: &str) -> Option<Doc> {
    if !comment.starts_with("/**") {
        return None;
    }
    let body = comment
        .trim_start_matches("/**")
        .trim_end_matches("*/")
        .lines()
        .map(|line| line.trim().trim_start_matches('*').trim())
        .collect::<Vec<_>>()
        .join("\n");
    let mut doc = Doc::default();
    for tag in body.split('@').skip(1) {
        let mut parts = tag.splitn(2, |c: char| c.is_whitespace());
        let name = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("");
        match name {
            "param" => {
                let (ty, rest) = braced(rest)?;
                let name = rest
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim_matches(|c| c == '[' || c == ']');
                if !name.is_empty() {
                    doc.params.push((name.to_string(), clean_type(ty)));
                }
            }
            "returns" | "return" => {
                let (ty, _) = braced(rest)?;
                doc.returns = Some(clean_type(ty));
            }
            "type" => {
                let (ty, _) = braced(rest)?;
                doc.ty = Some(clean_type(ty));
            }
            _ => {}
        }
    }
    Some(doc)
}

/// The JSDoc block directly before `node` (skipping an enclosing `export`).
fn doc_for(source: &str, node: tree_sitter::Node<'_>) -> Option<Doc> {
    let mut anchor = node;
    if let Some(parent) = node.parent() {
        if parent.kind() == "export_statement" {
            anchor = parent;
        }
    }
    let previous = anchor.prev_sibling()?;
    if previous.kind() != "comment" {
        return None;
    }
    parse_doc(node_text(source, previous))
}

fn has_child(node: tree_sitter::Node<'_>, kind: &str) -> bool {
    let mut cursor = node.walk();
    let found = node.children(&mut cursor).any(|child| child.kind() == kind);
    found
}

fn annotate_function(
    source: &str,
    node: tree_sitter::Node<'_>,
    doc: &Doc,
    edits: &mut Vec<Edit>,
    constructor_fields: bool,
) {
    let Some(parameters) = node.child_by_field_name("parameters") else {
        return;
    };
    let mut cursor = parameters.walk();
    for parameter in parameters.named_children(&mut cursor) {
        if has_child(parameter, "type_annotation") {
            continue;
        }
        let Some(pattern) = parameter.child_by_field_name("pattern") else {
            continue;
        };
        if pattern.kind() != "identifier" {
            continue;
        }
        let name = node_text(source, pattern);
        if let Some((_, ty)) = doc.params.iter().find(|(param, _)| param == name) {
            if constructor_fields {
                edits.push(Edit {
                    start: parameter.start_byte(),
                    end: parameter.start_byte(),
                    text: "public ".to_string(),
                });
            }
            edits.push(Edit {
                start: pattern.end_byte(),
                end: pattern.end_byte(),
                text: format!(": {ty}"),
            });
        }
    }
    if let Some(returns) = &doc.returns {
        if node.child_by_field_name("return_type").is_none() {
            edits.push(Edit {
                start: parameters.end_byte(),
                end: parameters.end_byte(),
                text: format!(": {returns}"),
            });
        }
    }
}

/// A constructor whose body is only `this.p = p;` for its own parameters becomes
/// TypeScript parameter properties; returns the body statement ranges to delete.
fn constructor_body_deletions(
    source: &str,
    node: tree_sitter::Node<'_>,
) -> Option<Vec<(usize, usize)>> {
    let parameters = node.child_by_field_name("parameters")?;
    let body = node.child_by_field_name("body")?;
    let mut names = Vec::new();
    let mut cursor = parameters.walk();
    for parameter in parameters.named_children(&mut cursor) {
        let pattern = parameter.child_by_field_name("pattern")?;
        names.push(node_text(source, pattern).to_string());
    }
    let mut ranges = Vec::new();
    let mut body_cursor = body.walk();
    for statement in body.named_children(&mut body_cursor) {
        if statement.kind() == "comment" {
            continue;
        }
        if statement.kind() != "expression_statement" {
            return None;
        }
        let assignment = statement.named_child(0)?;
        if assignment.kind() != "assignment_expression" {
            return None;
        }
        let left = assignment.child_by_field_name("left")?;
        let right = assignment.child_by_field_name("right")?;
        if left.kind() != "member_expression"
            || node_text(source, left.child_by_field_name("object")?) != "this"
        {
            return None;
        }
        let field = node_text(source, left.child_by_field_name("property")?);
        if right.kind() != "identifier" || node_text(source, right) != field {
            return None;
        }
        if !names.iter().any(|name| name == field) {
            return None;
        }
        ranges.push((statement.start_byte(), statement.end_byte()));
    }
    Some(ranges)
}

/// Drops a bare, untyped field (`side;`) that the constructor re-declares as a parameter
/// property; anything else is left for the TypeScript lowering to accept or refuse.
fn drop_redeclared_field(source: &str, node: tree_sitter::Node<'_>, edits: &mut Vec<Edit>) {
    if node.child_by_field_name("value").is_some() || node.child_by_field_name("type").is_some() {
        return;
    }
    let (Some(name), Some(class_body)) = (
        node.child_by_field_name("name")
            .or_else(|| node.child_by_field_name("property")),
        node.parent(),
    ) else {
        return;
    };
    let field = node_text(source, name);
    let mut cursor = class_body.walk();
    let declared_by_constructor = class_body
        .named_children(&mut cursor)
        .filter(|member| member.kind() == "method_definition")
        .filter(|member| {
            member
                .child_by_field_name("name")
                .is_some_and(|name| node_text(source, name) == "constructor")
        })
        .filter(|member| constructor_body_deletions(source, *member).is_some())
        .any(|member| {
            member
                .child_by_field_name("parameters")
                .is_some_and(|parameters| {
                    let mut cursor = parameters.walk();
                    let found = parameters.named_children(&mut cursor).any(|parameter| {
                        parameter
                            .child_by_field_name("pattern")
                            .is_some_and(|pattern| node_text(source, pattern) == field)
                    });
                    found
                })
        });
    if declared_by_constructor {
        edits.push(Edit {
            start: node.start_byte(),
            end: node.end_byte(),
            text: String::new(),
        });
    }
}

fn collect(source: &str, node: tree_sitter::Node<'_>, edits: &mut Vec<Edit>) {
    match node.kind() {
        "function_declaration" => {
            if let Some(doc) = doc_for(source, node) {
                annotate_function(source, node, &doc, edits, false);
            }
        }
        "method_definition" => {
            let is_constructor = node
                .child_by_field_name("name")
                .is_some_and(|name| node_text(source, name) == "constructor");
            if let Some(doc) = doc_for(source, node) {
                if is_constructor {
                    if let Some(deletions) = constructor_body_deletions(source, node) {
                        annotate_function(source, node, &doc, edits, true);
                        for (start, end) in deletions {
                            edits.push(Edit {
                                start,
                                end,
                                text: String::new(),
                            });
                        }
                    }
                } else {
                    annotate_function(source, node, &doc, edits, false);
                }
            }
        }
        // `/** @type {T} */ let x = ...;`
        "lexical_declaration" | "variable_declaration" => {
            if let Some(doc) = doc_for(source, node) {
                if let Some(ty) = doc.ty {
                    let mut cursor = node.walk();
                    for declarator in node.named_children(&mut cursor) {
                        if declarator.kind() != "variable_declarator"
                            || declarator.child_by_field_name("type").is_some()
                        {
                            continue;
                        }
                        if let Some(name) = declarator.child_by_field_name("name") {
                            edits.push(Edit {
                                start: name.end_byte(),
                                end: name.end_byte(),
                                text: format!(": {ty}"),
                            });
                        }
                    }
                }
            }
        }
        // Field declarations are replaced by the constructor's parameter properties.
        "field_definition" | "public_field_definition" => {
            let before = edits.len();
            drop_redeclared_field(source, node, edits);
            // `/** @type {T} */ field;` gains an explicit annotation when the field
            // survives (a field the constructor re-declares is dropped instead).
            if edits.len() == before {
                if let Some(doc) = doc_for(source, node) {
                    if let Some(ty) = doc.ty {
                        if node.child_by_field_name("type").is_none() {
                            if let Some(name) = node
                                .child_by_field_name("name")
                                .or_else(|| node.child_by_field_name("property"))
                            {
                                edits.push(Edit {
                                    start: name.end_byte(),
                                    end: name.end_byte(),
                                    text: format!(": {ty}"),
                                });
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect(source, child, edits);
    }
}

/// `const f = (a, b) => expr;` / `=> { ... }` becomes `function f(a, b) { ... }` so the
/// JSDoc written above it applies. Only plain, non-async arrow functions bound by a
/// single-declarator `const` are rewritten; anything else is left untouched (and is
/// then refused by the TypeScript lowering if it is a declaration it cannot model).
fn arrow_edits(source: &str, node: tree_sitter::Node<'_>, edits: &mut Vec<Edit>) {
    if node.kind() == "lexical_declaration" && node_text(source, node).starts_with("const") {
        let mut cursor = node.walk();
        let declarators = node
            .named_children(&mut cursor)
            .filter(|child| child.kind() == "variable_declarator")
            .collect::<Vec<_>>();
        if let [declarator] = declarators.as_slice() {
            if let (Some(name), Some(value)) = (
                declarator.child_by_field_name("name"),
                declarator.child_by_field_name("value"),
            ) {
                if name.kind() == "identifier"
                    && value.kind() == "arrow_function"
                    && declarator.child_by_field_name("type").is_none()
                    && !has_child(value, "async")
                {
                    let parameters = match (
                        value.child_by_field_name("parameters"),
                        value.child_by_field_name("parameter"),
                    ) {
                        (Some(parameters), _) => Some(node_text(source, parameters).to_string()),
                        (None, Some(parameter)) => {
                            Some(format!("({})", node_text(source, parameter)))
                        }
                        _ => None,
                    };
                    let body = value.child_by_field_name("body");
                    if let (Some(parameters), Some(body)) = (parameters, body) {
                        let body_text = if body.kind() == "statement_block" {
                            node_text(source, body).to_string()
                        } else {
                            format!("{{ return {}; }}", node_text(source, body))
                        };
                        edits.push(Edit {
                            start: node.start_byte(),
                            end: node.end_byte(),
                            text: format!(
                                "function {}{} {}",
                                node_text(source, name),
                                parameters,
                                body_text
                            ),
                        });
                        return;
                    }
                }
            }
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        arrow_edits(source, child, edits);
    }
}

fn apply(text: &str, edits: Vec<Edit>) -> String {
    // Apply back to front; identical-position insertions keep their push order.
    let mut indexed = edits.into_iter().enumerate().collect::<Vec<_>>();
    indexed.sort_by(|(ai, a), (bi, b)| {
        b.start
            .cmp(&a.start)
            .then(b.end.cmp(&a.end))
            .then(bi.cmp(ai))
    });
    let mut output = text.to_string();
    for (_, edit) in indexed {
        output.replace_range(edit.start..edit.end, &edit.text);
    }
    output
}

fn parse_typescript(path: &str, text: &str) -> Result<tree_sitter::Tree, ProjectError> {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
        .map_err(|error| ProjectError::Scan(error.to_string()))?;
    let tree = parser
        .parse(text, None)
        .ok_or_else(|| ProjectError::Scan("Tree-sitter produced no syntax tree".to_string()))?;
    if tree.root_node().has_error() {
        return Err(ProjectError::Scan(format!(
            "JavaScript syntax errors block semantic extraction: {path}"
        )));
    }
    Ok(tree)
}

/// CommonJS has its own module semantics that the IR does not model, so it is
/// refused explicitly instead of dropping its side effects.
fn check_module_style(
    path: &str,
    source: &str,
    node: tree_sitter::Node<'_>,
) -> Result<(), ProjectError> {
    let unsupported = |node: tree_sitter::Node<'_>, what: &str| {
        let position = node.start_position();
        ProjectError::Unsupported(format!(
            "unsupported JavaScript construct in {path}:{}:{}: {what}",
            position.row + 1,
            position.column + 1
        ))
    };
    match node.kind() {
        "call_expression" => {
            if let Some(function) = node.child_by_field_name("function") {
                if node_text(source, function).trim() == "require" {
                    return Err(unsupported(
                        node,
                        "CommonJS `require` is unsupported; use ESM imports",
                    ));
                }
            }
        }
        "assignment_expression" => {
            if let Some(left) = node.child_by_field_name("left") {
                let target = node_text(source, left).trim();
                if target == "module.exports" || target.starts_with("exports.") {
                    return Err(unsupported(
                        node,
                        "CommonJS `module.exports`/`exports` is unsupported; use ESM exports",
                    ));
                }
            }
        }
        _ => {}
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        check_module_style(path, source, child)?;
    }
    Ok(())
}

/// Rewrites JSDoc-typed JavaScript into TypeScript text.
pub(crate) fn jsdoc_to_typescript(path: &str, source: &[u8]) -> Result<Vec<u8>, ProjectError> {
    let text = std::str::from_utf8(source)
        .map_err(|_| ProjectError::Scan(format!("JavaScript source is not UTF-8: {path}")))?;
    // Pass 1: arrow-function declarations become function declarations.
    let tree = parse_typescript(path, text)?;
    check_module_style(path, text, tree.root_node())?;
    let mut arrows = Vec::new();
    arrow_edits(text, tree.root_node(), &mut arrows);
    let text = apply(text, arrows);
    // Pass 2: JSDoc becomes type annotations.
    let tree = parse_typescript(path, &text)?;
    let mut edits = Vec::new();
    collect(&text, tree.root_node(), &mut edits);
    Ok(apply(&text, edits).into_bytes())
}
