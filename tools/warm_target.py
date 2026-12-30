#!/usr/bin/env python3
"""Make a `target/` restored from another checkout's build usable by Cargo.

Cargo decides whether a workspace package is stale by comparing its files' modification times with
those of its last build. A fresh checkout gives every file the current time, so a restored `target/`
is rebuilt whole. `record` writes what the build was made from beside its outputs; `apply`, after a
later checkout restores them, gives every file whose content is unchanged an old time and every other
file the current one, so Cargo rebuilds exactly what changed and what depends on it.

A directory is dated by its listing: a build script told to watch one reruns when a file in it is
added, removed or changed.
"""
import argparse
import hashlib
import json
import os
import subprocess
import time
from pathlib import Path

OLD = 1_000_000_000
STATE = "target/source-state.json"
# A change here can make every dependent target compile again. Directory digests
# include their entire subtrees, including additions and removals.
SHARED = ("Cargo.lock", "Cargo.toml", ".cargo/", "rust-toolchain.toml", "crates/luxforge-core/")


def sources(root: Path) -> dict[str, str]:
    """Every tracked file and directory, each with a digest of its content."""
    listed = subprocess.run(
        ["git", "ls-files", "-z"], cwd=root, check=True, capture_output=True
    ).stdout
    digests: dict[str, str] = {}
    directories: dict[str, list[str]] = {}
    for name in sorted(os.fsdecode(entry) for entry in listed.split(b"\0") if entry):
        path = root / name
        if path.is_symlink() or not path.is_file():
            continue
        mode = path.stat().st_mode & 0o111
        digests[name] = f"{hashlib.sha256(path.read_bytes()).hexdigest()}{mode:o}"
        parent = os.path.dirname(name)
        while True:
            directories.setdefault(parent or ".", []).append(name)
            if not parent:
                break
            parent = os.path.dirname(parent)
    for name, files in directories.items():
        content = "\n".join(f"{file} {digests[file]}" for file in files)
        digests[name + "/"] = hashlib.sha256(content.encode()).hexdigest()
    return digests


def record(root: Path) -> bool:
    """Record the build and tell CI whether its snapshot is worth uploading."""
    state = root / STATE
    state.parent.mkdir(exist_ok=True)
    current = sources(root)
    save = True
    if state.is_file():
        previous = json.loads(state.read_text())
        # The restored archive retains the build's timestamps. Small edits can wait
        # for a new UTC day. This decision affects uploads only, never Cargo's inputs.
        new_day = state.stat().st_mtime // 86400 < time.time() // 86400
        shared_edit = any(previous.get(k) != current.get(k) for k in SHARED)
        save = shared_edit or (new_day and previous != current)
    state.write_text(json.dumps(current))
    return save


def apply(root: Path) -> int:
    """Date the checkout's files; the number that changed since the recorded build."""
    state = root / STATE
    if not state.is_file():
        print("No recorded build: everything is built.")
        return -1
    before = json.loads(state.read_text())
    now = time.time()
    changed = []
    for name, digest in sources(root).items():
        same = before.get(name) == digest
        os.utime(root / name, (OLD, OLD) if same else (now, now))
        if not same and not name.endswith("/"):
            changed.append(name)
    print(f"{len(changed)} files changed since the restored build.")
    for name in changed[:40]:
        print(f"  {name}")
    return len(changed)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["record", "apply"])
    action = parser.parse_args().action
    root = Path(__file__).resolve().parent.parent
    if action == "record":
        print("save=true" if record(root) else "save=false")
    else:
        apply(root)
