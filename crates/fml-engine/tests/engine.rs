//! Running maps without FHIRPath: element paths, targets, transforms and groups.

use fml_check::{CoreDefinitions, Release};
use fml_engine::{Engine, MapSet, NoExpressions};
use serde_json::{Value, json};

async fn run(map: &str, source: Value) -> Result<Value, String> {
    let compiled = fml_model::compile(map);
    assert!(!compiled.has_errors(), "{:?}", compiled.diagnostics);
    let definitions = CoreDefinitions::new(Release::R5);
    Engine::new(&definitions, NoExpressions)
        .transform(&compiled.map, &source)
        .await
        .map(|t| t.target)
        .map_err(|e| e.to_string())
}

const HEADER: &str = r#"uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as source
uses "http://hl7.org/fhir/StructureDefinition/Basic" alias Basic as target
"#;

#[tokio::test]
async fn copies_and_creates() {
    let map = format!(
        r#"{HEADER}
group Main(source src : Patient, target tgt : Basic) {{
  src.id as v -> tgt.id = v;
  src.birthDate as d -> tgt.created = d;
  src.name as n -> tgt.extension as ext, ext.url = 'http://example.org/name', ext.value = create('HumanName') as hn then {{
    n.family as f -> hn.family = f;
    n.given as g -> hn.given = g;
  }} "names";
  src -> tgt.code = cc('http://example.org/cs', 'patient', 'Patient') "code";
  src -> tgt.identifier = id('http://example.org/ids', 'b-1') "identifier";
  src -> tgt.extension as ext, ext.url = 'http://example.org/ref', ext.value = create('Reference') as r, r.reference = reference(src) "ref";
}}
"#
    );
    let source = json!({
        "resourceType": "Patient",
        "id": "p1",
        "birthDate": "1970-01-01",
        "name": [
            { "family": "Doe", "given": ["Jane", "Q"] },
            { "family": "Roe" }
        ]
    });
    assert_eq!(
        run(&map, source).await.unwrap(),
        json!({
            "resourceType": "Basic",
            "id": "p1",
            "extension": [
                { "url": "http://example.org/name", "valueHumanName": { "family": "Doe", "given": ["Jane", "Q"] } },
                { "url": "http://example.org/name", "valueHumanName": { "family": "Roe" } },
                { "url": "http://example.org/ref", "valueReference": { "reference": "Patient/p1" } }
            ],
            "identifier": [{ "system": "http://example.org/ids", "value": "b-1" }],
            "code": { "coding": [{ "system": "http://example.org/cs", "code": "patient", "display": "Patient" }] },
            "created": "1970-01-01"
        })
    );
}

#[tokio::test]
async fn choice_sources_filter_by_type_and_list_modes_pick_items() {
    let map = r#"uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as source
uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as target

group Main(source src : Patient, target tgt : Patient) {
  src.deceased : boolean as d -> tgt.deceased = d "deceasedBoolean";
  src.deceased : dateTime as d -> tgt.active = true "deceasedDateTime";
  src.name first as n -> tgt.name = n "firstName";
  src.telecom last as t -> tgt.telecom = t "lastTelecom";
}
"#;
    let source = json!({
        "resourceType": "Patient",
        "deceasedBoolean": true,
        "name": [{ "family": "A" }, { "family": "B" }],
        "telecom": [{ "value": "1" }, { "value": "2" }]
    });
    assert_eq!(
        run(map, source).await.unwrap(),
        json!({
            "resourceType": "Patient",
            "deceasedBoolean": true,
            "name": [{ "family": "A" }],
            "telecom": [{ "value": "2" }]
        })
    );
}

#[tokio::test]
async fn shared_targets_and_dependent_groups() {
    let map = r#"uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as source
uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as target

group Main(source src : Patient, target tgt : Patient) {
  src.name as n -> tgt.contact as c share contact then Contact(n, c) "first";
  src.telecom as t -> tgt.contact as c share contact then Telecom(t, c) "second";
  src -> tgt : gender, birthDate;
}

group Contact(source src, target tgt) {
  src -> tgt.name = src "name";
}

group Telecom(source src, target tgt) {
  src -> tgt.telecom = src "telecom";
}
"#;
    let source = json!({
        "resourceType": "Patient",
        "gender": "female",
        "birthDate": "1980-02-03",
        "name": [{ "family": "Doe" }],
        "telecom": [{ "system": "phone", "value": "555" }]
    });
    assert_eq!(
        run(map, source).await.unwrap(),
        json!({
            "resourceType": "Patient",
            "gender": "female",
            "birthDate": "1980-02-03",
            "contact": [{
                "name": { "family": "Doe" },
                "telecom": [{ "system": "phone", "value": "555" }]
            }]
        })
    );
}

