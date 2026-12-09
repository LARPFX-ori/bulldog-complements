#!/usr/bin/env python3
"""Render all Bulldog Complements OpenFX plugin previews and convert them to WebP for docs/."""

from __future__ import annotations

import shutil
import subprocess
import sys
from pathlib import Path

from PIL import Image


def main() -> int:
    repo_root = Path(__file__).resolve().parent.parent
    ppm_dir = repo_root / "target" / "preview-ppm"
    docs_previews = repo_root / "docs" / "previews"
    docs_data = repo_root / "docs" / "data"

    if ppm_dir.exists():
        shutil.rmtree(ppm_dir)

    cmd = [
        "cargo",
        "run",
        "--release",
        "-p",
        "bulldog_packager",
        "--",
        "render-previews",
        "--out-dir",
        str(ppm_dir),
    ]
    print("Running:", " ".join(cmd))
    subprocess.run(cmd, cwd=repo_root, check=True)

    docs_previews.mkdir(parents=True, exist_ok=True)
    docs_data.mkdir(parents=True, exist_ok=True)

    # Remove stale preview webp files before copying fresh ones.
    for old in docs_previews.glob("*.webp"):
        old.unlink()

    total_bytes = 0
    converted = 0
    for ppm_path in sorted(ppm_dir.glob("*.ppm")):
        out_path = docs_previews / f"{ppm_path.stem}.webp"
        with Image.open(ppm_path) as img:
            img.save(out_path, format="WEBP", quality=86, method=6)
        total_bytes += out_path.stat().st_size
        converted += 1

    manifest_src = ppm_dir / "effects-v0.1.0.json"
    manifest_dst = docs_data / "effects-v0.1.0.json"
    shutil.copy2(manifest_src, manifest_dst)

    kb = total_bytes / 1024.0
    print(f"Converted {converted} previews to WebP ({kb:.1f} KiB total) -> {docs_previews}")
    print(f"Manifest written -> {manifest_dst}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
