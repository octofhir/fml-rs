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
    /// Evaluate a mapping condition for `where` or `check`. Empty results and
    /// a single JSON false fail. All other results pass, including multiple values.
    /// Hosts can override this to avoid materializing output items.
    fn evaluate_predicate(
        &self,
        expression: &str,
        focus: Option<Item>,
        variables: Vec<(String, Item)>,
    ) -> impl Future<Output = Result<bool, String>> {
        async move {
            let values = self.evaluate_owned(expression, focus, variables).await?;
            Ok(match values.as_slice() {
                [] => false,
                [single] => single.json != Value::Bool(false),
                _ => true,
            })
        }
    }

    /// Evaluate a condition whose focus is also bound as `variables[index]`.
    /// Hosts can reuse the typed variable instead of converting the same item twice.
    fn evaluate_predicate_at(
        &self,
        expression: &str,
        index: usize,
        variables: Vec<(String, Item)>,
    ) -> impl Future<Output = Result<bool, String>> {
        async move {
            let (_, focus) = variables.get(index).ok_or("missing focus variable")?;
            self.evaluate_predicate(expression, Some(focus.clone()), variables)
                .await
        }
    }

    #[cfg(feature = "fhirpath")]
    #[doc(hidden)]
    fn as_fhirpath(&self) -> Option<&crate::FhirPathExpressions> {
        None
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

    fn evaluate_predicate(
        &self,
        expression: &str,
        focus: Option<Item>,
        variables: Vec<(String, Item)>,
    ) -> impl Future<Output = Result<bool, String>> {
        (**self).evaluate_predicate(expression, focus, variables)
    }

    fn evaluate_predicate_at(
        &self,
        expression: &str,
        index: usize,
        variables: Vec<(String, Item)>,
    ) -> impl Future<Output = Result<bool, String>> {
        (**self).evaluate_predicate_at(expression, index, variables)
    }

    #[cfg(feature = "fhirpath")]
    #[doc(hidden)]
    fn as_fhirpath(&self) -> Option<&crate::FhirPathExpressions> {
        (**self).as_fhirpath()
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
        .bind(expression, |name| variables.contains(name))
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
        is_bound: impl Fn(&str) -> bool,
    ) -> Cow<'e, str> {
        let mut out = String::new();
        let mut last = 0;
        for range in &self.bare {
            if is_bound(&expression[range.clone()]) {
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

    #[tokio::test]
    async fn borrowed_hosts_see_the_alias_as_both_focus_and_variable() {
        struct Host;
        impl Expressions for Host {
            async fn evaluate(
                &self,
                _: &str,
                focus: Option<&Item>,
                variables: &[(String, Item)],
            ) -> Result<Vec<Item>, String> {
                assert_eq!(variables[0].0, "src");
                assert_eq!(variables[1].0, "n");
                assert_eq!(focus, Some(&variables[1].1));
                Ok(vec![variables[1].1.clone()])
            }
        }
        let item = |b| Item {
            json: Value::Bool(b),
            type_name: Some("boolean".into()),
        };
        let vars = vec![("src".into(), item(true)), ("n".into(), item(false))];
        assert!(
            !Expressions::evaluate_predicate_at(&&Host, "%n", 1, vars)
                .await
                .unwrap()
        );
        assert!(Host.evaluate_predicate_at("%n", 0, vec![]).await.is_err());
    }

    #[tokio::test]
    async fn borrowed_hosts_keep_mapping_predicate_semantics() {
        struct Host;
        impl Expressions for Host {
            async fn evaluate(
                &self,
                expression: &str,
                _: Option<&Item>,
                _: &[(String, Item)],
            ) -> Result<Vec<Item>, String> {
                let values: Vec<Value> =
                    serde_json::from_str(expression).map_err(|e| e.to_string())?;
                Ok(values
                    .into_iter()
                    .map(|json| Item {
                        json,
                        type_name: None,
                    })
                    .collect())
            }
        }
        for (expr, expected) in [
            ("[]", false),
            ("[false]", false),
            ("[true]", true),
            ("[false,false]", true),
            ("[0]", true),
            (r#"["false"]"#, true),
        ] {
            assert_eq!(
                Expressions::evaluate_predicate(&&Host, expr, None, vec![])
                    .await
                    .unwrap(),
                expected
            );
        }
        assert!(
            Host.evaluate_predicate("invalid", None, vec![])
                .await
                .is_err()
        );
    }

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
            plan.bind(text, |name| name == "a"),
            "%a = 'Иван' and b = %a and %a = b.a"
        );
        assert_eq!(
            plan.bind(text, |name| name == "b"),
            "a = 'Иван' and %b = a and %a = %b.a"
        );
        assert!(matches!(plan.bind(text, |_| false), Cow::Borrowed(_)));
    }
}