#[tokio::test]
async fn simple_copies_use_default_groups_by_type() {
    let map = r#"uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as source
uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as target

group Main(source src : Patient, target tgt : Patient) {
  src.name -> tgt.name;
  src.active -> tgt.active;
}

group HumanName(source src : HumanName, target tgt : HumanName) <<type+>> {
  src.family as f -> tgt.family = f "family";
  src.family as f -> tgt.text = f "text";
}
"#;
    let source = json!({ "resourceType": "Patient", "active": true, "name": [{ "family": "Doe", "given": ["J"] }] });
    assert_eq!(
        run(map, source).await.unwrap(),
        json!({ "resourceType": "Patient", "active": true, "name": [{ "family": "Doe", "text": "Doe" }] })
    );
}

#[tokio::test]
async fn translate_with_a_contained_concept_map() {
    let map = r#"conceptmap "gender" {
  prefix s = "http://hl7.org/fhir/administrative-gender"
  prefix t = "http://terminology.hl7.org/CodeSystem/v2-0001"
  s:male == t:M
  s:female == t:F
}

uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as source
uses "http://hl7.org/fhir/StructureDefinition/Basic" alias Basic as target

group Main(source src : Patient, target tgt : Basic) {
  src.gender as g -> tgt.code = translate(g, '#gender', 'CodeableConcept') "code";
}
"#;
    assert_eq!(
        run(
            map,
            json!({ "resourceType": "Patient", "gender": "female" })
        )
        .await
        .unwrap(),
        json!({
            "resourceType": "Basic",
            "code": { "coding": [{ "system": "http://terminology.hl7.org/CodeSystem/v2-0001", "code": "F" }] }
        })
    );
}

#[tokio::test]
async fn imported_groups_resolve_through_the_map_set() {
    let library = fml_model::compile(
        r#"/// url = 'http://example.org/StructureMap/lib'
/// name = 'lib'
group CopyName(source src, target tgt) {
  src.family as f -> tgt.family = f "family";
}
"#,
    )
    .map;
    let mut maps = MapSet::new();
    maps.add(library);
    let mut main = fml_model::compile(
        r#"/// url = 'http://example.org/StructureMap/main'
/// name = 'main'
uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as source
uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as target
imports "http://example.org/StructureMap/*"

group Main(source src : Patient, target tgt : Patient) {
  src.name as n -> tgt.name as t then CopyName(n, t) "name";
}
"#,
    )
    .map;
    let definitions = CoreDefinitions::new(Release::R5);
    let engine = Engine::new(&definitions, NoExpressions).with_maps(&maps);
    let patient = json!({ "resourceType": "Patient", "name": [{ "family": "X", "given": ["Y"] }] });
    let expected = json!({ "resourceType": "Patient", "name": [{ "family": "X" }] });
    let result = engine.transform(&main, &patient).await.unwrap();
    assert_eq!(result.target, expected);

    // The same canonical URL may be run again with a different set of imports.
    // Neither a successful lookup nor a miss should leak across those maps.
    let imports = std::mem::take(&mut main.import);
    let error = engine.transform(&main, &patient).await.unwrap_err();
    assert!(error.to_string().contains("no group `CopyName`"), "{error}");
    main.import = imports;
    let result = engine.transform(&main, &patient).await.unwrap();
    assert_eq!(result.target, expected);
}

