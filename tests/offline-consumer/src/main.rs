use fml_check::{CoreDefinitions, Definitions, Release};
use fml_engine::{Expressions, FhirPathExpressions, Item};

fn main() {
    futures::executor::block_on(async {
        for release in [Release::R4, Release::R4B, Release::R5, Release::R6] {
            let definitions = CoreDefinitions::new(release);
            assert!(
                definitions
                    .structure("http://hl7.org/fhir/StructureDefinition/Patient")
                    .is_some()
            );
            let expressions = FhirPathExpressions::new(release).await.unwrap();
            let focus = Item {
                json: serde_json::json!({"resourceType": "Patient", "name": [{"given": ["Иван"]}]}),
                type_name: Some("Patient".to_owned()),
            };
            let result = expressions
                .evaluate("name.given", Some(&focus), &[])
                .await
                .unwrap();
            assert_eq!(result.len(), 1);
            assert_eq!(result[0].json, "Иван");
            filter_answers(&definitions, &expressions).await;
        }
    });
}

async fn filter_answers(definitions: &CoreDefinitions, expressions: &FhirPathExpressions) {
    use serde_json::json;
    use std::sync::Arc;

    let compiled = fml_model::compile(
        r#"
uses "http://hl7.org/fhir/StructureDefinition/QuestionnaireResponse" alias QR as source
uses "http://hl7.org/fhir/StructureDefinition/QuestionnaireResponse" alias QR as target

group Main(source src : QR, target tgt : QR) {
  src.status as s -> tgt.status = s;
  src.item as i where (i.answer.value.exists() and src.status = 'completed') -> tgt.item = i;
}
"#,
    );
    assert!(!compiled.has_errors(), "{:?}", compiled.diagnostics);
    let map = Arc::new(compiled.map);
    let engine = fml_engine::Engine::new(definitions, expressions);
    let items = json!([
        {"linkId":"a","answer":[{"valueString":"Иван","_valueString":{"id":"text"}}]},
        {"linkId":"b"},
        {"linkId":"c","answer":[{"valueBoolean":false}]}
    ]);
    for status in ["completed", "in-progress", "completed"] {
        let mut expected = json!({"resourceType":"QuestionnaireResponse","status":status});
        let mut source = expected.clone();
        source["item"] = items.clone();
        if status == "completed" {
            expected["item"] = json!([items[0], items[2]]);
        }
        let result = engine.transform_shared(&map, &source).await.unwrap();
        assert_eq!(result.target, expected);
        assert!(result.warnings.is_empty());
        assert!(result.produced.is_empty());
    }
}
