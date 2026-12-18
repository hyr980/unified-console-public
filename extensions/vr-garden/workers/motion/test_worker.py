"""Regression test for duration and live slot changes without model weights."""

import io
import json
import os
from pathlib import Path
import subprocess
import sys
import unittest


class MotionWorkerTest(unittest.TestCase):
    def test_resize_and_duration(self):
        def job(name, slots, lane, **extra):
            return dict(v=1, op="generate_motion", jobId=name, prompt="A person waves.",
                        activeSlots=slots, lane=lane, **extra)

        requests = [
            job("default", 1, 0),
            job("left", 2, 0, frames=40),
            job("right", 2, 1, durationSec=5.5),
            job("single", 1, 0),
            dict(v=1, op="status", jobId="status"),
        ]
        data = b"".join(json.dumps(r).encode() + bytes([10]) for r in requests)
        env = dict(os.environ, GARDEN_MOTION_DRY_RUN="1", GARDEN_MOTION_LANES="1")
        env.pop("GARDEN_MOTION_FRAMES", None)
        result = subprocess.run(
            [sys.executable, str(Path(__file__).with_name("worker.py"))],
            input=data, env=env, capture_output=True, check=True, timeout=20,
        )
        stream = io.BytesIO(result.stdout)
        replies = {}
        for _ in requests:
            h = json.loads(stream.readline())
            self.assertTrue(h["ok"], h)
            payload = stream.read(h["payloadBytes"])
            if h["jobId"] == "status":
                self.assertEqual(h["lanes"], 1)
            else:
                self.assertIn(b"Frames:", payload)
                replies[h["jobId"]] = (h["lane"], h["frames"], h["durationMs"])
        self.assertEqual(replies, {
            "default": (0, 80, 4000), "left": (0, 40, 2000),
            "right": (1, 110, 5500), "single": (0, 80, 4000),
        })


if __name__ == "__main__":
    unittest.main()