#[tokio::test]
async fn reports_errors_with_the_rule() {
    let map = format!(
        "{HEADER}\ngroup Main(source src : Patient, target tgt : Basic) {{\n  src.id as v -> tgt.nope = v \"bad\";\n}}\n"
    );
    assert_eq!(
        run(&map, json!({ "resourceType": "Patient", "id": "1" })).await,
        Err("rule `bad`: `Basic` has no element `nope`".to_owned())
    );
    let map = format!(
        "{HEADER}\ngroup Main(source src : Patient, target tgt : Basic) {{\n  src.id as v where (v.length() > 1) -> tgt.id = v \"needsFhirPath\";\n}}\n"
    );
    let error = run(&map, json!({ "resourceType": "Patient", "id": "1" }))
        .await
        .unwrap_err();
    assert!(error.contains("needs FHIRPath"), "{error}");
}

#[tokio::test]
async fn date_time_and_escape_transforms() {
    let map = format!(
        r#"{HEADER}
group Main(source src : Patient, target tgt : Basic) {{
  src.id as v -> tgt.created = toDate(v, 'dd/MM/yyyy') "date";
  src.id as v -> tgt.extension as e, e.url = 'http://example.org/when', e.value = unixToDateTime(1714570200000, '+10:00') "unix";
  src.id as v -> tgt.extension as e, e.url = 'http://example.org/text', e.value = escape('a < b', 'none', 'html') "escaped";
}}
"#
    );
    assert_eq!(
        run(
            &map,
            json!({ "resourceType": "Patient", "id": "02/03/1980" })
        )
        .await
        .unwrap(),
        json!({
            "resourceType": "Basic",
            "extension": [
                { "url": "http://example.org/when", "valueDateTime": "2024-05-01T23:30:00+10:00" },
                { "url": "http://example.org/text", "valueString": "a &lt; b" }
            ],
            "created": "1980-03-02"
        })
    );
}

#[tokio::test]
async fn resources_created_outside_the_target_are_produced() {
    let compiled = fml_model::compile(&format!(
        r#"{HEADER}
group Main(source src : Patient, target tgt : Basic) {{
  src.id as v -> create('Observation') as obs, obs.status = 'final', obs.id = v, tgt.id = v "split";
  src.id as v -> create('Condition') as kept, tgt.extension as e, e.url = 'http://example.org/c' "notProduced";
}}
"#
    ));
    assert!(!compiled.has_errors(), "{:?}", compiled.diagnostics);
    let definitions = CoreDefinitions::new(Release::R5);
    let result = Engine::new(&definitions, NoExpressions)
        .transform(
            &compiled.map,
            &json!({ "resourceType": "Patient", "id": "p1" }),
        )
        .await
        .unwrap();
    assert_eq!(
        result.target,
        json!({
            "resourceType": "Basic",
            "id": "p1",
            "extension": [{ "url": "http://example.org/c" }]
        })
    );
    // Both are produced: neither was put into the target (the Condition stays empty).
    assert_eq!(
        result.produced,
        vec![
            json!({ "resourceType": "Observation", "id": "p1", "status": "final" }),
            json!({ "resourceType": "Condition" })
        ]
    );
}

