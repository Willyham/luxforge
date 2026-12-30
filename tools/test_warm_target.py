"""The dates `warm_target.py` gives a checkout, as Cargo reads them."""
import os
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import warm_target


class WarmTarget(unittest.TestCase):
    def setUp(self):
        held = tempfile.TemporaryDirectory()
        self.addCleanup(held.cleanup)
        self.root = Path(held.name)
        subprocess.run(["git", "init", "-q"], cwd=self.root, check=True)
        for name in ("a/kept.rs", "a/edited.rs", "b/kept.rs", "b/removed.rs"):
            path = self.root / name
            path.parent.mkdir(exist_ok=True)
            path.write_text(name)
        self.add()

    def add(self):
        subprocess.run(["git", "add", "-A", "-f", "a", "b"], cwd=self.root, check=True)

    def old(self, name):
        return os.stat(self.root / name).st_mtime == warm_target.OLD

    def test_shared_inputs_refresh_the_snapshot_without_waiting_for_tomorrow(self):
        shader = self.root / "crates/luxforge-core/src/presence.wgsl"
        shader.parent.mkdir(parents=True)
        shader.write_text("a")
        lock = self.root / "Cargo.lock"
        lock.write_text("first")
        subprocess.run(["git", "add", "crates", "Cargo.lock"], cwd=self.root, check=True)
        self.assertTrue(warm_target.record(self.root))
        self.assertFalse(warm_target.record(self.root))
        shader.write_text("b")
        self.assertTrue(warm_target.record(self.root))
        shader.unlink()
        self.assertTrue(warm_target.record(self.root))
        lock.write_text("second")
        self.assertTrue(warm_target.record(self.root))

    def test_small_edits_wait_for_the_next_utc_day_and_unchanged_builds_need_no_save(self):
        state = self.root / warm_target.STATE
        warm_target.record(self.root)
        original = state.read_bytes()
        os.utime(state, (86000, 86000))
        with patch("warm_target.time.time", return_value=86400):
            self.assertFalse(warm_target.record(self.root))
        (self.root / "a/edited.rs").write_text("an isolated change")
        for now, save in ((86399, False), (86400, True)):
            # Each hosted job restores the same last uploaded snapshot.
            state.write_bytes(original)
            os.utime(state, (86000, 86000))
            with patch("warm_target.time.time", return_value=now):
                self.assertEqual(warm_target.record(self.root), save)

    def test_only_unchanged_files_and_directories_are_old(self):
        warm_target.record(self.root)
        (self.root / "a/edited.rs").write_text("edited")
        self.assertEqual(warm_target.apply(self.root), 1)
        self.assertTrue(self.old("a/kept.rs"))
        self.assertTrue(self.old("b/kept.rs"))
        self.assertTrue(self.old("b"))
        self.assertFalse(self.old("a/edited.rs"))
        self.assertFalse(self.old("a"))

    def test_added_and_removed_files_date_their_directory(self):
        warm_target.record(self.root)
        (self.root / "a/added.rs").write_text("added")
        (self.root / "b/removed.rs").unlink()
        self.add()
        warm_target.apply(self.root)
        self.assertFalse(self.old("a/added.rs"))
        self.assertFalse(self.old("a"))
        self.assertFalse(self.old("b"))
        self.assertTrue(self.old("b/kept.rs"))

    def test_a_file_edited_back_to_an_older_version_is_new(self):
        warm_target.record(self.root)
        path = self.root / "a/kept.rs"
        path.write_text("older")
        os.utime(path, (1, 1))
        warm_target.apply(self.root)
        self.assertFalse(self.old("a/kept.rs"))

    def test_without_a_recorded_build_nothing_is_dated(self):
        self.assertEqual(warm_target.apply(self.root), -1)
        self.assertFalse(self.old("a/kept.rs"))


if __name__ == "__main__":
    unittest.main()
