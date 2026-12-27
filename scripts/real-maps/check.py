"""Exercise pinned NDH and OMOP maps against synthetic, deterministic R4 data."""

import argparse
import copy
import hashlib
import json
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
NDH = "259d622747242c49ea037c1fd554bb66c80eab10"
OMOP = "ce85f35cac2f5434cb978f9d7e1b6492eb566184"
NDH_FILES = {
    f"https://raw.githubusercontent.com/HL7/fhir-us-ndh/{NDH}/input/maps/PlanNetToNdhEndpointSM.fml": "fbb6d9dde2eeb898b490a809210437c401f2501901e06ae0a0215ef4c813a660",
    "https://hl7.org/fhir/us/ndh/STU1/StructureDefinition-ndh-Endpoint.json": "8ff25c2c1f4e12ebef64dc78548ee95df1aa5cc181c4a993430b5f528f80deee",
    "https://hl7.org/fhir/us/davinci-pdex-plan-net/STU1.2/StructureDefinition-plannet-Endpoint.json": "8b3046ffd1a955724c8fe4bc216dbf67a01bb9002a2efb481ad554b3c2d65ecf",
}
OMOP_FILES = {
    f"https://raw.githubusercontent.com/HL7/fhir-omop-ig/{OMOP}/input/maps/ObservationV4.fml": "e67f7a981af6e57c4ea7212af67556576677f461438a0422f699466bc288bff8",
    "https://hl7.org/fhir/uv/omop/2.0.0/StructureDefinition-Observation.json": "4c9cb488c4e259a9715fe8e7ef793805d9d9b2ee84d1f60465127801476d4495",
    "https://hl7.org/fhir/uv/ipa/STU1/StructureDefinition-ipa-observation.json": "16c5fa4977978f2ae888c403d5dcf216aeac9abe7d461853a42274e49686c5b5",
}


FILES = {"ndh": NDH_FILES, "omop": OMOP_FILES, "all": {**NDH_FILES, **OMOP_FILES}}


def fetch(directory, cache_dir=None, offline=False, suite="all"):
    """Only stage verified bytes, never run the CLI against the cache itself."""
    if offline and cache_dir is None:
        raise ValueError("--offline requires --cache-dir PATH")
    for url, digest in FILES[suite].items():
        name = url.rsplit("/", 1)[1]
        cached = cache_dir / digest if cache_dir is not None else None
        hit = cached is not None and cached.is_file()
        if hit:
            data = cached.read_bytes()
        elif offline:
            raise ValueError(
                f"Missing {name} in {cache_dir}. "
                "Populate the cache by running once without --offline."
            )
        else:
            data = subprocess.check_output(["curl", "-fsSL", "--max-time", "30", url])
        if hashlib.sha256(data).hexdigest() != digest:
            if hit:
                raise ValueError(
                    f"SHA-256 mismatch for {name} in {cached}. "
                    "Remove that file and rerun without --offline."
                )
            raise ValueError(f"Unexpected content at {url}")
        if cached is not None and not hit:
            cache_dir.mkdir(parents=True, exist_ok=True)
            # Stage on the same filesystem so readers never see a partial file.
            with tempfile.TemporaryDirectory(dir=cache_dir) as staging:
                pending = Path(staging) / digest
                pending.write_bytes(data)
                pending.replace(cached)
        (directory / name).write_bytes(data)


def run(fml, directory, filename, source):
    return subprocess.run(
        [
            fml,
            "run",
            directory / filename,
            source,
            "--fhir",
            "r4",
            "--package",
            directory,
            "--output-format",
            "json",
        ],
        text=True,
        capture_output=True,
        check=False,
    )


def check_original(fml, directory, stream):
    # Keep the upstream reproduction separate. Either an empty result or a
    # diagnostic is possible, so this is not a normal exact-output test.
    original = run(fml, directory, "ObservationV4.fml", HERE / "observation.json")
    if original.returncode:
        # A parser error may include the original line containing "contains".
        # Only the FHIRPath singleton diagnostic is the expected alternative.
        if "Right operand of 'contains' must be a single value" not in original.stderr:
            raise ValueError(original.stderr.strip() or "OMOP map failed without a diagnostic")
        print("OMOP map rejected the invalid contains expression.", file=stream, flush=True)
    elif json.loads(original.stdout) == {}:
        print("Reproduced FHIR-60398. The original map produced an empty object.", file=stream, flush=True)
    else:
        raise ValueError("Unexpected nonempty result from the original OMOP map")