#[tokio::test]
async fn traces_follow_the_stack_rules() {
    use fml_engine::{Phase, TraceStatus};
    let compiled = fml_model::compile(&format!(
        "{HEADER}\ngroup Main(source src : Patient, target tgt : Basic) {{\n  src.name as n -> tgt.extension as e then Name(n, e) \"names\";\n}}\ngroup Name(source n, target e) {{\n  n.family as f -> e.url = f \"family\";\n}}\n"
    ));
    let definitions = CoreDefinitions::new(Release::R5);
    let engine = Engine::new(&definitions, NoExpressions).with_trace(true);
    let source =
        json!({ "resourceType": "Patient", "name": [{ "family": "A" }, { "family": "B" }] });
    let trace = engine
        .transform(&compiled.map, &source)
        .await
        .unwrap()
        .trace
        .unwrap();
    assert_eq!(trace.status, TraceStatus::Complete);
    // Every enter has a matching exit at the same depth; steps are one deeper than their scope.
    let mut stack: Vec<(usize, String)> = Vec::new();
    for event in &trace.events {
        match event.phase {
            Phase::Enter => {
                assert_eq!(event.depth, stack.len());
                stack.push((event.depth, event.position.clone()));
            }
            Phase::Step => assert_eq!(event.depth, stack.len()),
            Phase::Exit => {
                let (depth, position) = stack.pop().expect("an exit without an enter");
                assert_eq!((event.depth, &event.position), (depth, &position));
            }
        }
    }
    assert!(stack.is_empty());
    assert_eq!(
        trace.events.first().unwrap().position,
        "StructureMap.group[0]"
    );
    assert!(
        trace
            .events
            .iter()
            .any(|e| e.position == "StructureMap.group[1].rule[0].target[0]")
    );

    let nested = fml_model::compile(&format!(
        r#"{HEADER}
group Main(source src : Patient, target tgt : Basic) {{
  src.name as n -> tgt.extension as e then {{
    n.family as f -> e.url = f;
  }} "nested";
  src.id as id -> tgt.id = id;
}}
"#
    ));
    assert!(!nested.has_errors(), "{:?}", nested.diagnostics);
    let trace = engine
        .transform(&nested.map, &source)
        .await
        .unwrap()
        .trace
        .unwrap();
    let rules: Vec<_> = trace
        .events
        .iter()
        .filter(|event| event.phase == Phase::Enter)
        .map(|event| event.position.as_str())
        .collect();
    assert_eq!(
        rules,
        [
            "StructureMap.group[0]",
            "StructureMap.group[0].rule[0]",
            "StructureMap.group[0].rule[0].rule[0]",
            "StructureMap.group[0].rule[0].rule[0]",
            "StructureMap.group[0].rule[1]",
        ]
    );

    // On an error the trace stops where evaluation stopped, without closing open scopes.
    let broken = fml_model::compile(&format!(
        "{HEADER}\ngroup Main(source src : Patient, target tgt : Basic) {{\n  src.name as n -> tgt.nope = n \"bad\";\n}}\n"
    ));
    let error = engine.transform(&broken.map, &source).await.unwrap_err();
    let trace = error.trace.unwrap();
    assert_eq!(trace.status, TraceStatus::Stopped);
    assert_eq!(trace.events.last().unwrap().phase, Phase::Step);
}

#[tokio::test]
async fn primitive_arrays_keep_their_shadow_elements_aligned() {
    let map = r#"uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as source
uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as target

group Main(source src : Patient, target tgt : Patient) {
  src.name as n -> tgt.name as t then {
    n.given as g -> t.given = g "given";
  } "name";
}
"#;
    // A single child still represents a repeating element. Metadata can
    // also be the only content of that child.
    for name in [
        json!({"given": ["one"], "_given": [{"id":"first"}]}),
        json!({"_given": [{"id":"only"}]}),
        json!({"given": ["one","two"], "_given": [null, {"id":"second"}]}),
    ] {
        let source = json!({"resourceType":"Patient", "name":[name]});
        assert_eq!(run(map, source.clone()).await.unwrap(), source);
    }
    let source = json!({
        "resourceType": "Patient",
        "name": [{
            "given": [null, "first", "second"],
            "_given": [{ "id": "g0" }, null, { "extension": [{ "url": "http://example.org/x", "valueString": "y" }] }]
        }]
    });
    assert_eq!(
        run(map, source).await.unwrap(),
        json!({
            "resourceType": "Patient",
            "name": [{
                "given": [null, "first", "second"],
                "_given": [{ "id": "g0" }, null, { "extension": [{ "url": "http://example.org/x", "valueString": "y" }] }]
            }]
        })
    );
}

#[tokio::test]
async fn quantities_from_text() {
    let map = r#"uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as source
uses "http://hl7.org/fhir/StructureDefinition/Observation" alias Observation as target

group Main(source src : Patient, target tgt : Observation) {
  src -> tgt.component as c, c.value = qty('< 5.5 mg') "a";
  src -> tgt.component as c, c.value = qty('>=-2.5 kg') "b";
  src -> tgt.component as c, c.value = qty('120 mm[Hg]') "c";
}
"#;
    let target = run(map, json!({ "resourceType": "Patient" }))
        .await
        .unwrap();
    assert_eq!(
        target["component"],
        json!([
            { "valueQuantity": { "comparator": "<", "value": 5.5, "unit": "mg" } },
            { "valueQuantity": { "comparator": ">=", "value": -2.5, "unit": "kg" } },
            { "valueQuantity": { "value": 120, "unit": "mm[Hg]" } }
        ])
    );
}

