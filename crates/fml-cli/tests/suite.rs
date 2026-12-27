//! End-to-end tests of fixture execution, exit codes and reporting.

use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn test(path: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_fml"))
        .arg("test")
        .arg(path)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn example_runs_from_directory() {
    let output = test(Path::new("examples/tests"), &[]);
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed, 0 failed"));
}

#[test]
fn junit_continues_after_failures_and_resets_ids() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for file in ["patient.fml", "patient.json", "expected.json"] {
        fs::copy(Path::new("examples/tests").join(file), root.join(file)).unwrap();
    }
    let mut expected: Value =
        serde_json::from_str(include_str!("../examples/tests/expected.json")).unwrap();
    expected["subject"]["reference"] = json!("Patient/not-for-reports");
    fs::write(root.join("wrong.json"), expected.to_string()).unwrap();
    let manifest = root.join("suite.json");
    let case = |name: &str, expected: &str| {
        json!({
            "name":name, "map":"patient.fml", "input":"patient.json", "expected":expected
        })
    };
    let tests = json!({"tests":[
        case("Missing fixture", "missing.json"),
        case("Check A & <B>", "wrong.json"),
        case("Reset", "expected.json")
    ]});
    fs::write(&manifest, tests.to_string()).unwrap();
    let output = test(&manifest, &["--format", "junit"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let report = String::from_utf8(output.stdout).unwrap();
    assert!(report.contains(r#"tests="3" failures="2""#), "{report}");
    assert!(report.contains("Check A &amp; &lt;B&gt;"));
    assert!(report.contains("missing.json"));
    assert!(report.contains("/subject/reference"));
    assert!(!report.contains("not-for-reports"));
    assert!(report.ends_with("</testsuite>\n"));
}

#[test]
fn invalid_manifests_cannot_pass() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = dir.path().join("tests.json");
    let case = json!({"name":"duplicate","map":"a","input":"b","expected":"c"});
    for bad in [
        json!({"tests":[]}),
        json!({"tests":[case,case]}),
        json!({"tests":[case], "typo":true}),
    ] {
        fs::write(&manifest, bad.to_string()).unwrap();
        let output = test(&manifest, &[]);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn fhirpath_assertions_require_one_true_boolean() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for file in ["patient.fml", "patient.json"] {
        fs::copy(Path::new("examples/tests").join(file), root.join(file)).unwrap();
    }
    let case = |name: &str, expression: &str| {
        json!({
            "name":name, "map":"patient.fml", "input":"patient.json", "assert":[expression]
        })
    };
    let manifest = root.join("tests.json");
    let tests = json!({"tests":[
        case("valid", "code.text.exists()"),
        case("wrong", "subject.reference = 'Patient/wrong'"),
        case("absent", "subject.display"),
        case("string", "'true'"),
        case("many", "true | false"),
    ]});
    fs::write(&manifest, tests.to_string()).unwrap();
    let output = test(&manifest, &[]);
    let report = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1), "{report}");
    for message in [
        "PASS valid",
        "returned false",
        "an empty collection",
        "a non-boolean value",
        "multiple values",
        "1 passed, 4 failed",
    ] {
        assert!(report.contains(message), "{report}");
    }
    for invalid in [json!([]), json!([" "])] {
        let mut unchecked = case("unchecked", "true");
        unchecked["assert"] = invalid;
        fs::write(&manifest, json!({"tests":[unchecked]}).to_string()).unwrap();
        assert_eq!(test(&manifest, &[]).status.code(), Some(2));
    }
}
