//! FHIRPath through octofhir-fhirpath, typed by the embedded core definitions.

use std::collections::HashMap;
use std::sync::Arc;

use fml_check::Release;
use octofhir_fhir_model::{ServerProvider, ValidationProvider};
use octofhir_fhirpath::evaluator::functions::HasTemplateIdOfFunctionEvaluator;
use octofhir_fhirpath::{
    Collection, EvaluationContext, FhirPathEngine, FhirPathValue, create_function_registry,
};
use octofhir_fhirschema::{
    EmbeddedSchemaProvider, ModelFhirVersion, ModelProvider,
    create_validation_provider_from_embedded,
};

use crate::expressions::{Expressions, Item};

/// FHIRPath for one FHIR release.
#[derive(Clone)]
pub struct FhirPathExpressions {
    engine: Arc<FhirPathEngine>,
    provider: Arc<dyn ModelProvider + Send + Sync>,
    /// For `conformsTo()`.
    validation: Option<Arc<dyn ValidationProvider>>,
    server: Option<Arc<dyn ServerProvider>>,
}

impl FhirPathExpressions {
    pub async fn new(release: Release) -> Result<Self, String> {
        Self::with_templates(release, HashMap::new()).await
    }

    /// Connects a server for `resolve()` and `%server` through the existing FHIRPath API.
    /// External requests are disabled without a provider. The provider controls permissions:
    /// `%server` supports writes as well as reads. Clones share the engine and schemas,
    /// but each request can have its own provider.
    pub fn with_server_provider(mut self, provider: Arc<dyn ServerProvider>) -> Self {
        self.server = Some(provider);
        self
    }

    /// FHIRPath whose `hasTemplateIdOf(profileUrl)` (CDA) knows the templates of these profiles,
    /// such as [`PackageDefinitions::template_profiles`](fml_check::PackageDefinitions) gives.
    pub async fn with_templates(
        release: Release,
        templates: HashMap<String, Vec<fml_check::TemplateId>>,
    ) -> Result<Self, String> {
        let version = match release {
            Release::R4 => ModelFhirVersion::R4,
            Release::R4B => ModelFhirVersion::R4B,
            Release::R5 => ModelFhirVersion::R5,
            Release::R6 => ModelFhirVersion::R6,
        };
        let embedded = Arc::new(EmbeddedSchemaProvider::new(version));
        let provider: Arc<dyn ModelProvider + Send + Sync> = embedded.clone();
        let mut registry = create_function_registry();
        if !templates.is_empty() {
            let resolver: HashMap<String, Vec<(String, Option<String>)>> = templates
                .into_iter()
                .map(|(url, ids)| {
                    let ids = ids.into_iter().map(|t| (t.root, t.extension)).collect();
                    (url, ids)
                })
                .collect();
            registry.register_pure_function(HasTemplateIdOfFunctionEvaluator::with_resolver(
                Arc::new(resolver),
            ));
        }
        let engine = FhirPathEngine::new(Arc::new(registry), provider.clone())
            .await
            .map_err(|e| e.to_string())?;
        let validation = create_validation_provider_from_embedded(embedded)
            .await
            .ok();
        Ok(Self {
            engine: Arc::new(engine),
            provider,
            validation,
            server: None,
        })
    }

    async fn collection(&self, item: Item) -> Result<Collection, String> {
        Collection::from_json_typed_arc(
            Arc::new(item.json),
            item.type_name.as_deref(),
            Some(self.provider.clone()),
        )
        .await
        .map_err(|e| e.to_string())
    }
}

impl Expressions for FhirPathExpressions {
    async fn evaluate(
        &self,
        expression: &str,
        focus: Option<&Item>,
        variables: &[(String, Item)],
    ) -> Result<Vec<Item>, String> {
        self.evaluate_owned(expression, focus.cloned(), variables.to_vec())
            .await
    }

    async fn evaluate_owned(
        &self,
        expression: &str,
        focus: Option<Item>,
        variables: Vec<(String, Item)>,
    ) -> Result<Vec<Item>, String> {
        let values = self
            .evaluate_collection(expression, focus, variables)
            .await?;
        Ok(values.into_vec().into_iter().map(item).collect())
    }

    async fn evaluate_predicate(
        &self,
        expression: &str,
        focus: Option<Item>,
        variables: Vec<(String, Item)>,
    ) -> Result<bool, String> {
        let values = self
            .evaluate_collection(expression, focus, variables)
            .await?;
        Ok(condition(&values))
    }

    async fn evaluate_predicate_at(
        &self,
        expression: &str,
        index: usize,
        mut variables: Vec<(String, Item)>,
    ) -> Result<bool, String> {
        if index >= variables.len() {
            return Err("missing focus variable".into());
        }
        let (name, item) = variables.remove(index);
        let input = self.collection(item).await?;
        let values = self
            .run_collection(expression, input, Some(name), variables)
            .await?;
        Ok(condition(&values))
    }

