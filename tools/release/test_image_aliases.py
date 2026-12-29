"""No registry, credentials or Docker daemon required."""

import hashlib
import subprocess
import unittest
from unittest.mock import patch

from image_aliases import MAIN, aliases, promote, release_tag


class ImageAliases(unittest.TestCase):
    def test_build_tags_stay_distinct_before_promotion(self):
        versions = ["1.2.3", "1.2.3+amd", "1.2.3+intel", "1.2.3-amd", "1.2.3-rc.0+amd"]
        refs = {"refs/tags/v" + v: v for v in versions}
        self.assertEqual([release_tag(ref) for ref in refs],
                         ["1.2.3", "1.2.3_amd", "1.2.3_intel", "1.2.3-amd", "1.2.3-rc.0_amd"])
        for ref, sha in refs.items():
            self.assertEqual(aliases(ref, sha, refs), [])

    def test_invalid_or_colliding_tags_fail_before_build(self):
        for version in ("1.2.3_amd", "1.2.3+bad..id", "1.2.3-01", "1.2.3+abc\n",
                        "1.2.3+bad/id", "1.02.3", "1.2.3+" + "a" * 123):
            with self.subTest(version=version), self.assertRaises(ValueError):
                release_tag("refs/tags/v" + version)
        self.assertEqual(len(release_tag("refs/tags/v1.2.3+" + "a" * 122)), 128)

    def test_current_and_out_of_order_main(self):
        refs = {MAIN: "new"}
        self.assertEqual(aliases(MAIN, "new", refs), ["main", "edge"])
        self.assertEqual(aliases(MAIN, "old", refs), [])
        self.assertEqual(aliases(MAIN, "old", {}), [])

    def test_numeric_order_and_maintenance_branch(self):
        refs = {
            "refs/tags/v1.2.9": "old",
            "refs/tags/v1.2.10": "patch",
            "refs/tags/v1.10.0": "current",
            "refs/tags/v2.0.0-rc1": "candidate",
        }
        self.assertEqual(aliases("refs/tags/v1.2.9", "old", refs), [])
        self.assertEqual(aliases("refs/tags/v1.2.10", "patch", refs), ["1.2"])
        self.assertEqual(aliases("refs/tags/v1.10.0", "current", refs), ["1.10", "latest"])
        self.assertEqual(aliases("refs/tags/v2.0.0-rc1", "candidate", refs), [])

    def test_stable_build_metadata_counts_for_both_aliases(self):
        refs = {
            "refs/tags/v1.2.3": "previous",
            "refs/tags/v1.2.4+build.7-ci": "new",
            "refs/tags/v1.2.5-rc.1+build.8": "pre",
            "refs/tags/v1.2.6+bad..metadata": "invalid",
        }
        self.assertEqual(aliases("refs/tags/v1.2.3", "previous", refs), [])
        self.assertEqual(aliases("refs/tags/v1.2.4+build.7-ci", "new", refs), ["1.2", "latest"])
        self.assertEqual(aliases("refs/tags/v1.2.5-rc.1+build.8", "pre", refs), [])
        self.assertEqual(aliases("refs/tags/v1.2.6+bad..metadata", "invalid", refs), [])

    def test_equal_precedence_never_repromotes_an_ambiguous_build(self):
        a, b = "refs/tags/v1.2.4+build.7", "refs/tags/v1.2.4+build.8"
        refs = {a: "a", b: "b"}
        for ref, sha in refs.items():
            self.assertEqual(aliases(ref, sha, refs), [])
        refs["refs/tags/v1.3.0"] = "new"
        self.assertEqual(aliases(a, "a", refs), [])
        self.assertEqual(aliases("refs/tags/v1.3.0", "new", refs), ["1.3", "latest"])
        refs["refs/tags/v1.2.5"] = "patch"
        self.assertEqual(aliases("refs/tags/v1.2.5", "patch", refs), ["1.2"])

    def test_annotated_or_moved_tag(self):
        ref = "refs/tags/v0.0.3"
        refs = {ref: "object", ref + "^{}": "commit"}
        self.assertEqual(aliases(ref, "commit", refs), ["0.0", "latest"])
        self.assertEqual(aliases(ref, "old", refs), [])

    @patch("image_aliases.subprocess.run")
    def test_suppressed_and_invalid_builds_never_push(self, run):
        promote({"image": "ignored"}, [])
        with self.assertRaises(ValueError):
            promote({"image": "sha256:" + "a" * 64, "image-kvm": ""}, ["main"])
        run.assert_not_called()

    @patch("image_aliases.subprocess.run")
    def test_uses_each_signed_digest_and_propagates_failure(self, run):
        images = {"image": "sha256:" + "a" * 64, "image-kvm": "sha256:" + "b" * 64}
        run.side_effect = [None, subprocess.CalledProcessError(1, "docker")]
        with self.assertRaises(subprocess.CalledProcessError):
            promote(images, ["main", "edge"])
        self.assertEqual(run.call_count, 2)
        for (image, digest), call in zip(images.items(), run.call_args_list):
            self.assertTrue(call.kwargs["check"])
            self.assertEqual(call.args[0], [
                "docker", "buildx", "imagetools", "create", "--prefer-index=false",
                "--tag", image + ":main", "--tag", image + ":edge", image + "@" + digest,
            ])

    @patch("image_aliases.subprocess.check_output")
    @patch("image_aliases.subprocess.run")
    def test_rerun_after_partial_failure_verifies_every_alias(self, run, inspect):
        images = {name: "sha256:" + hashlib.sha256(name.encode()).hexdigest()
                  for name in ("mock", "kvm")}
        run.side_effect = [None, subprocess.CalledProcessError(1, "docker"), None, None]
        with self.assertRaises(subprocess.CalledProcessError):
            promote(images, ["main", "edge"])
        inspect.assert_not_called()
        inspect.side_effect = [b"mock", b"mock", b"kvm", b"kvm"]
        promote(images, ["main", "edge"])
        self.assertEqual(run.call_args_list[:2], run.call_args_list[2:])
        self.assertEqual([call.args[0][-2] for call in inspect.call_args_list],
                         ["mock:main", "mock:edge", "kvm:main", "kvm:edge"])

    @patch("image_aliases.subprocess.check_output", return_value=b"different manifest")
    @patch("image_aliases.subprocess.run")
    def test_successful_copy_with_an_unexpected_digest_fails(self, run, inspect):
        with self.assertRaisesRegex(RuntimeError, "mock:edge"):
            promote({"mock": "sha256:" + "a" * 64}, ["edge"])
