#!/usr/bin/env python3
"""Compare two release CLIs using temporary copies of the same SigLIP inputs."""
import argparse
import os
from pathlib import Path
import random
import shutil
import subprocess
import tempfile
import time


def measure(binary, root, label, pages):
    profile = root / label
    profile.mkdir()
    shutil.copytree(args.models / "base", profile / "models" / "base")
    command = [
        binary.resolve(), "local", "--gallery", root / "art", "--backend", "cuda",
        "--vision", "base", "--tagging", "false",
    ]
    if label == "current":
        command.extend(["--quality", "original"])
    durations = []
    for mode in ("cold", "resume"):
        start = time.perf_counter()
        result = subprocess.run(
            command + ["index"],
            env=dict(os.environ, PIXIV_MANAGER_CONFIG_DIR=str(profile)),
            capture_output=True,
            text=True,
            check=True,
        )
        seconds = time.perf_counter() - start
        if f"{pages} pages indexed" not in result.stderr:
            raise RuntimeError("CLI did not confirm the expected number of indexed pages")
        print(f"{label} {mode}   {seconds:.3f} seconds   {pages / seconds:.2f} pages/s")
        durations.append(seconds)
    return durations[0]


def main():
    candidates = sorted(
        p for p in args.gallery.glob("*/0.jpg")
        if not p.is_symlink() and not p.parent.is_symlink()
        and p.is_file() and p.stat().st_size < 6_000_000
    )
    if not 0 < args.count <= len(candidates):
        raise ValueError("Choose a positive count within the available sample")
    with tempfile.TemporaryDirectory() as temporary:
        root = Path(temporary)
        sample = random.Random(23).sample(candidates, args.count)
        for i, file in enumerate(sample, start=100000):
            folder = root / "art" / str(i)
            folder.mkdir(parents=True)
            shutil.copyfile(file, folder / "0.jpg")
        old = measure(args.baseline, root, "baseline", len(sample))
        new = measure(args.current, root, "current", len(sample))
        print(f"Cold indexing speedup   {old / new:.2f}×")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, required=True, help="Earlier CLI binary")
    parser.add_argument("--current", type=Path, required=True, help="New CLI binary")
    parser.add_argument("--models", type=Path, required=True, help="Directory containing the installed base pack")
    parser.add_argument("--gallery", type=Path, required=True)
    parser.add_argument("--count", type=int, default=512)
    args = parser.parse_args()
    main()