#[tokio::test]
async fn literal_arguments_are_values() {
    let map = r#"uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as source
uses "http://hl7.org/fhir/StructureDefinition/Basic" alias Basic as target

group Main(source src : Patient, target tgt : Basic) {
  src -> tgt.code as code then Coded(src, code, 'from-a-literal');
}

group Coded(source src, target code, source text) {
  text as t -> code.text = t;
}
"#;
    let source = json!({ "resourceType": "Patient" });
    assert_eq!(
        run(map, source).await.unwrap(),
        json!({ "resourceType": "Basic", "code": { "text": "from-a-literal" } })
    );
}

#[tokio::test]
async fn base_elements_are_written_first() {
    let map = r#"uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as source
uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as target

group Main(source src : Patient, target tgt : Patient) {
  src -> tgt.identifier as i, i.value = 'x';
  src -> tgt.meta as m, m.versionId = '1';
  src -> tgt.id = 'p';
}
"#;
    let result = run(map, json!({ "resourceType": "Patient" }))
        .await
        .unwrap();
    let keys: Vec<&String> = result.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["resourceType", "id", "meta", "identifier"]);
}

#[tokio::test]
async fn repeated_contained_translations_keep_case_and_result_shape() {
    let compiled = fml_model::compile(&format!(
        r#"{HEADER}
group Main(source src : Patient, target tgt : Basic) {{
  src.gender as g -> tgt.code = translate(g, '#genders', 'CodeableConcept');
  src.gender as g -> tgt.id = translate(g, '#genders', 'code');
}}"#
    ));
    assert!(!compiled.has_errors(), "{:?}", compiled.diagnostics);
    let mut map = compiled.map;
    map.contained.push(json!({
        "resourceType":"ConceptMap", "id":"genders",
        "group":[{"target":"http://example.org/out|1","element":[
            {"code":"female","target":[{"code":"F","display":"Female"}]},
            {"code":"male","target":[{"code":"M"}]},
            {"code":"unknown","noMap":true}
        ]}]
    }));
    let map = std::sync::Arc::new(map);
    let definitions = CoreDefinitions::new(Release::R4);
    let engine = Engine::new(&definitions, NoExpressions);
    for (gender, coding) in [
        (
            "female",
            json!({"system":"http://example.org/out","code":"F","display":"Female"}),
        ),
        (
            "male",
            json!({"system":"http://example.org/out","code":"M"}),
        ),
    ] {
        let patient = json!({"resourceType":"Patient","gender":gender});
        let result = engine.transform_shared(&map, &patient).await.unwrap();
        assert!(result.warnings.is_empty());
        assert_eq!(result.target["id"], coding["code"]);
        assert_eq!(result.target["code"]["coding"], json!([coding]));
    }
    let patient = json!({"resourceType":"Patient","gender":"unknown"});
    let error = engine.transform_shared(&map, &patient).await.unwrap_err();
    assert!(error.message.contains("noMap = true"), "{error}");
    let result = engine
        .with_lenient_translations(true)
        .transform_shared(&map, &patient)
        .await
        .unwrap();
    assert_eq!(result.warnings.len(), 2);
    assert!(result.warnings.iter().all(|w| w.contains("noMap = true")));
    assert_eq!(result.target, json!({"resourceType":"Basic"}));
}

#[tokio::test]
async fn translations_without_a_usable_target_fail_or_are_left_out() {
    let map = r#"uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as source
uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as target

group Main(source src : Patient, target tgt : Patient) {
  src.gender as g -> tgt.gender = translate(g, '#genders', 'code');
}
"#;
    let concept_map = json!({
        "resourceType": "ConceptMap", "id": "genders", "url": "http://example.org/genders", "status": "active",
        "group": [{ "element": [{ "code": "male", "target": [{ "equivalence": "unmatched" }] }] }]
    });
    let mut compiled = fml_model::compile(map);
    assert!(!compiled.has_errors(), "{:?}", compiled.diagnostics);
    compiled.map.contained.push(concept_map);
    let definitions = CoreDefinitions::new(Release::R5);
    let source = json!({ "resourceType": "Patient", "gender": "male" });
    let strict = Engine::new(&definitions, NoExpressions)
        .transform(&compiled.map, &source)
        .await;
    assert!(strict.is_err());
    let lenient = Engine::new(&definitions, NoExpressions)
        .with_lenient_translations(true)
        .transform(&compiled.map, &source)
        .await
        .unwrap();
    assert_eq!(lenient.target, json!({ "resourceType": "Patient" }));
    assert_eq!(lenient.warnings.len(), 1, "{:?}", lenient.warnings);
}

