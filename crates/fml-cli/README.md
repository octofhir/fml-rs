# fml

A command-line tool for the [FHIR Mapping Language](https://build.fhir.org/ig/HL7/mapping-language-ig/):
check, format, compile, print, run and test FML maps. A single binary, no JVM.

```sh
cargo install --locked fml-cli
```

Or download a binary for Linux, macOS or Windows from the
[releases page](https://github.com/octofhir/fml-rs/releases).

```sh
fml check maps/                    # syntax and type errors, rustc-style
fml check --format json maps/      # the same for editors and CI
fml fmt maps/                      # format in place
fml fmt --check maps/              # list unformatted files, exit 1 (CI)
fml compile map.fml -o map.json    # FML → StructureMap JSON (--fhir r4 for the R4 form)
fml print map.json                 # StructureMap JSON (R4 or R5) → FML
fml test tests/                    # run JSON fixtures and FHIRPath assertions
fml run map.fml input.json         # run a map over a FHIR resource
fml run Patient4to5.fml patient.json --maps R4toR5/ --maps codes/
                                   # with imported groups and ConceptMaps for translate()
fml run map.fml in.json --debug    # the $transform debug trace, as Parameters
fml run map.fml in.json --bundle   # the target and the resources the map produced
fml check --package hl7.fhir.us.core@6.1.0 maps/
                                   # with the profiles and extensions of a FHIR package
fml lsp --fhir r4                  # language server for editors, over stdio
```

What each command is built on:

- `check`: the [fml-check](https://crates.io/crates/fml-check) type checker against FHIR R4, R4B,
  R5 and R6; `--fhir` picks the release unversioned core URLs refer to, `--package` adds a FHIR
  package (a folder, or `name@version` from the package registry).
- `fmt`: the [fml-syntax](https://crates.io/crates/fml-syntax) formatter, which keeps comments
  and refuses to write text that would change the map.
- `compile` and `print`: [fml-model](https://crates.io/crates/fml-model), which builds the same
  StructureMap as the HL7 reference compiler.
- `run`: the [fml-engine](https://crates.io/crates/fml-engine) StructureMap engine with FHIRPath;
  `--maps` and `--package` bring imported StructureMaps and ConceptMaps, `--debug` writes the
  trace, `--bundle` a collection Bundle with the resources the map produced.
- `lsp`: the [fml-lsp](https://crates.io/crates/fml-lsp) language server over standard input and
  output, with the `--fhir` and `--package` options of `check`. It is the default `lsp` feature;
  `--no-default-features` builds without it.

## Test mappings

From the extracted archive, try the bundled synthetic fixtures offline.
On Windows, replace `./fml` with `.\fml.exe` in PowerShell.

```sh
./fml test examples/tests
./fml test examples/official-names --fhir r4
./fml test examples/tests/tests.json --format junit > report.xml
```

With an installed `fml` and a source checkout, run these commands from the repository root.

```sh
fml test crates/fml-cli/examples/tests
fml test crates/fml-cli/examples/tests/tests.json --format junit > report.xml
```

To test a filter with repeating fields, run the [official names example](examples/official-names/tests.json)
from the repository root.

```sh
fml test crates/fml-cli/examples/official-names --fhir r4
```

The [map](examples/official-names/project.fml) copies each official HumanName as a
whole. In the first case, a missing middle value in `given` has an extension in
the matching slot of `_given`. The JSON comparison checks the exact positions,
including null placeholders. FHIRPath checks that two values and the reason
for the missing value remain readable. In the second case, a nickname and a
name without a use both fail the filter, so `name.empty()` must be true.

A directory selects its `tests.json`. Each test has a unique name, an FML or StructureMap
JSON file, an input and one or both of the following checks.

- `expected` points to an independently reviewed JSON result.
- `assert` lists FHIRPath expressions evaluated on the actual target or Bundle. Each must
  return exactly one boolean `true`. A missing field yielding an empty collection fails.
  Use assertions alone to check selected fields when other values vary across runs.

```json
{
  "tests": [
    {
      "name": "Patient identifier",
      "map": "patient.fml",
      "input": "patient.json",
      "expected": "expected.json",
      "assert": ["subject.reference = 'Patient/example'", "code.text.exists()"]
    }
  ]
}
```

For several inputs using the same map, put the cases in one manifest and reuse
the same `map` path. One `fml test` process loads that map once, shares the
compiled map across cases and starts each transformation with fresh IDs.

Paths resolve relative to the manifest. If a map uses other StructureMaps
or ConceptMaps, put them in an `imports` directory beside the manifest and
add `"maps": ["imports/"]` alongside `"tests"`. Use `--fhir` and `--package` as for `run`,
including for XML inputs. Test maps have no server access. Package specifications
may still download definitions. FML-generated UUIDs count up from 1 for each case.
Avoid time-dependent expressions in exact-output tests.

By default the runner compares only the target. Set `"bundle": true` on a test to
compare a collection Bundle including all produced resources. Object key order is
ignored, array order matters and absent fields differ from null. The first difference
is reported as a JSON Pointer. Check the expected output independently, since exact
comparison alone cannot verify profile conformance.

Tests run in manifest order and continue after case failures. Exit code 0 means all
passed, 1 indicates failed cases, and 2 indicates a configuration or setup error.
JUnit output goes to stdout. Use synthetic data as engine diagnostics on invalid
inputs can contain resource values.

## Package downloads

With `--package name@version`, the CLI checks the local package store first. It downloads
missing packages from the configured registry, independently of `--server-url`. Set
`FCM_REGISTRY_URL` to change the primary registry. For a private registry, configure
`fallbacks = []` in the `[registry]` section of the working directory's `fcm.toml`
to prevent requests to public fallbacks.

For offline package loading, pass an extracted directory such as `--package ./ig`.
The CLI reads JSON files from `./ig/package` if present, otherwise from `./ig`.

## External FHIR server

```sh
fml run map.fml input.json --server-url https://example.org/fhir
```

`--server-url` sets the base URL for `resolve()` and `%server` through the existing
`HttpServerProvider`. For a relative reference `BodyStructure/abc`, the provider
reads `GET https://example.org/fhir/BodyStructure/abc`. FHIR server requests are disabled
without this flag. The URL must use HTTP or HTTPS, with no credentials, query or
fragment. The provider does not currently accept authentication settings.

This flag enables more than reads: `%server` can create, update and delete resources,
and `%server.at(url)` can access another server. Only enable it for trusted maps.
An unresolved reference returns an empty result; the current FHIRPath implementation
also handles read errors this way, including denied access and network failures.

Part of [fml-rs](https://github.com/octofhir/fml-rs). Licensed under MIT or Apache-2.0.
