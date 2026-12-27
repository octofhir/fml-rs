//! Keep the Patient ID and work email addresses in a synthetic R4 batch.
use fml_check::{CoreDefinitions, Release};
use fml_engine::{Engine, FhirPathExpressions};
use serde_json::json;
use std::sync::Arc;

const MAP: &str = r#"
uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as source
uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as target

group Main(source src : Patient, target tgt : Patient) {
  src.id as v -> tgt.id = v;
  src.telecom as t where (t.system = 'email' and t.use = 'work') -> tgt.telecom = t;
}
"#;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let compiled = fml_model::compile(MAP);
    if compiled.has_errors() {
        return Err(format!("Invalid map: {:?}", compiled.diagnostics).into());
    }
    let map = Arc::new(compiled.map);
    let definitions = CoreDefinitions::new(Release::R4);
    let provider = FhirPathExpressions::new(Release::R4).await?;
    let engine = Engine::new(&definitions, &provider);

    let patients = [
        json!({"resourceType":"Patient", "id":"p1", "telecom":[
            {"system":"email", "use":"home", "value":"alex.home@example.org"},
            {"system":"email", "use":"work", "value":"alex@example.org"}
        ]}),
        json!({"resourceType":"Patient", "id":"p2", "telecom":[
            {"system":"phone", "use":"work", "value":"555-0100"}
        ]}),
    ];
    let expected = [
        json!({"resourceType":"Patient", "id":"p1", "telecom":[
            {"system":"email", "use":"work", "value":"alex@example.org"}
        ]}),
        json!({"resourceType":"Patient", "id":"p2"}),
    ];

    for (source, expected) in patients.iter().zip(expected) {
        let result = engine.transform_shared(&map, source).await?;
        if !result.warnings.is_empty() {
            return Err(format!("Mapping warnings: {:?}", result.warnings).into());
        }
        assert!(result.produced.is_empty());
        assert_eq!(result.target, expected);
        println!("{}", result.target);
    }
    Ok(())
}