#[tokio::test]
async fn endpoint_profile_keeps_repeated_identifiers_and_single_payload_array() {
    // Reduced from the NDH Plan-Net Endpoint mapping in scripts/real-maps.
    let mut definitions = fml_check::PackageDefinitions::new(CoreDefinitions::new(Release::R4));
    definitions
        .add(&json!({
            "resourceType": "StructureDefinition",
            "url": "http://example.org/StructureDefinition/profile",
            "name": "EndpointProfile", "status": "active", "kind": "resource",
            "abstract": false, "type": "Endpoint", "derivation": "constraint",
            "baseDefinition": "http://hl7.org/fhir/StructureDefinition/Endpoint",
            "differential": {"element": [
                {"id": "Endpoint", "path": "Endpoint"},
                {"id": "Endpoint.identifier", "path": "Endpoint.identifier", "min": 1},
                {"id": "Endpoint.payloadType", "path": "Endpoint.payloadType", "max": "1"}
            ]}
        }))
        .unwrap();
    let compiled = fml_model::compile(
        r#"
uses "http://hl7.org/fhir/StructureDefinition/Endpoint" alias Endpoint as source
uses "http://example.org/StructureDefinition/profile" alias Profile as target
group Main(source src : Endpoint, target tgt : Profile) {
  src.identifier as i -> tgt.identifier = i;
  src.payloadType as p -> tgt.payloadType = p;
}
"#,
    );
    assert!(!compiled.has_errors(), "{:?}", compiled.diagnostics);
    let source = json!({
        "resourceType": "Endpoint",
        "identifier": [{"value":"123"}, {"value":"456"}],
        "payloadType": [{"text":"FHIR resources"}]
    });
    let result = Engine::new(&definitions, NoExpressions)
        .transform(&compiled.map, &source)
        .await
        .unwrap();
    assert_eq!(result.target, source);
}

#[tokio::test]
async fn shared_map_keeps_record_scope_and_sparse_metadata() {
    let compiled = fml_model::compile(
        r#"
uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as source
uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as target
group Main(source src : Patient, target tgt : Patient) {
  src.name as n -> tgt.name = n;
}
"#,
    );
    assert!(!compiled.has_errors());
    let map = std::sync::Arc::new(compiled.map);
    let definitions = CoreDefinitions::new(Release::R4);
    let engine = Engine::new(&definitions, NoExpressions);
    for name in [
        json!({"given":["A",null,"B"],"_given":[null,{"id":"mid"},null]}),
        json!({"_given":[{"id":"no-value"}]}),
        json!({"given":["C"]}),
    ] {
        let source = json!({"resourceType":"Patient","name":[name]});
        let result = engine.transform_shared(&map, &source).await.unwrap();
        assert_eq!(result.target, source);
        assert!(result.produced.is_empty());
        assert_eq!(
            engine.transform(&map, &source).await.unwrap().target,
            source
        );
    }
}

#[tokio::test]
async fn shadow_fields_keep_their_own_metadata_in_definition_order() {
    let map = r#"
uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as source
uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as target
group Main(source src : Patient, target tgt : Patient) {
  src.name as n -> tgt.name = n;
}
"#;
    // Both an already ordered and an out-of-order input must serialize identically.
    let ordered = json!({
        "use":"official", "family":"Sample", "_family":{"id":"family-id"},
        "given":["A", null], "_given":[null, {"id":"given-id"}],
        "_prefix":[{"id":"prefix-id"}]
    });
    let reversed = json!({
        "_prefix":[{"id":"prefix-id"}], "_given":[null, {"id":"given-id"}],
        "given":["A", null], "_family":{"id":"family-id"},
        "family":"Sample", "use":"official"
    });
    for name in [ordered.clone(), reversed] {
        let output = run(map, json!({"resourceType":"Patient", "name":[name]}))
            .await
            .unwrap();
        assert_eq!(output["name"][0].to_string(), ordered.to_string());
    }
}

