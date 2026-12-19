"""Tier B should judge the same CPU allocation the same way for all list forms."""

from types import SimpleNamespace
import unittest

import measure


class CpuShare(unittest.TestCase):
    def test_share_counts_distinct_logical_cpus(self):
        for cpus in ("0,1", "0-1", "0-3:2", "0,1,0", "0-1,1"):
            with self.subTest(cpus=cpus):
                self.assertEqual(measure.share(100, cpus), 50)
        self.assertEqual(measure.share(200, "0-3:2,4,6"), 50)
        self.assertEqual(measure.share(75, None), 75)
        self.assertEqual(measure.share(75, "0"), 75)

    def test_ranges_do_not_change_the_load_limit(self):
        def limited(engine, load):
            args = SimpleNamespace(engine_cpus=engine, load_cpus=load, node_cpus="4-5")
            return measure.load_limited(args, 100, 90, 100)

        self.assertTrue(limited("0-1", "2"))
        self.assertFalse(limited("0,1", "2-3"))


if __name__ == "__main__":
    unittest.main()
