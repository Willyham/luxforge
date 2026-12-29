"""The dates `warm_target.py` gives a checkout, as Cargo reads them."""
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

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
