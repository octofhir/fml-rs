# fml-engine

A StructureMap engine for the [FHIR Mapping Language](https://build.fhir.org/ig/HL7/mapping-language-ig/):
runs maps over FHIR JSON, the way the HL7 reference engine does.

## Try a Patient batch

With Rust 1.98 or later, run the [Patient example](examples/patient_batch.rs)
from the workspace root. It uses embedded R4 definitions and full FHIRPath.

```sh
cargo run --locked -p fml-engine --features fhirpath --example patient_batch
```

The map keeps each Patient ID and selects work email addresses. The first
output has only `alex@example.org` in `telecom`. The second Patient has a work
phone only, so its output omits `telecom`. The example checks both complete
outputs and treats warnings or unexpected extra resources as failures.

### Use the example in your own Rust application

For **0.2.9** and later, add these dependencies to `Cargo.toml`.

```toml
[dependencies]
fml-check = { version = "0.2.9", features = ["fhirschema"] }
fml-engine = { version = "0.2.9", features = ["fhirpath"] }
fml-model = "0.2.9"
serde_json = "1"
tokio = { version = "1", features = ["macros", "rt"] }
```

Copy [patient_batch.rs](examples/patient_batch.rs) into `src/main.rs` and
run `cargo run`. The example reuses the compiled map, definitions and evaluator.

If you use 0.2.8, keep your existing dependency versions and replace
`engine.transform_shared(&map, source)` with `engine.transform(&map, source)`.

## Features

- **Passes the reference tests.** Every JSON structure-mapping test of the
  [FHIR test cases](https://github.com/FHIR/fhir-test-cases) (12 of 12, R4B and R5).
- **Converts FHIR versions.** With the HL7 [cross-version maps](https://github.com/HL7/fhir-cross-version)
  and their ConceptMaps, a local corpus run converted 2,863 of 2,880 mapped R4
  resources to R5. Of those conversions, 60 reported omitted values. See
  [translation checks](#check-translation-results) before using the output.
- **The whole language.** Groups and `extends`, source filters (type, `where`, `check`, `log`,
  list modes, `default`), targets that create or reuse elements (repeating, choice elements written
  as `valueReference`, `share`), dependent groups, default groups chosen by type, imported maps,
  primitives with their `id` and extensions, and rules with several sources.
- **Transforms:** `create`, `copy`, `evaluate`, `truncate`, `cast`, `append`, `translate`,
  `reference`, `pointer`, `uuid`, `cc`, `c`, `id`, `cp`, `qty`, `escape` (html, xml, json), and
  the IG's date and time transforms: `toDateTime`, `toDate`, `toTime` with format patterns
  (`dd/MM/yyyy HH:mm`, `MMMM d, yyyy`, …) and `unixToDateTime`, `unixToDate`, `unixToTime`.
  Time zones can be named, with `z` in a format or as the timezone of `unixTo*`: IANA ids
  (`America/New_York`), Windows names (`Eastern Standard Time`) and abbreviations that name one
  offset (`EST`, `CEST`). The result has the offset in force at that date, daylight saving
  included. Abbreviations shared by several zones (`CST`, `IST`) are refused.
  `dateOp` is listed among the StructureMap transforms, but neither the IG nor the transform codes
  define it ("Parameters to be documented"), so it is refused with that reason and `fml check`
  warns about it.
- **Produced resources.** Resources a map creates outside the target (a `create` with no target
  element) come back in `produced`, ready for a Bundle.
- **Follows the IG where it says more than the reference engine.** Named groups and nested rules
  after `then` both run; a source's `min..max` is enforced; `evaluate` with several values makes
  one target per value; a group name in several imported maps is an error; `cast` takes `FHIR.`
  and `System.` types and checks the value.
- **Debug trace.** `with_trace(true)` records the trace of the IG's debug page for
  `$transform?debug=true`: `enter` / `step` / `exit` events with their depth, the position in the
  StructureMap (`StructureMap.group[0].rule[2]`) and the variables in scope. `debug_parameters`
  writes the `Parameters` response with `traceStatus` (`complete`, `truncated`, `stopped`), the
  text range of each event (rows and UTF-16 columns, from `fml_model::Locations`), and an
  `outcome` with the failure and where it happened, why events were left out, and values left out
  of the result.
- **Safe to run on maps you did not write.** `Limits` bound the group depth, the rules run, the
  values created and the size of the trace; a flag cancels a run. Failures say what kind they are
  (`ErrorKind`) and where (`position`).
- **Pluggable.** Structure definitions come from [fml-check](https://crates.io/crates/fml-check)'s
  `Definitions`, FHIRPath from an `Expressions` implementation (the `fhirpath` feature uses
  [octofhir-fhirpath](https://crates.io/crates/octofhir-fhirpath)), imported maps from a
  `MapResolver`, ConceptMaps from a `ConceptMapResolver`, and any other ConceptMap through a
  `TranslateService` (`$translate` on a terminology server). ConceptMaps are found by URL and by
  the canonical URLs they replace. `uuid()` and new ids come from an `IdGenerator`
  (`SequentialIds` makes runs repeatable).

```rust
use fml_check::{CoreDefinitions, Release};
use fml_engine::{ConceptMapSet, Engine, FhirPathExpressions, Limits, MapSet};

let definitions = CoreDefinitions::new(Release::R5);
let expressions = FhirPathExpressions::new(Release::R5).await?;
let output = Engine::new(&definitions, expressions)
    .with_maps(&maps)                 // MapSet: StructureMaps for `imports`
    .with_concept_maps(&concept_maps) // ConceptMapSet: for translate()
    .with_limits(Limits::default())   // depth, rules, values, trace size
    .transform(&map, &input)
    .await?;
println!("{}", output.target);        // also: output.produced, output.warnings
```

## Check translation results

Run the [local ConceptMap example](examples/translate.rs) from the workspace
root. It uses synthetic Observation codes, embedded R4 definitions and no
terminology server.

```sh
cargo run --locked -p fml-engine --no-default-features --example translate
```

To run [translate.rs](examples/translate.rs) in your own project with
0.2.9 or later, copy it into `src/main.rs` and use the dependencies from
the Patient example with one change. Set
`fml-engine = { version = "0.2.9", default-features = false }`.
The map uses no FHIRPath expressions.

For 0.2.8, replace `Arc::new(compiled.map)` with `compiled.map`, remove
the `Arc` import and replace each `transform_shared` call with `transform`.

The example reuses a compiled map and a `ConceptMapSet`. Only the first
Observation goes to standard output. The other two demonstrate why callers
should inspect both the returned `Result` and `Transformed::warnings`.

| Input | Mapping | Default outcome |
| --- | --- | --- |
| A | One equivalent target | The output contains the shared code `test-a`. |
| B | Explicit R4 `unmatched` | The rule fails because no target is usable. |
| C | Absent from the map, no fallback | The rule omits the value and records a warning. The partial Observation lacks its required code. |

An explicit R5 `noMap`, multiple usable targets or only narrower targets
also cause an error by default. With `with_lenient_translations(true)`, the
engine records a warning and leaves the target unset when no coding yields
a translation. Check required fields before passing partial results on.

To investigate the cross-version corpus after running `scripts/fetch-corpus.sh`,
use the following command. The detailed log includes filenames and source
codes. Use public examples or synthetic data.

```sh
FML_XVER_DETAILS=1 cargo test --locked -p fml-engine --features fhirpath --test cross_version r4_examples_to_r5 -- --nocapture
```

The corpus test checks a minimum conversion count. It also reports missing
maps, failures, omitted values and differences from the R5 examples. A
successful transform alone does not establish that the output is complete.

### Reuse large ConceptMaps

For repeated translations, keep one engine and reuse the
same compiled map with `transform_shared`. A `ConceptMapSet` already returns
shared maps. A custom `ConceptMapResolver` can do the same by returning an
`Arc::clone` of its existing value for each lookup.

After repeated scans of a large group, the engine builds a bounded index of
code positions. It still checks the exact code, preserves the first matching
element and applies the original group order. Small groups and standalone
`translate` calls keep scanning directly.

The index holds weak references. If you edit a shared map, use
`Arc::make_mut` or replace the `Arc`. A replacement gets a fresh index even
when the canonical URL stays the same. This cache does not store input
resources or answers from an external terminology service.

## Batch processing

With 0.2.9 or later, store the compiled map in an `Arc<StructureMap>` and call
`transform_shared` for each record to avoid a deep copy of the map. For
0.2.8, use `transform` as described above.

```rust,ignore
let map = std::sync::Arc::new(compiled.map);
let provider = FhirPathExpressions::new(Release::R4).await?;
let engine = Engine::new(&definitions, &provider);
for source in &records {
    let result = engine.transform_shared(&map, source).await?;
    consume(result);
}
```

Reuse an engine only while definitions, imports and evaluator permissions are
unchanged. The engine caches syntax for up to 256 short expressions. Each
evaluation binds variables from the current record and rule scope.

For maps with wildcard imports, populate the `MapSet` once before creating
the engine. Reusing the engine lets it reuse imported group lookups by name
and type across records. Template-specific dispatch still checks each source
element carrying a `templateId`, so two elements of the same type can select
different groups.

The [batch example](examples/batch.rs) alternates two synthetic Patients and
checks every result, including primitive metadata and the absence of a filtered
name. Compare `host` and `predicate` with the same map and records. Both
check whether a name is official. The second host implements
`Expressions::evaluate_predicate` (available since 0.2.9) so `where`
and `check` can receive a boolean directly. Existing hosts can keep
implementing only `evaluate`. The default treats an empty result or a
single JSON `false` as false. It propagates evaluation errors.

The `full` and `vars` cases use
the embedded R4 model and FHIRPath. The latter references both a HumanName
and its parent Patient. Run from the workspace root.

```sh
cargo run --release -p fml-engine --no-default-features --example batch -- 40000 host
cargo run --release -p fml-engine --no-default-features --example batch -- 40000 predicate
cargo run --release -p fml-engine --features fhirpath --example batch -- 40000 full
cargo run --release -p fml-engine --features fhirpath --example batch -- 40000 vars
```

Add a third argument to repeat each name in the two input records. For example,
`batch -- 500 vars 50` alternates between 100 and 50 names. The filter checks
the same source Patient ID for every candidate. Compare with `batch -- 500 full 50`
to measure the cost of the outer variable. The embedded evaluator prepares
outer values once per repeated `where` filter. Each candidate still has a fresh
focus and each record gets its own bindings.

After warmup, the example counts allocation and reallocation requests on the
evaluation thread over 100 transforms. Requested bytes include the full new
size of each reallocation. This measures allocator traffic, not peak memory.
Timing uses a separate loop with counting disabled and output checks enabled.

## FHIR server access

With the `fhirpath` feature, `FhirPathExpressions::with_server_provider` accepts
an `Arc<dyn ServerProvider>` from `octofhir-fhir-model`, also exported as
`fml_engine::ServerProvider`. It connects the existing FHIRPath mechanism:
`resolve()` first looks in the current resource tree, then calls the provider's
`read` for a `Type/id` reference. Resolved resources retain their FHIR types.
Unresolved references return an empty result, as the [specification](https://hl7.org/fhir/R5/fhirpath.html#functions)
requires. This adapter does not add absolute or versioned reference resolution,
or canonical lookup.

Inside a FHIR server, the provider should call internal services with the caller's
permissions, rather than make HTTP requests back to the same server. Reuse the engine:

```rust
let shared_expressions = FhirPathExpressions::new(Release::R5).await?;
let expressions = shared_expressions.clone().with_server_provider(request_provider);
let output = Engine::new(&definitions, expressions)
    .transform(&map, &input)
    .await?;
```

Clones share the engine, schemas and expression cache, but configuring one clone's
provider does not change another clone's provider or evaluation context. Do not put
a caller-specific provider in the shared instance. This follows the [FML execution model](https://hl7.org/fhir/R5/mapping-language.html):
the host application supplies access to external data.

Standalone applications can use `octofhir_fhir_model::HttpServerProvider`, enabling
`http-client` **in the application**. The `fml-engine` library does not enable HTTP.
External requests are disabled without a provider.

The provider is also available through `%server`, including write operations. Use
a restricted provider for untrusted maps; engine limits do not replace authorization.
The current FHIRPath implementation turns `read` errors into empty results. If the
host must fail the operation on such an error, retain it in the provider and check
it after the map finishes.

Connecting a server does not restore the root context for `contained` resources:
`evaluate(reference, resolve())` still cannot see the original resource. For local
references, evaluate the path from the resource, for example
`evaluate(src, bodyStructure.reference.resolve())`.

Part of [fml-rs](https://github.com/octofhir/fml-rs). Licensed under MIT or Apache-2.0.
