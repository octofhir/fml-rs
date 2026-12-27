"""Check the real-map fixture loader without network access or an FML binary."""

import contextlib
import hashlib
import io
import json
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import check


class CacheTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.work = Path(temp.name)
        self.cache = self.work / "cache"
        self.content = b"source"
        self.digest = hashlib.sha256(self.content).hexdigest()
        self.url = "https://example.org/test.fml"
        files = patch.object(check, "FILES", {"all": {self.url: self.digest}})
        files.start()
        self.addCleanup(files.stop)
        curl = patch.object(check.subprocess, "check_output", return_value=self.content)
        self.download = curl.start()
        self.addCleanup(curl.stop)

    def test_cache_isolated_from_generated_files_and_reused(self):
        check.fetch(self.work, self.cache)
        staged = self.work / "test.fml"
        staged.write_bytes(b"local edits")
        (self.cache / "extra.json").write_bytes(b"unrelated")
        check.fetch(self.work, self.cache, offline=True)
        self.assertEqual(staged.read_bytes(), self.content)
        self.assertFalse((self.work / "extra.json").exists())
        check.fetch(self.work, self.cache)
        self.download.assert_called_once()

    def test_offline_missing_never_downloads(self):
        with self.assertRaisesRegex(ValueError, "--cache-dir"):
            check.fetch(self.work, offline=True)
        with self.assertRaisesRegex(ValueError, "Missing test.fml"):
            check.fetch(self.work, self.cache, offline=True)
        self.download.assert_not_called()
        self.assertFalse(self.cache.exists())

    def test_bad_download_never_cached_or_staged(self):
        self.download.return_value = b"changed"
        with self.assertRaisesRegex(ValueError, "Unexpected content"):
            check.fetch(self.work, self.cache)
        self.assertFalse((self.cache / self.digest).exists())
        self.assertFalse((self.work / "test.fml").exists())

    def test_bad_cache_never_used_or_silently_replaced(self):
        self.cache.mkdir()
        entry = self.cache / self.digest
        entry.write_bytes(b"damaged")
        for offline in (True, False):
            with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
                check.fetch(self.work, self.cache, offline=offline)
        self.download.assert_not_called()
        self.assertEqual(entry.read_bytes(), b"damaged")
        self.assertFalse((self.work / "test.fml").exists())

    def test_default_does_not_persist_files(self):
        check.fetch(self.work)
        check.fetch(self.work)
        self.assertEqual(self.download.call_count, 2)
        self.assertEqual(list(self.work.iterdir()), [self.work / "test.fml"])


class SuiteTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.work = Path(temp.name)
        self.map = self.work / "ObservationV4.fml"
        self.predicate = (
            "src.category.coding.code contains 'social-history' | 'imaging' | "
            "'survey' | 'exam' | 'therapy' | 'activity' | 'procedure'"
        )
        self.map.write_text(self.predicate)

    def test_only_the_selected_guide_is_required_offline(self):
        cache = self.work / "cache"
        cache.mkdir()
        data = b"example"
        digest = hashlib.sha256(data).hexdigest()
        (cache / digest).write_bytes(data)
        files = {
            "ndh": {"https://example.org/ndh.fml": digest},
            "omop": {"https://example.org/omop.fml": "missing"},
        }
        with patch.object(check, "FILES", files), patch.object(check.subprocess, "check_output") as curl:
            check.fetch(self.work, cache, offline=True, suite="ndh")
            self.assertEqual((self.work / "ndh.fml").read_bytes(), data)
            with self.assertRaisesRegex(ValueError, "Missing omop.fml"):
                check.fetch(self.work, cache, offline=True, suite="omop")
            curl.assert_not_called()

    def test_ndh_only_uses_one_process_without_an_omop_map(self):
        self.map.unlink()
        with patch.object(check.subprocess, "run") as cli:
            check.check_maps("fml", self.work, suite="ndh")
        cli.assert_called_once()
        self.assertEqual(cli.call_args.args[0][1], "test")
        tests = json.loads((self.work / "tests.json").read_text())["tests"]
        self.assertEqual(len(tests), 1)
        self.assertEqual(tests[0]["map"], "PlanNetToNdhEndpointSM.fml")

    def test_junit_reserves_stdout_for_the_cli_report(self):
        rejection = subprocess.CompletedProcess([], 1, "", "Right operand of 'contains' must be a single value, got 7 items")
        stdout, stderr = io.StringIO(), io.StringIO()
        with patch.object(check.subprocess, "run", return_value=rejection) as cli:
            with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                check.check_maps("fml", self.work, suite="omop", report="junit")
        self.assertEqual(stdout.getvalue(), "")
        self.assertIn("contains", stderr.getvalue())
        self.assertEqual(cli.call_args.args[0][-2:], ["--format", "junit"])
        tests = json.loads((self.work / "tests.json").read_text())["tests"]
        self.assertEqual(len(tests), 11)
        self.assertTrue(all(case["map"] == "control.fml" for case in tests))

    def test_positive_and_negative_examples_share_one_control(self):
        manifest = check.make_suite(self.work)
        tests = json.loads(manifest.read_text())["tests"]
        self.assertEqual(len(tests), 12)
        self.assertEqual(len({case["name"] for case in tests}), 12)
        self.assertEqual(len(tests[0]["assert"]), 2)
        self.assertEqual(self.map.read_text(), self.predicate)
        self.assertIn(".where($this in (", (self.work / "control.fml").read_text())
        results = {}
        for case in tests[1:]:
            self.assertEqual(case["map"], "control.fml")
            resource = json.loads((self.work / case["input"]).read_text())
            expected = json.loads((self.work / case["expected"]).read_text())
            codes = tuple(
                coding["code"]
                for category in resource.get("category", [])
                for coding in category["coding"]
            )
            results[codes] = expected
        self.assertEqual(len(results), 11)
        self.assertEqual(len(results[("survey",)]), 6)
        self.assertEqual(results[("laboratory", "survey")], results[("survey",)])
        self.assertEqual(results[("laboratory",)], {})
        self.assertEqual(results[("laboratory", "vital-signs")], {})
        self.assertEqual(results[()], {})

    def test_missing_or_repeated_condition_does_not_create_a_control(self):
        for text in ("missing", self.predicate * 2):
            self.map.write_text(text)
            with self.assertRaisesRegex(ValueError, "exactly one"):
                check.make_suite(self.work)
            self.assertFalse((self.work / "control.fml").exists())

    def test_unrelated_failure_stops_before_running_the_controls(self):
        result = subprocess.CompletedProcess([], 1, "", "unresolved import near code contains ...")
        with patch.object(check.subprocess, "run", return_value=result) as cli:
            with self.assertRaisesRegex(ValueError, "unresolved import"):
                check.check_maps("fml", self.work)
        cli.assert_called_once()

    def test_only_two_cli_invocations_and_failed_assertions_propagate(self):
        original = subprocess.CompletedProcess([], 0, "{}", "")
        failure = subprocess.CalledProcessError(1, ["fml", "test"])
        with patch.object(check.subprocess, "run", side_effect=[original, failure]) as cli:
            with patch("builtins.print"), self.assertRaises(subprocess.CalledProcessError):
                check.check_maps("fml", self.work)
        self.assertEqual([call.args[0][1] for call in cli.call_args_list], ["run", "test"])
        self.assertTrue(cli.call_args.kwargs["check"])


if __name__ == "__main__":
    unittest.main()
