# Real-world map checks

From the repository root, with Python 3, curl and network access available, run

```sh
cargo build -p fml-cli --locked
python3 scripts/real-maps/check.py target/debug/fml
```

The script fetches two pinned maps and four published StructureDefinitions into
a temporary directory and checks their SHA-256 digests. Only synthetic example
resources are used. No input data leaves the machine. All results use JSON,
including the OMOP logical model.

## Repeat without network access

Choose a cache outside your checkout. After building the CLI, run these
commands from the repository root. The first run downloads missing files.
The second needs neither curl nor network access.

```sh
cache="$HOME/.cache/octofhir/fml-maps"
python3 scripts/real-maps/check.py target/debug/fml --cache-dir "$cache"
python3 scripts/real-maps/check.py target/debug/fml --cache-dir "$cache" --offline
```

The cache stores only the selected upstream files, named by SHA-256 digest.
Each run verifies the bytes and copies them into a fresh temporary directory
before calling FML. The control map and test inputs stay outside the cache.
For a missing digest, repeat the first command. For a failed integrity check,
remove only the reported cache file and repeat the first command. Without
`--cache-dir` the script still uses a temporary directory for all downloads.

## Run one guide or collect a CI report

Use `--suite ndh` to check the Endpoint mapping with one CLI process, or
`--suite omop` for the Observation reproduction and its controls. Each guide
needs just its own map and two profiles. Use the same selector when populating
a partial cache and when running offline.

```sh
python3 scripts/real-maps/check.py target/debug/fml --suite ndh --cache-dir "$cache" --offline
python3 scripts/real-maps/check.py target/debug/fml --cache-dir "$cache" --offline \
  --format junit > mapping-results.xml
```

The second command runs both guides. JUnit contains the exact checks and
FHIRPath assertions. The separate upstream OMOP reproduction writes its status
to standard error. Check the exit code as well as the XML file. A fixture or
upstream failure can stop the run before the test manifest starts.

## Expected results

- [NDH Plan-Net Endpoint](https://github.com/HL7/fhir-us-ndh/blob/259d622747242c49ea037c1fd554bb66c80eab10/input/maps/PlanNetToNdhEndpointSM.fml).
  The hand-written expectation keeps both identifiers and the JSON arrays
  for contact, payload type and profile. The profile narrows payload type to
  one item. The base Endpoint still requires an array. The input includes a
  timestamp so that the map never falls back to the current time. The map
  copies only the value and system of the contact.
- [OMOP ObservationV4](https://github.com/HL7/fhir-omop-ig/blob/ce85f35cac2f5434cb978f9d7e1b6492eb566184/input/maps/ObservationV4.fml),
  [FHIR-60398](https://jira.hl7.org/browse/FHIR-60398).
  The original predicate passes a union of seven values to the right of
  `contains`. With FHIRPath 0.5.16 the survey input produces an empty object.
  The check also accepts a diagnostic rejecting multiple right operands.
  A local control changes just the predicate to check membership per coding.
  Each of the seven accepted categories must produce the same six fields.
  A matching second coding must also work. A laboratory coding alone, two
  nonmatching codings and an absent category must each produce an empty object.
  This checks the filter and observed output shape only. No claim
  of valid OMOP terminology or database field types is implied.

The script runs the original OMOP map separately because either an empty
result or a diagnostic can reproduce the problem. It then runs one
`fml test` manifest for the NDH example and the eleven OMOP controls.
A successful run ends with `12 passed, 0 failed`. The controls reuse a
compiled map and compare complete JSON results with [the expected output](omop-expected.json)
or an empty object. The original upstream files remain unchanged.