#[tokio::test]
async fn repeated_ordinary_copies_do_not_rescan_template_imports() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[derive(Default)]
    struct Imports(AtomicUsize);
    impl fml_engine::MapResolver for Imports {
        fn resolve(&self, _: &str) -> Vec<Arc<fml_model::StructureMap>> {
            self.0.fetch_add(1, Ordering::Relaxed);
            vec![]
        }
    }

    let compiled = fml_model::compile(
        r#"
uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as source
uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as target
imports "http://example.org/StructureMap/*"
group Main(source src : Patient, target tgt : Patient) {
  src.name -> tgt.name;
}
"#,
    );
    assert!(!compiled.has_errors(), "{:?}", compiled.diagnostics);
    let map = Arc::new(compiled.map);
    let imports = Imports::default();
    let definitions = CoreDefinitions::new(Release::R4);
    let engine = Engine::new(&definitions, NoExpressions).with_maps(&imports);
    let patient = json!({"resourceType":"Patient","name":[{"family":"Example"}]});
    let first = engine.transform_shared(&map, &patient).await.unwrap();
    assert_eq!(first.target, patient);
    let warm = imports.0.load(Ordering::Relaxed);
    assert!(warm > 0, "the default type lookup must still check imports");
    let second = engine.transform_shared(&map, &patient).await.unwrap();
    assert_eq!(second.target, patient);
    assert_eq!(imports.0.load(Ordering::Relaxed), warm);
}

#[tokio::test]
async fn later_sources_keep_their_binding_and_skip_empty_matches() {
    let map = r#"
uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as source
uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as target
group Main(source src : Patient, target tgt : Patient) {
  src.name as n, n.family as f, n.given as g -> tgt.name as out, out.family = f, out.given = g "pairs";
  src.name.prefix as p -> tgt.contact.name.prefix = p "prefix";
}
"#;
    let input = json!({
        "resourceType": "Patient",
        "name": [
            {"family":"Doe", "given":["A","B"]},
            {"family":"Skip"},
            {"given":["No family"]},
            {"family":"Lee", "given":["C"], "prefix":["Dr"]}
        ]
    });
    assert_eq!(
        run(map, input).await.unwrap(),
        json!({
            "resourceType":"Patient",
            "name":[
                {"family":"Doe", "given":["A"]},
                {"family":"Doe", "given":["B"]},
                {"family":"Lee", "given":["C"]}
            ],
            "contact":[{"name":{"prefix":["Dr"]}}]
        })
    );
}

#[tokio::test]
async fn a_custom_filter_stops_on_its_first_error_and_sees_each_alias() {
    use fml_engine::{Expressions, Item};
    use std::cell::Cell;
    struct Host(Cell<usize>);
    impl Expressions for Host {
        async fn evaluate(
            &self,
            _: &str,
            focus: Option<&Item>,
            vars: &[(String, Item)],
        ) -> Result<Vec<Item>, String> {
            let call = self.0.get();
            self.0.set(call + 1);
            let binding = |name: &str| &vars.iter().find(|(key, _)| key == name).unwrap().1;
            assert_eq!(binding("src").json["id"], "p1");
            assert_eq!(focus, Some(binding("n")));
            assert_eq!(binding("n").json["family"], ["A", "B"][call]);
            if call == 1 {
                return Err("stop at B".into());
            }
            Ok(vec![Item {
                json: Value::Bool(true),
                type_name: Some("boolean".into()),
            }])
        }
    }
    let compiled = fml_model::compile(&format!(
        r#"{HEADER}
group Main(source src : Patient, target tgt : Basic) {{
  src.name as n where (n.family = src.id) -> tgt.id = 'filtered' "match";
}}
"#
    ));
    assert!(!compiled.has_errors(), "{:?}", compiled.diagnostics);
    let source = json!({"resourceType":"Patient","id":"p1","name":[{"family":"A"},{"family":"B"},{"family":"C"}]});
    let host = Host(Cell::new(0));
    let definitions = CoreDefinitions::new(Release::R5);
    let result = Engine::new(&definitions, &host)
        .transform(&compiled.map, &source)
        .await;
    assert!(result.unwrap_err().to_string().contains("stop at B"));
    assert_eq!(host.0.get(), 2);
}
