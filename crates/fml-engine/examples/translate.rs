//! Translate local Observation codes using an in-memory R4 ConceptMap.
use fml_check::{CoreDefinitions, Release};
use fml_engine::{ConceptMapSet, Engine, NoExpressions};
use serde_json::{Value, json};
use std::sync::Arc;

const MAP: &str = r#"
uses "http://hl7.org/fhir/StructureDefinition/Observation" alias Observation as source
uses "http://hl7.org/fhir/StructureDefinition/Observation" alias Observation as target

group Main(source src : Observation, target tgt : Observation) {
  src.status as s -> tgt.status = s;
  src.code as c -> tgt.code = translate(c, 'https://example.org/ConceptMap/tests|1', 'CodeableConcept') "testCode";
}
"#;

fn observation(code: &str) -> Value {
    json!({
        "resourceType": "Observation", "status": "final",
        "code": {"coding": [{"system": "https://example.org/local", "code": code}]}
    })
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let compiled = fml_model::compile(MAP);
    if compiled.has_errors() {
        return Err(format!("Invalid map: {:?}", compiled.diagnostics).into());
    }
    let map = Arc::new(compiled.map);
    let mut codes = ConceptMapSet::new();
    assert!(codes.add(json!({
        "resourceType": "ConceptMap", "status": "active",
        "url": "https://example.org/ConceptMap/tests", "version": "1",
        "group": [{
            "source": "https://example.org/local", "target": "https://example.org/shared",
            "element": [
                {"code": "A", "target": [{"code": "test-a", "equivalence": "equivalent"}]},
                {"code": "B", "target": [{"equivalence": "unmatched"}]}
            ]
        }]
    })));
    let definitions = CoreDefinitions::new(Release::R4);
    let engine = Engine::new(&definitions, NoExpressions).with_concept_maps(&codes);

    let result = engine.transform_shared(&map, &observation("A")).await?;
    assert!(result.warnings.is_empty() && result.produced.is_empty());
    assert_eq!(
        result.target,
        json!({
            "resourceType": "Observation", "status": "final",
            "code": {"coding": [{"system": "https://example.org/shared", "code": "test-a"}]}
        })
    );
    println!("{}", result.target);

    // A listed code with no usable target fails by default.
    let error = engine
        .transform_shared(&map, &observation("B"))
        .await
        .unwrap_err();
    assert!(error.message.contains("no usable translation"));
    eprintln!("{error}");

    // An unknown code can produce a partial result. Inspect warnings before
    // accepting a resource, especially when a required field is missing.
    let partial = engine.transform_shared(&map, &observation("C")).await?;
    assert_eq!(partial.warnings.len(), 1);
    assert!(partial.target.get("code").is_none());
    eprintln!("{}", partial.warnings[0]);
    Ok(())
}