def ndh_tests():
    return [
        {
            "name": "NDH Endpoint preserves both identifiers",
            "map": "PlanNetToNdhEndpointSM.fml",
            "input": str(HERE / "endpoint.json"),
            "expected": str(HERE / "ndh-expected.json"),
            "assert": [
                "identifier.count() = 2",
                "identifier[0].assigner.reference = 'Organization/example'",
            ],
        }
    ]


def omop_tests(directory):
    tests = []
    text = (directory / "ObservationV4.fml").read_text()
    allowed = ("social-history", "imaging", "survey", "exam", "therapy", "activity", "procedure")
    values = " | ".join(f"'{code}'" for code in allowed)
    old = f"src.category.coding.code contains {values}"
    new = f"src.category.coding.code.where($this in ({values})).exists()"
    if text.count(old) != 1:
        raise ValueError("Expected exactly one occurrence of the OMOP category condition")
    (directory / "control.fml").write_text(text.replace(old, new))
    (directory / "excluded.json").write_text("{}")

    sample = json.loads((HERE / "observation.json").read_text())

    def observation(name, codes, included):
        resource = copy.deepcopy(sample)
        if codes:
            category = resource["category"][0]
            template = category["coding"][0]
            category["coding"] = [dict(template, code=code) for code in codes]
        else:
            del resource["category"]
        filename = f"input-{name}.json"
        (directory / filename).write_text(json.dumps(resource))
        tests.append(
            {
                "name": f"OMOP control {name}",
                "map": "control.fml",
                "input": filename,
                "expected": str(HERE / "omop-expected.json") if included else "excluded.json",
            }
        )

    for code in allowed:
        observation(code, [code], True)
    observation("second-coding", ["laboratory", "survey"], True)
    observation("laboratory", ["laboratory"], False)
    observation("no-match", ["laboratory", "vital-signs"], False)
    observation("missing-category", [], False)
    return tests


def make_suite(directory, suite="all"):
    """Reuse one environment for all selected exact checks."""
    tests = []
    if suite in ("ndh", "all"):
        tests.extend(ndh_tests())
    if suite in ("omop", "all"):
        tests.extend(omop_tests(directory))
    manifest = directory / "tests.json"
    manifest.write_text(json.dumps({"tests": tests}))
    return manifest


def check_maps(fml, directory, suite="all", report="text"):
    if suite in ("omop", "all"):
        check_original(fml, directory, sys.stderr if report == "junit" else sys.stdout)
    manifest = make_suite(directory, suite)
    subprocess.run(
        [fml, "test", manifest, "--fhir", "r4", "--package", directory, "--format", report],
        check=True,
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "fml", nargs="?", default="fml", help="FML executable (default: fml)"
    )
    parser.add_argument(
        "--cache-dir", type=Path, help="reuse verified maps and profiles here"
    )
    parser.add_argument(
        "--offline", action="store_true", help="require all fixtures in --cache-dir"
    )
    parser.add_argument(
        "--suite", choices=sorted(FILES), default="all",
        help="only fetch and run the selected guide (default: all)",
    )
    parser.add_argument(
        "--format", choices=("text", "junit"), default="text",
        help="report exact checks on stdout (default: text)",
    )
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        path = Path(temp)
        try:
            fetch(path, args.cache_dir, args.offline, args.suite)
            check_maps(args.fml, path, args.suite, args.format)
        except subprocess.CalledProcessError as error:
            if error.cmd[0] == args.fml:
                # The CLI already reported individual failures, including JUnit output.
                parser.exit(1)
            parser.error(str(error))
        except (OSError, ValueError) as error:
            parser.error(str(error))


if __name__ == "__main__":
    main()
