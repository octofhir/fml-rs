//! Batch transforms using a host predicate or the embedded R4 FHIRPath evaluator.
//! Pass a record count, host/predicate/full/vars, and optionally the number of copies of each name.
use fml_check::{CoreDefinitions, Release};
use fml_engine::{Engine, Expressions, Item};
use serde_json::json;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;
use std::time::Instant;

struct Meter;

thread_local! {
    static TOTAL: Cell<Option<(u64,u64)>> = const { Cell::new(None) };
}

fn record(size: usize) {
    TOTAL.with(|c| {
        if let Some((n, bytes)) = c.get() {
            c.set(Some((n + 1, bytes + size as u64)));
        }
    });
}

// SAFETY: each method forwards its arguments unchanged to System. Counting
// only updates a const-initialized thread-local Cell and never allocates.
unsafe impl GlobalAlloc for Meter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record(layout.size());
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        record(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        record(size);
        unsafe { System.realloc(ptr, layout, size) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}
#[global_allocator]
static GLOBAL: Meter = Meter;

const MAP: &str = r#"
uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as source
uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as target
group Main(source src : Patient, target tgt : Patient) {
  src.id as v -> tgt.id = v;
  src.name as n where (use = 'official') -> tgt.name = n;
}
"#;

fn official(expr: &str, focus: Option<&Item>) -> Result<bool, String> {
    if expr.trim() != "use = 'official'" {
        return Err(format!("unsupported expression: {expr}"));
    }
    let name = focus.ok_or("missing name")?;
    Ok(name.json["use"] == "official")
}

struct Host;
impl Expressions for Host {
    async fn evaluate(
        &self,
        expr: &str,
        focus: Option<&Item>,
        _: &[(String, Item)],
    ) -> Result<Vec<Item>, String> {
        Ok(vec![Item {
            json: json!(official(expr, focus)?),
            type_name: Some("boolean".into()),
        }])
    }
}

// A host can answer conditions directly and still return items for value expressions.
struct PredicateHost;
impl Expressions for PredicateHost {
    async fn evaluate(
        &self,
        expr: &str,
        focus: Option<&Item>,
        variables: &[(String, Item)],
    ) -> Result<Vec<Item>, String> {
        Host.evaluate(expr, focus, variables).await
    }

    async fn evaluate_predicate(
        &self,
        expr: &str,
        focus: Option<Item>,
        _: Vec<(String, Item)>,
    ) -> Result<bool, String> {
        official(expr, focus.as_ref())
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let count: usize = std::env::args()
        .nth(1)
        .map(|s| s.parse().expect("record count"))
        .unwrap_or(10000);
    assert!(count > 0);
    let mode = std::env::args().nth(2).unwrap_or_else(|| "host".into());
    match mode.as_str() {
        "host" => measure(count, Host, MAP).await,
        "predicate" => measure(count, PredicateHost, MAP).await,
        #[cfg(feature = "fhirpath")]
        "full" | "vars" => {
            let provider = fml_engine::FhirPathExpressions::new(Release::R4)
                .await
                .unwrap();
            let map = if mode == "vars" {
                MAP.replace("use = 'official'", "n.use = 'official' and src.id.exists()")
            } else {
                MAP.to_owned()
            };
            measure(count, provider, &map).await;
        }
        _ => panic!("use host or predicate, or enable --features fhirpath for full and vars"),
    }
}

async fn measure(count: usize, host: impl Expressions, text: &str) {
    let compiled = fml_model::compile(text);
    assert!(!compiled.has_errors(), "{:?}", compiled.diagnostics);
    let definitions = CoreDefinitions::new(Release::R4);
    let map = Arc::new(compiled.map);
    let engine = Engine::new(&definitions, &host);
    let official = json!({"use":"official","given":["Alex","Jo"],"_given":[null,{"id":"second"}]});
    let other = json!({"use":"nickname","given":["AJ"]});
    let copies: usize = std::env::args()
        .nth(3)
        .map(|n| n.parse().expect("copies per name"))
        .unwrap_or(1);
    assert!(copies > 0);
    let mut mixed = Vec::new();
    for _ in 0..copies {
        mixed.extend([other.clone(), official.clone()]);
    }
    let cases = [
        (
            json!({"resourceType":"Patient","id":"p1","name":mixed}),
            json!({"resourceType":"Patient","id":"p1","name":vec![official; copies]}),
        ),
        (
            json!({"resourceType":"Patient","id":"p2","name":vec![other; copies]}),
            json!({"resourceType":"Patient","id":"p2"}),
        ),
    ];
    let run = async |i: usize| {
        let (source, expected) = &cases[i % cases.len()];
        let result = engine.transform_shared(&map, source).await.unwrap();
        assert!(result.warnings.is_empty() && result.produced.is_empty());
        assert_eq!(&result.target, expected);
    };
    for i in 0..cases.len() {
        run(i).await;
    }
    const SAMPLES: usize = 100;
    TOTAL.with(|c| c.set(Some((0, 0))));
    for i in 0..SAMPLES {
        run(i).await;
    }
    let (allocs, bytes) = TOTAL.with(|c| c.take().unwrap());
    println!(
        "{:.1} allocations, {:.1} requested bytes per record",
        allocs as f64 / SAMPLES as f64,
        bytes as f64 / SAMPLES as f64
    );
    let start = Instant::now();
    for i in 0..count {
        run(i).await;
    }
    let seconds = start.elapsed().as_secs_f64();
    println!(
        "{count} verified transforms in {seconds:.3}s ({:.0}/s)",
        count as f64 / seconds
    );
}
