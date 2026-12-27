"""Stdlib CLI preflight regressions; socket.create_connection is a mock sentinel, no real network."""
import os, runpy, sys, tempfile, unittest
import unittest.mock as mock

SCRIPT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "cull-bench.py")

class CullBenchCliPreflightTest(unittest.TestCase):
    def _run(self, *extra_args):
        connect = mock.Mock(side_effect=AssertionError("reached connection"))
        with tempfile.TemporaryDirectory() as tmp:
            argv = ["cull-bench.py", "18520", "/photos", "--label", tmp + "/bench", *extra_args]
            with mock.patch.object(sys, "argv", argv), mock.patch("socket.create_connection", connect):
                try:
                    runpy.run_path(SCRIPT, run_name="__main__")
                except SystemExit as exc:
                    return connect, exc
                except AssertionError:
                    return connect, None
        return connect, None

    def test_invalid_size_fails_before_connecting(self):
        for size in ("", "abc", "800", "800x", "0x600", "800x0", "800x600x2"):
            with self.subTest(size=size):
                connect, exit_ = self._run("--size", size)
                self.assertIsNotNone(exit_)
                self.assertIn(f"--size {size!r}", str(exit_.code))
                connect.assert_not_called()

    def test_valid_and_absent_size_reach_connection(self):
        for extra_args in (("--size", "800x600"), ()):
            with self.subTest(extra_args=extra_args):
                connect, exit_ = self._run(*extra_args)
                self.assertIsNone(exit_)
                connect.assert_called_once()

if __name__ == "__main__":
    unittest.main()
