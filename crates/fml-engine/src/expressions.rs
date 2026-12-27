//! FHIRPath, supplied by the host.
//!
//! The engine evaluates `where`, `check`, `log`, `default` and `evaluate` through [`Expressions`],
//! so it builds without a FHIRPath implementation; the `fhirpath` feature provides one.

use std::borrow::Cow;
use std::collections::HashSet;
use std::future::Future;

use fml_syntax::{AstNode, SyntaxKind, SyntaxNode, parse};
use serde_json::Value;

/// A value passed to or returned by FHIRPath: FHIR JSON and its FHIR type where known
/// (`Patient`, `HumanName`, `string`).
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub json: Value,
    pub type_name: Option<String>,
}

/// Evaluates FHIRPath expressions.
pub trait Expressions {
    /// Evaluates `expression` against `focus` (none for expressions that only use variables).
    /// Variables are available as `%name`.
    fn evaluate(
        &self,
        expression: &str,
        focus: Option<&Item>,
        variables: &[(String, Item)],
    ) -> impl Future<Output = Result<Vec<Item>, String>>;

    /// Evaluate materialized inputs. Hosts that retain JSON can move it into
    /// their own representation. Existing borrowed evaluators need no changes.
    fn evaluate_owned(
        &self,
        expression: &str,
        focus: Option<Item>,
        variables: Vec<(String, Item)>,
    ) -> impl Future<Output = Result<Vec<Item>, String>> {
        async move { self.evaluate(expression, focus.as_ref(), &variables).await }
    }
}

/// A shared evaluator: one FHIRPath engine for many transforms.
impl<T: Expressions> Expressions for &T {
    fn evaluate(
        &self,
        expression: &str,
        focus: Option<&Item>,
        variables: &[(String, Item)],
    ) -> impl Future<Output = Result<Vec<Item>, String>> {
        (**self).evaluate(expression, focus, variables)
    }

    fn evaluate_owned(
        &self,
        expression: &str,
        focus: Option<Item>,
        variables: Vec<(String, Item)>,
    ) -> impl Future<Output = Result<Vec<Item>, String>> {
        (**self).evaluate_owned(expression, focus, variables)
    }
}

/// No FHIRPath: maps that use expressions fail with a clear error.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoExpressions;

impl Expressions for NoExpressions {
    async fn evaluate(
        &self,
        expression: &str,
        _focus: Option<&Item>,
        _variables: &[(String, Item)],
    ) -> Result<Vec<Item>, String> {
        Err(format!(
            "`{expression}` needs FHIRPath; build fml-engine with the `fhirpath` feature or supply an evaluator"
        ))
    }
}

/// Rewrites the map's variables to FHIRPath environment variables: in a StructureMap, a name
/// that is a variable refers to it (the reference engine resolves such names before the focus),
/// so `item.answer` with a variable `item` becomes `%item.answer`.
pub fn bind_variables(expression: &str, variables: &HashSet<String>) -> String {
    ExpressionPlan::parse(expression)
        .bind(expression, variables)
        .into_owned()
}

/// Only syntax is reusable. Groups can bind different variables for identical text.
#[derive(Default)]
pub(crate) struct ExpressionPlan {
    pub(crate) names: HashSet<String>,
    // Byte ranges of bare names. Explicit %variables are never rewritten.
    bare: Vec<std::ops::Range<usize>>,
}

impl ExpressionPlan {
    pub(crate) fn parse(expression: &str) -> Self {
        const PREFIX: &str = "let _ = ";
        let source = format!("{PREFIX}{expression};");
        let parsed = parse(&source);
        let mut plan = Self::default();
        let Some(root) = parsed
            .tree()
            .constants()
            .next()
            .and_then(|c| c.expression())
        else {
            return plan;
        };
        for node in root.syntax().descendants() {
            match node.kind() {
                SyntaxKind::NameRef if is_path_start(&node) => {
                    if let Some(token) =
                        node.first_token().filter(|t| t.kind() == SyntaxKind::Ident)
                    {
                        let start = usize::from(token.text_range().start()) - PREFIX.len();
                        plan.bare.push(start..start + token.text().len());
                        plan.names.insert(token.text().to_owned());
                    }
                }
                SyntaxKind::ExternalConstant => {
                    if let Some(token) = node
                        .children_with_tokens()
                        .filter_map(|e| e.into_token())
                        .find(|t| t.kind() == SyntaxKind::Ident)
                    {
                        plan.names.insert(token.text().to_owned());
                    }
                }
                _ => {}
            }
        }
        plan
    }

    pub(crate) fn bind<'e>(
        &self,
        expression: &'e str,
        variables: &HashSet<String>,
    ) -> Cow<'e, str> {
        let mut out = String::new();
        let mut last = 0;
        for range in &self.bare {
            if variables.contains(&expression[range.clone()]) {
                if out.is_empty() {
                    out.reserve(expression.len() + self.bare.len());
                }
                out.push_str(&expression[last..range.start]);
                out.push('%');
                last = range.start;
            }
        }
        if out.is_empty() {
            return Cow::Borrowed(expression);
        }
        out.push_str(&expression[last..]);
        Cow::Owned(out)
    }
}

/// Whether a name starts a path, rather than following a `.`.
fn is_path_start(name: &SyntaxNode) -> bool {
    match name.parent() {
        Some(parent) if parent.kind() == SyntaxKind::MemberExpr => {
            parent.children().next().as_ref() == Some(name)
        }
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binds_variables_at_path_starts() {
        let variables: HashSet<String> = ["item", "src"].into_iter().map(String::from).collect();
        assert_eq!(
            bind_variables("item.answer.valueString", &variables),
            "%item.answer.valueString"
        );
        assert_eq!(
            bind_variables("linkId.value = 'x' and src.item.exists()", &variables),
            "linkId.value = 'x' and %src.item.exists()"
        );
        assert_eq!(
            bind_variables("answer.where(item = 1).item", &variables),
            "answer.where(%item = 1).item"
        );
        assert_eq!(bind_variables("%item", &variables), "%item");
    }

    #[test]
    fn finds_the_names_that_can_be_variables() {
        let names =
            ExpressionPlan::parse("item.answer.where(x > 1) and %s1.substring(0) = y.z").names;
        let mut names: Vec<_> = names.into_iter().collect();
        names.sort();
        assert_eq!(names, vec!["item", "s1", "x", "y"]);
    }

    #[test]
    fn rebinds_the_same_expression_per_scope() {
        let text = "a = 'Иван' and b = a and %a = b.a";
        let plan = ExpressionPlan::parse(text);
        assert_eq!(
            plan.bind(text, &HashSet::from(["a".into()])),
            "%a = 'Иван' and b = %a and %a = b.a"
        );
        assert_eq!(
            plan.bind(text, &HashSet::from(["b".into()])),
            "a = 'Иван' and %b = a and %a = %b.a"
        );
        assert!(matches!(plan.bind(text, &HashSet::new()), Cow::Borrowed(_)));
    }
}
