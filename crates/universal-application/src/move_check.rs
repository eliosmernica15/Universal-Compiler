//! A small use-after-move analysis for the Rust backend.
//!
//! TypeScript and Python let a value be passed to a function and used again. In Rust a
//! non-`Copy` argument is moved, so the generated code would not compile. Strings are
//! cloned by the backend; everything else (class instances, lists, type parameters) must
//! not be reused after being passed by value, or conversion is refused instead of
//! publishing Rust that `rustc` rejects.
//!
//! The analysis is intentionally conservative: it follows source order, treats loop
//! bodies as running twice, merges `if` branches by union and forgets branches that
//! always return or throw.

use std::collections::{BTreeMap, BTreeSet};

use universal_core::{Expression, ExpressionKind, Statement, StatementKind};

pub(crate) fn check_moves(
    body: &Statement,
    names: &BTreeMap<String, String>,
) -> Result<(), String> {
    let mut checker = Checker {
        names,
        moved: BTreeSet::new(),
    };
    checker.statement(body)
}

struct Checker<'a> {
    names: &'a BTreeMap<String, String>,
    moved: BTreeSet<String>,
}

impl Checker<'_> {
    fn moves_on_pass(&self, id: &str) -> bool {
        self.names.contains_key(&format!("@nc:{id}"))
            && !self.names.contains_key(&format!("@str:{id}"))
    }

    fn statement(&mut self, statement: &Statement) -> Result<(), String> {
        match &statement.kind {
            StatementKind::Block { statements } => {
                for statement in statements {
                    self.statement(statement)?;
                }
            }
            StatementKind::Let {
                binding,
                initializer,
            } => {
                if let Some(initializer) = initializer {
                    self.expression(initializer)?;
                }
                self.moved.remove(&binding.id);
            }
            StatementKind::Expression { expression } => self.expression(expression)?,
            StatementKind::Return { value } => {
                if let Some(value) = value {
                    self.expression(value)?;
                }
            }
            StatementKind::Throw { value } => self.expression(value)?,
            StatementKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.expression(condition)?;
                let start = self.moved.clone();
                self.statement(then_branch)?;
                let then_state = std::mem::replace(&mut self.moved, start.clone());
                let after_then = if diverges(then_branch) {
                    start.clone()
                } else {
                    then_state
                };
                if let Some(else_branch) = else_branch {
                    self.statement(else_branch)?;
                }
                let else_state = std::mem::take(&mut self.moved);
                let after_else = if else_branch.as_ref().is_some_and(|branch| diverges(branch)) {
                    start
                } else {
                    else_state
                };
                self.moved = after_then.union(&after_else).cloned().collect();
            }
            StatementKind::While { condition, body } => {
                for _ in 0..2 {
                    self.expression(condition)?;
                    self.statement(body)?;
                }
            }
            StatementKind::For {
                initializer,
                condition,
                update,
                body,
            } => {
                if let Some(initializer) = initializer {
                    self.statement(initializer)?;
                }
                for _ in 0..2 {
                    if let Some(condition) = condition {
                        self.expression(condition)?;
                    }
                    self.statement(body)?;
                    if let Some(update) = update {
                        self.expression(update)?;
                    }
                }
            }
            StatementKind::ForEach {
                binding,
                iterable,
                body,
            } => {
                self.expression(iterable)?;
                // `for x in xs` consumes a non-`Copy` Vec in the Rust backend unless
                // the loop was rendered as `.iter().copied()`/`.iter().cloned()`, so
                // any later use must be refused instead of emitting non-compiling Rust.
                let consumed = match &iterable.kind {
                    ExpressionKind::Identifier { declaration_id }
                        if self.moves_on_pass(declaration_id)
                            && !self
                                .names
                                .contains_key(&format!("@iter_copy:{declaration_id}"))
                            && !self
                                .names
                                .contains_key(&format!("@iter_clone:{declaration_id}")) =>
                    {
                        Some(declaration_id.clone())
                    }
                    _ => None,
                };
                for iteration in 0..2 {
                    // The first iteration moves the collection before the second.
                    if iteration == 1 {
                        if let Some(id) = &consumed {
                            self.moved.insert(id.clone());
                        }
                    }
                    self.moved.remove(&binding.id);
                    self.statement(body)?;
                }
                if let Some(id) = consumed {
                    self.moved.insert(id);
                }
            }
            StatementKind::Assignment { target, value } => {
                self.expression(value)?;
                match &target.kind {
                    ExpressionKind::Identifier { declaration_id } => {
                        self.moved.remove(declaration_id);
                    }
                    _ => self.expression(target)?,
                }
            }
            StatementKind::Switch {
                discriminant,
                cases,
            } => {
                self.expression(discriminant)?;
                let start = self.moved.clone();
                let mut merged = start.clone();
                for case in cases {
                    self.moved = start.clone();
                    if let Some(test) = &case.test {
                        self.expression(test)?;
                    }
                    for statement in &case.statements {
                        self.statement(statement)?;
                    }
                    merged.extend(std::mem::take(&mut self.moved));
                }
                self.moved = merged;
            }
            StatementKind::Try {
                body,
                catch,
                finally,
            } => {
                self.statement(body)?;
                if let Some(catch) = catch {
                    self.statement(&catch.body)?;
                }
                if let Some(finally) = finally {
                    self.statement(finally)?;
                }
            }
            StatementKind::Break | StatementKind::Continue => {}
        }
        Ok(())
    }

    fn use_identifier(&mut self, id: &str) -> Result<(), String> {
        if self.moved.contains(id) {
            let name = self.names.get(id).map_or(id, String::as_str);
            return Err(format!(
                "`{name}` is passed by value (moved) and then used again; the Rust backend has no borrow analysis to preserve this"
            ));
        }
        Ok(())
    }

    fn arguments(&mut self, arguments: &[Expression]) -> Result<(), String> {
        for argument in arguments {
            self.expression(argument)?;
            if let ExpressionKind::Identifier { declaration_id } = &argument.kind {
                if self.moves_on_pass(declaration_id) {
                    self.moved.insert(declaration_id.clone());
                }
            }
        }
        Ok(())
    }

    fn expression(&mut self, expression: &Expression) -> Result<(), String> {
        match &expression.kind {
            ExpressionKind::Literal { .. } => {}
            ExpressionKind::Identifier { declaration_id } => self.use_identifier(declaration_id)?,
            ExpressionKind::Call { callee, arguments } => {
                self.expression(callee)?;
                self.arguments(arguments)?;
            }
            ExpressionKind::New { callee, arguments } => {
                self.expression(callee)?;
                self.arguments(arguments)?;
            }
            ExpressionKind::Binary { left, right, .. } => {
                self.expression(left)?;
                self.expression(right)?;
            }
            ExpressionKind::Member { target, .. } => self.expression(target)?,
            ExpressionKind::Unary { operand, .. } => self.expression(operand)?,
            ExpressionKind::Index { target, index } => {
                self.expression(target)?;
                self.expression(index)?;
            }
            ExpressionKind::Await { value } | ExpressionKind::Length { value, .. } => {
                self.expression(value)?
            }
            ExpressionKind::Array { elements } => self.arguments(elements)?,
            ExpressionKind::Object { entries } => {
                for entry in entries {
                    self.expression(&entry.value)?;
                }
            }
            ExpressionKind::Map { entries } => {
                for entry in entries {
                    self.expression(&entry.key)?;
                    self.expression(&entry.value)?;
                }
            }
            ExpressionKind::Set { elements } => {
                for element in elements {
                    self.expression(element)?;
                }
            }
            ExpressionKind::Contains {
                collection, value, ..
            } => {
                self.expression(collection)?;
                self.expression(value)?;
            }
            ExpressionKind::MapGet { collection, key } => {
                self.expression(collection)?;
                self.expression(key)?;
            }
            ExpressionKind::SetInsert { collection, value } => {
                self.expression(collection)?;
                self.expression(value)?;
            }
            ExpressionKind::CollectionDelete {
                collection, value, ..
            } => {
                self.expression(collection)?;
                self.expression(value)?;
            }
            ExpressionKind::CollectionClear { collection } => {
                self.expression(collection)?;
            }
            ExpressionKind::Conditional {
                condition,
                then_value,
                else_value,
            } => {
                self.expression(condition)?;
                let start = self.moved.clone();
                self.expression(then_value)?;
                let after_then = std::mem::replace(&mut self.moved, start);
                self.expression(else_value)?;
                self.moved.extend(after_then);
            }
            ExpressionKind::Lambda { .. } => {}
        }
        Ok(())
    }
}

/// True when control cannot fall out of the end of `statement`.
fn diverges(statement: &Statement) -> bool {
    match &statement.kind {
        StatementKind::Return { .. } | StatementKind::Throw { .. } => true,
        StatementKind::Block { statements } => statements.last().is_some_and(diverges),
        StatementKind::If {
            then_branch,
            else_branch: Some(else_branch),
            ..
        } => diverges(then_branch) && diverges(else_branch),
        _ => false,
    }
}
