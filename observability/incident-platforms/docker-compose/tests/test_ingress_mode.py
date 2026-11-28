"""A durable reference must never select native failed cases or storage."""

import os
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from ingress_mode import case_service, matches_case, project_name


class VariantOwnership(unittest.TestCase):
    def test_native_names_remain_unchanged(self):
        with patch.dict(os.environ, {"INGRESS_MODE": "native"}):
            self.assertEqual(project_name(), "obs-incident-platforms")
            self.assertTrue(
                matches_case(
                    {"backend": "clickstack", "service": "clickstack"}, "clickstack"
                )
            )
            self.assertFalse(
                matches_case(
                    {"backend": "clickstack", "service": "clickstack-persistent-queue"},
                    "clickstack",
                )
            )

    def test_persistent_project_and_cases_are_separate(self):
        with patch.dict(
            os.environ, {"INGRESS_MODE": "persistent-queue", "PLATFORM": "signoz"}
        ):
            self.assertEqual(
                project_name(), "obs-incident-platforms-signoz-persistent-queue"
            )
            self.assertEqual(case_service("signoz"), "signoz-persistent-queue")
            self.assertFalse(
                matches_case({"backend": "signoz", "service": "signoz"}, "signoz")
            )
            self.assertTrue(
                matches_case(
                    {"backend": "signoz", "service": "signoz-persistent-queue"},
                    "signoz",
                )
            )

    def test_unknown_mode_and_unsupported_platform_fail_closed(self):
        with patch.dict(os.environ, {"INGRESS_MODE": "typo"}):
            with self.assertRaises(ValueError):
                project_name()
        with patch.dict(
            os.environ, {"INGRESS_MODE": "persistent-queue", "PLATFORM": "grafana"}
        ):
            with self.assertRaises(ValueError):
                project_name()
