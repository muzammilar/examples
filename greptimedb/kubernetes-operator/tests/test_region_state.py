"""Exercise the native scale planner under membership and routing changes."""

import unittest

from operator_state import region_state


class RegionState(unittest.TestCase):
    def setUp(self):
        self.peers = {"original": [0, 1, 2], "added": [3, 4]}
        self.current = [0, 1, 2, 3, 4]
        self.first = 9_007_199_254_740_993
        self.initial = [
            ["fleet_load", self.first, 0, "ALIVE"],
            ["fleet_load", self.first + 1, 1, "ALIVE"],
            ["fleet_load", self.first + 2, 2, "ALIVE"],
            ["events", 100, 2, "ALIVE"],
        ]

    def plan(self, direction, regions, current=None):
        return region_state(
            "plan",
            direction=direction,
            peers=self.peers,
            current=self.current if current is None else current,
            regions=regions,
        )

    def test_addition_requires_all_original_peers(self):
        for peers in ([0, 1, 3, 4], [0, 1, 3, 4, 5], [0, 1, 2, 3]):
            self.assertIsNone(
                region_state("added", original=self.peers["original"], current=peers)
            )
        self.assertEqual(
            region_state(
                "added", original=self.peers["original"], current=self.current
            ),
            [3, 4],
        )

    def test_scale_out_and_drain_keep_exact_region_ids(self):
        scale_out = self.plan("out", self.initial[::-1])
        self.assertEqual(
            scale_out["moves"], [[self.first, 0, 3], [self.first + 1, 1, 4]]
        )
        drained = self.plan("in", scale_out["expected_regions"])
        self.assertEqual(
            drained["moves"],
            [
                [self.first, 3, self.first % 3],
                [self.first + 1, 4, (self.first + 1) % 3],
            ],
        )
        self.assertEqual(
            region_state(
                "complete",
                peers=self.peers["original"],
                expected=drained["expected_regions"],
                observed=drained["expected_regions"][::-1],
            ),
            {"verified_regions": 4},
        )

    def test_drain_refuses_a_stale_roster(self):
        for current in ([0, 1, 2, 3, 5], [3, 1, 2, 0, 4]):
            with self.subTest(current=current), self.assertRaisesRegex(
                RuntimeError, "saved scale plan"
            ):
                self.plan("in", self.initial, current)
        self.peers["added"] = [2, 3]
        with self.assertRaisesRegex(RuntimeError, "distinct added peers"):
            self.plan("in", self.initial)

    def test_peer_registrations_are_unique_and_ordered_by_pod(self):
        pods = [
            {
                "metadata": {"name": f"telemetry-datanode-{ordinal}"},
                "status": {
                    "podIP": f"10.244.0.{ordinal + 1}",
                    "conditions": [{"type": "Ready", "status": "True"}],
                },
            }
            for ordinal in range(4)
        ]
        peers = [[id, f"10.244.0.{i + 1}:4001"] for i, id in enumerate([2, 1, 0, 3])]
        self.assertEqual(
            region_state(
                "peers", pods=pods[::-1], peers=[*peers, [4, "10.244.1.1:4001"]]
            ),
            [2, 1, 0, 3],
        )
        self.assertIsNone(region_state("peers", pods=pods, peers=peers[:3]))
        with self.assertRaisesRegex(RuntimeError, "multiple peer registrations"):
            region_state("peers", pods=pods, peers=[*peers, [4, peers[-1][1]]])

    def test_missing_duplicate_or_misplaced_regions_fail(self):
        for invalid in (
            [],
            self.initial[:-1],
            [*self.initial, self.initial[0]],
            [[*self.initial[0][:2], 4, "ALIVE"], *self.initial[1:]],
            [[*self.initial[0][:3], "DEAD"], *self.initial[1:]],
            [[self.initial[0][0], float(self.first), 0, "ALIVE"], *self.initial[1:]],
        ):
            with self.subTest(invalid=invalid), self.assertRaises(RuntimeError):
                region_state(
                    "complete",
                    peers=self.peers["original"],
                    expected=self.initial,
                    observed=invalid,
                )

    def test_live_wrong_owner_fails_even_when_region_count_matches(self):
        with self.assertRaisesRegex(RuntimeError, "ownership differs"):
            region_state(
                "complete",
                peers=self.peers["original"],
                expected=self.initial,
                observed=[
                    [*self.initial[0][:2], 1, "ALIVE"],
                    *self.initial[1:],
                ],
            )
