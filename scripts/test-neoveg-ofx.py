#!/usr/bin/env python3
"""OpenFX 1.4 host integration test harness for Bulldog Complements against Neoveg.

Supports two execution modes:
1. Linux Docker container (`--docker`):
   Builds all 9 Bulldog Complements Linux `.ofx.bundle` suites inside Docker and
   validates plugin loading & OpenFX descriptors via `neoveg --plugin-host probe-ofx`.
   Uses either the dedicated `docker/neoveg-ofx.Dockerfile` image (which clones
   `https://github.com/LARPFX-ori/neoveg.git`) or an existing local Neoveg container
   image + binary path (`--image` / `--neoveg-bin`).

2. Direct OpenFX 1.4 host verification (`--host-exe <path/to/neoveg>`):
   Runs both `probe-ofx` and (on Windows x86_64 where Neoveg implements `serve-ofx`)
   full OpenFX 1.4 lifecycle + RGBA32F rendering across every plugin in `dist/`,
   including pixel-level assertions for multi-clip General, Transition, and Text plugins.
"""

from __future__ import annotations

import argparse
import glob
import json
import math
import os
import struct
import subprocess
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
EXPECTED_SUITES = 9
EXPECTED_PLUGINS = 148


def send_msg(pipe, obj: dict, data: bytes = b"") -> None:
    payload = json.dumps(obj).encode("utf-8")
    pipe.write(struct.pack("<I", len(payload)))
    pipe.write(payload)
    pipe.write(struct.pack("<Q", len(data)))
    if data:
        pipe.write(data)
    pipe.flush()


def recv_msg(pipe) -> tuple[dict, bytes]:
    raw4 = pipe.read(4)
    if len(raw4) < 4:
        raise EOFError("truncated JSON length header from Neoveg host")
    jl = struct.unpack("<I", raw4)[0]
    j = pipe.read(jl)
    raw8 = pipe.read(8)
    if len(raw8) < 8:
        raise EOFError("truncated data length header from Neoveg host")
    dl = struct.unpack("<Q", raw8)[0]
    data = pipe.read(dl) if dl else b""
    return json.loads(j.decode("utf-8")), data


def make_gradient_frame(w: int, h: int, r_base: float, g_base: float, b_base: float) -> bytes:
    buf = bytearray(w * h * 16)
    off = 0
    for y in range(h):
        v = (y + 0.5) / h
        for x in range(w):
            u = (x + 0.5) / w
            r = min(1.0, max(0.0, r_base * (0.3 + 0.7 * u)))
            g = min(1.0, max(0.0, g_base * (0.3 + 0.7 * v)))
            b = b_base
            a = 1.0 if (x > 2 and y > 2) else 0.0
            struct.pack_into("<ffff", buf, off, r, g, b, a)
            off += 16
    return bytes(buf)


def make_solid_frame(w: int, h: int, r: float, g: float, b: float, a: float = 1.0) -> bytes:
    return struct.pack("<ffff", r, g, b, a) * (w * h)


def find_ofx_binaries(dist_dir: Path) -> list[Path]:
    patterns = [
        dist_dir / "Bulldog*.ofx.bundle" / "Contents" / "Win64" / "Bulldog*.ofx",
        dist_dir / "Bulldog*.ofx.bundle" / "Contents" / "Linux-x86-64" / "Bulldog*.ofx",
        dist_dir / "Bulldog*.ofx.bundle" / "Contents" / "MacOS" / "Bulldog*.ofx",
    ]
    for pat in patterns:
        matches = sorted(Path(p) for p in glob.glob(str(pat)))
        if matches:
            return matches
    return []