    fn as_fhirpath(&self) -> Option<&Self> {
        Some(self)
    }
}

impl FhirPathExpressions {
    pub(crate) async fn evaluate_filter(
        &self,
        expression: &str,
        items: impl Iterator<Item = Item>,
        alias: Option<String>,
        variables: Vec<(String, Item)>,
    ) -> Result<Vec<bool>, String> {
        // Bind the first focus before typing the outer variables, just as
        // in scalar evaluation. Only this filter can reuse those variables.
        let mut outer = Vec::with_capacity(variables.len());
        let mut result = Vec::with_capacity(items.size_hint().0);
        let mut pending = variables.into_iter();
        for item in items {
            let input = self.collection(item).await?;
            let context = self.context(input, alias.clone());
            for (name, item) in pending.by_ref() {
                outer.push((name, variable_value(self.collection(item).await?)));
            }
            for (name, value) in &outer {
                context.set_variable(name.clone(), value.clone());
            }
            result.push(condition(
                &self.evaluate_context(expression, &context).await?,
            ));
        }
        Ok(result)
    }
}

fn condition(values: &Collection) -> bool {
    match values.len() {
        0 => false,
        1 => values.first().is_some_and(|value| !is_json_false(value)),
        _ => true,
    }
}

fn variable_value(values: Collection) -> FhirPathValue {
    let mut values = values.into_vec();
    if values.len() == 1 {
        values.remove(0)
    } else {
        FhirPathValue::collection(values)
    }
}

impl FhirPathExpressions {
    async fn evaluate_collection(
        &self,
        expression: &str,
        focus: Option<Item>,
        variables: Vec<(String, Item)>,
    ) -> Result<Collection, String> {
        let input = match focus {
            Some(item) => self.collection(item).await?,
            None => Collection::empty(),
        };
        self.run_collection(expression, input, None, variables)
            .await
    }

    async fn run_collection(
        &self,
        expression: &str,
        input: Collection,
        alias: Option<String>,
        variables: Vec<(String, Item)>,
    ) -> Result<Collection, String> {
        let context = self.context(input, alias);
        for (name, item) in variables {
            context.set_variable(name, variable_value(self.collection(item).await?));
        }
        self.evaluate_context(expression, &context).await
    }

    fn context(&self, input: Collection, alias: Option<String>) -> EvaluationContext {
        let binding = alias.map(|name| (name, variable_value(input.clone())));
        let context = EvaluationContext::new_with_server(
            input,
            self.provider.clone(),
            None,
            self.validation.clone(),
            None,
            self.server.clone(),
        );
        if let Some((name, value)) = binding {
            context.set_variable(name, value);
        }
        context
    }

    async fn evaluate_context(
        &self,
        expression: &str,
        context: &EvaluationContext,
    ) -> Result<Collection, String> {
        let result = self
            .engine
            .evaluate(expression, context)
            .await
            .map_err(|e| e.to_string())?;
        Ok(result.value)
    }
}

// Only a JSON boolean false fails a singleton condition. Inspect shared
// nodes directly rather than serializing an entire resource for the check.
fn is_json_false(mut value: &FhirPathValue) -> bool {
    loop {
        match value {
            FhirPathValue::Boolean(b, ..) => return !*b,
            FhirPathValue::Resource(node, ..) => return node.as_bool() == Some(false),
            FhirPathValue::Collection(values) if values.len() == 1 => value = &values[0],
            _ => return false,
        }
    }
}

fn item(value: FhirPathValue) -> Item {
    let info = value.type_info();
    let type_name = if info.namespace.as_deref() == Some("System") {
        match info.type_name.as_str() {
            "String" => Some("string".to_owned()),
            "Boolean" => Some("boolean".to_owned()),
            "Integer" => Some("integer".to_owned()),
            "Long" => Some("integer64".to_owned()),
            "Decimal" => Some("decimal".to_owned()),
            "Date" => Some("date".to_owned()),
            "DateTime" => Some("dateTime".to_owned()),
            "Time" => Some("time".to_owned()),
            "Quantity" => Some("Quantity".to_owned()),
            _ => None,
        }
    } else {
        info.name.clone().or_else(|| Some(info.type_name.clone()))
    };
    Item {
        json: value.to_json_value(),
        type_name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn singleton_conditions_match_json_without_copying_the_result() {
        let no = FhirPathValue::boolean(false);
        for value in [
            no.clone(),
            FhirPathValue::boolean(true),
            FhirPathValue::Empty,
            FhirPathValue::integer(0),
            FhirPathValue::string("false"),
            FhirPathValue::resource(json!(false)),
            FhirPathValue::resource(json!({"active":false})),
            FhirPathValue::Collection(Collection::empty()),
            FhirPathValue::Collection(Collection::single(no.clone())),
            FhirPathValue::Collection(Collection::from_values(vec![no.clone(), no])),
        ] {
            assert_eq!(is_json_false(&value), value.to_json_value() == json!(false));
        }
    }
}
