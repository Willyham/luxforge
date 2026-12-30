"""Hosted setup with isolated stand-ins for the installers and native compilers."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
STUB = """#!/bin/sh
tool=${0##*/}
echo "$tool $*" >> "$RUNNER_TEMP/trace"
case "$tool" in
  rustup) exit "${RUSTUP_STATUS:-0}" ;;
  sudo) exit "${APT_STATUS:-0}" ;;
  date) test "$*" = "-u +%Y%m%d%H" || exit 2; echo "$DAY$HOUR" ;;
  xcrun) echo "$RUNNER_TEMP" ;;
  *) echo "$tool $VERSION" ;;
esac
"""


class Setup(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.path = Path(temp.name)
        for name in ("bash", "sed", "git"):
            (self.path / name).symlink_to(shutil.which(name))
        for name in ("rustup", "rustc", "cc", "c++", "date", "xcrun", "sudo"):
            stub = self.path / name
            stub.write_text(STUB)
            stub.chmod(0o755)

    def setup(self, lane="test", status=0, **settings):
        output = self.path / "outputs"
        trace = self.path / "trace"
        output.write_text("")
        trace.write_text("")
        env = dict(os.environ, PATH=str(self.path), GITHUB_OUTPUT=str(output),
                   RUNNER_TEMP=str(self.path), RUNNER_OS="Linux",
                   LUXFORGE_RUNNER_IMAGE="ubuntu-24.04", DAY="20261229", HOUR="08", VERSION="1")
        env.update(settings)
        result = subprocess.run(["bash", "tools/ci-setup", lane], cwd=ROOT, env=env,
                                timeout=15, capture_output=True, text=True)
        self.assertEqual(result.returncode, status, result.stderr)
        self.trace = trace.read_text()
        return dict(line.split("=", 1) for line in output.read_text().splitlines())

    def test_install_failure_blocks_both_build_and_cache(self):
        for failure in ["RUSTUP_STATUS", "APT_STATUS"]:
            self.assertEqual(self.setup(status=7, **{failure: "7"}), {})
            self.assertIn("rustup toolchain install", self.trace)
            self.assertIn("sudo apt-get update", self.trace)
            self.assertNotIn("rustc --version", self.trace)

    def test_shards_get_the_heic_decoder_and_no_build_cache(self):
        self.assertEqual(self.setup("shard"), {})
        self.assertIn("libheif-plugin-libde265", self.trace)
        self.assertNotIn("build-essential", self.trace)

    def test_only_compatible_snapshots_share_a_restore_prefix(self):
        today = self.setup()
        self.assertIn("build-essential", self.trace)
        self.assertIn("--target wasm32-unknown-unknown", self.trace)
        self.assertTrue(today["key"].startswith(today["prefix"]))
        later = self.setup(HOUR="09")
        self.assertEqual(today["prefix"], later["prefix"])
        self.assertNotEqual(today["key"], later["key"])
        tomorrow = self.setup(DAY="20261230")
        self.assertEqual(today["prefix"], tomorrow["prefix"])
        self.assertNotEqual(today["key"], tomorrow["key"])
        for other in [
            self.setup("lint"), self.setup("release"), self.setup(VERSION="2"),
            self.setup(LUXFORGE_RUNNER_IMAGE="ubuntu-24.04-arm"), self.setup(DAY="20270101"),
        ]:
            self.assertNotEqual(today["prefix"], other["prefix"])

    def test_mac_cache_requires_matching_sdk_contents(self):
        sdk = self.path / "SDKSettings.json"
        settings = {"RUNNER_OS": "macOS", "LUXFORGE_RUNNER_IMAGE": "macos-15"}
        sdk.write_text("first")
        before = self.setup("release", **settings)
        self.assertNotIn("sudo", self.trace)
        sdk.write_text("second")
        self.assertNotEqual(before["prefix"], self.setup("release", **settings)["prefix"])


if __name__ == "__main__":
    unittest.main()