def run_serve_ofx_single(
    host_exe: Path,
    binary: Path,
    plugin_id: str,
    w: int,
    h: int,
    src_bytes: bytes,
    aux_map: dict[str, bytes],
    values: list[dict],
) -> tuple[dict, list[tuple[float, float, float, float]]]:
    proc = subprocess.Popen(
        [str(host_exe), "--plugin-host", "serve-ofx", str(binary), plugin_id],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    assert proc.stdin is not None and proc.stdout is not None and proc.stderr is not None
    try:
        hello, _ = recv_msg(proc.stdout)
        if not hello.get("ok"):
            raise RuntimeError(f"open failed: {hello}")
        aux_names = list(aux_map.keys())
        payload = src_bytes + b"".join(aux_map[name] for name in aux_names)
        send_msg(
            proc.stdin,
            {
                "w": w,
                "h": h,
                "time": 12.0,
                "fps": 30.0,
                "values": values,
                "aux_clips": aux_names,
            },
            payload,
        )
        reply, out_data = recv_msg(proc.stdout)
        if not reply.get("ok"):
            raise RuntimeError(f"render failed: {reply}")
        expected_len = w * h * 16
        if len(out_data) != expected_len:
            raise RuntimeError(f"output byte length {len(out_data)} != {expected_len}")
        pixels = [struct.unpack_from("<ffff", out_data, i * 16) for i in range(w * h)]
        for px in pixels:
            if not all(math.isfinite(c) for c in px):
                raise RuntimeError(f"non-finite output pixel: {px}")
        return hello, pixels
    finally:
        try:
            proc.stdin.close()
        except OSError:
            pass
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()


def run_host_verification(host_exe: Path, dist_dir: Path, probe_only: bool) -> int:
    binaries = find_ofx_binaries(dist_dir)
    if len(binaries) != EXPECTED_SUITES:
        print(
            f"ERROR: expected {EXPECTED_SUITES} packaged .ofx bundles in {dist_dir}, found {len(binaries)}",
            file=sys.stderr,
        )
        return 1

    w, h = 32, 32
    src_bytes = make_gradient_frame(w, h, 0.9, 0.5, 0.2)
    aux_bytes = make_gradient_frame(w, h, 0.1, 0.8, 0.9)

    total_plugins = 0
    failures: list[tuple[str, str]] = []
    by_bundle: dict[str, Path] = {}

    for binary in binaries:
        by_bundle[binary.stem] = binary
        probe_out = subprocess.check_output(
            [str(host_exe), "--plugin-host", "probe-ofx", str(binary)],
            text=True,
            timeout=30,
        )
        plugins = json.loads(probe_out)
        print(f"Suite {binary.name}: probed {len(plugins)} plugins")

        for entry in plugins:
            total_plugins += 1
            pid = entry["identifier"]
            if entry.get("api") != "OfxImageEffectPluginAPI" or entry.get("api_version") != 1:
                failures.append((pid, f"unexpected OpenFX API metadata: {entry}"))
                continue
            if not pid.startswith("br.com.bulldog.complements."):
                failures.append((pid, "identifier missing br.com.bulldog.complements.* prefix"))
                continue

            if probe_only:
                continue

            # Open with Neoveg serve-ofx and render a real RGBA32F frame.
            proc = subprocess.Popen(
                [str(host_exe), "--plugin-host", "serve-ofx", str(binary), pid],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
            )
            assert proc.stdin is not None and proc.stdout is not None and proc.stderr is not None
            try:
                hello, _ = recv_msg(proc.stdout)
                if not hello.get("ok"):
                    failures.append((pid, f"open failed: {hello}"))
                    continue
                ctx = hello.get("context", "")
                declared_aux = hello.get("aux_clips", [])
                req_aux = [
                    name
                    for name in declared_aux
                    if (ctx == "OfxImageEffectContextTransition" and name == "SourceTo")
                    or (ctx != "OfxImageEffectContextTransition" and name not in ("Source", "Output"))
                ]
                payload = bytearray(src_bytes)
                for _ in req_aux:
                    payload.extend(aux_bytes)
                values = (
                    [{"name": "Transition", "values": [0.5]}]
                    if ctx == "OfxImageEffectContextTransition"
                    else []
                )
                send_msg(
                    proc.stdin,
                    {
                        "w": w,
                        "h": h,
                        "time": 12.0,
                        "fps": 30.0,
                        "values": values,
                        "aux_clips": req_aux,
                    },
                    bytes(payload),
                )
                reply, out_data = recv_msg(proc.stdout)
                if not reply.get("ok"):
                    failures.append((pid, f"render failed: {reply}"))
                    continue
                if len(out_data) != w * h * 16:
                    failures.append((pid, f"unexpected output size {len(out_data)}"))
                    continue
                floats = struct.unpack(f"<{w * h * 4}f", out_data)
                if not all(math.isfinite(v) for v in floats):
                    failures.append((pid, "non-finite pixel rendered"))
                    continue
                print(f"  PASS {pid} (ctx={ctx}, aux={req_aux})")
            except Exception as exc:
                failures.append((pid, str(exc)))
            finally:
                try:
                    proc.stdin.close()
                except OSError:
                    pass
                try:
                    proc.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    proc.kill()

    if not probe_only and not failures:
        # Behavioral pixel assertions across key Filter, Transition, General, and String plugins.
        _, px_split = run_serve_ofx_single(
            host_exe,
            by_bundle["BulldogCaeruleusNebulosus"],
            "br.com.bulldog.complements.caeruleus_nebulosus.split_layout",
            32,
            32,
            make_solid_frame(32, 32, 0.9, 0.1, 0.1),
            {"Secondary": make_solid_frame(32, 32, 0.1, 0.1, 0.9)},
            [{"name": "divider_width", "values": [0.0]}],
        )
        assert px_split[16 * 32 + 4][0] > 0.8 and px_split[16 * 32 + 28][2] > 0.8

        _, px_text = run_serve_ofx_single(
            host_exe,
            by_bundle["BulldogCaeruleusNebulosus"],
            "br.com.bulldog.complements.caeruleus_nebulosus.text_title",
            32,
            32,
            make_solid_frame(32, 32, 0.05, 0.05, 0.05),
            {},
            [{"name": "font_size", "values": [0.25]}],
        )
        assert sum(1 for p in px_text if p[0] > 0.5) > 10

        _, px_cube = run_serve_ofx_single(
            host_exe,
            by_bundle["BulldogTransitions3d"],
            "br.com.bulldog.complements.transitions_3d.cube_spin",
            32,
            32,
            make_solid_frame(32, 32, 0.9, 0.1, 0.1),
            {"SourceTo": make_solid_frame(32, 32, 0.1, 0.2, 0.9)},
            [{"name": "Transition", "values": [0.5]}],
        )
        assert any(p[0] > 0.4 and p[2] < 0.2 for p in px_cube)
        assert any(p[2] > 0.4 and p[0] < 0.2 for p in px_cube)

        mask = bytearray(32 * 32 * 16)
        for y in range(10, 22):
            for x in range(10, 22):
                struct.pack_into("<ffff", mask, (y * 32 + x) * 16, 1.0, 1.0, 1.0, 1.0)
        _, px_clean = run_serve_ofx_single(
            host_exe,
            by_bundle["BulldogTrackerMan"],
            "br.com.bulldog.complements.tracker_man.clean_plate_fill",
            32,
            32,
            make_solid_frame(32, 32, 0.9, 0.1, 0.1),
            {
                "CleanPlate": make_solid_frame(32, 32, 0.1, 0.85, 0.1),
                "Mask": bytes(mask),
            },
            [{"name": "edge_feather", "values": [0.0]}],
        )
        assert px_clean[16 * 32 + 16][1] > 0.7 and px_clean[2 * 32 + 2][0] > 0.8
        print("Behavioral pixel assertions PASSED (split_layout, text_title, cube_spin, clean_plate_fill).")

    mode = "probe-ofx" if probe_only else "probe-ofx + serve-ofx"
    print(
        f"\n=== Neoveg OpenFX verification ({mode}): {total_plugins - len(failures)}/{total_plugins} passed ==="
    )
    if failures:
        for pid, reason in failures:
            print(f"  FAIL {pid}: {reason}", file=sys.stderr)
        return 1
    if total_plugins != EXPECTED_PLUGINS:
        print(
            f"ERROR: expected {EXPECTED_PLUGINS} plugins, probed {total_plugins}",
            file=sys.stderr,
        )
        return 1
    return 0


def run_docker_linux(args: argparse.Namespace) -> int:
    image = args.image
    if args.build_image or subprocess.call(
        ["docker", "image", "inspect", image],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    ) != 0:
        print(f"Building Docker image '{image}' from docker/neoveg-ofx.Dockerfile...")
        rc = subprocess.call(
            [
                "docker",
                "build",
                "-f",
                str(REPO_ROOT / "docker" / "neoveg-ofx.Dockerfile"),
                "-t",
                image,
                str(REPO_ROOT / "docker"),
            ]
        )
        if rc != 0:
            return rc

    docker_cmd = [
        "docker",
        "run",
        "--rm",
        "-v",
        f"{REPO_ROOT}:/src",
        "-v",
        "bulldog-target:/target",
        "-v",
        "bulldog-cargo:/usr/local/cargo/registry",
        "-e",
        "CARGO_TARGET_DIR=/target",
    ]
    if args.neoveg_volume:
        docker_cmd += ["-v", f"{args.neoveg_volume}:/neoveg-target:ro"]

    neoveg_bin = args.neoveg_bin
    inner_cmd = (
        "set -euo pipefail; "
        "cd /src; "
        "cargo build --workspace --exclude bulldog_gpu --release -j 4; "
        "cargo run --release -p bulldog_packager -- package --profile release --out-dir /target/dist; "
        f"python3 /src/scripts/test-neoveg-ofx.py --host-exe \"{neoveg_bin}\" --dist-dir /target/dist --probe-only"
    )
    docker_cmd += [image, "bash", "-lc", inner_cmd]
    return subprocess.call(docker_cmd)


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Validate Bulldog Complements OpenFX bundles with the Neoveg host."
    )
    parser.add_argument(
        "--docker",
        action="store_true",
        help="Build Linux bundles and run Neoveg probe-ofx inside a Linux Docker container.",
    )
    parser.add_argument(
        "--build-image",
        action="store_true",
        help="Rebuild the Docker image before running --docker.",
    )
    parser.add_argument(
        "--image",
        default="bulldog-neoveg-ofx",
        help="Docker image name for --docker (default: bulldog-neoveg-ofx).",
    )
    parser.add_argument(
        "--neoveg-bin",
        default="/opt/neoveg/bin/neoveg",
        help="Path to the Neoveg binary inside the Docker container.",
    )
    parser.add_argument(
        "--neoveg-volume",
        default="",
        help="Optional Docker volume mounted at /neoveg-target:ro (e.g. neoveg-target).",
    )
    parser.add_argument(
        "--host-exe",
        type=Path,
        help="Path to the Neoveg executable for direct OpenFX verification.",
    )
    parser.add_argument(
        "--dist-dir",
        type=Path,
        default=REPO_ROOT / "dist",
        help="Directory containing packaged Bulldog*.ofx.bundle folders (default: ./dist).",
    )
    parser.add_argument(
        "--probe-only",
        action="store_true",
        help="Run only `probe-ofx` (skip `serve-ofx` rendering, e.g. on Linux).",
    )
    args = parser.parse_args()

    if args.docker:
        return run_docker_linux(args)
    if args.host_exe:
        return run_host_verification(args.host_exe, args.dist_dir, args.probe_only)
    parser.error("Specify either --docker or --host-exe <path/to/neoveg>.")
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
