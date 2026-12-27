//! Run JSON fixtures in manifest order with the same map engine as `fml run`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Args, ValueEnum};
use fml_check::Release;
use fml_engine::{Engine, Expressions, FhirPathExpressions, IdGenerator, Item, SequentialIds};
use fml_model::StructureMap;
use serde::Deserialize;
use serde_json::Value;

use super::{Environment, Result, Sources, load_map, output_json, parse_release};

#[derive(Args)]
pub(super) struct Options {
    /// JSON manifest or a directory containing tests.json.
    path: PathBuf,
    /// FHIR release used for unversioned URLs.
    #[arg(long, default_value = "r5", value_parser = parse_release)]
    fhir: Release,
    /// Package folder or name@version, as for `fml run`.
    #[arg(long = "package")]
    packages: Vec<String>,
    /// Report format on standard output.
    #[arg(long, value_enum, default_value_t = Format::Text)]
    format: Format,
}

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Text,
    Junit,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    #[serde(default)]
    maps: Vec<PathBuf>,
    tests: Vec<Case>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    name: String,
    map: PathBuf,
    input: PathBuf,
    expected: Option<PathBuf>,
    #[serde(default, rename = "assert")]
    assertions: Vec<String>,
    #[serde(default)]
    bundle: bool,
}

pub(super) fn run(options: Options) -> Result<ExitCode> {
    let mut path = options.path;
    if path.is_dir() {
        path.push("tests.json");
    }
    let root = path.parent().ok_or("missing manifest path")?;
    let manifest: Manifest = read_json(&path)?;
    if manifest.tests.is_empty() {
        return Err("manifest has no tests".into());
    }
    let mut names = HashSet::new();
    for case in &manifest.tests {
        if case.expected.is_none() && case.assertions.is_empty() {
            return Err(format!(
                "test {:?} requires expected or at least one assertion",
                case.name
            )
            .into());
        }
        if case.assertions.iter().any(|expr| expr.trim().is_empty()) {
            return Err(format!("test {:?} contains an empty assertion", case.name).into());
        }
        if case.name.trim().is_empty() || !names.insert(&case.name) {
            return Err(format!(
                "test names must be unique and nonempty, got {:?}",
                case.name
            )
            .into());
        }
    }
    let imports: Vec<_> = manifest.maps.iter().map(|p| root.join(p)).collect();
    let env = Environment::new(
        options.fhir,
        &imports,
        &options.packages,
        &mut Sources::default(),
    )?;
    let mut compiled = HashMap::new();
    let ids = CaseIds::default();
    let engine = env.engine().with_ids(&ids);
    let results: Vec<_> = manifest
        .tests
        .iter()
        .map(|case| {
            ids.0.replace(SequentialIds::new());
            let failure = check(&env, &engine, root, case, &mut compiled)
                .err()
                .map(|e| e.to_string());
            (case.name.as_str(), failure)
        })
        .collect();
    let total = results.len();
    let failures = results.iter().filter(|(_, err)| err.is_some()).count();
    match options.format {
        Format::Text => {
            for (name, failure) in results {
                match failure {
                    None => println!("PASS {name}"),
                    Some(message) => println!("FAIL {name}: {message}"),
                }
            }
            println!("{} passed, {failures} failed", total - failures);
        }
        Format::Junit => {
            println!(r#"<testsuite name="fml" tests="{total}" failures="{failures}">"#);
            for (name, failure) in results {
                println!(r#"  <testcase classname="fml" name="{}">"#, escape(name));
                if let Some(message) = failure {
                    println!(r#"    <failure message="{}"/>"#, escape(&message));
                }
                println!("  </testcase>");
            }
            println!("</testsuite>");
        }
    }
    Ok(if failures == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()).into())
}

// Cases run sequentially. Reset only UUID state between them so the engine
// can keep imported groups, expression plans and translation indexes.
#[derive(Default)]
struct CaseIds(RefCell<SequentialIds>);

impl IdGenerator for CaseIds {
    fn uuid(&self) -> String {
        self.0.borrow().uuid()
    }
}

fn check(
    env: &Environment,
    engine: &Engine<'_, FhirPathExpressions>,
    root: &Path,
    case: &Case,
    compiled: &mut HashMap<PathBuf, Result<Arc<StructureMap>>>,
) -> Result<()> {
    let expected = case
        .expected
        .as_ref()
        .map(|file| read_json::<Value>(&root.join(file)))
        .transpose()?;
    let map = compiled
        .entry(root.join(&case.map))
        .or_insert_with_key(|path| load_map(path, &mut Sources::default()).map(Arc::new))
        .as_ref()
        .map_err(|err| format!("{}: {err}", case.map.display()))?;
    let input = env
        .read_input(map, &root.join(&case.input))
        .map_err(|err| format!("{}: {err}", case.input.display()))?;
    let transformed = env.runtime.block_on(engine.transform_shared(map, &input))?;
    let actual = output_json(transformed.target, transformed.produced, case.bundle);
    if let Some(expected) = expected
        && expected != actual
        && let Some(reason) = difference(&expected, &actual, "")
    {
        return Err(reason.into());
    }
    let focus = Item {
        type_name: actual
            .get("resourceType")
            .and_then(Value::as_str)
            .map(str::to_owned),
        json: actual,
    };
    for expression in &case.assertions {
        let values = env
            .runtime
            .block_on(env.expressions.evaluate(expression, Some(&focus), &[]))
            .map_err(|err| format!("assertion `{expression}`: {err}"))?;
        let problem = match values.as_slice() {
            [item] if item.json.as_bool() == Some(true) => continue,
            [item] if item.json.as_bool() == Some(false) => "false",
            [_] => "a non-boolean value",
            [] => "an empty collection",
            _ => "multiple values",
        };
        return Err(format!(
            "assertion `{expression}` returned {problem}, expected a single true value"
        )
        .into());
    }
    Ok(())
}

/// Return the first mismatching JSON Pointer without printing resource values in CI.
fn difference(expected: &Value, actual: &Value, path: &str) -> Option<String> {
    match (expected, actual) {
        (Value::Object(left), Value::Object(right)) => {
            let mut keys: Vec<_> = left.keys().chain(right.keys()).collect();
            keys.sort_unstable();
            keys.dedup();
            for key in keys {
                let next = format!("{path}/{}", key.replace('~', "~0").replace('/', "~1"));
                match (left.get(key), right.get(key)) {
                    (Some(l), Some(r)) => {
                        if let Some(reason) = difference(l, r, &next) {
                            return Some(reason);
                        }
                    }
                    (Some(_), None) => return Some(format!("missing {next}")),
                    _ => return Some(format!("unexpected {next}")),
                }
            }
        }
        (Value::Array(left), Value::Array(right)) => {
            for (i, (l, r)) in left.iter().zip(right).enumerate() {
                if let Some(reason) = difference(l, r, &format!("{path}/{i}")) {
                    return Some(reason);
                }
            }
            if left.len() != right.len() {
                return Some(format!(
                    "array length at {path:?}: expected {}, got {}",
                    left.len(),
                    right.len()
                ));
            }
        }
        _ if expected != actual => return Some(format!("value differs at {path:?}")),
        _ => {}
    }
    None
}

fn escape(value: &str) -> String {
    value
        .replace(
            |c: char| c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}'),
            " ",
        )
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::{difference, output_json};
    use serde_json::json;

    #[test]
    fn pointer_escapes_keys_and_distinguishes_absent_from_null() {
        let left = json!({"items": [{"a/~b": null}]});
        let right = json!({"items": [{}]});
        assert_eq!(
            difference(&left, &right, "").as_deref(),
            Some("missing /items/0/a~1~0b")
        );
        assert_eq!(
            difference(&right, &left, "").as_deref(),
            Some("unexpected /items/0/a~1~0b")
        );
    }

    #[test]
    fn array_order_and_lengths_matter() {
        assert!(
            difference(&json!([1, 2]), &json!([2, 1]), "")
                .unwrap()
                .contains("/0")
        );
        assert!(
            difference(&json!([1]), &json!([1, 2]), "")
                .unwrap()
                .contains("length")
        );
    }

    #[test]
    fn bundle_includes_target_then_produced_resources() {
        let target = serde_json::json!({"resourceType":"Patient"});
        let produced = serde_json::json!({"resourceType":"Observation"});
        assert_eq!(
            output_json(target.clone(), vec![produced.clone()], true),
            serde_json::json!({"resourceType":"Bundle", "type":"collection", "entry":[{"resource":target}, {"resource":produced}]})
        );
    }
}
